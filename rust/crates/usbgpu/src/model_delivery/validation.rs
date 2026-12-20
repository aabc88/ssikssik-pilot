//! Device-local validation receipts bound to the actual native execution provider.
use super::{sha256, Error};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::Path};

#[derive(Serialize, Deserialize)]
pub struct Device {
    pub device: String,
    pub machine_id: String,
    pub os: String,
    pub kernel: String,
    pub machine: String,
}
impl Device {
    pub fn read(root: &Path) -> Result<Self, Error> {
        let device = fs::read_to_string(root.join("sys/firmware/devicetree/base/model"))?;
        Ok(Self {
            device: device
                .trim_matches('\0')
                .split("comma ")
                .last()
                .unwrap_or("")
                .to_owned(),
            machine_id: fs::read_to_string(root.join("etc/machine-id"))?
                .trim()
                .to_owned(),
            os: fs::read_to_string(root.join("VERSION"))?.trim().to_owned(),
            kernel: fs::read_to_string(root.join("proc/sys/kernel/osrelease"))?
                .trim()
                .to_owned(),
            machine: std::env::consts::ARCH.into(),
        })
    }
}

#[must_use]
pub fn cameras(device: &str) -> Vec<[u32; 2]> {
    match device {
        "mici" => vec![[1344, 760]],
        "tici" | "tizi" => vec![[1928, 1208]],
        _ => vec![[1928, 1208], [1344, 760]],
    }
}

pub struct Provider<'a> {
    pub worker: &'a Path,
    pub runner: &'a Path,
    pub manifest_sha256: &'a str,
}

/// Unknown device/OS identity disables reuse, preserving the source fallback.
///
/// # Errors
/// Missing or unreadable provider inputs must not issue a reusable receipt.
pub fn key(
    model: &Path,
    device: &Device,
    provider: &Provider<'_>,
) -> Result<Option<String>, Error> {
    if !matches!(device.device.as_str(), "mici" | "tici" | "tizi")
        || device.machine_id.is_empty()
        || device.os.is_empty()
    {
        return Ok(None);
    }
    let (catalog, worker_path, kind) = if crate::local_artifact::is_local(model) {
        (
            crate::local_artifact::validation::identity(model)?,
            provider.worker.to_path_buf(),
            "native-usbgpu",
        )
    } else {
        let force_python = provider.manifest_sha256.starts_with("python-precompiled:");
        let (worker_path, kind) =
            crate::client::resolved_worker_path(provider.worker, model, force_python)?;
        (super::packaged::identity(model)?, worker_path, kind)
    };
    let identity = serde_json::json!({"schema":2,"catalog":catalog,"device":device,"camera_sizes":cameras(&device.device),
        "provider":{"kind":kind,"worker_sha256":sha256(&worker_path)?,"runner_sha256":sha256(provider.runner)?,
            "assets_manifest_sha256":provider.manifest_sha256}});
    Ok(Some(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&identity)?)
    )))
}

pub fn cached(model: &Path, key: Option<&str>) -> bool {
    let Some(key) = key else {
        return false;
    };
    if crate::local_artifact::is_local(model) {
        return crate::local_artifact::validation::cached(model, key);
    }
    let Some(root) = model.parent() else {
        return false;
    };
    if root.join("rejected").exists() {
        return false;
    }
    let Ok(bytes) = fs::read(root.join("boot_validation.json")) else {
        return false;
    };
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .is_ok_and(|value| value == serde_json::json!({"key":key}))
}

