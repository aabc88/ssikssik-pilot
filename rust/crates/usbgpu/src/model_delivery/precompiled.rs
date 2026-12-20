use super::{
    archive, assets, catalog::Catalog, download_fallible, packaged, sha256, DownloadKind, Error,
    Event,
};
use crate::model::Manifest;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

const RETRY_REQUEST: &str = "retry_request.json";
const MAX_DIAGNOSTIC_BYTES: usize = 65536;

fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take((MAX_DIAGNOSTIC_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() <= MAX_DIAGNOSTIC_BYTES).then_some(data)
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn rejection_binding(root: &Path) -> Option<(serde_json::Value, String, String)> {
    let installed: serde_json::Value =
        serde_json::from_slice(&read_bounded(&root.join("installed.json"))?).ok()?;
    let raw = read_bounded(&root.join("last_failure.json"))?;
    let failure: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let pickle = installed["pickle"]["sha256"].as_str()?;
    let runtime = installed["runtime"]["sha256"].as_str()?;
    if !valid_sha256(pickle)
        || !valid_sha256(runtime)
        || read_bounded(&root.join("rejected"))? != pickle.as_bytes()
        || failure["pickle_sha256"].as_str() != Some(pickle)
        || failure["rejected"] != serde_json::Value::Bool(true)
    {
        return None;
    }
    let binding = serde_json::json!({
        "pickle_sha256": pickle,
        "runtime_sha256": runtime,
        "failure_sha256": format!("{:x}", Sha256::digest(&raw)),
    });
    Some((binding, pickle.to_owned(), runtime.to_owned()))
}

/// Consume a one-shot, next-boot user retry request (`egpu_rejection.consume_retry_request`).
/// Unlinks `retry_request.json` before returning `true` so a failed verification cannot replay.
#[must_use]
pub fn consume_retry_request(
    root: &Path,
    pickle_sha256: &str,
    runtime_sha256: &str,
    current_boot: &str,
) -> bool {
    if current_boot.is_empty() {
        return false;
    }
    let Some(request) = read_bounded(&root.join(RETRY_REQUEST))
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    else {
        return false;
    };
    let Some(request_boot) = request
        .get("boot_id")
        .and_then(serde_json::Value::as_str)
        .filter(|boot| !boot.is_empty())
    else {
        return false;
    };
    if request_boot == current_boot {
        return false;
    }
    let Some((binding, installed_pickle, installed_runtime)) = rejection_binding(root) else {
        return false;
    };
    if request.get("binding") != Some(&binding)
        || pickle_sha256 != installed_pickle
        || runtime_sha256 != installed_runtime
    {
        return false;
    }
    // Consume BEFORE any download/GPU work, so a failed attempt is not replayed.
    fs::remove_file(root.join(RETRY_REQUEST)).is_ok()
}

fn check_quarantine(root: &Path, catalog: &Catalog, current_boot: &str) -> Result<bool, Error> {
    let rejected = root.join("rejected");
    if rejected.is_file() && fs::read_to_string(&rejected)? == catalog.pickle.sha256 {
        let requested = consume_retry_request(
            root,
            &catalog.pickle.sha256,
            &catalog.runtime.sha256,
            current_boot,
        );
        if !(requested
            || super::failure::retry_rejection(root, &catalog.pickle.sha256, current_boot))
        {
            return Ok(false);
        }
        match fs::remove_file(root.join("boot_validation.json")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

fn marker(root: &Path, model: &Manifest) -> Result<Option<Catalog>, Error> {
    let bytes = match fs::read(root.join("installed.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    let Some(url) = value["catalog_url"].as_str() else {
        return Ok(None);
    };
    match Catalog::parse(&bytes, &model.sha256, url) {
        Ok(catalog) => Ok(Some(catalog)),
        Err(Error::Invalid(_) | Error::Json(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

fn package(catalog: &Catalog, assets: &Path) -> Result<assets::Package, Error> {
    if !catalog.generic {
        return Err(Error::Invalid(
            "native comma-run-model companions/runtime adapter unavailable".into(),
        ));
    }
    let package = assets::validate(assets, &catalog.pickle.sha256, catalog.pickle.size)?;
    if catalog.value["model_checkpoint"] != package.checkpoint {
        return Err(Error::Invalid(
            "native model checkpoint differs from precompiled catalog".into(),
        ));
    }
    Ok(package)
}

// A broken native package must never be reinterpreted by another worker.
pub(crate) fn allows_python_fallback(catalog: &Catalog, assets: &Path) -> bool {
    !assets::native_model(&catalog.pickle.sha256)
        && (!catalog.generic || !assets::has_manifest_for(assets, &catalog.pickle.sha256))
}

fn ensure_package_or_python_fallback(
    catalog: &Catalog,
    assets: &Path,
) -> Result<Option<assets::Package>, Error> {
    match package(catalog, assets) {
        Ok(pkg) => Ok(Some(pkg)),
        Err(_) if allows_python_fallback(catalog, assets) => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn catalog_url(model: &Manifest) -> Result<String, Error> {
    crate::model::resolve(&model.url, "precompiled.json")
        .map_err(|error| Error::Invalid(error.to_string()))
}

/// Check native readiness without treating a Python import as an execution provider.
pub fn installed(model: &Manifest, cache: &Path, assets: &Path) -> Result<Option<PathBuf>, Error> {
    if let Some(pin) = crate::spt::find(&model.sha256) {
        return pin.installed(cache, assets);
    }
    let root = cache.join("precompiled").join(&model.sha256);
    let Some(catalog) = marker(&root, model)? else {
        // A native-package-only install would run the Rust native worker;
        // wait for carrot's artifacts instead unless that worker is forced.
        if native_worker_forced() {
            return packaged::installed(model, cache, assets);
        }
        return Ok(None);
    };
    if root.join("rejected").exists() {
        return Ok(None);
    }
    let path = root.join("model.pkl");
    if !path.is_file() || path.metadata()?.len() != catalog.pickle.size {
        return Ok(None);
    }
    if ensure_package_or_python_fallback(&catalog, assets)?.is_some() {
        return Ok(Some(path));
    }
    let directory = format!("runtime-{}", &catalog.runtime.sha256[..16]);
    if catalog.value["runtime_directory"] != directory || !root.join(&directory).is_dir() {
        return Ok(None);
    }
    Ok(Some(path))
}

/// Install the original catalog's verified artifacts plus existing native companions.
/// Missing native support retains downloaded data and leaves the internal model selected.
pub fn ensure(
    catalog_agent: &ureq::Agent,
    artifact_agent: &ureq::Agent,
    model: &Manifest,
    cache: &Path,
    assets: &Path,
    progress: &mut impl FnMut(u64, u64),
) -> Result<Option<PathBuf>, Error> {
    ensure_fallible(
        catalog_agent,
        artifact_agent,
        model,
        cache,
        assets,
        &mut |done, total| {
            progress(done, total);
            Ok(())
        },
    )
}

fn verified_existing(
    root: &Path,
    existing: &Path,
    catalog: &Catalog,
    assets: &Path,
) -> Result<bool, Error> {
    match sha256(existing) {
        Ok(digest) if digest == catalog.pickle.sha256 => {}
        Ok(_) => return Ok(false),
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    if package(catalog, assets).is_ok() {
        return Ok(true);
    }
    match sha256(&root.join("runtime.tar.gz")) {
        Ok(digest) => Ok(digest == catalog.runtime.sha256),
        // Missing cached runtime archive should fall through to re-download rather than fail permanently.
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn ensure_fallible(
    catalog_agent: &ureq::Agent,
    artifact_agent: &ureq::Agent,
    model: &Manifest,
    cache: &Path,
    assets: &Path,
    progress: &mut impl FnMut(u64, u64) -> Result<(), Error>,
) -> Result<Option<PathBuf>, Error> {
    if let Some(pin) = crate::spt::find(&model.sha256) {
        return pin.install(cache, assets);
    }
    let native = native_worker_forced();
    if let Some(existing) = installed(model, cache, assets)? {
        let root = existing
            .parent()
            .ok_or_else(|| Error::Invalid("installed model has no directory".into()))?;
        match marker(root, model)? {
            Some(catalog) => {
                if verified_existing(root, &existing, &catalog, assets)? {
                    return Ok(Some(existing));
                }
            }
            None if native => return packaged::ensure(model, cache, assets),
            // A native-package install has no carrot runtime: install carrot's
            // artifacts so its own worker runs the model (client::python_worker).
            None => {}
        }
    }
    if native && packaged::present(assets, model)? {
        return packaged::ensure(model, cache, assets);
    }
    ensure_original(
        catalog_agent,
        artifact_agent,
        model,
        cache,
        assets,
        progress,
    )
}

/// USBGPU_NATIVE_WORKER=1 keeps the Rust native eGPU runtime and its packages.
fn native_worker_forced() -> bool {
    std::env::var_os("USBGPU_NATIVE_WORKER").is_some_and(|value| value == "1")
}

/// carrot's precompiled.json artifacts: model.pkl, the pinned tinygrad runtime
/// and installed.json, exactly as carrot-wip installs them.
fn ensure_original(
    catalog_agent: &ureq::Agent,
    artifact_agent: &ureq::Agent,
    model: &Manifest,
    cache: &Path,
    assets: &Path,
    progress: &mut impl FnMut(u64, u64) -> Result<(), Error>,
) -> Result<Option<PathBuf>, Error> {
    let url = catalog_url(model)?;
    let catalog = Catalog::fetch(catalog_agent, &model.sha256, url.as_str())?;
    let root = cache.join("precompiled").join(&model.sha256);
    let rejected = root.join("rejected");
    if !check_quarantine(&root, &catalog, &super::failure::boot_identity())? {
        return Ok(None);
    }
    fs::create_dir_all(&root)?;
    let path = root.join("model.pkl");
    let original = cache.join(model.cache_filename());
    if catalog.generic
        && !path.exists()
        && original.is_file()
        && original.metadata()?.len() == catalog.pickle.size
        && sha256(&original)? == model.sha256
    {
        if let Err(link_error) = fs::hard_link(&original, &path) {
            eprintln!(
                "optional model hard link unavailable; copying verified artifact: {link_error}"
            );
            fs::copy(&original, &path)?;
        }
    }
    let python = ensure_package_or_python_fallback(&catalog, assets)?.is_none();
    for (artifact, target) in [
        (&catalog.pickle, path.clone()),
        (&catalog.runtime, root.join("runtime.tar.gz")),
    ] {
        if !python && target != path {
            continue;
        }
        let mut observe = |event| match event {
            Event::Progress { downloaded, total } if target == path => progress(downloaded, total),
            Event::Progress { .. } | Event::Verifying => Ok(()),
        };
        download_fallible(
            artifact_agent,
            &artifact.url,
            &target,
            artifact.size,
            &artifact.sha256,
            DownloadKind::Precompiled,
            &mut observe,
        )?;
    }
    let mut value = catalog.value;
    if python {
        let directory = format!("runtime-{}", &catalog.runtime.sha256[..16]);
        archive::install(&root.join("runtime.tar.gz"), &root.join(&directory))?;
        value["runtime_directory"] = serde_json::json!(directory);
    }
    value["catalog_url"] = serde_json::json!(url.as_str());
    let mut staging = tempfile::Builder::new()
        .prefix(".installed-")
        .tempfile_in(&root)?;
    serde_json::to_writer_pretty(&mut staging, &value)?;
    staging.flush()?;
    staging.as_file().sync_all()?;
    staging
        .persist(root.join("installed.json"))
        .map_err(|error| error.error)?;
    match fs::remove_file(rejected) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_catalog(pickle_sha: &str, runtime_sha: &str) -> Catalog {
        let raw = json!({
            "protocol": 1,
            "format": "comma-generic-onnx",
            "serialization": "oob-v1",
            "model_sha256": pickle_sha,
            "gpu_arch": "gfx1200",
            "frame_skip": 4,
            "camera_resolutions": [[1928, 1208], [1344, 760]],
            "pickle": {"url": "model.pkl", "size": 128, "sha256": pickle_sha},
            "runtime": {"url": "runtime.tar.gz", "size": 256, "sha256": runtime_sha},
        });
        Catalog::parse(
            &serde_json::to_vec(&raw).unwrap(),
            pickle_sha,
            "https://nas.example/models/precompiled.json",
        )
        .unwrap()
    }

    fn write_quarantine(
        root: &Path,
        pickle_sha: &str,
        runtime_sha: &str,
        boot_id: &str,
    ) -> Vec<u8> {
        fs::write(
            root.join("installed.json"),
            json!({
                "pickle": {"sha256": pickle_sha},
                "runtime": {"sha256": runtime_sha},
            })
            .to_string(),
        )
        .unwrap();
        fs::write(root.join("rejected"), pickle_sha).unwrap();
        let failure = json!({
            "pickle_sha256": pickle_sha,
            "rejected": true,
            "boot_id": boot_id,
            "phase": "load",
            "error": "ValueError: checkpoint mismatch",
        })
        .to_string()
        .into_bytes();
        fs::write(root.join("last_failure.json"), &failure).unwrap();
        failure
    }

    fn write_retry_request(
        root: &Path,
        pickle_sha: &str,
        runtime_sha: &str,
        failure_raw: &[u8],
        boot_id: &str,
    ) {
        let request = json!({
            "boot_id": boot_id,
            "binding": {
                "pickle_sha256": pickle_sha,
                "runtime_sha256": runtime_sha,
                "failure_sha256": format!("{:x}", Sha256::digest(failure_raw)),
            }
        });
        fs::write(root.join(RETRY_REQUEST), request.to_string()).unwrap();
    }

    #[test]
    fn retry_request_is_next_boot_one_shot_and_unlinked_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let pickle = "a".repeat(64);
        let runtime = "b".repeat(64);
        let evidence = write_quarantine(root, &pickle, &runtime, "boot-1");
        write_retry_request(root, &pickle, &runtime, &evidence, "boot-1");

        // Same boot and missing boot must not consume or clear the request.
        assert!(!consume_retry_request(root, &pickle, &runtime, "boot-1"));
        assert!(!consume_retry_request(root, &pickle, &runtime, ""));
        assert!(root.join(RETRY_REQUEST).exists());
        assert!(root.join("rejected").exists());

        // Mismatched catalog runtime/pickle rejects without consuming.
        assert!(!consume_retry_request(
            root,
            &pickle,
            &"c".repeat(64),
            "boot-2"
        ));
        assert!(!consume_retry_request(
            root,
            &"c".repeat(64),
            &runtime,
            "boot-2"
        ));
        assert!(root.join(RETRY_REQUEST).exists());

        // Next boot with exact binding succeeds and unlinks retry_request.json before return.
        assert!(consume_retry_request(root, &pickle, &runtime, "boot-2"));
        assert!(!root.join(RETRY_REQUEST).exists());
        // One-shot: replaying the same call must fail, while evidence & rejected stay intact.
        assert!(!consume_retry_request(root, &pickle, &runtime, "boot-2"));
        assert_eq!(fs::read(root.join("last_failure.json")).unwrap(), evidence);
        assert!(root.join("rejected").exists());
    }

    #[test]
    fn retry_request_rejects_modified_failure_missing_files_or_bad_binding() {
        let pickle = "a".repeat(64);
        let runtime = "b".repeat(64);

        // Appending a single byte to last_failure.json invalidates failure_sha256.
        {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let mut evidence = write_quarantine(root, &pickle, &runtime, "boot-1");
            write_retry_request(root, &pickle, &runtime, &evidence, "boot-1");
            evidence.push(b' ');
            fs::write(root.join("last_failure.json"), &evidence).unwrap();
            assert!(!consume_retry_request(root, &pickle, &runtime, "boot-2"));
            assert!(root.join(RETRY_REQUEST).exists());
        }

        // Extra field in binding or non-string/empty boot_id fails closed.
        for bad_request in [
            json!({"boot_id": "", "binding": {"pickle_sha256": &pickle, "runtime_sha256": &runtime, "failure_sha256": "0".repeat(64)}}),
            json!({"boot_id": true, "binding": {"pickle_sha256": &pickle, "runtime_sha256": &runtime, "failure_sha256": "0".repeat(64)}}),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            write_quarantine(root, &pickle, &runtime, "boot-1");
            fs::write(root.join(RETRY_REQUEST), bad_request.to_string()).unwrap();
            assert!(!consume_retry_request(root, &pickle, &runtime, "boot-2"));
        }
        {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let evidence = write_quarantine(root, &pickle, &runtime, "boot-1");
            fs::write(
                root.join(RETRY_REQUEST),
                json!({
                    "boot_id": "boot-1",
                    "binding": {
                        "pickle_sha256": &pickle,
                        "runtime_sha256": &runtime,
                        "failure_sha256": format!("{:x}", Sha256::digest(&evidence)),
                        "extra": 1,
                    }
                })
                .to_string(),
            )
            .unwrap();
            assert!(!consume_retry_request(root, &pickle, &runtime, "boot-2"));
        }

        // Missing any required evidence file or non-bool rejected fails closed.
        for missing in [
            "installed.json",
            "last_failure.json",
            "rejected",
            RETRY_REQUEST,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let evidence = write_quarantine(root, &pickle, &runtime, "boot-1");
            write_retry_request(root, &pickle, &runtime, &evidence, "boot-1");
            fs::remove_file(root.join(missing)).unwrap();
            assert!(!consume_retry_request(root, &pickle, &runtime, "boot-2"));
        }
        {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            write_quarantine(root, &pickle, &runtime, "boot-1");
            let bad_failure = json!({
                "pickle_sha256": &pickle,
                "rejected": 1,
                "boot_id": "boot-1",
                "phase": "load",
                "error": "bad",
            })
            .to_string()
            .into_bytes();
            fs::write(root.join("last_failure.json"), &bad_failure).unwrap();
            write_retry_request(root, &pickle, &runtime, &bad_failure, "boot-1");
            assert!(!consume_retry_request(root, &pickle, &runtime, "boot-2"));
        }
        // Oversized (>64 KiB) last_failure.json fails closed.
        {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            write_quarantine(root, &pickle, &runtime, "boot-1");
            let big_failure = json!({
                "pickle_sha256": &pickle,
                "rejected": true,
                "boot_id": "boot-1",
                "phase": "load",
                "error": "x".repeat(MAX_DIAGNOSTIC_BYTES),
            })
            .to_string()
            .into_bytes();
            assert!(big_failure.len() > MAX_DIAGNOSTIC_BYTES);
            fs::write(root.join("last_failure.json"), &big_failure).unwrap();
            write_retry_request(root, &pickle, &runtime, &big_failure, "boot-1");
            assert!(!consume_retry_request(root, &pickle, &runtime, "boot-2"));
        }
    }

    #[test]
    fn previous_worker_lookup_failure_requires_fresh_validation_without_manual_retry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let pickle = "a".repeat(64);
        let runtime = "b".repeat(64);
        let catalog = sample_catalog(&pickle, &runtime);
        let raw = write_quarantine(root, &pickle, &runtime, "boot-1");
        let mut failure: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        failure["phase"] = json!("boot_validation");
        failure["error"] = json!("precompiled Python eGPU worker unavailable\n");
        fs::write(root.join("last_failure.json"), failure.to_string()).unwrap();
        let receipt = root.join("boot_validation.json");
        fs::write(&receipt, r#"{"key":"old"}"#).unwrap();
        assert!(!check_quarantine(root, &catalog, "boot-1").unwrap());
        assert!(check_quarantine(root, &catalog, "boot-2").unwrap());
        assert!(!receipt.exists());
        assert!(root.join("rejected").exists());
    }

    #[test]
    fn check_quarantine_consumes_retry_request_and_clears_boot_receipt_only_when_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let pickle = "a".repeat(64);
        let runtime = "b".repeat(64);
        let catalog = sample_catalog(&pickle, &runtime);
        let evidence = write_quarantine(root, &pickle, &runtime, "boot-1");
        write_retry_request(root, &pickle, &runtime, &evidence, "boot-1");
        let receipt = root.join("boot_validation.json");
        fs::write(&receipt, r#"{"key":"old"}"#).unwrap();

        // Same boot remains blocked and preserves receipt and pending request.
        assert!(!check_quarantine(root, &catalog, "boot-1").unwrap());
        assert!(receipt.exists());
        assert!(root.join(RETRY_REQUEST).exists());
        assert!(root.join("rejected").exists());

        // Next boot consumes the request and removes boot_validation.json, keeping rejected until install finishes.
        assert!(check_quarantine(root, &catalog, "boot-2").unwrap());
        assert!(!root.join(RETRY_REQUEST).exists());
        assert!(!receipt.exists());
        assert!(root.join("rejected").exists());

        // A second attempt on boot-2 (if the first failed before clearing rejected) is blocked again.
        assert!(!check_quarantine(root, &catalog, "boot-2").unwrap());
    }

    #[test]
    fn springbock_cannot_use_python_if_native_assets_are_missing_or_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let assets = dir.path().join("assets");
        fs::create_dir_all(&assets).unwrap();

        let springbock_sha = assets::SPRINGBOCK_SHA256;
        let runtime_sha = "c".repeat(64);
        let runtime_dir = format!("runtime-{}", &runtime_sha[..16]);
        let model = Manifest {
            model_id: "comma-springbock-83fa09bf-165e00a3".into(),
            filename: "big_driving_tinygrad.pkl".into(),
            size: 128,
            sha256: springbock_sha.into(),
            url: "https://upload.shind0.synology.me/models/comma4-big-springbock-165e00a3/big_driving_tinygrad.pkl".into(),
        };
        let root = cache.join("precompiled").join(&model.sha256);
        fs::create_dir_all(root.join(&runtime_dir)).unwrap();
        fs::write(root.join("model.pkl"), vec![0u8; 128]).unwrap();
        fs::write(
            root.join("installed.json"),
            json!({
                "protocol": 1,
                "format": "comma-generic-onnx",
                "serialization": "persistent-buffer-v1",
                "model_sha256": springbock_sha,
                "model_checkpoint": "83fa09bf",
                "gpu_arch": "gfx1200",
                "frame_skip": 4,
                "camera_resolutions": [[1928, 1208], [1344, 760]],
                "pickle": {"url": "https://upload.shind0.synology.me/models/comma4-big-springbock-165e00a3/big_driving_tinygrad.pkl", "size": 128, "sha256": springbock_sha},
                "runtime": {"url": "https://upload.shind0.synology.me/models/comma4-big-springbock-165e00a3/runtime.tar.gz", "size": 256, "sha256": runtime_sha},
                "runtime_directory": runtime_dir,
                "catalog_url": "https://upload.shind0.synology.me/models/comma4-big-springbock-165e00a3/precompiled.json",
            })
            .to_string(),
        )
        .unwrap();

        assert!(installed(&model, &cache, &assets).is_err());
        let package = assets.join("models").join(springbock_sha);
        fs::create_dir_all(&package).unwrap();
        fs::write(package.join("manifest.json"), b"broken").unwrap();
        assert!(installed(&model, &cache, &assets).is_err());
    }

    #[test]
    fn corrupt_shipped_native_manifest_for_oob_model_stays_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let assets = dir.path().join("assets");
        let oob_sha = "e".repeat(64);
        let runtime_sha = "f".repeat(64);
        let runtime_dir = format!("runtime-{}", &runtime_sha[..16]);
        let model = Manifest {
            model_id: "comma-test-oob".into(),
            filename: "big_driving_tinygrad.pkl".into(),
            size: 128,
            sha256: oob_sha.clone(),
            url: "https://nas.example/models/big_driving_tinygrad.pkl".into(),
        };
        let root = cache.join("precompiled").join(&model.sha256);
        fs::create_dir_all(root.join(&runtime_dir)).unwrap();
        fs::write(root.join("model.pkl"), vec![0u8; 128]).unwrap();
        fs::write(
            root.join("installed.json"),
            json!({
                "protocol": 1,
                "format": "comma-generic-onnx",
                "serialization": "oob-v1",
                "model_sha256": oob_sha,
                "model_checkpoint": "11111111",
                "gpu_arch": "gfx1200",
                "frame_skip": 4,
                "camera_resolutions": [[1928, 1208], [1344, 760]],
                "pickle": {"url": "https://nas.example/models/model.pkl", "size": 128, "sha256": oob_sha},
                "runtime": {"url": "https://nas.example/models/runtime.tar.gz", "size": 256, "sha256": runtime_sha},
                "runtime_directory": runtime_dir,
                "catalog_url": "https://nas.example/models/precompiled.json",
            })
            .to_string(),
        )
        .unwrap();

        // Missing companions completely -> allowed to fall back to precompiled_worker.py.
        fs::create_dir_all(&assets).unwrap();
        assert_eq!(
            installed(&model, &cache, &assets).unwrap(),
            Some(root.join("model.pkl"))
        );

        // Once a native manifest is shipped for this digest, a corrupt/incomplete one fails closed.
        let model_assets = assets.join("models").join(&oob_sha);
        fs::create_dir_all(&model_assets).unwrap();
        fs::write(
            model_assets.join("manifest.json"),
            format!(r#"{{"version":1,"model_sha256":"{oob_sha}","files":[]}}"#),
        )
        .unwrap();
        assert!(installed(&model, &cache, &assets).is_err());
    }

    #[test]
    fn missing_or_mismatched_runtime_archive_falls_through_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let assets = dir.path().join("assets");
        fs::create_dir_all(&assets).unwrap();

        let pickle_bytes = b"model-payload".to_vec();
        let runtime_bytes = b"runtime-archive".to_vec();
        let pickle_sha = format!("{:x}", Sha256::digest(&pickle_bytes));
        let runtime_sha = format!("{:x}", Sha256::digest(&runtime_bytes));
        let runtime_dir = format!("runtime-{}", &runtime_sha[..16]);
        let model = Manifest {
            model_id: "comma-test-runtime-missing".into(),
            filename: "big_driving_tinygrad.pkl".into(),
            size: pickle_bytes.len() as u64,
            sha256: pickle_sha.clone(),
            url: "https://nas.example/models/big_driving_tinygrad.pkl".into(),
        };
        let root = cache.join("precompiled").join(&model.sha256);
        fs::create_dir_all(root.join(&runtime_dir)).unwrap();
        fs::write(root.join("model.pkl"), &pickle_bytes).unwrap();
        fs::write(
            root.join("installed.json"),
            json!({
                "protocol": 1,
                "format": "comma-generic-onnx",
                "serialization": "oob-v1",
                "model_sha256": &pickle_sha,
                "model_checkpoint": "11111111",
                "gpu_arch": "gfx1200",
                "frame_skip": 4,
                "camera_resolutions": [[1928, 1208], [1344, 760]],
                "pickle": {"url": "https://nas.example/models/model.pkl", "size": pickle_bytes.len(), "sha256": &pickle_sha},
                "runtime": {"url": "https://nas.example/models/runtime.tar.gz", "size": runtime_bytes.len(), "sha256": &runtime_sha},
                "runtime_directory": runtime_dir,
                "catalog_url": "https://nas.example/models/precompiled.json",
            })
            .to_string(),
        )
        .unwrap();

        let existing = installed(&model, &cache, &assets).unwrap().unwrap();
        let catalog = marker(&root, &model).unwrap().unwrap();

        // Missing runtime.tar.gz returns Ok(false) so ensure_fallible re-downloads.
        assert!(!verified_existing(&root, &existing, &catalog, &assets).unwrap());

        // Corrupt runtime.tar.gz also returns Ok(false).
        fs::write(root.join("runtime.tar.gz"), b"wrong").unwrap();
        assert!(!verified_existing(&root, &existing, &catalog, &assets).unwrap());

        // Matching runtime.tar.gz returns Ok(true).
        fs::write(root.join("runtime.tar.gz"), &runtime_bytes).unwrap();
        assert!(verified_existing(&root, &existing, &catalog, &assets).unwrap());

        // Missing model.pkl returns Ok(false) instead of failing with NotFound.
        fs::remove_file(&existing).unwrap();
        assert!(!verified_existing(&root, &existing, &catalog, &assets).unwrap());
    }
}
