use super::*;
use openpilot_params::Params;
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};

const RUNTIME: &str = "cb9bf2cfa14746485f75b1dd89d8b7ab65011c10c8fc6c4aea4d41b45a47dc51";
const CHANGED: &str = "model changed; refresh before requesting verification";
const BLOCKED: &str =
    "turn ignition off and wait for offroad; matching blocked-model diagnostics are required";

struct Fixture {
    _dir: tempfile::TempDir,
    files: ModelFiles,
    params: Backend,
    sha: String,
    folder: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cache = root.join("cache");
        let sha = "a".repeat(64);
        let folder = cache.join("precompiled").join(&sha);
        fs::create_dir_all(&folder).unwrap();
        let write = |file: PathBuf, value: Json| {
            fs::write(file, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
        };
        write(
            cache.join("state.json"),
            json!({"active":{
                "model_id":"fixture","filename":"model.pkl","size":4,
                "sha256":sha,"url":"https://example.invalid/model.pkl"
            }}),
        );
        fs::write(cache.join("model-aaaaaaaaaaaaaaaa.pkl"), b"test").unwrap();
        write(
            folder.join("installed.json"),
            json!({
                "pickle":{"sha256":sha},"runtime":{"sha256":RUNTIME}
            }),
        );
        fs::write(folder.join("rejected"), &sha).unwrap();
        write(
            folder.join("last_failure.json"),
            json!({
                "pickle_sha256":sha, "rejected":true, "boot_id":"previous", "phase":"boot_validation",
                "error":"RuntimeError: AMD failed with -7\nRuntimeError: Device hang detected"
            }),
        );
        let boot_id = root.join("boot_id");
        fs::write(&boot_id, b"boot-now\n").unwrap();
        let files = ModelFiles {
            paths: Paths {
                cache,
                models: root.join("models"),
                assets: root.join("assets"),
            },
            usb_devices: root.join("absent"),
            timestamp: Some(42.0),
            telemetry: diagnostics::Telemetry {
                root: root.into(),
                boot_id,
                now: Some(42.0),
            },
        };
        let params = Params::open(&root.join("params"), "d").unwrap();
        for key in ["UsbGpuHardwareSeen", "IsOffroad"] {
            params.put_bool(key, true).unwrap();
        }
        let params = Backend::native(params, root.join("state"));
        Self {
            _dir: dir,
            files,
            params,
            sha,
            folder,
        }
    }

    fn body(&self) -> Result<Value, Error> {
        Ok(Value::object([("sha256", Value::text(&self.sha))]))
    }

    fn retry(&self, params: &Backend, body: Result<Value, Error>, code: StatusCode) -> Json {
        let (status, result) = self.files.retry(params, body).unwrap();
        assert_eq!(status, code, "{:?}", result.encode());
        assert!(self
            .params
            .native_params()
            .unwrap()
            .get("DoReboot")
            .unwrap()
            .is_none());
        if !status.is_success() {
            assert!(!self.folder.join("retry_request.json").exists());
        }
        serde_json::from_str(&result.encode().unwrap()).unwrap()
    }

    fn blocked(&self) {
        let status = self.files.status(&self.params).unwrap();
        assert!(!status.get("rejection").get("can_request").truth());
        assert_eq!(
            self.retry(&self.params, self.body(), StatusCode::CONFLICT),
            json!({"ok":false,"error":BLOCKED})
        );
    }
}

#[test]
fn retry_queues_only_a_boot_bound_request_and_keeps_diagnostics() {
    assert!(matches("/api/egpu/model/retry-verification"));
    let f = Fixture::new();
    let status = f.files.status(&f.params).unwrap();
    let rejection = status.get("rejection");
    assert!(rejection.get("blocked").truth() && rejection.get("can_request").truth());
    assert!(!rejection.get("retry_pending").truth());
    assert!(rejection.get("reason").text_eq("device_restart_required"));
    assert!(status
        .get("detail")
        .text_eq("RuntimeError: Device hang detected"));
    assert!(status.get("error_code").text_eq("rejected"));
    assert!(!status.get("can_restart").truth() && !status.get("compiled").truth());

    let original = ["installed.json", "last_failure.json", "rejected"]
        .map(|name| (name, fs::read(f.folder.join(name)).unwrap()));
    assert_eq!(
        f.retry(&f.params, f.body(), StatusCode::OK),
        json!({"ok":true, "reboot_required":true})
    );
    let request: Json =
        serde_json::from_slice(&fs::read(f.folder.join("retry_request.json")).unwrap()).unwrap();
    assert_eq!(
        request,
        json!({"boot_id":"boot-now","binding":{
            "pickle_sha256":f.sha,"runtime_sha256":RUNTIME,
            "failure_sha256":format!("{:x}", Sha256::digest(&original[1].1))
        }})
    );
    for (name, bytes) in original {
        assert_eq!(fs::read(f.folder.join(name)).unwrap(), bytes);
    }
    assert_eq!(fs::read_dir(&f.folder).unwrap().count(), 4);
    let pending = || {
        f.files
            .status(&f.params)
            .unwrap()
            .get("rejection")
            .get("retry_pending")
            .truth()
    };
    assert!(pending());
    // A different report, even with the same model and error, invalidates this binding.
    let path = f.folder.join("last_failure.json");
    let mut raw = fs::read(&path).unwrap();
    raw.push(b'\n');
    fs::write(path, raw).unwrap();
    assert!(!pending());
}

