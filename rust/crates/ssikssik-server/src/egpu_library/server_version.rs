//! Read the last provisioning report. Only the USB owner can confirm an install.
use serde_json::{json, Value};
use std::{fs::File, io::Read, path::Path};

const TARGET: &str = "0.10.4-ssikssik-0.8";
const LEGACY: &str = "0.10.4-ssikssik-n16.4";
const BRIDGE: &str = "0.10.4-ssikssik-n16.5";
const PREFIX: &str = "0.10.4-ssikssik-0.";

fn report(record: &Value) -> Option<Value> {
    let version = record["version"].as_str()?;
    let digits = version
        .strip_prefix(PREFIX)
        .or_else(|| version.strip_prefix("0.10.4-ssikssik-n16."))?;
    if !(1..=6).contains(&digits.len())
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let checked = record["checked"]
        .as_u64()
        .filter(|v| (1..100_000_000_000).contains(v))?;
    let release = digits.parse::<u32>().ok()?;
    let target = TARGET.strip_prefix(PREFIX)?.parse::<u32>().ok()?;
    let pending = |next: &str| {
        if record["queued"] == next {
            "confirming"
        } else {
            "pending"
        }
    };
    let state = match version {
        TARGET if record["automatic"] == true => "updated",
        TARGET => "installed",
        LEGACY => pending(BRIDGE),
        BRIDGE => pending(TARGET),
        _ if version.starts_with(PREFIX) && (5..target).contains(&release) => pending(TARGET),
        _ if version.starts_with(PREFIX) && release > target => "newer",
        _ => "unsupported",
    };
    Some(json!({"state": state, "target": TARGET, "version": version, "checked": checked}))
}

pub(super) fn read(path: Option<&Path>) -> Value {
    path.and_then(|p| File::open(p).ok())
        .and_then(|file| serde_json::from_reader::<_, Value>(file.take(65536)).ok())
        .and_then(|record| report(&record))
        .unwrap_or_else(|| json!({"state": "unknown", "target": TARGET}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_uses_only_the_last_report_while_usb_is_enabled() {
        let temp = tempfile::tempdir().unwrap();
        let params = openpilot_params::Params::open(temp.path(), "d").unwrap();
        let file = temp.path().join("server-version.json");
        let mut library = json!({});
        let render = |library: &mut Value| {
            openpilot_ssikssik::library(&params, library, false).unwrap();
            super::super::add_server_version(library, Some(&file));
        };
        params.put_bool(openpilot_ssikssik::USB, true).unwrap();
        render(&mut library);
        assert_eq!(
            library["orin_server"],
            json!({"state":"unknown", "target":TARGET})
        );
        assert!(!file.exists());
        std::fs::write(&file, "{").unwrap();
        render(&mut library);
        assert_eq!(library["orin_server"]["state"], "unknown");
        let data = json!({"version": TARGET, "checked": 123}).to_string();
        std::fs::write(&file, &data).unwrap();
        render(&mut library);
        assert_eq!(library["orin_server"]["state"], "installed");
        assert_eq!(library["orin_server"]["version"], TARGET);
        params.put_bool(openpilot_ssikssik::USB, false).unwrap();
        render(&mut library);
        assert!(library.get("orin_server").is_none());
        assert_eq!(std::fs::read_to_string(file).unwrap(), data);
    }

    #[test]
    fn versions_distinguish_queued_and_observed_releases() {
        for (version, queued, automatic, expected) in [
            (TARGET, "", false, "installed"),
            (TARGET, "", true, "updated"),
            (LEGACY, TARGET, false, "pending"),
            (LEGACY, BRIDGE, false, "confirming"),
            (BRIDGE, TARGET, false, "confirming"),
            ("0.10.4-ssikssik-0.5", "", false, "pending"),
            ("0.10.4-ssikssik-0.5", TARGET, false, "confirming"),
            ("0.10.4-ssikssik-0.6", "", true, "pending"),
            ("0.10.4-ssikssik-0.6", TARGET, false, "confirming"),
            ("0.10.4-ssikssik-0.7", "", true, "pending"),
            ("0.10.4-ssikssik-0.7", TARGET, false, "confirming"),
            ("0.10.4-ssikssik-0.9", "", false, "newer"),
            ("0.10.4-ssikssik-0.4", "", false, "unsupported"),
            ("0.10.4-ssikssik-n16.9", "", false, "unsupported"),
        ] {
            let raw = json!({"version":version,"checked":42,"queued":queued,"automatic":automatic,"private":"omit"});
            assert_eq!(
                report(&raw),
                Some(json!({"state":expected,"version":version,"checked":42,"target":TARGET}))
            );
        }
    }

    #[test]
    fn invalid_reports_do_not_confirm_an_installation() {
        for checked in [
            json!(true),
            json!(0),
            json!(-1),
            json!(100_000_000_000u64),
            json!(1.5),
            json!("5"),
        ] {
            assert_eq!(report(&json!({"version":TARGET,"checked":checked})), None);
        }
        for version in [
            "",
            "0.10.4-ssikssik-0.06",
            "0.10.4-ssikssik-0.1234567",
            "0.10.4-ssikssik-0.+6",
            "0.10.4-ssikssik-0.6\n",
        ] {
            assert_eq!(report(&json!({"version":version,"checked":2})), None);
        }
    }
}
