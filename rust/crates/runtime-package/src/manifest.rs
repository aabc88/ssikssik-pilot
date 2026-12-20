use crate::Error;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    os::unix::fs::PermissionsExt,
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

impl Manifest {
    pub fn verify_identity(&self, root: &Path) -> Result<(), Error> {
        if root.join(".git").exists()
            && openpilot_runtime_version::git::get_head(Some(root))? != self.source_commit
        {
            return Err(Error::Configuration(
                "runtime package source commit differs from Git HEAD".into(),
            ));
        }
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
            artifact.verify(&root)?;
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

    /// Check only the named files with the same per-file rules as `verify`, for
    /// code that must run before the full check. Each must be listed exactly once.
    pub fn verify_artifacts(&self, root: &Path, paths: &[&str]) -> Result<(), Error> {
        self.verify_header()?;
        let root = root.canonicalize()?;
        for wanted in paths {
            let mut found = self
                .files
                .iter()
                .filter(|artifact| artifact.path == Path::new(wanted));
            match (found.next(), found.next()) {
                (Some(artifact), None) => artifact.verify(&root)?,
                _ => {
                    return Err(Error::Configuration(format!(
                        "runtime artifact absent or duplicate in manifest: {wanted}"
                    )))
                }
            }
        }
        Ok(())
    }
}

impl Artifact {
    /// `root` must already be canonical.
    fn verify(&self, root: &Path) -> Result<(), Error> {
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
        let mut digest = Sha256::new();
        let mut buffer = [0; 65536];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
        if format!("{:x}", digest.finalize()) != self.sha256 {
            return Err(Error::Configuration(format!(
                "runtime artifact digest mismatch: {}",
                self.path.display()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