pub fn save(model: &Path, key: Option<&str>) -> Result<(), Error> {
    let Some(key) = key else {
        return Ok(());
    };
    if crate::local_artifact::is_local(model) {
        return Ok(crate::local_artifact::validation::save(model, key)?);
    }
    let root = model
        .parent()
        .ok_or_else(|| Error::Invalid("installed model has no directory".into()))?;
    let mut staging = tempfile::Builder::new()
        .prefix("boot-validation-")
        .tempfile_in(root)?;
    serde_json::to_writer(&mut staging, &serde_json::json!({"key":key}))?;
    staging.flush()?;
    staging.as_file().sync_all()?;
    staging
        .persist(root.join("boot_validation.json"))
        .map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_device() -> Device {
        Device {
            device: "mici".into(),
            machine_id: "0123456789abcdef".into(),
            os: "12.0".into(),
            kernel: "6.1.0".into(),
            machine: "aarch64".into(),
        }
    }

    #[test]
    fn python_fallback_receipt_hashes_precompiled_worker_script_not_rust_binary() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("openpilot");
        let worker = repo.join("rust/bin/openpilot-usbgpu-worker");
        let runner = repo.join("rust/bin/openpilot-usbgpu-model");
        let script = repo.join("openpilot/selfdrive/modeld/precompiled_worker.py");
        fs::create_dir_all(worker.parent().unwrap()).unwrap();
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&worker, b"rust-worker-v1").unwrap();
        fs::write(&runner, b"rust-runner-v1").unwrap();
        fs::write(&script, b"# precompiled_worker v1\n").unwrap();

        let installed = root.path().join("models/precompiled/springbock");
        fs::create_dir_all(installed.join("runtime-0123456789abcdef")).unwrap();
        fs::write(
            installed.join("installed.json"),
            r#"{"format":"comma-generic-onnx","serialization":"persistent-buffer-v1","runtime_directory":"runtime-0123456789abcdef"}"#,
        )
        .unwrap();
        let model = installed.join("model.pkl");
        fs::write(&model, b"pkl").unwrap();

        let device = test_device();
        let provider = Provider {
            worker: &worker,
            runner: &runner,
            manifest_sha256: "python-precompiled:abc",
        };
        let key_v1 = key(&model, &device, &provider).unwrap().unwrap();

        // Editing the Rust worker binary does not invalidate a Python fallback receipt.
        fs::write(&worker, b"rust-worker-v2").unwrap();
        let key_after_rust_edit = key(&model, &device, &provider).unwrap().unwrap();
        assert_eq!(key_v1, key_after_rust_edit);

        // Editing precompiled_worker.py MUST invalidate the receipt.
        fs::write(&script, b"# precompiled_worker v2\n").unwrap();
        let key_after_py_edit = key(&model, &device, &provider).unwrap().unwrap();
        assert_ne!(key_v1, key_after_py_edit);

        // Missing precompiled_worker.py fails closed instead of hashing the Rust binary.
        fs::remove_file(&script).unwrap();
        assert!(key(&model, &device, &provider).is_err());
    }

    #[test]
    fn native_receipt_hashes_rust_worker_binary() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("openpilot");
        let worker = repo.join("rust/bin/openpilot-usbgpu-worker");
        let runner = repo.join("rust/bin/openpilot-usbgpu-model");
        fs::create_dir_all(worker.parent().unwrap()).unwrap();
        fs::write(&worker, b"rust-worker-v1").unwrap();
        fs::write(&runner, b"rust-runner-v1").unwrap();

        let installed = root.path().join("models/precompiled/native");
        fs::create_dir_all(&installed).unwrap();
        fs::write(
            installed.join("installed.json"),
            r#"{"format":"comma-generic-onnx","serialization":"persistent-buffer-v1"}"#,
        )
        .unwrap();
        let model = installed.join("model.pkl");
        fs::write(&model, b"pkl").unwrap();

        let device = test_device();
        let provider = Provider {
            worker: &worker,
            runner: &runner,
            manifest_sha256: "native-manifest-hash",
        };
        let key_v1 = key(&model, &device, &provider).unwrap().unwrap();
        fs::write(&worker, b"rust-worker-v2").unwrap();
        let key_v2 = key(&model, &device, &provider).unwrap().unwrap();
        assert_ne!(key_v1, key_v2);
    }
}
