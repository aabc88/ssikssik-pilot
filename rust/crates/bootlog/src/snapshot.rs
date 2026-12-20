//! Params copy and detached startup worker from manager/helpers.py::save_bootlog.
use openpilot_process_supervision::CapturedCommand;
use std::{
    ffi::OsStr,
    fs::{self, File, Metadata},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    thread::{self, JoinHandle},
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Process(#[from] openpilot_process_supervision::Error),
    #[error("Params copy failed; snapshot retained at {}: {failures:?}", .snapshot.display())]
    Copy {
        snapshot: PathBuf,
        failures: Vec<(PathBuf, String)>,
    },
}

pub struct Snapshot {
    path: PathBuf,
}

impl Snapshot {
    pub fn run_executable(self, binary: &Path, launcher: &Path) -> Result<(), Error> {
        let cwd = binary.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "bootlog executable has no parent",
            )
        })?;
        let mut child = CapturedCommand {
            launcher: launcher.to_owned(),
            cwd: cwd.to_owned(),
            argv: vec![binary.as_os_str().to_owned()],
        }
        .spawn_inherited_with_env(&[(
            "PARAMS_COPY_PATH".into(),
            self.path.clone().into_os_string(),
        )])?;
        child.process.wait()?;
        fs::remove_dir_all(self.path)?;
        Ok(())
    }
    pub fn capture(params_directory: &Path, temp_root: &Path) -> Result<Self, Error> {
        // Keep the directory on copy/thread/spawn errors, matching mkdtemp without finally.
        let path = tempfile::Builder::new()
            .prefix("bootlog-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(temp_root)?
            .keep();
        let name = params_directory
            .file_name()
            .unwrap_or_else(|| OsStr::new(""));
        let mut failures = Vec::new();
        // AGNOS uses d_tmp and Params::open_namespace creates .tmp_<random>.
        // Accept a direct sibling only, never an arbitrary root link or a
        // chain. copy_tree checks the sibling itself with lstat.
        let mut source = params_directory.to_owned();
        if name == "d" {
            if let Ok(target) = fs::read_link(params_directory) {
                if let Some(leaf) = target.file_name().and_then(OsStr::to_str) {
                    let sibling = params_directory.with_file_name(leaf);
                    let generated = leaf.strip_prefix(".tmp_").is_some_and(|suffix| {
                        !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
                    });
                    if (leaf == "d_tmp" || generated)
                        && (target == Path::new(leaf)
                            || (target.is_absolute() && target == sibling))
                    {
                        source = sibling;
                    }
                }
            }
        }
        copy_tree(&source, &path.join(name), &mut failures);
        if !failures.is_empty() {
            return Err(Error::Copy {
                snapshot: path,
                failures,
            });
        }
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn run(self, loggerd_directory: &Path, launcher: &Path) -> Result<(), Error> {
        let binary = loggerd_directory.join("bootlog");
        if binary.exists() {
            // An unsuccessful child exit still returns normally and triggers cleanup.
            let mut child = CapturedCommand {
                launcher: launcher.to_owned(),
                cwd: loggerd_directory.to_owned(),
                argv: vec![binary.into_os_string()],
            }
            .spawn_inherited_with_env(&[(
                "PARAMS_COPY_PATH".into(),
                self.path.clone().into_os_string(),
            )])?;
            child.process.wait()?;
        }
        fs::remove_dir_all(self.path)?;
        Ok(())
    }

    pub fn launch(
        self,
        loggerd_directory: PathBuf,
        launcher: PathBuf,
    ) -> io::Result<JoinHandle<Result<(), Error>>> {
        // Dropping the handle detaches the worker; Rust does not join it at process exit.
        thread::Builder::new()
            .name("bootlog".into())
            .spawn(move || {
                let result = self.run(&loggerd_directory, &launcher);
                if let Err(error) = &result {
                    eprintln!("bootlog snapshot worker: {error}");
                }
                result
            })
    }
}

pub fn save_bootlog(
    params_directory: &Path,
    loggerd_directory: &Path,
    launcher: &Path,
) -> Result<JoinHandle<Result<(), Error>>, Error> {
    let snapshot = Snapshot::capture(params_directory, &std::env::temp_dir())?;
    Ok(snapshot.launch(loggerd_directory.to_owned(), launcher.to_owned())?)
}

pub fn save_bootlog_executable(
    params_directory: &Path,
    binary: &Path,
    launcher: &Path,
) -> Result<JoinHandle<Result<(), Error>>, Error> {
    if !fs::metadata(binary)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bootlog executable is not a file",
        )
        .into());
    }
    let snapshot = Snapshot::capture(params_directory, &std::env::temp_dir())?;
    let binary = binary.to_owned();
    let launcher = launcher.to_owned();
    Ok(thread::Builder::new()
        .name("bootlog".into())
        .spawn(move || {
            let result = snapshot.run_executable(&binary, &launcher);
            if let Err(error) = &result {
                eprintln!("bootlog snapshot worker: {error}");
            }
            result
        })?)
}

