use crate::{
    model_delivery::{
        assets, catalog::Catalog, known_manifest, packaged, precompiled, sha256, Error,
    },
    worker::{Info, Metadata},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub struct Artifact {
    pub assets: PathBuf,
    pub descriptor: Vec<u8>,
    pub warp: Vec<u8>,
    pub info: Info,
    pub manifest_sha256: String,
}

pub struct Binding {
    root: PathBuf,
    manifest_sha256: String,
    python_fallback: bool,
}
impl Binding {
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }
    #[must_use]
    pub fn manifest_sha256(&self) -> &str {
        &self.manifest_sha256
    }
    #[must_use]
    pub fn is_python_fallback(&self) -> bool {
        self.python_fallback
    }
}

struct Identity {
    digest: String,
    bytes: u64,
    package: assets::Package,
}

fn package(model: &Path, root: &Path) -> Result<Identity, Error> {
    let directory = model
        .parent()
        .ok_or_else(|| Error::Invalid("installed model has no directory".into()))?;
    let bytes = match fs::read(directory.join("installed.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let package = packaged::worker_package(model, root)?;
            let identity = packaged::identity(model)?;
            let digest = identity["model_sha256"]
                .as_str()
                .ok_or_else(|| Error::Invalid("native model identity missing".into()))?;
            let pinned = known_manifest(digest)
                .ok_or_else(|| Error::Invalid("native model identity unknown".into()))?;
            return Ok(Identity {
                digest: pinned.sha256,
                bytes: pinned.size,
                package,
            });
        }
        Err(error) => return Err(error.into()),
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    let digest = value["pickle"]["sha256"]
        .as_str()
        .ok_or_else(|| Error::Invalid("installed model hash missing".into()))?;
    let url = value["catalog_url"]
        .as_str()
        .ok_or_else(|| Error::Invalid("installed catalog URL missing".into()))?;
    let catalog = Catalog::parse(&bytes, digest, url)?;
    if !catalog.generic {
        return Err(Error::Invalid(
            "native comma-run-model companion/queue adapter unavailable".into(),
        ));
    }
    let root = root.canonicalize()?;
    let package = assets::validate(&root, &catalog.pickle.sha256, catalog.pickle.size)?;
    if catalog.value["model_checkpoint"] != package.checkpoint {
        return Err(Error::Invalid("precompiled checkpoint mismatch".into()));
    }
    Ok(Identity {
        digest: catalog.pickle.sha256,
        bytes: catalog.pickle.size,
        package,
    })
}

fn bind_python_fallback(model: &Path, root: &Path) -> Result<Option<Binding>, Error> {
    bind_python_fallback_with_override(model, root, false)
}

fn bind_python_fallback_with_override(
    model: &Path,
    root: &Path,
    allow_native_override: bool,
) -> Result<Option<Binding>, Error> {
    let directory = model
        .parent()
        .ok_or_else(|| Error::Invalid("installed model has no directory".into()))?;
    let bytes = match fs::read(directory.join("installed.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    let digest = value["pickle"]["sha256"]
        .as_str()
        .ok_or_else(|| Error::Invalid("installed model hash missing".into()))?;
    let url = value["catalog_url"]
        .as_str()
        .ok_or_else(|| Error::Invalid("installed catalog URL missing".into()))?;
    let catalog = Catalog::parse(&bytes, digest, url)?;
    if !allow_native_override && !precompiled::allows_python_fallback(&catalog, root) {
        return Ok(None);
    }
    let runtime_dir = format!("runtime-{}", &catalog.runtime.sha256[..16]);
    if catalog.value["runtime_directory"] != runtime_dir || !directory.join(&runtime_dir).is_dir() {
        return Err(Error::Invalid(
            "installed precompiled runtime directory missing".into(),
        ));
    }
    if !model.is_file() || model.metadata()?.len() != catalog.pickle.size {
        return Err(Error::Invalid(
            "installed precompiled model file missing or truncated".into(),
        ));
    }
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    Ok(Some(Binding {
        root,
        manifest_sha256: format!("python-precompiled:{:x}", Sha256::digest(&bytes)),
        python_fallback: true,
    }))
}

pub fn bind(model: &Path, root: &Path) -> Result<Binding, Error> {
    if let Some(pin) = crate::spt::identify(model) {
        let root = root.canonicalize()?;
        return Ok(Binding {
            manifest_sha256: pin.binding(&root)?,
            root,
            python_fallback: false,
        });
    }
    if crate::local_artifact::is_local(model) {
        let package = crate::local_artifact::Package::open(model, root, None)?;
        return Ok(Binding {
            root: package.assets,
            manifest_sha256: package.manifest_sha256,
            python_fallback: false,
        });
    }
    if crate::client::python_worker_override() {
        if let Some(binding) = bind_python_fallback_with_override(model, root, true)? {
            return Ok(binding);
        }
    }
    match package(model, root) {
        Ok(Identity { package, .. }) => Ok(Binding {
            root: package.root,
            manifest_sha256: package.manifest_sha256,
            python_fallback: false,
        }),
        Err(error) => match bind_python_fallback(model, root)? {
            Some(binding) => Ok(binding),
            None => Err(error),
        },
    }
}

/// Hash the selected PKL and verify all native companions before opening a GPU.
///
/// # Errors
/// Missing/corrupt assets, a changed PKL or inconsistent catalog/metadata reject
/// the load. Adjacent unverified descriptors/firmware never override this package.
pub fn prepare(
    model: &Path,
    root: &Path,
    camera: [u32; 2],
    expected: Option<&str>,
) -> Result<Artifact, Error> {
    let Identity {
        digest,
        bytes,
        package,
    } = package(model, root)?;
    if expected.is_some_and(|expected| expected != package.manifest_sha256) {
        return Err(Error::Invalid(
            "native asset manifest differs from validated binding".into(),
        ));
    }
    if model.metadata()?.len() != bytes || sha256(model)? != digest {
        return Err(Error::Invalid("precompiled PKL checksum mismatch".into()));
    }
    let metadata: Metadata = serde_json::from_slice(&fs::read(&package.metadata)?)?;
    let info = Info::new(metadata, camera)?;
    Ok(Artifact {
        warp: fs::read(
            package
                .root
                .join(format!("warp-gfx1200-{}x{}.json", camera[0], camera[1])),
        )?,
        assets: package.root,
        descriptor: fs::read(package.descriptor)?,
        info,
        manifest_sha256: package.manifest_sha256,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_legacy_generic(root: &Path, checkpoint: &str) -> PathBuf {
        let sha = &"d".repeat(64);
        let runtime_sha = "b".repeat(64);
        let runtime_dir = format!("runtime-{}", &runtime_sha[..16]);
        fs::create_dir_all(root.join(&runtime_dir)).unwrap();
        let model = root.join("model.pkl");
        fs::write(&model, vec![0u8; 64]).unwrap();
        fs::write(
            root.join("installed.json"),
            json!({
                "protocol": 1,
                "format": "comma-generic-onnx",
                "serialization": "persistent-buffer-v1",
                "model_sha256": sha,
                "model_checkpoint": checkpoint,
                "gpu_arch": "gfx1200",
                "frame_skip": 4,
                "camera_resolutions": [[1928, 1208], [1344, 760]],
                "pickle": {"url": "https://nas.example/models/model.pkl", "size": 64, "sha256": sha},
                "runtime": {"url": "https://nas.example/models/runtime.tar.gz", "size": 128, "sha256": runtime_sha},
                "runtime_directory": runtime_dir,
                "catalog_url": "https://nas.example/models/precompiled.json",
            })
            .to_string(),
        )
        .unwrap();
        model
    }

    #[test]
    fn legacy_generic_binds_for_python_fallback_and_prepare_stays_native_only() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = dir.path().join("precompiled/legacy_generic");
        let assets_dir = dir.path().join("assets");
        fs::create_dir_all(&assets_dir).unwrap();
        let model = write_legacy_generic(&model_dir, "83fa09bf");

        let binding = bind(&model, &assets_dir).unwrap();
        assert!(binding.is_python_fallback());
        assert!(binding.manifest_sha256().starts_with("python-precompiled:"));
        // Idempotent across --smoke re-binding with binding.root().
        let rebound = bind(&model, binding.root()).unwrap();
        assert_eq!(rebound.manifest_sha256(), binding.manifest_sha256());

        // Mutating installed.json changes the fallback binding identity.
        write_legacy_generic(&model_dir, "deadbeef");
        let changed = bind(&model, &assets_dir).unwrap();
        assert_ne!(changed.manifest_sha256(), binding.manifest_sha256());

        // Native worker prepare() still refuses without native HCQ companions.
        assert!(prepare(&model, &assets_dir, [1344, 760], None).is_err());

        // Missing extracted runtime directory rejects fallback binding.
        fs::remove_dir(model_dir.join(format!("runtime-{}", &"b".repeat(16)))).unwrap();
        assert!(bind(&model, &assets_dir).is_err());
    }

    #[test]
    fn python_worker_override_binds_cached_native_model_and_rejects_missing_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = dir.path().join("precompiled/springbock");
        let assets_dir = dir.path().join("assets");
        fs::create_dir_all(&assets_dir).unwrap();
        let runtime_sha = "b".repeat(64);
        let runtime_dir = format!("runtime-{}", &runtime_sha[..16]);
        fs::create_dir_all(model_dir.join(&runtime_dir)).unwrap();
        let model = model_dir.join("model.pkl");
        fs::write(&model, vec![0u8; 64]).unwrap();
        let sha = crate::model_delivery::assets::SPRINGBOCK_SHA256;
        fs::write(
            model_dir.join("installed.json"),
            json!({
                "protocol": 1,
                "format": "comma-generic-onnx",
                "serialization": "persistent-buffer-v1",
                "model_sha256": sha,
                "model_checkpoint": "83fa09bf",
                "gpu_arch": "gfx1200",
                "frame_skip": 4,
                "camera_resolutions": [[1928, 1208], [1344, 760]],
                "pickle": {"url": "https://nas.example/models/model.pkl", "size": 64, "sha256": sha},
                "runtime": {"url": "https://nas.example/models/runtime.tar.gz", "size": 128, "sha256": runtime_sha},
                "runtime_directory": runtime_dir,
                "catalog_url": "https://nas.example/models/precompiled.json",
            })
            .to_string(),
        )
        .unwrap();

        // Default policy stays native-only for staged native models.
        assert!(bind_python_fallback_with_override(&model, &assets_dir, false)
            .unwrap()
            .is_none());
        // Explicit override binds the cached Python runtime when valid.
        let binding = bind_python_fallback_with_override(&model, &assets_dir, true)
            .unwrap()
            .expect("explicit override binds cached Python runtime");
        assert!(binding.is_python_fallback());
        assert!(binding.manifest_sha256().starts_with("python-precompiled:"));

        // Truncated model or missing runtime directory still fails closed.
        fs::write(&model, vec![0u8; 32]).unwrap();
        assert!(bind_python_fallback_with_override(&model, &assets_dir, true).is_err());
        fs::write(&model, vec![0u8; 64]).unwrap();
        fs::remove_dir(model_dir.join(&runtime_dir)).unwrap();
        assert!(bind_python_fallback_with_override(&model, &assets_dir, true).is_err());
    }
}
