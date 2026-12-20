//! Shared peripheral policy. No OS writes, BLE or camera access.
use std::{fs, path::Path};

pub const BT2_MARKER: &str = "/data/ssikssik-bt2-migration";
pub const RELEASE: &str = "/etc/ssikssik-bluetooth-release";

pub fn c4_variant(root: &Path) -> Option<String> {
    if fs::read_to_string(root.join("sys/firmware/devicetree/base/model"))
        .ok()?
        .trim_end_matches(['\0', '\n'])
        != "comma mici"
        || fs::read_to_string(root.join("VERSION")).ok()?.trim() != "20.8"
    {
        return None;
    }
    let release = root.join(&RELEASE[1..]);
    if !release.try_exists().ok()? {
        return Some("20.8".into());
    }
    fs::read_to_string(release)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("VARIANT=").map(str::to_owned))
}

/// Namespaced message buses must never authorize physical device access.
pub fn hardware_context() -> bool {
    std::env::var_os("OPENPILOT_PREFIX").is_none()
        && std::env::var_os("PARAMS_ROOT")
            .is_none_or(|root| Path::new(&root) == Path::new("/data/params"))
        && !["SIMULATION", "REPLAY"]
            .iter()
            .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty() && v != "0"))
}

pub fn bt2_waiting() -> bool {
    hardware_context() && migration_pending(Path::new("/"))
}

