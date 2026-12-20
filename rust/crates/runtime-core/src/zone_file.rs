//! AGNOS touches localtime at boot. Publish a regular file, never a symlink
//! to the read-only zoneinfo filesystem.
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::Command,
};

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid timezone")
}

pub fn zone_path(root: &Path, name: &str) -> io::Result<PathBuf> {
    if name.is_empty()
        || Path::new(name)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(invalid());
    }
    let root = root.canonicalize()?;
    let zone = root.join(name).canonicalize()?;
    if !zone.starts_with(&root) || !zone.is_file() {
        return Err(invalid());
    }
    let mut magic = [0; 4];
    fs::File::open(&zone)?.read_exact(&mut magic)?;
    if &magic != b"TZif" {
        return Err(invalid());
    }
    Ok(zone)
}

pub fn install(
    root: &Path,
    dest: &Path,
    name: &str,
    replace: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<bool> {
    let zone = zone_path(root, name)?;
    if dest.symlink_metadata().is_ok_and(|m| m.is_file()) && fs::read(dest)? == fs::read(&zone)? {
        return Ok(false);
    }
    replace(&zone, dest)?;
    Ok(true)
}

pub fn migrate(
    root: &Path,
    dest: &Path,
    replace: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<bool> {
    if !dest.is_symlink() {
        return Ok(false);
    }
    let target = dest.canonicalize()?;
    let name = target
        .strip_prefix(root.canonicalize()?)
        .map_err(|_| invalid())?;
    install(root, dest, name.to_str().ok_or_else(invalid)?, replace)
}

pub fn replace(zone: &Path, dest: &Path) -> io::Result<()> {
    replace_with(zone, dest, |args| {
        let output = Command::new("sudo").arg("-n").args(args).output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "sudo {} failed: {}",
                args[0], output.status
            )));
        }
        String::from_utf8(output.stdout).map_err(|_| invalid())
    })
}

fn replace_with(
    zone: &Path,
    dest: &Path,
    mut run: impl FnMut(&[&str]) -> io::Result<String>,
) -> io::Result<()> {
    let zone = zone.to_str().ok_or_else(invalid)?;
    let dest = dest.to_str().ok_or_else(invalid)?;
    let prefix = format!("{dest}.");
    let result = run(&["mktemp", &format!("{prefix}XXXXXXXX")])?;
    let tmp = result.trim_end_matches('\n');
    if !tmp
        .strip_prefix(&prefix)
        .is_some_and(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err(io::Error::other("unexpected mktemp path"));
    }
    // Same-directory rename replaces the link itself, including a matching link.
    let switched =
        run(&["install", "-m", "0644", zone, tmp]).and_then(|_| run(&["mv", "-T", tmp, dest]));
    if let Err(error) = switched {
        let _ = run(&["rm", "-f", tmp]);
        return Err(error);
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    // Emulate the privileged tools using files in an isolated temporary directory.
    fn fake(args: &[&str]) -> io::Result<String> {
        match args {
            ["mktemp", template] => {
                let name = template.replace("XXXXXXXX", "abcdef12");
                fs::File::create_new(&name)?;
                return Ok(format!("{name}\n"));
            }
            ["install", "-m", "0644", src, tmp] => {
                fs::copy(src, tmp)?;
            }
            ["mv", "-T", tmp, dest] => fs::rename(tmp, dest)?,
            ["rm", "-f", tmp] => fs::remove_file(tmp)?,
            _ => panic!("unexpected command: {args:?}"),
        }
        Ok(String::new())
    }

    #[test]
    fn matching_link_migrates_once_and_can_be_replaced() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("zoneinfo");
        fs::create_dir_all(root.join("Asia"))?;
        fs::write(root.join("Asia/Seoul"), b"TZifSeoul")?;
        fs::write(root.join("UTC"), b"TZifUTC")?;
        symlink("Asia/Seoul", root.join("ROK"))?;
        let dest = dir.path().join("localtime");
        symlink(root.join("ROK"), &dest)?;
        let swap = |z: &Path, d: &Path| replace_with(z, d, fake);
        assert!(migrate(&root, &dest, swap)?);
        assert!(dest.is_file() && !dest.is_symlink());
        assert_eq!(fs::read(&dest)?, b"TZifSeoul");
        assert!(!migrate(&root, &dest, swap)?);
        assert!(!install(&root, &dest, "ROK", |_, _| panic!("unchanged"))?);
        assert!(install(&root, &dest, "UTC", swap)?);
        assert_eq!(fs::read(&dest)?, b"TZifUTC");
        assert_eq!(fs::read(root.join("Asia/Seoul"))?, b"TZifSeoul");
        Ok(())
    }

    #[test]
    fn reject_non_zones_and_escaping_links_before_install() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("zoneinfo");
        fs::create_dir_all(root.join("Asia"))?;
        fs::write(root.join("UTC"), b"TZifUTC")?;
        fs::write(root.join("zone.tab"), b"text")?;
        let dest = dir.path().join("localtime");
        fs::write(&dest, b"TZifold")?;
        symlink(&dest, root.join("escape"))?;
        for name in [
            "",
            "../localtime",
            "/etc/passwd",
            "Asia/../UTC",
            "Asia",
            "zone.tab",
            "Missing",
            "escape",
        ] {
            assert!(install(&root, &dest, name, |_, _| panic!("invalid zone")).is_err());
        }
        let link = dir.path().join("legacy");
        symlink(&dest, &link)?;
        assert!(migrate(&root, &link, |_, _| panic!("outside root")).is_err());
        assert_eq!(fs::read(&dest)?, b"TZifold");
        assert!(link.is_symlink());
        Ok(())
    }

    #[test]
    fn failed_install_or_rename_keeps_old_file_and_removes_only_temp() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let dest = dir.path().join("localtime");
        let zone = dir.path().join("UTC");
        fs::write(&dest, b"old")?;
        fs::write(&zone, b"TZifUTC")?;
        for fail in ["install", "mv"] {
            let result = replace_with(&zone, &dest, |args| {
                if args[0] == fail {
                    return Err(io::Error::other("failed"));
                }
                fake(args)
            });
            assert!(result.is_err());
            assert_eq!(fs::read(&dest)?, b"old");
            assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        }
        Ok(())
    }
}