#[test]
fn retry_rejects_missing_params_malformed_input_and_stale_selection() {
    let f = Fixture::new();
    let absent = Backend::memory(f.folder.clone());
    assert_eq!(
        f.retry(&absent, f.body(), StatusCode::SERVICE_UNAVAILABLE),
        json!({"ok":false,"error":"params unavailable"})
    );
    let invalid = f.retry(
        &f.params,
        Err(Error::Source("invalid json".into())),
        StatusCode::CONFLICT,
    );
    assert_eq!(invalid["ok"], false);
    assert!(invalid["error"].is_string());
    for body in [
        json!({}),
        json!([]),
        json!(null),
        json!({"sha256":null}),
        json!({"sha256":"../../test"}),
        json!({"sha256":"b".repeat(64)}),
        json!({"sha256":f.sha,"force":true}),
    ] {
        assert_eq!(
            f.retry(
                &f.params,
                Ok(Value::parse(&body.to_string()).unwrap()),
                StatusCode::CONFLICT
            ),
            json!({"ok":false,"error":CHANGED})
        );
    }
    fs::remove_file(f.files.paths.cache.join("state.json")).unwrap();
    assert_eq!(
        f.retry(&f.params, f.body(), StatusCode::CONFLICT),
        json!({"ok":false,"error":CHANGED})
    );
}

#[test]
fn retry_requires_idle_offroad_hardware_and_matching_delivery() {
    let f = Fixture::new();
    let params = f.params.native_params().unwrap();
    for (key, value) in [
        ("UsbGpuHardwareSeen", false),
        ("IsOffroad", false),
        ("IsOnroad", true),
        ("IsEngaged", true),
        ("UsbGpuActive", true),
        ("UsbGpuLoading", true),
    ] {
        params.put_bool(key, value).unwrap();
        f.blocked();
        params.put_bool(key, !value).unwrap();
    }
    let delivery = f.files.paths.cache.join("status.json");
    for phase in [
        "checking",
        "downloading",
        "verifying",
        "compiling",
        "installing",
        "waiting_for_network",
    ] {
        fs::write(
            &delivery,
            json!({"schema_version":1, "state":phase, "sha256":f.sha}).to_string(),
        )
        .unwrap();
        f.blocked();
    }
    fs::write(
        &delivery,
        json!({"schema_version":1, "state":"downloading", "sha256":"b".repeat(64)}).to_string(),
    )
    .unwrap();
    let status = f.files.status(&f.params).unwrap();
    assert!(status.get("state").text_eq("downloading"));
    assert!(!status.get("rejection").get("blocked").truth());
    f.blocked();
    fs::remove_file(delivery).unwrap();
    let recovery = f.files.telemetry.root.join("carrot-egpu-recovery.json");
    for state in ["waiting", "recovering", "ready"] {
        fs::write(&recovery, json!({"state":state,"updated":41}).to_string()).unwrap();
        f.blocked();
    }
    fs::write(
        recovery,
        json!({"state":"waiting","updated":39}).to_string(),
    )
    .unwrap();
    assert!(f
        .files
        .status(&f.params)
        .unwrap()
        .get("rejection")
        .get("can_request")
        .truth());
}

#[test]
fn retry_requires_boot_id_and_consistent_bounded_diagnostics() {
    let f = Fixture::new();
    for (path, data) in [
        (f.files.telemetry.boot_id.clone(), " \n".into()),
        (f.folder.join("rejected"), "b".repeat(64)),
        (
            f.folder.join("installed.json"),
            json!({"pickle":{"sha256":f.sha}}).to_string(),
        ),
        (
            f.folder.join("last_failure.json"),
            json!({"pickle_sha256":f.sha,"rejected":1}).to_string(),
        ),
        (
            f.folder.join("last_failure.json"),
            json!({"pickle_sha256":"b".repeat(64),"rejected":true}).to_string(),
        ),
        (
            f.folder.join("last_failure.json"),
            json!({"pickle_sha256":f.sha,"rejected":true,"detail":"x".repeat(65536)}).to_string(),
        ),
    ] {
        let original = fs::read(&path).unwrap();
        fs::write(&path, data).unwrap();
        f.blocked();
        fs::remove_file(&path).unwrap();
        f.blocked();
        fs::write(path, original).unwrap();
    }
}

