//! Dynamic Jetson `host_release.json` selection matching `openpilot/common/jetson_model.py`.
//!
//! Resolves the selected model's signed release manifest from the repository
//! (`openpilot/selfdrive/modeld/jetlink/host_release.json` or
//! `openpilot/selfdrive/modeld/model_catalog/<jetson_release>` such as
//! `springbock-release.json`), falling back to the embedded N16 `host_release.json`
//! only when the repository release file is absent.
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const EMBEDDED_BYTES: &[u8] = include_bytes!("../data/host_release.json");
const CATALOG_DIR: &str = "openpilot/selfdrive/modeld/model_catalog";
const JETLINK_DIR: &str = "openpilot/selfdrive/modeld/jetlink";
const DEFAULT_MODEL: &str = "n16";

fn read_json_object(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.is_object().then_some(value)
}

fn valid_profile(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_https_url(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    if rest.is_empty() || rest.contains('#') {
        return false;
    }
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    !authority.is_empty() && !authority.contains('@')
}

fn model_matches_spec(model: &Value, spec: &Value) -> bool {
    let Some(sha) = spec.get("sha256").and_then(Value::as_str) else {
        return false;
    };
    let Some(nbytes) = spec.get("nbytes").and_then(Value::as_u64) else {
        return false;
    };
    model.get("sha256").and_then(Value::as_str) == Some(sha)
        && model.get("size").and_then(Value::as_u64) == Some(nbytes)
}

fn valid_local_release(value: &Value, spec: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj.len() != 4
        || !obj.contains_key("format")
        || !obj.contains_key("delivery")
        || !obj.contains_key("profile")
        || !obj.contains_key("model")
    {
        return false;
    }
    if obj["format"].as_u64() != Some(1)
        || obj["delivery"].as_str() != Some("local")
        || !obj["profile"].as_str().is_some_and(valid_profile)
    {
        return false;
    }
    let Some(model) = obj["model"].as_object() else {
        return false;
    };
    model.len() == 2 && model_matches_spec(&obj["model"], spec)
}

fn valid_usb_release(value: &Value, spec: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let expected = [
        "format",
        "delivery",
        "integrity",
        "profile",
        "source_commit",
        "runtime",
        "storage_format",
        "bundle",
        "model",
    ];
    if obj.len() != expected.len() || !expected.iter().all(|k| obj.contains_key(*k)) {
        return false;
    }
    if obj["format"].as_u64() != Some(2)
        || obj["delivery"].as_str() != Some("usb")
        || obj["integrity"].as_str() != Some("sha256")
        || obj["storage_format"].as_u64() != Some(1)
        || !obj["profile"].as_str().is_some_and(valid_profile)
        || !obj["source_commit"]
            .as_str()
            .is_some_and(|s| valid_hex(s, 40))
        || obj["runtime"] != json!({"arch": "aarch64", "l4t": "36.4.7", "tensorrt": "10.3.0"})
    {
        return false;
    }
    for kind in ["bundle", "model"] {
        let Some(item) = obj[kind].as_object() else {
            return false;
        };
        if item.len() != 3
            || !item
                .get("sha256")
                .and_then(Value::as_str)
                .is_some_and(|s| valid_hex(s, 64))
            || !item
                .get("size")
                .and_then(Value::as_u64)
                .is_some_and(|n| (1..=(4u64 << 30)).contains(&n))
            || !item
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(valid_https_url)
        {
            return false;
        }
    }
    model_matches_spec(&obj["model"], spec)
}

fn effective_catalog_entry<'a>(
    catalog: &'a serde_json::Map<String, Value>,
    storage: Option<&Path>,
    boot_id: &str,
) -> Option<&'a Value> {
    let selected = storage
        .and_then(|dir| read_json_object(&dir.join("boot-selection.json")))
        .and_then(|value| {
            let boot = value.get("boot").and_then(Value::as_str)?;
            let id = value.get("selected").and_then(Value::as_str)?;
            if boot != boot_id {
                return None;
            }
            if let Some(entry) = catalog.get(id) {
                if entry["egpu_only"] != true {
                    return Some(id.to_owned());
                }
            } else {
                // SPT models are added dynamically by the Chestnut runtime.
                let prefix = id.strip_prefix("spt-")?;
                let pins: Vec<Value> = serde_json::from_slice(include_bytes!(
                    "../../../../openpilot/selfdrive/modeld/model_catalog/spt.json"
                ))
                .ok()?;
                if prefix.len() != 12
                    || !pins.iter().any(|pin| {
                        pin["sha256"]
                            .as_str()
                            .is_some_and(|sha| sha.starts_with(prefix))
                    })
                {
                    return None;
                }
            }
            let previous = value.get("jetson")?.as_str()?;
            // Older eGPU boot records may still carry the policy alias.
            let previous = if previous == "springbock-noo-v8" {
                "springbock"
            } else {
                previous
            };
            let entry = catalog.get(previous)?;
            (entry["retired"] != true && entry["egpu_only"] != true).then(|| previous.to_owned())
        });
    let key = selected.as_deref().unwrap_or(DEFAULT_MODEL);
    catalog.get(key)
}

