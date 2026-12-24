//! Shared fork policy for the manager, web library and Jetlink USB client.
use openpilot_params::{Error, Params};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    sync::LazyLock,
    time::{Duration, Instant},
};
pub mod catalog;
pub mod jetpack;
pub mod jetson_version;
#[cfg(feature = "peripheral-input")]
pub mod lane_input;
pub mod obd;
pub mod peripherals;
mod printable;

/// Same storage as openpilot.common.big_model_catalog, including isolated host tests.
pub fn internal_model_store() -> Option<std::path::PathBuf> {
    use std::{env, path::PathBuf};
    if let Some(path) = env::var_os("CARROT_BIG_MODEL_DIR").filter(|p| !p.is_empty()) {
        Some(PathBuf::from(path))
    } else if Path::new("/TICI").is_file() {
        Some(PathBuf::from("/data/media/0/carrot/models"))
    } else {
        env::var_os("HOME").map(|p| PathBuf::from(p).join(".comma/models"))
    }
}

/// Internal model id saved before Scarab was told apart from the eGPU/Jetson
/// Springbok model. Readers of internal-selection.json and
/// internal-boot-selection.json map it to the current id.
#[must_use]
pub fn internal_model_id(saved: &str) -> &str {
    match saved {
        "springbock" => "scarab",
        other => other,
    }
}

pub const USB: &str = "SsikssikJetlinkUSB";
pub const ACTIVE: &str = "SsikssikJetlinkModel";
pub const NEXT: &str = "SsikssikJetlinkNextModel";
pub type Model = (&'static str, &'static str, u64);
pub static MODELS: LazyLock<Vec<Model>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("models.json")).expect("validated built-in model list")
});
pub fn model(key: &str) -> Option<Model> {
    if key == catalog::PARALLAX_SHA {
        return Some((
            catalog::PARALLAX_SHA,
            catalog::PARALLAX_NAME,
            catalog::PARALLAX_SIZE,
        ));
    }
    let name = match key {
        "default" => return MODELS.first().copied(),
        "n16" => "N16 Nav",
        "n16-kr-v5" => "N16 KR v5",
        "n16-kr-v8" => "N16 KR v8",
        "n16-kr-t6w5" => "N16 KR T6w5 (v9)",
        "ls2nav-v2-a0" => "LS2 Nav v2 A0",
        "ls2nav-l10b" => "LS2 Nav L10B",
        _ => return MODELS.iter().copied().find(|m| m.0 == key),
    };
    MODELS.iter().copied().find(|m| m.1 == name)
}
fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "desktop".into())
}
fn slot(p: &Params, key: &str) -> Result<Value, Error> {
    Ok(p.get(key)?
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null))
}
fn identity(v: &Value) -> Option<Model> {
    let sha = v["sha256"].as_str()?;
    model(sha).filter(|m| m.0 == sha)
}
fn identity_entry(v: &Value, storage: Option<&Path>) -> Option<catalog::ModelEntry> {
    let sha = v["sha256"].as_str()?;
    catalog::model_with_additions(storage, sha).filter(|entry| entry.sha == sha)
}
pub fn selected(p: &Params) -> Result<Option<Model>, Error> {
    let current = slot(p, ACTIVE)?;
    Ok(identity(&current).or_else(|| model("default")))
}
pub fn schedule(p: &Params, key: &str) -> Result<bool, Error> {
    let Some(entry) = catalog::model_with_additions(None, key) else {
        return Ok(false);
    };
    if !p.get_bool(USB)? || !(p.get_bool("IsOffroad")? || p.get_bool("IsOnroad")?) {
        return Ok(false);
    }
    p.put(
        NEXT,
        &serde_json::to_vec(&json!({"sha256":entry.sha,"boot":boot_id()})).unwrap(),
    )?;
    Ok(true)
}
pub fn library(p: &Params, value: &mut Value, parked: bool) -> Result<(), Error> {
    library_with_storage(p, value, parked, None)
}
fn library_with_storage(
    p: &Params,
    value: &mut Value,
    parked: bool,
    storage: Option<&Path>,
) -> Result<(), Error> {
    let active = catalog::selected_with_additions(p, storage)?.map(|m| m.sha);
    let requested = identity_entry(&slot(p, NEXT)?, storage).map(|m| m.sha);
    let parallax_on = catalog::parallax_graph_requested(p);
    value["orin_noo_v8"] = json!(p.get_bool("JetlinkOrinNooV8")?);
    let next = if let Some(req) = requested {
        let effective = catalog::effective_sha(p, &req);
        (active.as_deref() != Some(effective)).then(|| effective.to_owned())
    } else if active.as_deref() == Some(catalog::SPRINGBOCK_SHA) && parallax_on {
        Some(catalog::PARALLAX_SHA.to_owned())
    } else if active.as_deref() == Some(catalog::PARALLAX_SHA) && !parallax_on {
        Some(catalog::SPRINGBOCK_SHA.to_owned())
    } else {
        None
    };
    let include_parallax = active.as_deref() == Some(catalog::PARALLAX_SHA)
        || next.as_deref() == Some(catalog::PARALLAX_SHA)
        || (active.as_deref() == Some(catalog::SPRINGBOCK_SHA) && parallax_on);
    let mut orin_models = Vec::new();
    for m in catalog::all_models(storage) {
        let is_springbok = m.sha == catalog::SPRINGBOCK_SHA;
        orin_models.push(json!([m.sha, m.name, m.sha]));
        if include_parallax && is_springbok {
            orin_models.push(json!([
                catalog::PARALLAX_SHA,
                catalog::PARALLAX_NAME,
                catalog::PARALLAX_SHA
            ]));
        }
    }
    let editable = (p.get_bool("IsOffroad")? && !p.get_bool("IsOnroad")?) || parked;
    value["orin_model"] = json!(active);
    value["orin_next_model"] = json!(next);
    value["orin_models"] = Value::Array(orin_models);
    let enabled = p.get_bool(USB)?;
    value["orin_enabled"] = json!(enabled);
    if let Some(fields) = value.as_object_mut() {
        fields.remove("orin_progress");
    }
    if editable && enabled {
        let progress = slot(p, "SsikssikJetlinkProgress")?;
        if let (Some(stage @ ("download" | "upload" | "build" | "load")), Some(fraction)) =
            (progress["stage"].as_str(), progress["frac"].as_f64())
        {
            if (0.0..=1.0).contains(&fraction) {
                value["orin_progress"] = json!(format!("{stage} {}%", (fraction * 100.) as u8));
            }
        }
    }
    value["orin_editable"] = json!(editable);
    value["orin_can_schedule"] = json!(editable || p.get_bool("IsOnroad")?);
    Ok(())
}