#[test]
fn retry_rechecks_external_flag_changes_even_inside_params_cache_lifetime() {
    let f = Fixture::new();
    let params = f.params.native_params().unwrap();
    params.put_bool("IsOnroad", false).unwrap();
    assert!(f
        .files
        .status(&f.params)
        .unwrap()
        .get("rejection")
        .get("can_request")
        .truth());
    // Simulate a writer outside the server, without invalidating its cache.
    let onroad = params.directory().join("IsOnroad");
    for value in ["1", "invalid"] {
        fs::write(&onroad, value).unwrap();
        assert_eq!(
            f.retry(&f.params, f.body(), StatusCode::CONFLICT)["error"],
            BLOCKED
        );
    }
    fs::write(&onroad, "0").unwrap();
    assert_eq!(
        f.retry(&f.params, f.body(), StatusCode::OK)["reboot_required"],
        true
    );
}

#[test]
fn status_looks_up_display_name_from_catalog_by_displayed_sha() {
    let f = Fixture::new();
    // Without catalog.json, display_name falls back to null.
    assert_eq!(
        f.files.status(&f.params).unwrap().get("display_name"),
        &Value::Null
    );

    let other_sha = "b".repeat(64);
    let unknown_sha = "c".repeat(64);
    let catalog_dir = f.files.paths.models.parent().unwrap().join("model_catalog");
    fs::create_dir_all(&catalog_dir).unwrap();
    fs::write(
        catalog_dir.join("catalog.json"),
        serde_json::to_vec_pretty(&json!({
            "fixture": {
                "name": "Fixture Model",
                "egpu": { "sha256": f.sha }
            },
            "retired-other": {
                "name": "Retired Model",
                "retired": true,
                "egpu": { "sha256": other_sha }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Active manifest SHA matches catalog entry.
    let status = f.files.status(&f.params).unwrap();
    assert!(status.get("display_name").text_eq("Fixture Model"));

    // status.json SHA takes precedence over active manifest (including retired catalog rows).
    let delivery = f.files.paths.cache.join("status.json");
    fs::write(
        &delivery,
        json!({"schema_version": 1, "state": "downloading", "sha256": other_sha}).to_string(),
    )
    .unwrap();
    let status = f.files.status(&f.params).unwrap();
    assert!(status.get("display_name").text_eq("Retired Model"));

    // Unknown displayed_sha resolves to null.
    fs::write(
        &delivery,
        json!({"schema_version": 1, "state": "downloading", "sha256": unknown_sha}).to_string(),
    )
    .unwrap();
    let status = f.files.status(&f.params).unwrap();
    assert_eq!(status.get("display_name"), &Value::Null);

    // Real repository catalog.json lookup via ModelFiles::original.
    let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let mut real = ModelFiles::original(repo);
    real.paths.cache = f.files.paths.cache.clone();
    real.telemetry = diagnostics::Telemetry {
        root: f.files.telemetry.root.clone(),
        boot_id: f.files.telemetry.boot_id.clone(),
        now: Some(42.0),
    };
    fs::write(
        &delivery,
        json!({
            "schema_version": 1,
            "state": "downloading",
            "sha256": "52205044e136efb64a6a841c9b016cf35b1db81186dd0f941b62eee5ebdcde24"
        })
        .to_string(),
    )
    .unwrap();
    let status = real.status(&f.params).unwrap();
    assert!(status.get("display_name").text_eq("N16 Nav"));
}

#[test]
fn jetlink_diagnostics_are_gated_on_ssikssik_jetlink_usb() {
    let f = Fixture::new();
    fs::write(
        f.files.telemetry.root.join("carrot-jetlink.json"),
        json!({
            "updated": 41.5,
            "state": "ready",
            "noo_v8": true,
            "transport": "usb",
            "peer": {"protocol": 3, "backend": "trt", "device": "NVIDIA Orin"},
            "telemetry_updated": 41.5,
            "telemetry": {
                "carrot_health": {
                    "age_s": 0.0,
                    "severity": "ok",
                    "temp_c": 52.0
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        f.files.telemetry.root.join("carrot-jetlink-model.json"),
        json!({"updated": 41.5, "active": true}).to_string(),
    )
    .unwrap();

    // Off by default -> returns null even when fresh telemetry exists.
    assert_eq!(f.files.jetlink_status(&f.params).unwrap(), Value::Null);

    // Missing native params -> returns null.
    let absent = Backend::memory(f.folder.clone());
    assert_eq!(f.files.jetlink_status(&absent).unwrap(), Value::Null);

    // Enabled -> returns parsed Jetlink diagnostics.
    let params = f.params.native_params().unwrap();
    params.put_bool(openpilot_ssikssik::USB, true).unwrap();
    let diag = f.files.jetlink_status(&f.params).unwrap();
    assert!(diag.get("label").text_eq("jetSON"));
    assert!(diag.get("active").truth());
    assert!(diag.get("noo_v8").truth());
    assert!(diag.get("severity").text_eq("ok"));

    // Turning it back off returns null again.
    params.put_bool(openpilot_ssikssik::USB, false).unwrap();
    assert_eq!(f.files.jetlink_status(&f.params).unwrap(), Value::Null);
}