fn signed_parallax_in(catalog_dir: &Path, noo: bool) -> Option<Value> {
    let file = if noo {
        "noo-release.json"
    } else {
        "parallax-release.json"
    };
    let release = read_json_object(&catalog_dir.join(file))?;
    if noo
        && release
            != serde_json::from_slice::<Value>(include_bytes!(
                "../../../../openpilot/selfdrive/modeld/model_catalog/noo-release.json"
            ))
            .ok()?
    {
        return None;
    }
    let spec = read_json_object(&catalog_dir.join("parallax.json"))?;
    let sig = release.get("signature").and_then(Value::as_str)?;
    if sig.is_empty() || release.get("delivery").is_some() {
        return None;
    }
    let model = release.get("model")?;
    (model.is_object() && model_matches_spec(model, &spec)).then_some(release)
}

fn parallax_profile_in(catalog_dir: &Path, storage: Option<&Path>, boot_id: &str) -> Option<Value> {
    let boot = read_json_object(&storage?.join("boot-selection.json"))?;
    if boot.get("boot").and_then(Value::as_str) != Some(boot_id)
        || !matches!(
            boot.get("selected").and_then(Value::as_str),
            Some("springbock" | "springbock-noo-v8")
        )
    {
        return None;
    }
    let profile = boot.get("parallax")?;
    if boot["selected"] == "springbock-noo-v8" {
        return signed_parallax_in(catalog_dir, true).filter(|pin| pin == profile);
    }
    if !profile.as_object().is_some_and(|obj| !obj.is_empty()) {
        return None;
    }
    let local = read_json_object(&catalog_dir.join("parallax-local.json"));
    if local.as_ref() == Some(profile)
        || signed_parallax_in(catalog_dir, false).as_ref() == Some(profile)
    {
        Some(profile.clone())
    } else {
        None
    }
}

fn noo_boot(storage: Option<&Path>, id: &str) -> bool {
    storage
        .and_then(|dir| read_json_object(&dir.join("boot-selection.json")))
        .is_some_and(|boot| boot["boot"] == id && boot["selected"] == "springbock-noo-v8")
}

pub(crate) fn noo_requested() -> Result<bool, crate::Error> {
    if !Path::new("/TICI").is_file() {
        return Ok(false);
    }
    let storage = openpilot_ssikssik::internal_model_store();
    let id = boot_id();
    if !noo_boot(storage.as_deref(), &id) {
        return Ok(false);
    }
    let pin = repository_root()
        .and_then(|repo| parallax_profile_in(&repo.join(CATALOG_DIR), storage.as_deref(), &id));
    pin.map(|_| true)
        .ok_or(crate::Error::Contract("NOO v8 release pin"))
}

enum SelectedRelease {
    Path(PathBuf),
    Inline(Value),
}

fn resolve_spec_and_release(
    repo: &Path,
    storage: Option<&Path>,
    boot_id: &str,
    tici: bool,
) -> Option<(Value, SelectedRelease)> {
    let base_release = repo.join(JETLINK_DIR).join("host_release.json");
    if tici {
        let catalog_dir = repo.join(CATALOG_DIR);
        if let Some(profile) = parallax_profile_in(&catalog_dir, storage, boot_id) {
            let spec = read_json_object(&catalog_dir.join("parallax.json"))?;
            let model = profile.get("model")?;
            if !model_matches_spec(model, &spec) {
                return None;
            }
            return Some((spec, SelectedRelease::Inline(profile)));
        }
        if noo_boot(storage, boot_id) {
            return None;
        }
        let catalog = read_json_object(&catalog_dir.join("catalog.json"))?;
        let map = catalog.as_object()?;
        let entry = effective_catalog_entry(map, storage, boot_id)?;
        let spec_rel = entry.get("jetson_spec").and_then(Value::as_str)?;
        let release_rel = entry.get("jetson_release").and_then(Value::as_str)?;
        let spec = read_json_object(&catalog_dir.join(spec_rel))?;
        return Some((spec, SelectedRelease::Path(catalog_dir.join(release_rel))));
    }
    let jetlink_dir = repo.join(JETLINK_DIR);
    let pin = jetlink_dir.join("jetson_model.json");
    let spec_path = if pin.is_file() {
        pin
    } else {
        jetlink_dir.join("cinque_v2.json")
    };
    let spec = read_json_object(&spec_path)?;
    Some((spec, SelectedRelease::Path(base_release)))
}

