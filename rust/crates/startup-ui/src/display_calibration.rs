//! The native loader requires comma-deps-raylib 6.0.0.1.post103. On C3X,
//! avoid applying its shader on top of a confirmed hardware calibration.
use std::{
    process::{Command, Stdio},
    time::Duration,
};

fn query(program: &str, args: &[&str]) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let result =
        openpilot_process_supervision::capture_output(&mut child, Duration::from_millis(400))
            .ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8(result.stdout).ok())?
}

fn calibrated(
    device: &str,
    version: Option<&str>,
    mut run: impl FnMut(&str, &[&str]) -> Option<String>,
) -> bool {
    if !matches!(device, "tizi" | "c3x") || version != Some("20.8-carrot-bt1") {
        return false;
    }
    let Some(id) = run(
        "systemctl",
        &[
            "show",
            "magic.service",
            "--property=InvocationID",
            "--value",
        ],
    ) else {
        return false;
    };
    let id = id.trim();
    if id.len() != 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return false;
    }
    run(
        "journalctl",
        &[
            "-b",
            "--quiet",
            "--no-pager",
            "-o",
            "cat",
            "-n",
            "1",
            "--grep=Successfully setup color correction",
            &format!("_SYSTEMD_INVOCATION_ID={id}"),
        ],
    )
    .is_some_and(|line| line.contains("Successfully setup color correction"))
}

pub(crate) fn display_calibrated() -> bool {
    let hardware = openpilot_hardware_info::for_runtime();
    let Ok(device) = hardware.get_device_type() else {
        return false;
    };
    matches!(device.as_str(), "tizi" | "c3x")
        && calibrated(
            &device,
            hardware.get_os_version().ok().flatten().as_deref(),
            query,
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_current_magic_invocation_is_trusted() {
        let id = "0123456789abcdef0123456789abcdef";
        for device in ["tizi", "c3x"] {
            let mut calls = 0;
            assert!(calibrated(device, Some("20.8-carrot-bt1"), |name, args| {
                calls += 1;
                if name == "systemctl" {
                    assert!(args.contains(&"magic.service"));
                    return Some(format!("{id}\n"));
                }
                assert_eq!(name, "journalctl");
                assert!(args.contains(&"-b"));
                assert_eq!(
                    args.last().copied(),
                    Some(format!("_SYSTEMD_INVOCATION_ID={id}").as_str())
                );
                Some("Successfully setup color correction\n".into())
            }));
            assert_eq!(calls, 2);
        }
    }

    #[test]
    fn no_probe_on_other_hardware_or_other_release() {
        for (device, version) in [
            ("mici", Some("20.8-carrot-bt1")),
            ("tici", Some("20.8-carrot-bt1")),
            ("pc", None),
            ("tizi", Some("19.8-carrot-bt1")),
            ("c3x", None),
        ] {
            assert!(!calibrated(device, version, |_, _| panic!(
                "unexpected probe"
            )));
        }
    }

    #[test]
    fn missing_evidence_retains_shader() {
        for id in [
            None,
            Some(""),
            Some("stale"),
            Some("FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF"),
        ] {
            assert!(!calibrated("c3x", Some("20.8-carrot-bt1"), |name, _| {
                assert_eq!(name, "systemctl");
                id.map(String::from)
            }));
        }
        for line in [None, Some(""), Some("Failed to set SDE_DSPP_PCC_V4")] {
            assert!(!calibrated("tizi", Some("20.8-carrot-bt1"), |name, _| {
                if name == "systemctl" {
                    Some("f".repeat(32))
                } else {
                    line.map(String::from)
                }
            }));
        }
    }
}
