//! The ssikssik shell launcher owns OS migration. The Rust candidate must
//! never flash a different slot, edit Git hooks or change SSH settings.
use super::Paths;
use crate::Error;
use std::fs;

pub(super) fn is_c3x(model: &str) -> bool {
    matches!(
        model.trim_end_matches(['\0', '\n', '\r']),
        "comma tizi" | "tizi"
    )
}

pub(super) fn check_platform(paths: &Paths) -> Result<(), Error> {
    let root = &paths.system;
    if !root.join("AGNOS").is_file() {
        return Ok(());
    }
    let model = fs::read_to_string(root.join("sys/firmware/devicetree/base/model"))?;
    let version = fs::read_to_string(root.join("VERSION"))?;
    let c4 = matches!(
        model.trim_end_matches(['\0', '\n', '\r']),
        "comma mici" | "mici"
    );
    if (c4 && version.trim() == "20.8")
        || (is_c3x(&model) && matches!(version.trim(), "20.8" | "20.8-carrot-bt1"))
    {
        return Ok(());
    }
    Err(Error::Configuration(
        "ssikssik Rust requires comma 4 (20.8) or comma 3X (20.8 / 20.8-carrot-bt1)".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssikssik_boot_check_never_replaces_the_os() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = Paths {
            system: root.into(),
            ..Paths::default()
        };
        check_platform(&paths).unwrap();
        fs::write(root.join("AGNOS"), "").unwrap();
        let model = root.join("sys/firmware/devicetree/base/model");
        fs::create_dir_all(model.parent().unwrap()).unwrap();
        fs::write(&model, "comma mici\0").unwrap();
        assert!(check_platform(&paths).is_err());
        fs::write(root.join("VERSION"), "19.8-carrot-bt1").unwrap();
        assert!(check_platform(&paths).is_err());
        fs::write(root.join("VERSION"), "20.8\n").unwrap();
        check_platform(&paths).unwrap();
        for name in ["comma tizi\0", "tizi"] {
            fs::write(&model, name).unwrap();
            for version in ["20.8", "20.8-carrot-bt1\n"] {
                fs::write(root.join("VERSION"), version).unwrap();
                check_platform(&paths).unwrap();
                assert_eq!(fs::read_to_string(root.join("VERSION")).unwrap(), version);
            }
            fs::write(root.join("VERSION"), "19.8-carrot-bt1").unwrap();
            assert!(check_platform(&paths).is_err());
        }
        fs::write(root.join("VERSION"), "20.8\n").unwrap();
        fs::write(&model, "comma tici\0").unwrap();
        assert!(check_platform(&paths).is_err());
        assert_eq!(fs::read_to_string(root.join("VERSION")).unwrap(), "20.8\n");
    }
}