fn is_skippable_entry_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
    ) || rustix::io::Errno::from_io_error(error) == Some(rustix::io::Errno::LOOP)
}

fn copy_tree(source: &Path, destination: &Path, failures: &mut Vec<(PathBuf, String)>) {
    let mut operation = || -> io::Result<()> {
        let dir_meta = fs::symlink_metadata(source)?;
        if !dir_meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Params copy source is not a real directory",
            ));
        }
        let entries = fs::read_dir(source)?.collect::<io::Result<Vec<_>>>()?;
        fs::create_dir_all(destination)?;
        for entry in entries {
            let source = entry.path();
            let target = destination.join(entry.file_name());
            let metadata = match fs::symlink_metadata(&source) {
                Ok(metadata) => metadata,
                Err(error) if is_skippable_entry_error(&error) => {
                    eprintln!(
                        "WARNING: save_bootlog skipped unreadable param {}: {error}",
                        source.display()
                    );
                    continue;
                }
                Err(error) => {
                    failures.push((source, error.to_string()));
                    continue;
                }
            };
            if metadata.file_type().is_symlink() {
                eprintln!(
                    "WARNING: save_bootlog skipped symlink param {}",
                    source.display()
                );
                continue;
            }
            if metadata.is_dir() {
                copy_tree(&source, &target, failures);
            } else {
                let result = if metadata.file_type().is_fifo() {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "named pipe in Params copy",
                    ))
                } else {
                    copy_file(&source, &target)
                        .and_then(|file_meta| copy_stat(&source, &target, &file_meta))
                };
                if let Err(error) = result {
                    if is_skippable_entry_error(&error) {
                        let _ = fs::remove_file(&target);
                        eprintln!(
                            "WARNING: save_bootlog skipped unreadable param {}: {error}",
                            source.display()
                        );
                    } else {
                        failures.push((source, error.to_string()));
                    }
                }
            }
        }
        copy_stat(source, destination, &dir_meta)
    };
    if let Err(error) = operation() {
        failures.push((source.to_owned(), error.to_string()));
    }
}

fn copy_file(source: &Path, destination: &Path) -> io::Result<Metadata> {
    use rustix::fs::{open, Mode, OFlags};
    let fd = open(
        source,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut input = File::from(fd);
    let metadata = match input.metadata() {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => {
            let _ = nix::unistd::close(input);
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "non-regular file in Params copy",
            ));
        }
        Err(error) => {
            let _ = nix::unistd::close(input);
            return Err(error);
        }
    };
    let result = (|| {
        let mut output = File::create(destination)?;
        let copied = io::copy(&mut input, &mut output);
        nix::unistd::close(output)?;
        copied.map(|_| metadata)
    })();
    nix::unistd::close(input)?;
    result
}

fn copy_stat(source: &Path, destination: &Path, metadata: &Metadata) -> io::Result<()> {
    let times = rustix::fs::Timestamps {
        last_access: rustix::fs::Timespec {
            tv_sec: metadata.atime(),
            tv_nsec: metadata.atime_nsec(),
        },
        last_modification: rustix::fs::Timespec {
            tv_sec: metadata.mtime(),
            tv_nsec: metadata.mtime_nsec(),
        },
    };
    rustix::fs::utimensat(
        rustix::fs::CWD,
        destination,
        &times,
        rustix::fs::AtFlags::empty(),
    )?;
    copy_xattrs(source, destination)?;
    fs::set_permissions(destination, metadata.permissions())
}