// Only the manager may publish the active slot. Reconnecting the USB client
// or restarting the manager mid-drive must not apply a pending selection.
#[derive(Default)]
pub struct DriveSelection {
    previous: Option<bool>,
}
impl DriveSelection {
    pub fn update(&mut self, p: &Params, started: bool) -> Result<bool, Error> {
        let now = boot_id();
        self.update_with_boot_and_parked(p, started, &now, false)
    }

    pub fn update_with_boot_and_parked(
        &mut self,
        p: &Params,
        started: bool,
        current_boot: &str,
        parked: bool,
    ) -> Result<bool, Error> {
        let old = self.previous.replace(started);
        let parked_window = started && parked;
        if (started && old == Some(true) && !parked_window) || !p.get_bool(USB)? {
            return Ok(false);
        }
        let cold_boot = started && old.is_none() && !parked_window;
        let pending = slot(p, NEXT)?;
        if let Some(requested) = identity_entry(&pending, None) {
            let allow_request = if cold_boot {
                let origin = pending["boot"].as_str().unwrap_or_default();
                !origin.is_empty()
                    && origin != current_boot
                    && !current_boot.is_empty()
                    && current_boot != "desktop"
                    && origin != "desktop"
            } else {
                true
            };
            if allow_request {
                let target_sha = catalog::effective_sha(p, &requested.sha);
                let target_entry = if target_sha == requested.sha {
                    Some(requested)
                } else {
                    catalog::model_with_additions(None, target_sha)
                };
                if let Some(entry) = target_entry {
                    if !catalog::selected_with_additions(p, None)?
                        .is_some_and(|m| m.sha == entry.sha)
                    {
                        if slot(p, NEXT)? != pending {
                            return Ok(false);
                        }
                        p.put(
                            ACTIVE,
                            &serde_json::to_vec(
                                &json!({"sha256":entry.sha,"displayName":entry.name}),
                            )
                            .unwrap(),
                        )?;
                        return Ok(true);
                    }
                }
            }
        }
        if !cold_boot {
            if let Some(current) = catalog::selected_with_additions(p, None)? {
                let target_sha = catalog::effective_sha(p, &current.sha);
                if target_sha != current.sha {
                    if let Some(entry) = catalog::model_with_additions(None, target_sha) {
                        p.put(
                            ACTIVE,
                            &serde_json::to_vec(
                                &json!({"sha256":entry.sha,"displayName":entry.name}),
                            )
                            .unwrap(),
                        )?;
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}

pub fn chestnut_present(root: &Path) -> std::io::Result<bool> {
    for entry in fs::read_dir(root)? {
        let item = entry?;
        if item.file_name().to_string_lossy().contains(':') {
            continue;
        }
        let read = |f: &str| {
            fs::read_to_string(item.path().join(f))
                .ok()
                .and_then(|s| u16::from_str_radix(s.trim(), 16).ok())
        };
        if matches!(
            (read("idVendor"), read("idProduct")),
            (Some(0xadd1 | 0x3801), Some(1)) | (Some(0x174c), Some(0x2463 | 0x2464))
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}
#[derive(Default)]
pub struct UsbAvailability(Option<(Instant, bool)>);
impl UsbAvailability {
    pub fn available(&mut self, root: &Path) -> bool {
        let now = Instant::now();
        if let Some((at, result)) = self.0 {
            if now.duration_since(at) <= Duration::from_secs(2) {
                return result;
            }
        }
        let ok = matches!(chestnut_present(root), Ok(false));
        self.0 = Some((now, ok));
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn whole_catalog_roundtrips_without_changing_live_selection() {
        let directory = tempfile::tempdir().unwrap();
        let p = Params::open(directory.path(), "d").unwrap();
        p.put_bool(USB, true).unwrap();
        p.put_bool("IsOnroad", true).unwrap();
        let mut selection = DriveSelection::default();
        for &(sha, name, bytes) in MODELS.iter() {
            assert!(bytes > 0 && !name.is_empty());
            // Start the drive before creating a new request. An existing request
            // must also survive a same-boot restart without being applied in motion.
            assert!(!selection.update(&p, true).unwrap());
            let before = selected(&p).unwrap();
            assert!(schedule(&p, sha).unwrap());
            assert!(!selection.update(&p, true).unwrap());
            assert!(!DriveSelection::default().update(&p, true).unwrap());
            assert_eq!(selected(&p).unwrap(), before);
            p.put_bool("IsOnroad", false).unwrap();
            p.put_bool("IsOffroad", true).unwrap();
            assert_eq!(
                selection.update(&p, false).unwrap(),
                before.unwrap().0 != sha
            );
            p.put_bool("IsOnroad", true).unwrap();
            p.put_bool("IsOffroad", false).unwrap();
            assert_eq!(selected(&p).unwrap().unwrap().0, sha);
            let mut web = json!({});
            library(&p, &mut web, false).unwrap();
            assert_eq!(web["orin_model"], sha);
            assert_eq!(web["orin_models"].as_array().unwrap().len(), MODELS.len());
            assert_eq!(web["orin_next_model"], Value::Null);
        }
        assert!(!schedule(&p, "invalid").unwrap());
        p.put_bool(USB, false).unwrap();
        assert!(!schedule(&p, "n16").unwrap());
    }
    #[test]
    fn progress_only_for_parked_enabled_link_and_valid_state() {
        let directory = tempfile::tempdir().unwrap();
        let p = Params::open(directory.path(), "d").unwrap();
        let mut web = json!({});
        let key = "SsikssikJetlinkProgress";
        p.put(key, br#"{"stage":"build","frac":0.65}"#).unwrap();
        library(&p, &mut web, true).unwrap();
        assert!(web.get("orin_progress").is_none());
        p.put_bool(USB, true).unwrap();
        library(&p, &mut web, true).unwrap();
        assert_eq!(web["orin_progress"], "build 65%");
        library(&p, &mut web, false).unwrap();
        assert!(web.get("orin_progress").is_none());
        for payload in [
            r#"{"stage":"build","frac":1.2}"#,
            r#"{"stage":"unknown","frac":0.5}"#,
            "null",
        ] {
            p.put(key, payload.as_bytes()).unwrap();
            library(&p, &mut web, true).unwrap();
            assert!(web.get("orin_progress").is_none());
        }
    }
    #[test]
    fn usb_blocks_both_runtime_and_rom_ids() {
        let d = tempfile::tempdir().unwrap();
        assert!(!chestnut_present(d.path()).unwrap());
        let path = d.path().join("1-1");
        fs::create_dir(&path).unwrap();
        for (vendor, product) in [
            ("ADD1", "0001"),
            ("3801", "0001"),
            ("174c", "2464"),
            ("174c", "2463"),
        ] {
            fs::write(path.join("idVendor"), vendor).unwrap();
            fs::write(path.join("idProduct"), product).unwrap();
            assert!(chestnut_present(d.path()).unwrap());
        }
        fs::write(path.join("idVendor"), "abcd").unwrap();
        assert!(!chestnut_present(d.path()).unwrap());
        assert!(!UsbAvailability::default().available(&d.path().join("unknown")));
    }

    #[test]
    fn cold_boot_promotes_only_when_origin_differs_from_current_boot() {
        let directory = tempfile::tempdir().unwrap();
        let p = Params::open(directory.path(), "d").unwrap();
        p.put_bool(USB, true).unwrap();
        let default_sha = selected(&p).unwrap().unwrap().0;
        let target = model("n16-kr-v8").unwrap();
        assert_ne!(default_sha, target.0);

        // Same boot, missing boot, or "desktop" boot must never promote on a started cold check.
        for (origin, current) in [
            ("boot-a", "boot-a"),
            ("", "boot-b"),
            ("boot-a", ""),
            ("desktop", "boot-b"),
            ("boot-a", "desktop"),
        ] {
            p.put(
                NEXT,
                &serde_json::to_vec(&json!({"sha256": target.0, "boot": origin})).unwrap(),
            )
            .unwrap();
            assert!(
                !DriveSelection::default()
                    .update_with_boot_and_parked(&p, true, current, false)
                    .unwrap(),
                "origin={origin} current={current}"
            );
            assert_eq!(selected(&p).unwrap().unwrap().0, default_sha);
        }

        // Different non-desktop boot promotes on the first started check (cold boot).
        p.put(
            NEXT,
            &serde_json::to_vec(&json!({"sha256": target.0, "boot": "boot-a"})).unwrap(),
        )
        .unwrap();
        let mut selection = DriveSelection::default();
        assert!(selection
            .update_with_boot_and_parked(&p, true, "boot-b", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, target.0);
        // Repeating the same selection is idempotent.
        assert!(!selection
            .update_with_boot_and_parked(&p, true, "boot-b", false)
            .unwrap());
    }

    #[test]
    fn parked_window_promotes_during_started_drive() {
        let directory = tempfile::tempdir().unwrap();
        let p = Params::open(directory.path(), "d").unwrap();
        p.put_bool(USB, true).unwrap();
        let default_sha = selected(&p).unwrap().unwrap().0;
        let first = model("n16-kr-v5").unwrap();
        let second = model("n16-kr-t6w5").unwrap();
        assert_ne!(default_sha, first.0);

        let mut selection = DriveSelection::default();
        // Enter a started drive while not parked.
        assert!(!selection
            .update_with_boot_and_parked(&p, true, "boot-1", false)
            .unwrap());
        p.put(
            NEXT,
            &serde_json::to_vec(&json!({"sha256": first.0, "boot": "boot-1"})).unwrap(),
        )
        .unwrap();
        // Driving (not parked): pending selection stays unpromoted.
        assert!(!selection
            .update_with_boot_and_parked(&p, true, "boot-1", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, default_sha);

        // Entering the parked window while started promotes immediately.
        assert!(selection
            .update_with_boot_and_parked(&p, true, "boot-1", true)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, first.0);
        assert!(!selection
            .update_with_boot_and_parked(&p, true, "boot-1", true)
            .unwrap());

        // Even a fresh DriveSelection promotes on same boot when in the parked window.
        p.put(
            NEXT,
            &serde_json::to_vec(&json!({"sha256": second.0, "boot": "boot-1"})).unwrap(),
        )
        .unwrap();
        assert!(DriveSelection::default()
            .update_with_boot_and_parked(&p, true, "boot-1", true)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, second.0);
    }

    #[test]
    fn selected_and_library_fall_back_to_fairy_and_append_additions_after_builtins() {
        let directory = tempfile::tempdir().unwrap();
        let p = Params::open(directory.path(), "d").unwrap();
        let storage = directory.path().join("models");
        fs::create_dir_all(&storage).unwrap();

        let fairy = model("default").unwrap();
        assert_eq!(fairy.0, catalog::FAIRY_SHA);

        // Missing, malformed, non-object, alias, and unknown/stale SHAs all fall back to FAIRY.
        assert_eq!(selected(&p).unwrap(), Some(fairy));
        for payload in [
            "{broken",
            "null",
            "[]",
            "{}",
            r#"{"sha256":123}"#,
            r#"{"sha256":"n16"}"#,
            r#"{"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}"#,
        ] {
            p.put(ACTIVE, payload.as_bytes()).unwrap();
            assert_eq!(selected(&p).unwrap(), Some(fairy), "payload={payload}");
        }

        // Write a valid dynamic catalog with two additions (lexicographically reversed SHAs
        // to prove feed order is preserved after built-ins).
        let first_extra = "f".repeat(64);
        let second_extra = "2".repeat(64);
        let mut rows: Vec<Value> = MODELS
            .iter()
            .map(|&(sha, name, size)| json!({"sha": sha, "name": name, "size": size}))
            .collect();
        rows.push(json!({
            "sha": first_extra,
            "name": "Extra Alpha",
            "size": 766_137_036,
            "jetlink": "standard-v1",
        }));
        rows.push(json!({
            "sha": second_extra,
            "name": "Extra Beta",
            "size": 766_000_000,
            "jetlink": "standard-v1",
        }));
        fs::write(
            catalog::cache_path(&storage),
            serde_json::to_vec(&rows).unwrap(),
        )
        .unwrap();

        let mut web = json!({});
        library_with_storage(&p, &mut web, false, Some(&storage)).unwrap();
        assert_eq!(web["orin_model"], catalog::FAIRY_SHA);
        let listed = web["orin_models"].as_array().unwrap();
        assert_eq!(listed.len(), MODELS.len() + 2);
        assert_eq!(listed[0], json!([MODELS[0].0, MODELS[0].1, MODELS[0].0]));
        assert_eq!(
            listed[MODELS.len()],
            json!([first_extra, "Extra Alpha", first_extra])
        );
        assert_eq!(
            listed[MODELS.len() + 1],
            json!([second_extra, "Extra Beta", second_extra])
        );
    }

    #[test]
    fn drive_selection_and_library_promote_and_demote_parallax_safely() {
        use catalog::{FAIRY_SHA, PARALLAX_NAME, PARALLAX_SHA, PARALLAX_SIZE, SPRINGBOCK_SHA};
        let directory = tempfile::tempdir().unwrap();
        let p = Params::open(directory.path(), "d").unwrap();
        p.put_bool(USB, true).unwrap();
        p.put_bool("IsOffroad", true).unwrap();
        p.put("SsikssikCruiseMode", b"0").unwrap();
        assert_eq!(
            model(PARALLAX_SHA),
            Some((PARALLAX_SHA, PARALLAX_NAME, PARALLAX_SIZE))
        );

        let mut selection = DriveSelection::default();

        // Offroad: selecting Springbok with mode 0 stays Springbok; parallax hidden in orin_models.
        p.put(
            NEXT,
            &serde_json::to_vec(&json!({"sha256": SPRINGBOCK_SHA, "boot": "boot-1"})).unwrap(),
        )
        .unwrap();
        assert!(selection
            .update_with_boot_and_parked(&p, false, "boot-1", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, SPRINGBOCK_SHA);
        let mut web = json!({});
        library(&p, &mut web, false).unwrap();
        assert_eq!(web["orin_model"], SPRINGBOCK_SHA);
        assert_eq!(web["orin_next_model"], Value::Null);
        assert_eq!(web["orin_models"].as_array().unwrap().len(), MODELS.len());

        assert_eq!(web["orin_noo_v8"], false);
        p.put_bool("JetlinkOrinNooV8", true).unwrap();
        library(&p, &mut web, false).unwrap();
        assert_eq!(web["orin_noo_v8"], true);
        assert_eq!(web["orin_next_model"], PARALLAX_SHA);
        assert!(selection.update(&p, false).unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, PARALLAX_SHA);
        assert!(!catalog::parallax_requested(&p));
        assert!(!selection.update(&p, true).unwrap());
        p.put_bool("JetlinkOrinNooV8", false).unwrap();
        assert!(!selection.update(&p, true).unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, PARALLAX_SHA);
        assert!(selection.update(&p, false).unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, SPRINGBOCK_SHA);

        // Offroad: enabling SsikssikCruiseMode=1 shows PARALLAX_SHA as next and right after Springbok,
        // and promotes ACTIVE on update even without re-choosing model.
        p.put("SsikssikCruiseMode", b"1").unwrap();
        let mut web = json!({});
        library(&p, &mut web, false).unwrap();
        assert_eq!(web["orin_next_model"], PARALLAX_SHA);
        let listed = web["orin_models"].as_array().unwrap();
        let sb_idx = listed
            .iter()
            .position(|row| row[0] == SPRINGBOCK_SHA)
            .unwrap();
        assert_eq!(
            listed[sb_idx + 1],
            json!([PARALLAX_SHA, PARALLAX_NAME, PARALLAX_SHA])
        );

        assert!(selection
            .update_with_boot_and_parked(&p, false, "boot-1", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, PARALLAX_SHA);
        let mut web = json!({});
        library(&p, &mut web, false).unwrap();
        assert_eq!(web["orin_model"], PARALLAX_SHA);
        assert_eq!(web["orin_next_model"], Value::Null);
        assert_eq!(
            web["orin_models"].as_array().unwrap().len(),
            MODELS.len() + 1
        );

        // Offroad without NEXT: toggling mode 1 -> 0 -> 2 demotes and promotes cleanly.
        p.remove(NEXT).unwrap();
        p.put("SsikssikCruiseMode", b"0").unwrap();
        let mut web = json!({});
        library(&p, &mut web, false).unwrap();
        assert_eq!(web["orin_next_model"], SPRINGBOCK_SHA);
        assert!(selection
            .update_with_boot_and_parked(&p, false, "boot-1", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, SPRINGBOCK_SHA);

        p.put("SsikssikCruiseMode", b"2").unwrap();
        assert!(selection
            .update_with_boot_and_parked(&p, false, "boot-1", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, PARALLAX_SHA);

        // Mid-drive (started=true, previous=true, not parked): NEVER swaps on mode toggle or NEXT.
        p.put_bool("IsOffroad", false).unwrap();
        p.put_bool("IsOnroad", true).unwrap();
        assert!(!selection
            .update_with_boot_and_parked(&p, true, "boot-1", false)
            .unwrap());
        p.put("SsikssikCruiseMode", b"0").unwrap();
        p.put(
            NEXT,
            &serde_json::to_vec(&json!({"sha256": SPRINGBOCK_SHA, "boot": "boot-1"})).unwrap(),
        )
        .unwrap();
        assert!(!selection
            .update_with_boot_and_parked(&p, true, "boot-1", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, PARALLAX_SHA);

        // Same-boot manager restart mid-drive: NEVER swaps even when mode changed.
        assert!(!DriveSelection::default()
            .update_with_boot_and_parked(&p, true, "boot-1", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, PARALLAX_SHA);

        // Cold boot on a new boot with previous-boot NEXT: demotes to Springbok since mode == 0.
        assert!(DriveSelection::default()
            .update_with_boot_and_parked(&p, true, "boot-2", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, SPRINGBOCK_SHA);

        // P-gear park window while started promotes/demotes even without NEXT.
        p.remove(NEXT).unwrap();
        p.put("SsikssikCruiseMode", b"2").unwrap();
        assert!(selection
            .update_with_boot_and_parked(&p, true, "boot-2", true)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, PARALLAX_SHA);
        p.put("SsikssikCruiseMode", b"0").unwrap();
        assert!(selection
            .update_with_boot_and_parked(&p, true, "boot-2", true)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, SPRINGBOCK_SHA);

        // Non-Springbok models are completely unaffected by SsikssikCruiseMode.
        p.put("SsikssikCruiseMode", b"2").unwrap();
        p.put(
            NEXT,
            &serde_json::to_vec(&json!({"sha256": FAIRY_SHA, "boot": "boot-2"})).unwrap(),
        )
        .unwrap();
        assert!(selection
            .update_with_boot_and_parked(&p, false, "boot-2", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, FAIRY_SHA);
        assert!(!selection
            .update_with_boot_and_parked(&p, false, "boot-2", false)
            .unwrap());
        assert_eq!(selected(&p).unwrap().unwrap().0, FAIRY_SHA);
    }
}

#[cfg(test)]
mod internal_model_id_tests {
    #[test]
    fn legacy_scarab_id_maps_and_others_pass_through() {
        assert_eq!(super::internal_model_id("springbock"), "scarab");
        for id in ["scarab", "cd210", "cheddar", "dtr6", "", "Springbok"] {
            assert_eq!(super::internal_model_id(id), id);
        }
    }
}