/// Resolve the selected Jetson release bytes from `repo`, matching `jetson_model.selected_release`.
/// Returns `None` if no valid matching repository release is available.
pub fn find_selected_bytes_in(
    repo: &Path,
    storage: Option<&Path>,
    boot_id: &str,
    tici: bool,
) -> Option<Vec<u8>> {
    let (spec, release) = resolve_spec_and_release(repo, storage, boot_id, tici)?;
    if tici && noo_boot(storage, boot_id) {
        // A same-graph local override cannot provide the signed map engines.
        return match release {
            SelectedRelease::Inline(profile) => serde_json::to_vec(&profile).ok(),
            SelectedRelease::Path(_) => None,
        };
    }
    let default_dir = repo.join(JETLINK_DIR);
    let usb_path = default_dir.join("usb_host_sha256_release.json");
    let local_path = default_dir.join("local_host_release.json");
    if usb_path.is_file() || local_path.is_file() {
        if usb_path.is_file() && local_path.is_file() {
            return None;
        }
        if usb_path.is_file() {
            let bytes = fs::read(&usb_path).ok()?;
            let value: Value = serde_json::from_slice(&bytes).ok()?;
            return valid_usb_release(&value, &spec).then_some(bytes);
        }
        let bytes = fs::read(&local_path).ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        return valid_local_release(&value, &spec).then_some(bytes);
    }
    match release {
        SelectedRelease::Inline(profile) => serde_json::to_vec(&profile).ok(),
        SelectedRelease::Path(release_path) => {
            let bytes = fs::read(&release_path).ok()?;
            let value: Value = serde_json::from_slice(&bytes).ok()?;
            value
                .get("model")
                .is_some_and(|model| model_matches_spec(model, &spec))
                .then_some(bytes)
        }
    }
}

/// Resolve the selected Jetson release JSON bytes, falling back to the embedded N16
/// `host_release.json` only when the repository release file is absent.
pub fn selected_bytes_in(
    repo: &Path,
    storage: Option<&Path>,
    boot_id: &str,
    tici: bool,
) -> Vec<u8> {
    find_selected_bytes_in(repo, storage, boot_id, tici).unwrap_or_else(|| EMBEDDED_BYTES.to_vec())
}

fn repository_root() -> Option<PathBuf> {
    let has_repo = |root: &Path| {
        root.join(JETLINK_DIR).join("host_release.json").is_file()
            || root.join(CATALOG_DIR).join("catalog.json").is_file()
    };
    if let Ok(cwd) = std::env::current_dir() {
        if has_repo(&cwd) {
            return Some(cwd);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(5) {
            if has_repo(ancestor) {
                return Some(ancestor.to_path_buf());
            }
        }
    }
    let device_repo = Path::new("/data/openpilot");
    if has_repo(device_repo) {
        return Some(device_repo.to_path_buf());
    }
    None
}

fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| "desktop".into())
}

/// Load the selected Jetson release manifest as raw JSON bytes for wire delivery.
pub fn selected_bytes() -> Vec<u8> {
    let Some(repo) = repository_root() else {
        return EMBEDDED_BYTES.to_vec();
    };
    let storage = openpilot_ssikssik::internal_model_store();
    let tici = Path::new("/TICI").is_file();
    selected_bytes_in(&repo, storage.as_deref(), &boot_id(), tici)
}

