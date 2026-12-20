//! Experimental ports; no production vehicle daemon uses this crate yet.
pub mod filters;
pub mod jetlink_power;
pub mod proc_stat;
pub mod procfs;
pub mod python_float;
pub mod zone_file;

/// Only original C3 boards use ModemManager/QMI. Leave other device policies unchanged.
pub fn uses_qmi_modem(device_type: &str) -> bool {
    let model = device_type
        .trim_matches([' ', '\t', '\r', '\n', '\0'])
        .to_ascii_lowercase();
    matches!(
        model.strip_prefix("comma ").unwrap_or(&model),
        "tici" | "c3"
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn qmi_requires_an_exact_c3_model_or_alias() {
        for model in [
            "tici",
            "comma tici\0",
            "TICI",
            "C3",
            "comma c3",
            " COMMA C3\0\r\n",
        ] {
            assert!(super::uses_qmi_modem(model), "{model:?}");
        }
        for model in [
            "",
            "tizi",
            "C3X",
            "comma C3X",
            "mici",
            "c4",
            "comma tici-extra",
            "other c3",
        ] {
            assert!(!super::uses_qmi_modem(model), "{model:?}");
        }
    }
}