fn copy_xattrs(source: &Path, destination: &Path) -> io::Result<()> {
    use rustix::{
        fs::{getxattr, listxattr, setxattr, XattrFlags},
        io::Errno,
    };
    let mut names = vec![0u8; 65536];
    let size = match listxattr(source, names.as_mut_slice()) {
        Ok(size) => size,
        Err(Errno::NOTSUP | Errno::NODATA | Errno::INVAL) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for name in names[..size]
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let mut value = vec![0u8; 65536];
        let result =
            getxattr(source, OsStr::from_bytes(name), value.as_mut_slice()).and_then(|size| {
                setxattr(
                    destination,
                    OsStr::from_bytes(name),
                    &value[..size],
                    XattrFlags::empty(),
                )
            });
        match result {
            Ok(())
            | Err(Errno::PERM | Errno::NOTSUP | Errno::NODATA | Errno::INVAL | Errno::ACCESS) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_skips_unreadable_param_and_preserves_readable_ones() {
        let root = tempfile::tempdir().unwrap();
        let params_dir = root.path().join("params/d");
        let temp_root = root.path().join("tmp");
        fs::create_dir_all(&params_dir).unwrap();
        fs::create_dir_all(&temp_root).unwrap();

        fs::write(params_dir.join("GitBranch"), b"ssikssik-rust").unwrap();
        let blocked = params_dir.join("UsbGpuStartupFailed");
        fs::write(&blocked, b"1").unwrap();
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();

        let unreadable = matches!(
            File::open(&blocked),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied
        );
        let result = Snapshot::capture(&params_dir, &temp_root);
        let _ = fs::set_permissions(&blocked, fs::Permissions::from_mode(0o600));

        let snapshot = result.expect("snapshot must skip unreadable param files");
        let copied = snapshot.path().join("d");
        assert_eq!(
            fs::read_to_string(copied.join("GitBranch")).unwrap(),
            "ssikssik-rust"
        );
        if unreadable {
            assert!(!copied.join("UsbGpuStartupFailed").exists());
        }
        fs::remove_dir_all(snapshot.path()).unwrap();
    }

    #[test]
    fn capture_reports_missing_params_directory() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing/d");
        let temp_root = root.path().join("tmp");
        fs::create_dir_all(&temp_root).unwrap();

        match Snapshot::capture(&missing, &temp_root) {
            Err(Error::Copy { snapshot, failures }) => {
                assert!(!failures.is_empty());
                let _ = fs::remove_dir_all(snapshot);
            }
            Ok(snapshot) => {
                let _ = fs::remove_dir_all(snapshot.path());
                panic!("missing params root must return Error::Copy");
            }
            Err(other) => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn capture_accepts_only_direct_params_aliases() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let params = root.path().join("params");
        let alias = params.join("d");
        let actual = params.join("d_tmp");
        fs::create_dir_all(&actual).unwrap();
        fs::write(actual.join("GitBranch"), b"branch").unwrap();
        symlink(root.path(), actual.join("NestedLink")).unwrap();
        for target in [actual.as_path(), Path::new("d_tmp")] {
            symlink(target, &alias).unwrap();
            let snapshot = Snapshot::capture(&alias, root.path()).unwrap();
            let copied = snapshot.path().join("d");
            assert!(copied.symlink_metadata().unwrap().is_dir());
            assert_eq!(fs::read(copied.join("GitBranch")).unwrap(), b"branch");
            assert!(!copied.join("NestedLink").is_symlink());
            fs::remove_file(&alias).unwrap();
        }
        let outside = root.path().join("d_tmp");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, &alias).unwrap();
        assert!(matches!(
            Snapshot::capture(&alias, root.path()),
            Err(Error::Copy { .. })
        ));
        fs::remove_file(&alias).unwrap();
        for target in ["..", "../params/d_tmp", "d", "other"] {
            symlink(target, &alias).unwrap();
            assert!(matches!(
                Snapshot::capture(&alias, root.path()),
                Err(Error::Copy { .. })
            ));
            fs::remove_file(&alias).unwrap();
        }
        fs::rename(&actual, params.join("other")).unwrap();
        symlink("other", &actual).unwrap();
        symlink("d_tmp", &alias).unwrap();
        assert!(matches!(
            Snapshot::capture(&alias, root.path()),
            Err(Error::Copy { .. })
        ));
    }

    #[test]
    fn capture_skips_symlink_files_and_directories() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let params_dir = root.path().join("params/d");
        let temp_root = root.path().join("tmp");
        let outside = root.path().join("outside");
        fs::create_dir_all(&params_dir).unwrap();
        fs::create_dir_all(&temp_root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("secret");
        fs::write(&secret, b"TOP_SECRET").unwrap();

        fs::write(params_dir.join("GitBranch"), b"ssikssik-rust").unwrap();
        symlink(&secret, params_dir.join("SecretLink")).unwrap();
        symlink(&outside, params_dir.join("OutsideDir")).unwrap();

        let snapshot = Snapshot::capture(&params_dir, &temp_root).unwrap();
        let copied = snapshot.path().join("d");
        assert_eq!(
            fs::read_to_string(copied.join("GitBranch")).unwrap(),
            "ssikssik-rust"
        );
        assert!(!copied.join("SecretLink").exists());
        assert!(!copied.join("OutsideDir").exists());
        fs::remove_dir_all(snapshot.path()).unwrap();
    }
}