/// Load the selected Jetson release manifest as a parsed JSON `Value`.
pub fn selected_value() -> Option<Value> {
    serde_json::from_slice(&selected_bytes()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .unwrap()
    }

    #[test]
    fn embedded_host_release_matches_repo_n16_release() {
        let repo = repo_root();
        let repo_n16: Value = serde_json::from_slice(
            &fs::read(repo.join("openpilot/selfdrive/modeld/jetlink/host_release.json")).unwrap(),
        )
        .unwrap();
        let embedded: Value = serde_json::from_slice(EMBEDDED_BYTES).unwrap();
        assert_eq!(embedded, repo_n16);
        assert_eq!(embedded["model"]["sha256"], crate::jetson_pick::N16_SHA);
        assert_eq!(embedded["model"]["size"], 814_591_107);
    }

    #[test]
    fn boot_selection_keeps_the_signed_runtime_for_each_jetson_model() {
        let repo = repo_root();
        let storage = tempfile::tempdir().unwrap();
        for (model, release) in [
            ("n16", "../jetlink/host_release.json"),
            ("flip-flop", "md-v3-release.json"),
            ("light-speed", "light-speed-release.json"),
            ("light-speed-2", "light-speed-2-release.json"),
            ("springbock", "springbock-release.json"),
        ] {
            fs::write(
                storage.path().join("boot-selection.json"),
                json!({"boot": "current", "selected": model}).to_string(),
            )
            .unwrap();
            let selected = find_selected_bytes_in(&repo, Some(storage.path()), "current", true)
                .expect("selected model must have a matching runtime");
            assert_eq!(
                selected,
                fs::read(repo.join(CATALOG_DIR).join(release)).unwrap(),
                "{model}"
            );
        }
    }

    #[test]
    fn egpu_only_choices_retain_the_previous_jetson_release() {
        let repo = repo_root();
        let storage = tempfile::tempdir().unwrap();
        let expected = fs::read(repo.join(CATALOG_DIR).join("light-speed-2-release.json")).unwrap();
        for model in [
            "cinque-v3",
            "mdm-retrained",
            "md-v3-egpu",
            "spt-be059cc3d4e2",
        ] {
            fs::write(
                storage.path().join("boot-selection.json"),
                json!({"boot": "current", "selected": model, "jetson": "light-speed-2"})
                    .to_string(),
            )
            .unwrap();
            assert_eq!(
                find_selected_bytes_in(&repo, Some(storage.path()), "current", true).unwrap(),
                expected,
                "{model}"
            );
            assert_eq!(
                selected_bytes_in(&repo, Some(storage.path()), "other", true),
                EMBEDDED_BYTES
            );
        }
    }

    #[test]
    fn dynamic_selection_loads_n16_and_springbock_and_falls_back_when_absent() {
        let repo = repo_root();
        let storage = tempfile::tempdir().unwrap();

        // Default on /TICI (no boot-selection.json) loads N16 host_release.json.
        let n16_bytes = selected_bytes_in(&repo, Some(storage.path()), "boot-1", true);
        let n16: Value = serde_json::from_slice(&n16_bytes).unwrap();
        assert_eq!(n16["model"]["sha256"], crate::jetson_pick::N16_SHA);

        // Selecting springbock for the current boot loads springbock-release.json (db046c12b5...).
        fs::write(
            storage.path().join("boot-selection.json"),
            r#"{"boot":"boot-1","selected":"springbock"}"#,
        )
        .unwrap();
        let sb_bytes = selected_bytes_in(&repo, Some(storage.path()), "boot-1", true);
        let sb: Value = serde_json::from_slice(&sb_bytes).unwrap();
        assert_eq!(
            sb["source_commit"].as_str().unwrap().get(..10),
            Some("db046c12b5")
        );
        assert_eq!(
            sb["model"]["sha256"],
            "833d8f965c5db6dcfdf4ef6a5ac29e1470283b3e10bb6c0fd9094c3cca5b6432"
        );
        assert_eq!(sb["model"]["size"], 766_137_036);

        // Stale boot_id falls back to default N16.
        let stale: Value = serde_json::from_slice(&selected_bytes_in(
            &repo,
            Some(storage.path()),
            "boot-2",
            true,
        ))
        .unwrap();
        assert_eq!(stale["model"]["sha256"], crate::jetson_pick::N16_SHA);

        // Desktop (non-/TICI) uses openpilot/selfdrive/modeld/jetlink/host_release.json.
        let desktop: Value = serde_json::from_slice(&selected_bytes_in(
            &repo,
            Some(storage.path()),
            "boot-1",
            false,
        ))
        .unwrap();
        assert_eq!(desktop["model"]["sha256"], crate::jetson_pick::N16_SHA);

        // Missing repository falls back to embedded N16 host_release.json.
        let missing = tempfile::tempdir().unwrap();
        let fallback_bytes =
            selected_bytes_in(missing.path(), Some(storage.path()), "boot-1", true);
        assert_eq!(fallback_bytes, EMBEDDED_BYTES);
    }

    #[test]
    fn local_release_override_is_validated_against_active_spec() {
        let dir = tempfile::tempdir().unwrap();
        let jetlink_dir = dir.path().join(JETLINK_DIR);
        fs::create_dir_all(&jetlink_dir).unwrap();
        let sha = "a".repeat(64);
        fs::write(
            jetlink_dir.join("jetson_model.json"),
            json!({"sha256": sha, "nbytes": 12345}).to_string(),
        )
        .unwrap();
        fs::write(
            jetlink_dir.join("local_host_release.json"),
            json!({
                "format": 1,
                "delivery": "local",
                "profile": "dev-profile-1",
                "model": {"sha256": sha, "size": 12345}
            })
            .to_string(),
        )
        .unwrap();
        let bytes = find_selected_bytes_in(dir.path(), None, "boot-1", false).unwrap();
        let parsed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed["delivery"], "local");
        assert_eq!(parsed["profile"], "dev-profile-1");

        // Mismatched model hash is rejected (returns None -> falls back when using selected_bytes_in).
        fs::write(
            jetlink_dir.join("local_host_release.json"),
            json!({
                "format": 1,
                "delivery": "local",
                "profile": "dev-profile-1",
                "model": {"sha256": "b".repeat(64), "size": 12345}
            })
            .to_string(),
        )
        .unwrap();
        assert!(find_selected_bytes_in(dir.path(), None, "boot-1", false).is_none());
    }

    #[test]
    fn egpu_only_legacy_boot_record_cannot_request_the_noo_release() {
        let repo = repo_root();
        let catalog = repo.join(CATALOG_DIR);
        let storage = tempfile::tempdir().unwrap();
        let pin = signed_parallax_in(&catalog, true).unwrap();
        let previous = json!({"boot":"test","selected":"cinque-v3","jetson":"springbock-noo-v8","parallax":pin});
        fs::write(
            storage.path().join("boot-selection.json"),
            previous.to_string(),
        )
        .unwrap();
        let selected = find_selected_bytes_in(&repo, Some(storage.path()), "test", true).unwrap();
        assert_eq!(
            selected,
            fs::read(catalog.join("springbock-release.json")).unwrap()
        );
    }

    #[test]
    fn noo_v8_pin_is_required_even_with_the_same_graph_sha() {
        let repo = repo_root();
        let catalog = repo.join(CATALOG_DIR);
        let storage = tempfile::tempdir().unwrap();
        let pin = signed_parallax_in(&catalog, true).unwrap();
        for profile in [
            pin.clone(),
            signed_parallax_in(&catalog, false).unwrap(),
            Value::Null,
        ] {
            fs::write(
                storage.path().join("boot-selection.json"),
                json!({"boot":"test","selected":"springbock-noo-v8","parallax":profile})
                    .to_string(),
            )
            .unwrap();
            let resolved = find_selected_bytes_in(&repo, Some(storage.path()), "test", true)
                .map(|b| serde_json::from_slice::<Value>(&b).unwrap());
            assert_eq!(resolved, (profile == pin).then(|| pin.clone()));
        }
    }

    #[test]
    fn boot_selection_parallax_profile_resolves_local_and_signed_releases() {
        let repo = repo_root();
        let storage = tempfile::tempdir().unwrap();
        let catalog_dir = repo.join(CATALOG_DIR);

        let local: Value =
            serde_json::from_slice(&fs::read(catalog_dir.join("parallax-local.json")).unwrap())
                .unwrap();
        fs::write(
            storage.path().join("boot-selection.json"),
            json!({"boot": "boot-px", "selected": "springbock", "parallax": local}).to_string(),
        )
        .unwrap();
        let resolved: Value = serde_json::from_slice(
            &find_selected_bytes_in(&repo, Some(storage.path()), "boot-px", true).unwrap(),
        )
        .unwrap();
        assert_eq!(resolved, local);

        // Signed release profile in boot-selection.json resolves identically.
        let signed: Value =
            serde_json::from_slice(&fs::read(catalog_dir.join("parallax-release.json")).unwrap())
                .unwrap();
        fs::write(
            storage.path().join("boot-selection.json"),
            json!({"boot": "boot-px", "selected": "springbock", "parallax": signed}).to_string(),
        )
        .unwrap();
        let resolved: Value = serde_json::from_slice(
            &find_selected_bytes_in(&repo, Some(storage.path()), "boot-px", true).unwrap(),
        )
        .unwrap();
        assert_eq!(resolved, signed);

        // Untrusted/tampered parallax object falls back to regular springbock-release.json.
        let mut tampered = local;
        tampered["profile"] = json!("evil-profile");
        fs::write(
            storage.path().join("boot-selection.json"),
            json!({"boot": "boot-px", "selected": "springbock", "parallax": tampered}).to_string(),
        )
        .unwrap();
        let fallback: Value = serde_json::from_slice(
            &find_selected_bytes_in(&repo, Some(storage.path()), "boot-px", true).unwrap(),
        )
        .unwrap();
        assert_eq!(
            fallback["model"]["sha256"],
            openpilot_ssikssik::catalog::SPRINGBOCK_SHA
        );
    }
}