fn migration_pending(root: &Path) -> bool {
    matches!(
        c4_variant(root).as_deref(),
        Some("20.8" | "20.8-ssikssik-bt1")
    ) && matches!(fs::symlink_metadata(root.join(&BT2_MARKER[1..])), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

#[derive(Debug, PartialEq)]
pub enum DropFrame {
    HeldTooLong,
    Replaced,
}
pub fn check_buffer(id: u64, current: u64, recv: u64, now: u64) -> Result<(), DropFrame> {
    if now < recv || now - recv >= 500_000_000 {
        Err(DropFrame::HeldTooLong)
    } else if id != current {
        Err(DropFrame::Replaced)
    } else {
        Ok(())
    }
}

pub fn requires_live_rear_bsm(brand: &str, flags: u32) -> bool {
    brand == "hyundai" && flags & (1 << 13) != 0
}

pub fn has_oem_rear_bsm(brand: &str, flags: u32, ext_flags: u32, enable_bsm: bool) -> bool {
    // CAN-FD enableBsm also accepts a front-only 0x1E5 fingerprint.
    enable_bsm && (!requires_live_rear_bsm(brand, flags) || ext_flags & (1 << 25) != 0)
}

/// Mirrors opendbc.car.hyundai.values.is_hda1_ccnc, using CarParams.flags.
pub fn hda1_ccnc(brand: &str, flags: u32) -> bool {
    const CANFD: u32 = 1 << 13;
    const CAMERA_SCC: u32 = 1 << 3;
    const HDA2: u32 = 1;
    brand == "hyundai" && flags & (CANFD | CAMERA_SCC | HDA2) == CANFD | CAMERA_SCC
}

pub const LANE_TOPIC: &str = "customReservedRawData2";
pub fn lane_rate(p: &openpilot_params::Params) -> Result<u32, openpilot_params::Error> {
    Ok(match p.get("CcncLaneTypeDetection")?.as_deref() {
        Some(b"1") => 5,
        Some(b"2") => 10,
        Some(b"3") => 20,
        _ => 0,
    })
}

pub fn due(last: Option<u64>, stamp: u64, hz: u32) -> bool {
    if hz == 0 {
        return false;
    }
    last.is_none_or(|old| {
        stamp <= old || stamp - old >= (1_000_000_000 / u64::from(hz)).saturating_sub(25_000_000)
    })
}
pub fn lead_distance(valid: bool, distance: f32, radar_ns: u64, frame_ns: u64) -> Option<f32> {
    (valid && distance.is_finite() && radar_ns != 0 && radar_ns.abs_diff(frame_ns) <= 200_000_000)
        .then_some(distance)
}
pub fn obd_ev(hyundai: bool, flags: u32) -> bool {
    hyundai && flags & (1 << 11) != 0
}
pub fn stale_after(period: f64) -> f64 {
    3. * period.max(1.) + 10.
}
pub fn obd_reading(age: f64, period: f64, value: f32) -> Option<f32> {
    (value.is_finite() && period.is_finite() && (0.0..=stale_after(period)).contains(&age))
        .then_some(value)
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Marking {
    pub kind: Option<(&'static str, u64)>,
    pub color: Option<(&'static str, u64)>,
    pub reset_ns: Option<u64>,
}
impl Marking {
    /// Each classifier has its own age. A new colour must never renew the line type.
    pub fn packet(payload: &[u8], received: u64) -> Option<[Self; 2]> {
        let data: serde_json::Value = serde_json::from_slice(payload).ok()?;
        if data["type"] != "ccncLaneMarking" || data["version"] != 1 {
            return None;
        }
        let camera = data["cameraMonoTimeNanos"].as_u64().unwrap_or(0);
        Some(["left", "right"].map(|side| {
            let entry = &data[side];
            let head = |key: &str, age: &str, choices: [&'static str; 2]| {
                let value = entry[key].as_str()?;
                let name = choices.into_iter().find(|&s| s == value)?;
                let remaining = 500_000_000_u64.checked_sub(entry[age].as_u64()?)?;
                Some((name, received.checked_add(remaining)?))
            };
            Self {
                kind: head("type", "typeAgeNs", ["dashed", "solid"]),
                color: head("color", "colorAgeNs", ["white", "yellow"]),
                reset_ns: entry["displayResetNs"]
                    .as_u64()
                    .filter(|t| *t > 0 && *t <= camera),
            }
        }))
    }
    pub fn current(self, now: u64) -> [Option<&'static str>; 2] {
        [self.kind, self.color]
            .map(|head| head.and_then(|(name, until)| (now <= until).then_some(name)))
    }
}

#[derive(Clone, Copy, Default)]
pub struct Board {
    pub known: bool,
    pub harness: Option<bool>,
    pub ignition_line: bool,
    pub ignition_can: bool,
    pub controls_allowed: bool,
    pub rx: [u32; 3],
}
/// Detect a stable pair of eligible snapshots. The installer also checks harness orientation.
#[derive(Clone, Copy)]
pub struct Snapshot<'a> {
    pub now: u64,
    pub timestamps: [Option<u64>; 3],
    pub started: bool,
    pub voltage_mv: Option<u32>,
    pub boards: &'a [Board],
}
impl Snapshot<'_> {
    pub fn eligible(&self) -> bool {
        !self.started
            && !self.boards.is_empty()
            && self
                .timestamps
                .iter()
                .all(|item| item.is_some_and(|t| t <= self.now && self.now - t < 2_000_000_000))
            && self.boards.iter().all(|p| {
                p.known
                    && !p.ignition_line
                    && !p.ignition_can
                    && !p.controls_allowed
                    && match p.harness {
                        Some(false) => true,
                        Some(true) => self.voltage_mv.is_some_and(|mv| mv >= 11800),
                        None => false,
                    }
            })
    }
    // Every intervening snapshot must also match. A busy sample invalidates
    // the entire window, even if the last observed counters match again.
    pub fn stable_window(&self, samples: &[Self]) -> bool {
        let Some(last) = samples.last() else {
            return false;
        };
        let (Some(start), Some(end)) = (self.timestamps[1], last.timestamps[1]) else {
            return false;
        };
        let mut previous = self.now;
        end.checked_sub(start).is_some_and(|dt| dt >= 1_000_000_000)
            && last.now.saturating_sub(self.now) < 6_000_000_000
            && samples.iter().all(|sample| {
                let valid = sample.now > previous && self.unchanged(sample);
                previous = sample.now;
                valid
            })
    }
    pub fn unchanged(&self, next: &Self) -> bool {
        self.eligible()
            && next.eligible()
            && next.now > self.now
            && self.boards.len() == next.boards.len()
            && self
                .boards
                .iter()
                .zip(next.boards)
                .all(|(a, b)| a.harness == b.harness && a.rx == b.rx)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canfd_front_only_or_stale_profile_cannot_enable_overtake() {
        let canfd = 1 << 13;
        let rear = 1 << 25;
        assert!(!has_oem_rear_bsm("hyundai", canfd, 0, true));
        assert!(!has_oem_rear_bsm("hyundai", canfd, rear, false));
        assert!(has_oem_rear_bsm("hyundai", canfd, rear, true));
        assert!(has_oem_rear_bsm("hyundai", 0, 0, true));
        assert!(has_oem_rear_bsm("toyota", canfd, 0, true));
        assert!(!has_oem_rear_bsm("toyota", 0, rear, false));
    }

    #[test]
    fn line_and_color_expire_independently() {
        let data = serde_json::json!({"type":"ccncLaneMarking","version":1,"cameraMonoTimeNanos":20,
            "left":{"type":"dashed","typeAgeNs":499999999,"color":"yellow","colorAgeNs":1,"displayResetNs":20},
            "right":{"type":"solid","typeAgeNs":false,"color":"white","colorAgeNs":500000001,"displayResetNs":21}});
        let [left, right] = Marking::packet(&serde_json::to_vec(&data).unwrap(), 100).unwrap();
        assert_eq!(left.current(101), [Some("dashed"), Some("yellow")]);
        assert_eq!(left.current(102), [None, Some("yellow")]);
        assert_eq!(left.current(500000100), [None, None]);
        assert_eq!(left.reset_ns, Some(20));
        assert_eq!(right, Marking::default());
        assert!(Marking::packet(b"{}", 0).is_none());
    }
    #[test]
    fn frame_and_radar_boundaries() {
        assert!(due(None, 100, 5));
        assert!(!due(Some(1), 175_000_000, 5));
        assert!(due(Some(1), 175_000_001, 5));
        assert!(check_buffer(1, 1, 0, 499_999_999).is_ok());
        assert_eq!(
            check_buffer(1, 2, 0, 500_000_000),
            Err(DropFrame::HeldTooLong)
        );
        assert_eq!(check_buffer(1, 2, 0, 499_999_999), Err(DropFrame::Replaced));
        assert_eq!(lead_distance(true, 3., 1, 200_000_001), Some(3.));
        assert_eq!(lead_distance(true, 3., 1, 200_000_002), None);
    }
    #[test]
    fn unknown_obd_values_are_not_zero() {
        assert!(obd_ev(true, 2048));
        assert!(!obd_ev(false, 2048));
        assert_eq!(obd_reading(13., 0., 0.), Some(0.));
        assert_eq!(obd_reading(13.1, 1., 4.), None);
        assert_eq!(obd_reading(1., 3., f32::NAN), None);
    }
    #[test]
    fn migration_only_on_verified_mici_without_a_hold() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for path in ["sys/firmware/devicetree/base", "etc", "data"] {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        let model = root.join("sys/firmware/devicetree/base/model");
        fs::write(&model, b"comma tici\0").unwrap();
        fs::write(root.join("VERSION"), "20.8\n").unwrap();
        assert!(!migration_pending(root));
        fs::write(&model, b"comma mici\0").unwrap();
        assert!(migration_pending(root));
        let release = root.join(&RELEASE[1..]);
        fs::write(&release, "VARIANT=20.8-ssikssik-bt2\n").unwrap();
        assert!(!migration_pending(root));
        fs::write(&release, "VARIANT=20.8-ssikssik-bt1\n").unwrap();
        assert!(migration_pending(root));
        for state in ["switching", "rollback", "ready old-boot", ""] {
            fs::write(root.join(&BT2_MARKER[1..]), state).unwrap();
            assert!(!migration_pending(root));
        }
    }
    #[test]
    fn bt2_eligibility_fails_closed() {
        let board = Board {
            known: true,
            harness: Some(true),
            ..Board::default()
        };
        let a = Snapshot {
            now: 3_000_000_000,
            timestamps: [Some(2_000_000_000); 3],
            started: false,
            voltage_mv: Some(11_800),
            boards: &[board],
        };
        let b = Snapshot {
            now: a.now + 1,
            ..a
        };
        assert!(a.unchanged(&b));
        let end = Snapshot {
            now: 4_000_000_000,
            timestamps: [Some(3_000_000_000); 3],
            ..a
        };
        assert!(!a.stable_window(&[b]));
        assert!(a.stable_window(&[end]));
        assert!(!a.stable_window(&[Snapshot { started: true, ..b }, end]));
        assert!(!a.stable_window(&[Snapshot {
            timestamps: [Some(2_999_999_999); 3],
            ..end
        }]));
        assert!(!a.unchanged(&Snapshot {
            voltage_mv: Some(11_799),
            ..b
        }));
        assert!(!a.unchanged(&Snapshot {
            now: 4_000_000_000,
            ..b
        }));
        for bad in [
            Board {
                ignition_line: true,
                ..board
            },
            Board {
                ignition_can: true,
                ..board
            },
            Board {
                controls_allowed: true,
                ..board
            },
            Board {
                known: false,
                ..board
            },
            Board {
                harness: None,
                ..board
            },
            Board {
                rx: [0, 0, 1],
                ..board
            },
        ] {
            assert!(!a.unchanged(&Snapshot {
                boards: &[bad],
                ..b
            }));
        }
    }
}
