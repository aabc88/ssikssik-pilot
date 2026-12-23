use super::*;
use crate::{
    param_changes::Paths,
    param_qr::{Codec, Schema},
    params::filter_backup,
};
use openpilot_ssikssik::USB;

fn temporary_backend(root: &std::path::Path) -> Backend {
    Backend::native(
        openpilot_params::Params::open(root, "fixture").unwrap(),
        root.join("state"),
    )
}

#[test]
fn retired_gap_setting_preserves_the_bulk_read_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let backend = temporary_backend(tmp.path());
    assert_eq!(
        read_setting_value(&backend, "CruiseGapLevels", &Value::integer(0)),
        Value::integer(0)
    );
}

#[test]
fn legacy_usb_backups_resolve_to_one_current_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let mut params = temporary_backend(tmp.path());
    let catalog = Catalog::from_data(Value::object([])).unwrap();
    let history = History::new(Paths {
        log: tmp.path().join("log"),
        baseline: tmp.path().join("baseline"),
    });
    let legacy = Value::object([("SsikJetlinkUSB", Value::text("1"))]);
    let selected = Value::Array(vec![Value::text("SsikJetlinkUSB")]);
    let origin = Value::text("restore");
    let mut restore = Restore::new(&mut params, &catalog, &history);
    let preview = restore.preview(&legacy, &selected).unwrap();
    assert!(preview.get("summary").get("selected").number_eq(1));
    let result = restore.apply(&legacy, &selected, &origin).unwrap();
    assert!(result.get("result").get("ok_cnt").number_eq(1));
    assert_eq!(restore.backend.get(USB, &Value::Null), Value::Bool(true));

    // A current spelling always wins, including a false value.
    let both = Value::object([
        (USB, Value::Bool(false)),
        ("SsikJetlinkUSB", Value::Bool(true)),
    ]);
    let current = Value::object([(USB, Value::Bool(false))]);
    assert_eq!(filter_backup(&both).unwrap(), current);
    assert!(restore
        .preview(&current, &selected)
        .unwrap()
        .get("summary")
        .get("selected")
        .number_eq(1));
    assert!(restore
        .restore_values(&both, &origin)
        .unwrap()
        .get("ok_cnt")
        .number_eq(1));
    assert_eq!(restore.backend.get(USB, &Value::Null), Value::Bool(false));
    assert!(restore
        .restore_values(&legacy, &origin)
        .unwrap()
        .get("ok_cnt")
        .number_eq(1));
    assert_eq!(restore.backend.get(USB, &Value::Null), Value::Bool(true));
}

#[test]
fn previous_python_qr_codes_restore_the_renamed_usb_setting() {
    // Python services.params fixtures built with only the former USB name.
    let tmp = tempfile::tempdir().unwrap();
    let backend = temporary_backend(tmp.path());
    let codec = Codec::with_schema(Some(Schema::from_backend(&backend).unwrap()), true);
    let mut payloads = vec![
        "CQR2.eNqLNtKJjlaKN04PVdJRMlSKjY0FACz2BLo.158bcaad60f6",
        "CQR4:NCFGPCSNE467  HR2G7I2I00.DG22:4496A2E7CA23",
        r#"{"values":{"SsikJetlinkUSB":"1"}}"#,
    ];
    if crate::static_web::brotli::Brotli::load().is_some() {
        payloads.push("CQR3:VH1B8G-C0/41J1PFDWHB030:BCCAA8E0CEC9");
    }
    for payload in payloads {
        assert_eq!(
            codec.parse(&Value::text(payload)).unwrap(),
            Value::object([(USB, Value::text("1"))])
        );
    }
    let corrupt = Value::text("CQR4:NCFGPCSNE467  HR2G7I2I00.DG22:4496A2E7CA20");
    assert!(codec.parse(&corrupt).is_err());
}

#[test]
fn wifi_pairing_state_is_excluded_from_edits_and_backups() {
    let tmp = tempfile::tempdir().unwrap();
    let mut params = temporary_backend(tmp.path());
    let catalog = Catalog::from_data(Value::object([])).unwrap();
    let history = History::new(Paths {
        log: tmp.path().join("log"),
        baseline: tmp.path().join("baseline"),
    });
    let wifi = ["SsikssikJetlinkWifi", "SsikssikJetlinkWifiStatus"];
    let values = Value::object(wifi.map(|name| (name, Value::object([]))));
    for name in wifi {
        assert!(params.put(name, values.get(name), None).is_err());
        assert!(params.native_params().unwrap().get(name).unwrap().is_none());
    }
    assert_eq!(filter_backup(&values).unwrap(), Value::object([]));
    let mut restore = Restore::new(&mut params, &catalog, &history);
    let result = restore
        .apply(&values, &Value::Null, &Value::text("restore"))
        .unwrap();
    assert!(result
        .get("preview")
        .get("summary")
        .get("invalid")
        .number_eq(2));
    assert!(result.get("result").get("ok_cnt").number_eq(0));
}

#[test]
fn previous_qr_codes_and_restore_selection_use_the_new_cruise_key() {
    let temporary = tempfile::tempdir().unwrap();
    let mut backend = temporary_backend(temporary.path());
    let old_key = "CarrotCruiseMode";
    let new_key = "SsikssikCruiseMode";
    let legacy = Value::object([(old_key, Value::text("2"))]);
    let old = Codec::with_schema(
        Some(Schema {
            names: vec![old_key.into()],
            types: Vec::new(),
        }),
        false,
    );
    let current = Codec::new(&backend);
    for version in [2, 4] {
        let qr = old.build_version(&legacy, version).unwrap();
        assert_eq!(
            current.parse(qr.get("payload")).unwrap(),
            Value::object([(new_key, Value::text("2"))])
        );
    }
    let history = History::new(Paths {
        log: temporary.path().join("log"),
        baseline: temporary.path().join("baseline"),
    });
    let catalog = Catalog::from_data(Value::object([])).unwrap();
    let mut restore = Restore::new(&mut backend, &catalog, &history);
    let result = restore
        .apply(
            &legacy,
            &Value::Array(vec![Value::text(old_key)]),
            &Value::text("restore"),
        )
        .unwrap();
    assert!(result.get("result").get("ok_cnt").number_eq(1));
    assert!(restore.backend.get(new_key, &Value::Null).number_eq(2));
}
