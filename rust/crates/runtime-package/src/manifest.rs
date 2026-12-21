use crate::Error;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub path: PathBuf,
    pub sha256: String,
    pub executable: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: u32,
    pub source_commit: String,
    pub agnos_version: String,
    pub files: Vec<Artifact>,
}

const BOOT_READ_BYTES: usize = 256 * 1024;

impl Manifest {
    pub fn verify_identity(&self, root: &Path) -> Result<(), Error> {
        if root.join(".git").try_exists()? {
            self.verify_git_head(root)?;
            // Without packaged metadata the checkout's metadata commit is this
            // same HEAD. Skip the Git queries for branch, origin, date and dirty
            // state, which nothing here compares, but still require the version
            // header and release notes that the metadata reads.
            if !root
                .join(openpilot_runtime_version::BUILD_METADATA_FILENAME)
                .try_exists()?
            {
                openpilot_runtime_version::get_version(root)?;
                openpilot_runtime_version::get_release_notes(root)?;
                return Ok(());
            }
        }
        self.verify_metadata(root)
    }

    pub(crate) fn verify_git_head(&self, root: &Path) -> Result<(), Error> {
        if openpilot_runtime_version::git::get_head(Some(root))? != self.source_commit {
            return Err(Error::Configuration(
                "runtime package source commit differs from Git HEAD".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn verify_metadata(&self, root: &Path) -> Result<(), Error> {
        let metadata = openpilot_runtime_version::get_build_metadata(root)?;
        if !metadata.openpilot.git_commit.text_eq(&self.source_commit) {
            return Err(Error::Configuration(
                "runtime package source commit differs from checkout metadata".into(),
            ));
        }
        Ok(())
    }

    pub fn read(root: &Path) -> Result<Self, Error> {
        Ok(serde_json::from_reader(File::open(
            root.join("rust/runtime-manifest.json"),
        )?)?)
    }

    /// Parse one bounded snapshot and bind its exact bytes for descendant admission.
    pub fn read_with_digest(root: &Path) -> Result<(Self, String), Error> {
        let mut bytes = Vec::new();
        File::open(root.join("rust/runtime-manifest.json"))?
            .take((4 << 20) + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 4 << 20 {
            return Err(Error::Configuration("runtime manifest size limit".into()));
        }
        let digest = format!("{:x}", Sha256::digest(&bytes));
        Ok((serde_json::from_slice(&bytes)?, digest))
    }

    /// Carry only the verified snapshot identity into descendant process state.
    pub fn bind_descendant(
        command: &mut std::process::Command,
        root: &Path,
        digest: &str,
    ) -> Result<(), Error> {
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(Error::Configuration(
                "invalid descendant manifest identity".into(),
            ));
        }
        command
            .env("CARROT_RUNTIME_MANIFEST_SHA256", digest)
            .env("CARROT_RUNTIME_ROOT", root);
        Ok(())
    }

    fn verify_header(&self) -> Result<(), Error> {
        if self.schema != 1
            || self.source_commit.len() != 40
            || !self
                .source_commit
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || self.agnos_version != "20.8"
        {
            return Err(Error::Configuration(
                "invalid runtime manifest identity or required AGNOS version".into(),
            ));
        }
        Ok(())
    }

    pub fn verify(&self, root: &Path, required_executables: &[&str]) -> Result<(), Error> {
        self.verify_with_workers(root, required_executables, 1)
    }

    /// Only the launcher, before starting services, may use multiple readers.
    pub fn verify_for_boot(&self, root: &Path, required_executables: &[&str]) -> Result<(), Error> {
        // Leave bandwidth for the two spinner readers and Git metadata. With
        // shared model files, fewer streams also compete with the largest read.
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        self.verify_with_workers(root, required_executables, workers)
    }

    fn verify_with_workers(
        &self,
        root: &Path,
        required_executables: &[&str],
        workers: usize,
    ) -> Result<(), Error> {
        self.verify_header()?;
        let root = root.canonicalize()?;
        let mut entries = BTreeMap::new();
        for artifact in &self.files {
            if entries.insert(&artifact.path, artifact).is_some() {
                return Err(Error::Configuration(format!(
                    "invalid or duplicate runtime artifact: {}",
                    artifact.path.display()
                )));
            }
            if workers <= 1 {
                artifact.verify(&root)?;
            }
        }
        if workers > 1 {
            Self::verify_parallel(&self.files, &root, workers, true)?;
        }
        for required in required_executables {
            if !entries
                .get(&PathBuf::from(required))
                .is_some_and(|artifact| artifact.executable)
            {
                return Err(Error::Configuration(format!(
                    "required executable absent from runtime manifest: {required}"
                )));
            }
        }
        let binaries = root.join("rust/bin");
        if binaries.exists() {
            let mut directories = vec![binaries];
            while let Some(directory) = directories.pop() {
                for entry in fs::read_dir(directory)? {
                    let entry = entry?;
                    let path = entry.path();
                    if entry.file_type()?.is_dir() {
                        directories.push(path);
                    } else {
                        let relative = path.strip_prefix(&root).map_err(|error| {
                            Error::Configuration(format!("invalid runtime artifact path: {error}"))
                        })?;
                        if !entries.contains_key(&relative.to_path_buf()) {
                            return Err(Error::Configuration(format!(
                                "installed runtime artifact absent from manifest: {}",
                                relative.display()
                            )));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn verify_parallel(
        files: &[Artifact],
        root: &Path,
        workers: usize,
        group_links: bool,
    ) -> Result<(), Error> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Equal digests only schedule candidates together. They never establish
        // file identity. Bound each batch so independent copies can still fan out.
        let mut jobs: Vec<Vec<usize>> = Vec::new();
        let mut groups = BTreeMap::new();
        for (index, artifact) in files.iter().enumerate() {
            let job = if group_links {
                *groups.entry(&artifact.sha256).or_insert(jobs.len())
            } else {
                jobs.len()
            };
            if job == jobs.len() {
                jobs.push(Vec::new());
            }
            jobs[job].push(index);
            if jobs[job].len() == 8 {
                groups.remove(&artifact.sha256);
            }
        }
        // Claim files dynamically: small metadata files and large models are interleaved.
        // The counter only assigns indices. Results are synchronized by joining every reader.
        let next = AtomicUsize::new(0);
        let shared_bytes = std::sync::atomic::AtomicU64::new(0);
        let check = || {
            // Reuse one buffer per reader across all files, including tiny metadata.
            let mut buffer = vec![0; BOOT_READ_BYTES];
            loop {
                let job = jobs.get(next.fetch_add(1, Ordering::Relaxed))?;
                let mut previous = None;
                for &index in job {
                    match files[index].verify_shared(root, &mut buffer, &mut previous) {
                        Ok(0) => (),
                        Ok(bytes) => {
                            shared_bytes.fetch_add(bytes, Ordering::Relaxed);
                        }
                        Err(error) => {
                            next.store(jobs.len(), Ordering::Relaxed);
                            return Some((index, error));
                        }
                    }
                }
            }
        };
        std::thread::scope(|scope| {
            let mut readers = Vec::new();
            for _ in 1..workers.min(jobs.len()) {
                // If threads are scarce the caller still drains the same queue.
                match std::thread::Builder::new().spawn_scoped(scope, check) {
                    Ok(reader) => readers.push(reader),
                    Err(_) => break,
                }
            }
            let mut failure = check();
            for reader in readers {
                let result = reader.join().unwrap_or_else(|_| {
                    Some((
                        usize::MAX,
                        Error::Configuration("runtime verification worker panicked".into()),
                    ))
                });
                if let Some((index, error)) = result {
                    if failure.as_ref().is_none_or(|(first, _)| index < *first) {
                        failure = Some((index, error));
                    }
                }
            }
            failure.map_or(Ok(()), |(_, error)| Err(error))
        })?;
        if group_links {
            eprintln!(
                "runtime package: paths={} hardlink_shared_bytes={}",
                files.len(),
                shared_bytes.load(Ordering::Relaxed)
            );
        }
        Ok(())
    }

    /// Check only the named files with the same per-file rules as `verify`, for
    /// code that must run before the full check. Each must be listed exactly once.
    pub fn verify_artifacts(&self, root: &Path, paths: &[&str]) -> Result<(), Error> {
        self.verify_header()?;
        let root = root.canonicalize()?;
        // Walk the manifest once, retaining its large-first order. Never
        // accept a missing or ambiguous entry, even for a library alias.
        let mut wanted: BTreeMap<&Path, bool> =
            paths.iter().map(|p| (Path::new(p), false)).collect();
        let invalid = |path: &Path| {
            Error::Configuration(format!(
                "runtime artifact absent or duplicate in manifest: {}",
                path.display()
            ))
        };
        let mut selected = Vec::with_capacity(wanted.len());
        for file in &self.files {
            if let Some(found) = wanted.get_mut(file.path.as_path()) {
                if *found {
                    return Err(invalid(&file.path));
                }
                *found = true;
                selected.push(file.clone());
            }
        }
        if let Some((path, _)) = wanted.iter().find(|(_, found)| !**found) {
            return Err(invalid(path));
        }
        // Keep this pool small: the full verification runs at the same time.
        let readers = std::thread::available_parallelism().map_or(1, |n| n.get().min(2));
        Self::verify_parallel(&selected, &root, readers, false)
    }
}

// Pin the verified inode until the next candidate is opened. No result is
// shared between workers, spinner checks, verification passes or boots.
struct VerifiedFile {
    _pin: File,
    metadata: fs::Metadata,
    sha256: String,
}

fn same_version(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.len() == b.len()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.mode() == b.mode()
        && a.nlink() == b.nlink()
}

impl Artifact {
    /// `root` must already be canonical.
    fn verify(&self, root: &Path) -> Result<(), Error> {
        self.verify_buffered(root, &mut [0; 65536])
    }

    fn verify_buffered(&self, root: &Path, buffer: &mut [u8]) -> Result<(), Error> {
        self.verify_shared(root, buffer, &mut None).map(|_| ())
    }

    /// Returns the number of bytes already hashed through another live link.
    fn verify_shared(
        &self,
        root: &Path,
        buffer: &mut [u8],
        previous: &mut Option<VerifiedFile>,
    ) -> Result<u64, Error> {
        if buffer.is_empty() {
            return Err(Error::Configuration("empty verification buffer".into()));
        }
        if self.path.as_os_str().is_empty()
            || !self
                .path
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            return Err(Error::Configuration(format!(
                "invalid or duplicate runtime artifact: {}",
                self.path.display()
            )));
        }
        let path = root.join(&self.path).canonicalize()?;
        if !path.starts_with(root) {
            return Err(Error::Configuration(format!(
                "runtime artifact escapes checkout: {}",
                self.path.display()
            )));
        }
        let metadata = fs::metadata(&path)?;
        if !metadata.is_file() || (self.executable && metadata.permissions().mode() & 0o111 == 0) {
            return Err(Error::Configuration(format!(
                "runtime artifact has wrong file type or mode: {}",
                self.path.display()
            )));
        }
        let mut file = File::open(&path)?;
        // Check the opened object, including each alias's executable policy,
        // before considering reuse. Fail closed on a replacement during open.
        let opened = file.metadata()?;
        if !same_version(&metadata, &opened) {
            return Err(Error::Configuration(format!(
                "runtime artifact changed while opening: {}",
                self.path.display()
            )));
        }
        if opened.nlink() > 1
            && previous
                .as_ref()
                .is_some_and(|p| p.sha256 == self.sha256 && same_version(&p.metadata, &opened))
        {
            return Ok(opened.len());
        }
        #[cfg(target_os = "linux")]
        let mut read_ahead = if buffer.len() == BOOT_READ_BYTES && metadata.len() >= 8 * 1024 * 1024
        {
            let _ = rustix::fs::fadvise(&file, 0, None, rustix::fs::Advice::Sequential);
            Some((0u64, 0u64))
        } else {
            None
        };
        let mut digest = Sha256::new();
        loop {
            let count = file.read(buffer)?;
            if count == 0 {
                break;
            }
            #[cfg(target_os = "linux")]
            if let Some((offset, scheduled)) = read_ahead.as_mut() {
                const WINDOW: u64 = 1024 * 1024;
                *offset += count as u64;
                // Request the next window while hashing this one. Hints never
                // replace reads and a kernel declining them is harmless.
                if *offset > *scheduled {
                    *scheduled += WINDOW;
                    if *scheduled < metadata.len() {
                        let _ = rustix::fs::fadvise(
                            &file,
                            *scheduled,
                            std::num::NonZeroU64::new(WINDOW),
                            rustix::fs::Advice::WillNeed,
                        );
                    }
                }
            }
            digest.update(&buffer[..count]);
        }
        if format!("{:x}", digest.finalize()) != self.sha256 {
            return Err(Error::Configuration(format!(
                "runtime artifact digest mismatch: {}",
                self.path.display()
            )));
        }
        if opened.nlink() > 1 {
            if !same_version(&opened, &file.metadata()?) {
                return Err(Error::Configuration(format!(
                    "runtime artifact changed while hashing: {}",
                    self.path.display()
                )));
            }
            *previous = Some(VerifiedFile {
                _pin: file,
                metadata: opened,
                sha256: self.sha256.clone(),
            });
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_identity_checks_head_version_header_and_packaged_metadata() {
        use std::process::Command;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "--quiet"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "commit.gpgsign", "false"]);
        fs::write(root.join("README.md"), "v1\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "--quiet", "-m", "v1"]);
        let manifest = |source_commit: String| Manifest {
            schema: 1,
            source_commit,
            agnos_version: "20.8".into(),
            files: Vec::new(),
        };
        let head = manifest(git(&["rev-parse", "HEAD"]));

        // No origin or upstream branch: HEAD and the version header decide.
        assert!(
            head.verify_identity(root).is_err(),
            "version header is required"
        );
        fs::create_dir_all(root.join("openpilot/common")).unwrap();
        fs::write(
            root.join("openpilot/common/version.h"),
            r#"#define VERSION "test""#,
        )
        .unwrap();
        fs::write(root.join("RELEASES.md"), "notes").unwrap();
        head.verify_identity(root).unwrap();
        let other = manifest("b".repeat(40));
        assert!(other
            .verify_identity(root)
            .unwrap_err()
            .to_string()
            .contains("Git HEAD"));

        // Packaged metadata, when present, is still compared as well.
        let build = root.join(openpilot_runtime_version::BUILD_METADATA_FILENAME);
        let packaged = |commit: &str| {
            fs::write(
                &build,
                format!(r#"{{"openpilot": {{"git_commit": "{commit}"}}}}"#),
            )
            .unwrap();
        };
        packaged(&"c".repeat(40));
        let error = head.verify_identity(root).unwrap_err().to_string();
        assert!(error.contains("checkout metadata"), "{error}");
        packaged(&head.source_commit);
        head.verify_identity(root).unwrap();
    }

    #[test]
    fn verify_artifacts_checks_only_named_files_with_full_rules() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("rust/bin")).unwrap();
        fs::write(root.join("rust/bin/tool"), "tool").unwrap();
        fs::write(root.join("rust/bin/other"), "changed").unwrap();
        let sha = |text: &str| format!("{:x}", Sha256::digest(text));
        let artifact = |path: &str, text: &str| Artifact {
            path: path.into(),
            sha256: sha(text),
            executable: false,
        };
        let mut manifest = Manifest {
            schema: 1,
            source_commit: "a".repeat(40),
            agnos_version: "20.8".into(),
            files: vec![
                artifact("rust/bin/tool", "tool"),
                artifact("rust/bin/other", "other"),
            ],
        };
        // Only the named file is checked; the stale other file is left to `verify`.
        manifest.verify_artifacts(root, &["rust/bin/tool"]).unwrap();
        assert!(manifest.verify(root, &[]).is_err());
        let error = |manifest: &Manifest, path: &str| {
            manifest
                .verify_artifacts(root, &[path])
                .unwrap_err()
                .to_string()
        };
        assert!(error(&manifest, "rust/bin/other").contains("digest mismatch"));
        assert!(error(&manifest, "rust/bin/absent").contains("absent or duplicate"));
        manifest.files[0].executable = true;
        assert!(error(&manifest, "rust/bin/tool").contains("wrong file type or mode"));
        manifest.files[0].executable = false;
        manifest.files.push(artifact("rust/bin/tool", "tool"));
        assert!(error(&manifest, "rust/bin/tool").contains("absent or duplicate"));
        manifest.files.pop();
        manifest.agnos_version = "19.8".into();
        assert!(error(&manifest, "rust/bin/tool").contains("AGNOS"));
    }

    #[test]
    fn precheck_verifies_every_alias_and_rejects_partial_sets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let payload = vec![9; BOOT_READ_BYTES + 1];
        fs::write(root.join("real"), &payload).unwrap();
        fs::hard_link(root.join("real"), root.join("hard")).unwrap();
        std::os::unix::fs::symlink("real", root.join("link")).unwrap();
        let paths = ["link", "real", "hard"];
        let mut manifest = Manifest {
            schema: 1,
            source_commit: "a".repeat(40),
            agnos_version: "20.8".into(),
            files: paths
                .iter()
                .rev()
                .map(|path| Artifact {
                    path: PathBuf::from(path),
                    executable: false,
                    sha256: format!("{:x}", Sha256::digest(&payload)),
                })
                .collect(),
        };
        manifest.verify_artifacts(root, &paths).unwrap();
        for i in 0..manifest.files.len() {
            let original = std::mem::replace(&mut manifest.files[i].sha256, "0".repeat(64));
            let error = manifest
                .verify_artifacts(root, &paths)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("digest mismatch")
                    && error.contains(manifest.files[i].path.to_str().unwrap())
            );
            manifest.files[i].sha256 = original;
        }
        manifest.files.push(manifest.files[0].clone());
        assert!(manifest.verify_artifacts(root, &paths).is_err());
        manifest.files.pop();
        manifest.files.pop();
        assert!(manifest.verify_artifacts(root, &paths).is_err());
    }

    #[test]
    fn reuse_requires_a_live_matching_inode_and_independent_path_checks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("model");
        let alias = root.join("alias");
        fs::write(&path, b"original").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::hard_link(&path, &alias).unwrap();
        let first = Artifact {
            path: "model".into(),
            executable: false,
            sha256: format!("{:x}", Sha256::digest(b"original")),
        };
        let mut second = Artifact {
            path: "alias".into(),
            ..first.clone()
        };
        let mut previous = None;
        let mut buf = [0; 16];
        first.verify_shared(&root, &mut buf, &mut previous).unwrap();
        assert_eq!(&buf[..8], b"original");
        buf.fill(0);
        second
            .verify_shared(&root, &mut buf, &mut previous)
            .unwrap();
        assert_eq!(buf, [0; 16]); // Same open inode, no second content read.
        second.executable = true;
        assert!(second
            .verify_shared(&root, &mut buf, &mut previous)
            .is_err());
        second.executable = false;
        let mut wrong = second.clone();
        wrong.sha256 = "0".repeat(64);
        assert!(wrong.verify_shared(&root, &mut buf, &mut previous).is_err());

        // Different inode, same size, same expected digest and two links.
        fs::remove_file(&alias).unwrap();
        fs::write(&alias, b"tampered").unwrap();
        fs::hard_link(&alias, root.join("another")).unwrap();
        assert!(second
            .verify_shared(&root, &mut buf, &mut previous)
            .is_err());
        assert_eq!(&buf[..8], b"tampered");
        fs::remove_file(&alias).unwrap();
        assert!(second
            .verify_shared(&root, &mut buf, &mut previous)
            .is_err());
    }

    #[test]
    fn shared_files_are_rehashed_each_pass_and_each_group_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data = vec![7; BOOT_READ_BYTES + 11];
        let original = root.join("original");
        fs::write(&original, &data).unwrap();
        let digest = format!("{:x}", Sha256::digest(&data));
        let files: Vec<_> = (0..19)
            .map(|i| {
                let path = PathBuf::from(format!("alias{i}"));
                fs::hard_link(&original, root.join(&path)).unwrap();
                Artifact {
                    path,
                    executable: false,
                    sha256: digest.clone(),
                }
            })
            .collect();
        let verify = || Manifest::verify_parallel(&files, root, 6, true);
        verify().unwrap();
        fs::write(&original, vec![0; data.len()]).unwrap();
        assert!(verify().is_err());
        fs::write(&original, &data).unwrap();
        verify().unwrap();
        fs::remove_file(root.join("alias18")).unwrap();
        assert!(verify().is_err());
    }

    #[test]
    fn large_boot_read_checks_window_boundaries_and_tail() {
        use std::io::{Seek, SeekFrom, Write};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let data = vec![1u8; 8 * 1024 * 1024 + 1];
        let path = root.join("model");
        fs::write(&path, &data).unwrap();
        let artifact = Artifact {
            path: "model".into(),
            sha256: format!("{:x}", Sha256::digest(&data)),
            executable: false,
        };
        let mut buffer = vec![0; BOOT_READ_BYTES];
        artifact.verify_buffered(&root, &mut buffer).unwrap();
        let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
        for pos in [1024 * 1024 - 1, 1024 * 1024, data.len() - 1] {
            file.seek(SeekFrom::Start(pos as u64)).unwrap();
            file.write_all(&[2]).unwrap();
            let err = artifact.verify_buffered(&root, &mut buffer).unwrap_err();
            assert!(err.to_string().contains("digest mismatch"));
            file.seek(SeekFrom::Start(pos as u64)).unwrap();
            file.write_all(&[1]).unwrap();
        }
    }

    #[test]
    fn boot_checks_every_file_again_and_preserves_rejections() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("rust/bin")).unwrap();
        let data = vec![7u8; BOOT_READ_BYTES + 1];
        let hash = format!("{:x}", Sha256::digest(&data));
        let mut manifest = Manifest {
            schema: 1,
            source_commit: "a".repeat(40),
            agnos_version: "20.8".into(),
            files: (0..17)
                .map(|n| {
                    let path = PathBuf::from(format!("rust/bin/{n}"));
                    fs::write(root.join(&path), &data).unwrap();
                    Artifact {
                        path,
                        sha256: hash.clone(),
                        executable: n == 0,
                    }
                })
                .collect(),
        };
        let tool = root.join("rust/bin/0");
        let chmod = |mode| fs::set_permissions(&tool, fs::Permissions::from_mode(mode)).unwrap();
        chmod(0o755);
        let required = &["rust/bin/0"];
        let reject = |m: &Manifest| {
            let reason = m.verify(root, required).unwrap_err().to_string();
            for workers in [0, 2, 4, 6] {
                assert_eq!(
                    m.verify_with_workers(root, required, workers)
                        .unwrap_err()
                        .to_string(),
                    reason
                );
            }
        };
        manifest.verify_for_boot(root, required).unwrap();
        for entry in &manifest.files {
            let path = root.join(&entry.path);
            let mut damaged = data.clone();
            *damaged.last_mut().unwrap() ^= 1;
            fs::write(&path, damaged).unwrap();
            reject(&manifest);
            fs::write(&path, &data).unwrap();
        }
        chmod(0o644);
        reject(&manifest);
        chmod(0o755);
        manifest.files.push(manifest.files[0].clone());
        reject(&manifest);
        manifest.files.pop();
        assert!(manifest.verify_for_boot(root, &["rust/bin/1"]).is_err());
        let extra = root.join("rust/bin/unlisted");
        fs::write(&extra, b"extra").unwrap();
        reject(&manifest);
        fs::remove_file(extra).unwrap();
        let last = root.join("rust/bin/16");
        fs::remove_file(&last).unwrap();
        reject(&manifest);
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), &data).unwrap();
        std::os::unix::fs::symlink(outside.path(), last).unwrap();
        reject(&manifest);
    }
}
