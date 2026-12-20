//! C4 C-to-C recovery. Only the cable owner runs this state machine.
//! Never reset a USB host or disturb a configured or suspended bus.
use crate::gadget::{egpu_present, GADGET};
use std::{fs, io, path::Path, thread, time::Duration};

const USB: &str = "/sys/bus/usb/devices";
const VOTER: &str = "/sys/kernel/debug/pmic-votable/DISABLE_POWER_ROLE_SWITCH";
const MODE: &str = "/sys/devices/platform/soc/a600000.ssusb/mode";
const ORIENTATION: &str = "/sys/class/power_supply/usb/typec_cc_orientation";
const DATA_ROLE: &str = "/sys/class/usbpd/usbpd0/current_dr";
const CONTRACT: &str = "/sys/class/usbpd/usbpd0/contract";
const HARD_RESET: &str = "/sys/class/usbpd/usbpd0/hard_reset";
const DUAL_ROLE_DATA: &str = "/sys/class/dual_role_usb/otg_default/data_role";
const DUAL_ROLE_POWER: &str = "/sys/class/dual_role_usb/otg_default/power_role";
const THERMAL: &str = "/sys/devices/virtual/thermal";

const HOT_ZONES: &[&str] = &[
    "cpu0-silver-usr",
    "cpu1-silver-usr",
    "cpu2-silver-usr",
    "cpu3-silver-usr",
    "cpu0-gold-usr",
    "cpu1-gold-usr",
    "cpu2-gold-usr",
    "cpu3-gold-usr",
    "gpu0-usr",
    "gpu1-usr",
    "ddr-usr",
    "pm8998_tz",
    "pm8005_tz",
];
pub const HOT_C: f64 = 90.0;
const HOT_SMOOTHING: f64 = 0.2;
const SWAP_TRIES: u8 = 3;
const RETRY_AFTER: f64 = 2.0;
/// Settle interval between `mode=none` and `mode=peripheral` so DWC3 enters
/// low-power mode, resets QMP SuperSpeed PHY, and presents a clean edge.
const RESTART_SETTLE: Duration = Duration::from_millis(500);

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub enum Role {
    Source,
    /// Comma powers the far end while remaining the USB device (e.g. an iPhone
    /// hosting the link while charging from the comma via USB PD PR_Swap).
    SourceUfp,
    Sink,
    /// Far end powers the comma while the comma is still USB host. A power-role
    /// hold cannot fix this; needs USB PD DR_Swap followed by PD Hard Reset.
    SinkDfp,
    Empty,
    #[default]
    Other,
}

#[derive(Default, Clone, Copy)]
pub struct Cable {
    pub role: Role,
    pub parked: bool,
    pub busy: bool,
    pub egpu: bool,
    pub jetson: bool,
    pub stalled: bool,
    pub peripheral_off: bool,
    pub peripheral_on: bool,
    pub configured: bool,
    pub charge_phone: bool,
    pub pd_explicit: bool,
    pub temp_c: Option<f64>,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Action {
    Hold,
    Retry,
    Release,
    Off,
    Restart,
    /// Cold-reset the peripheral/QMP SuperSpeed PHY (`none` -> settle -> `peripheral`)
    /// after an unbound UDC teardown when a Jetson fell back to USB 2.0 `high-speed`.
    RestartPhy,
    Start,
    Stop,
    Device,
    Reset,
    PowerSource,
    PowerSink,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Retry => "retry",
            Self::Release => "release",
            Self::Off => "off",
            Self::Restart => "restart",
            Self::RestartPhy => "restart-phy",
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Device => "device",
            Self::Reset => "reset",
            Self::PowerSource => "source",
            Self::PowerSink => "sink",
        }
    }
}

#[derive(Default)]
pub struct Recovery {
    role: Role,
    since: f64,
    cleared: bool,
    held: bool,
    settled: bool,
    retried: bool,
    woke_for_jetson: bool,
    stale_hold_pending: bool,
    restarted: bool,
    unplugged: bool,
    asks: u8,
    next_ask: f64,
    charge_asked: bool,
    charging: bool,
    smoothed_temp: Option<f64>,
    jetson_since: Option<f64>,
    unattached: Option<f64>,
    next_probe: f64,
    next_start: f64,
}

impl Recovery {
    pub fn step(&mut self, now: f64, c: Cable, mut apply: impl FnMut(Action) -> bool) {
        if self.role != c.role {
            if self.charging && c.role == Role::Sink {
                // Phone took the source role back; do not ask again until next plug.
                self.charging = false;
            }
            self.role = c.role;
            self.since = now;
            self.jetson_since = None;
            self.unattached = None;
            if c.role != Role::Empty {
                self.unplugged = false;
            }
        }
        let elapsed = now - self.since;
        // iPhone PD charging: ask once per plug once configured, unless hot.
        if c.role == Role::Sink
            && c.configured
            && c.charge_phone
            && !self.charge_asked
            && elapsed >= 3.
            && c.pd_explicit
            && !c.egpu
        {
            let hot = if let Some(temp) = c.temp_c {
                let smoothed = match self.smoothed_temp {
                    None => temp,
                    Some(prev) => prev + (temp - prev) * HOT_SMOOTHING,
                };
                self.smoothed_temp = Some(smoothed);
                smoothed >= HOT_C
            } else {
                false
            };
            if !hot {
                self.charge_asked = true;
                if self.held && apply(Action::Off) {
                    self.held = false;
                    self.stale_hold_pending = false;
                }
                if apply(Action::PowerSource) {
                    self.charging = true;
                    self.stale_hold_pending = false;
                }
            }
        }
        // A working session separates two Jetson boots even when CC never
        // stays detached for the full unplug interval.
        if c.role == Role::Sink && c.configured && c.busy {
            self.woke_for_jetson = false;
            self.stale_hold_pending = false;
        }
        // If the link dropped while charging the phone, hand the source role back.
        if self.charging && !c.configured && c.role == Role::SourceUfp {
            self.charging = false;
            apply(Action::PowerSink);
        }
        if c.busy {
            self.unattached = None;
            self.jetson_since = None;
            return;
        }
        match c.role {
            Role::Empty if self.held && elapsed >= 5. => {
                if apply(Action::Release) {
                    self.held = false;
                    self.stale_hold_pending = false;
                    self.since = now;
                }
            }
            Role::Empty if !self.held && elapsed >= 1.5 => {
                if !self.unplugged && c.peripheral_on && !c.egpu {
                    apply(Action::Stop);
                }
                *self = Self {
                    role: Role::Empty,
                    since: self.since,
                    cleared: self.cleared,
                    unplugged: true,
                    ..Self::default()
                };
            }
            // A role hold can outlive a brief disconnect. Release only our
            // own vote after a stable, positively identified reverse boot.
            // A new sample is required for the subsequent ordinary retry.
            Role::Source if self.held && self.stale_hold_pending => {
                if !c.parked || !c.jetson || c.egpu || c.configured {
                    self.jetson_since = None;
                } else if now - *self.jetson_since.get_or_insert(now) >= 3. {
                    self.jetson_since = None;
                    if apply(Action::Off) {
                        self.held = false;
                        self.stale_hold_pending = false;
                        self.settled = true;
                        self.next_probe = now + RETRY_AFTER;
                    }
                }
            }
            Role::Source if !self.held && elapsed >= 3. => {
                // The probe is rate limited, but every observation can break
                // the continuous Jetson presence required for a retry.
                if !c.jetson || c.egpu {
                    self.jetson_since = None;
                }
                if !self.settled {
                    if c.egpu {
                        self.settled = true;
                    } else {
                        self.settled = true;
                        self.held = apply(Action::Hold);
                    }
                } else if !self.retried && now >= self.next_probe {
                    self.next_probe = now + 2.;
                    if !c.jetson || c.egpu {
                        return;
                    }
                    if now - *self.jetson_since.get_or_insert(now) >= 3. && c.parked {
                        self.retried = true;
                        self.held = apply(Action::Retry);
                    }
                }
            }
            Role::SinkDfp if !self.held && !self.settled && elapsed >= 3. && now >= self.next_ask => {
                if self.asks == 0 && c.egpu {
                    self.settled = true;
                } else if !c.egpu {
                    self.asks += 1;
                    self.next_ask = now + RETRY_AFTER;
                    if self.asks <= SWAP_TRIES {
                        apply(Action::Device);
                    } else if self.asks == SWAP_TRIES + 1 {
                        apply(Action::Reset);
                    } else {
                        self.settled = true;
                    }
                }
            }
            Role::Sink => {
                self.settled = false;
                if !c.stalled {
                    self.unattached = None;
                }
                if c.peripheral_off
                    && !c.egpu
                    && elapsed >= 3.
                    && now >= self.next_start
                {
                    self.next_start = now + 10.;
                    apply(Action::Start);
                } else if !self.restarted && now >= self.next_probe {
                    self.next_probe = now + 2.;
                    if c.stalled
                        && now - *self.unattached.get_or_insert(now) >= 12.
                        && c.parked
                        && !c.egpu
                    {
                        self.restarted = true;
                        apply(Action::Restart);
                    }
                }
            }
            _ => {}
        }
    }
    pub fn held(&self) -> bool {
        self.held
    }

    pub fn charging(&self) -> bool {
        self.charging
    }

    pub fn cleared(&self) -> bool {
        self.cleared
    }

    /// A late boot can leave the comma hosting the Jetson after the gadget
    /// has gone dormant. Wake once per connection, without changing roles.
    pub fn take_jetson_wake(&mut self, observe: impl FnOnce() -> Cable) -> bool {
        if self.woke_for_jetson || self.role != Role::Source {
            return false;
        }
        let c = observe();
        if c.role != Role::Source || !c.parked || !c.jetson || c.busy || c.configured || c.egpu {
            return false;
        }
        self.woke_for_jetson = true;
        self.stale_hold_pending = self.held;
        true
    }

    /// Keep any live hold. Require fresh evidence before a new bounded
    /// role retry or peripheral restart, even after a long dormant interval.
    pub fn on_wake(&mut self) {
        self.retried = false;
        self.jetson_since = None;
        self.next_probe = 0.;
        self.restarted = false;
        self.unattached = None;
    }

    /// Clear any stale role hold left behind by an owner killed mid-hold,
    /// once no host is attached to the gadget (`port.py`: `if not self.cleared`).
    pub fn clear_stale_hold(
        &mut self,
        host_attached: bool,
        mut apply: impl FnMut(Action) -> bool,
    ) -> bool {
        if self.cleared || host_attached {
            return false;
        }
        self.cleared = true;
        apply(Action::Off)
    }

    /// Release an active role hold on clean shutdown (`port.py`: `Port.off`).
    pub fn release_on_shutdown(&mut self, mut apply: impl FnMut(Action) -> bool) -> bool {
        let released = if self.held { apply(Action::Off) } else { false };
        *self = Self {
            cleared: self.cleared,
            ..Self::default()
        };
        released
    }
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Releases a PMIC debugfs voter (`jetlink-root.sh: release_voter`), zeroing
/// `force_val` after disabling `force_active`.
pub fn release_voter(voter: &Path) -> io::Result<()> {
    fs::write(voter.join("force_active"), "0\n")?;
    fs::write(voter.join("force_val"), "0\n")
}

/// Restores the `USB_ICL` input-current draw voter only when the USB-C port is
/// empty (`owner.py: steer_draw(False)`). Returns `Ok(true)` if restored.
pub fn restore_usb_draw(role: &Path, voter: &Path) -> io::Result<bool> {
    if read(role) != "none" {
        return Ok(false);
    }
    release_voter(voter)?;
    Ok(true)
}

/// Hottest temperature in degrees C across `HOT_ZONES` under `thermal_root`,
/// matching `port.py: thermal_zones()` / `hottest()`.
pub fn hottest_temp_c(thermal_root: &Path) -> Option<f64> {
    let entries = fs::read_dir(thermal_root).ok()?;
    let mut hottest: Option<f64> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("thermal_zone") {
            continue;
        }
        let path = entry.path();
        let kind = read(path.join("type"));
        if !HOT_ZONES.contains(&kind.as_str()) {
            continue;
        }
        let Ok(milli_c) = read(path.join("temp")).parse::<i64>() else {
            continue;
        };
        let temp = milli_c as f64 / 1000.0;
        hottest = Some(hottest.map_or(temp, |prev| prev.max(temp)));
    }
    hottest
}

pub fn roles_from(pr: &str, dr: &str) -> Role {
    match (pr, dr) {
        ("source", "ufp") => Role::SourceUfp,
        ("source", _) => Role::Source,
        ("sink", "ufp") => Role::Sink,
        ("sink", "dfp") => Role::SinkDfp,
        ("none", _) => Role::Empty,
        _ => Role::Other,
    }
}

fn roles() -> Role {
    let pr = read(openpilot_runtime_core::jetlink_power::POWER_ROLE);
    let dr = read(DATA_ROLE);
    roles_from(pr.as_str(), dr.as_str())
}
fn jetson(usb: &Path) -> bool {
    fs::read_dir(usb).into_iter().flatten().flatten().any(|d| {
        !d.file_name().to_string_lossy().contains(':')
            && read(d.path().join("idVendor")) == "0955"
            && read(d.path().join("idProduct")) == "7020"
    })
}

pub fn host_attached() -> bool {
    let udc = read(Path::new(GADGET).join("UDC"));
    if udc.is_empty() || udc.contains('/') {
        return false;
    }
    let state = read(Path::new("/sys/class/udc").join(&udc).join("state"));
    state != "not attached"
}

pub fn observe(parked: bool, connected: bool) -> Cable {
    observe_with_charging(parked, connected, false)
}

pub fn observe_with_charging(parked: bool, connected: bool, charge_phone: bool) -> Cable {
    let role = roles();
    let udc = read(Path::new(GADGET).join("UDC"));
    let state = if !udc.is_empty() && !udc.contains('/') {
        read(Path::new("/sys/class/udc").join(&udc).join("state"))
    } else {
        String::new()
    };
    let configured = !udc.is_empty() && state == "configured";
    if connected || role == Role::Other {
        let usb = Path::new(USB);
        let egpu = if charge_phone && role == Role::Sink && configured {
            egpu_present(usb).unwrap_or(true)
        } else {
            false
        };
        return Cable {
            role,
            parked,
            busy: true,
            egpu,
            configured,
            charge_phone,
            pd_explicit: charge_phone && role == Role::Sink && read(CONTRACT) == "explicit",
            temp_c: if charge_phone && role == Role::Sink && configured {
                hottest_temp_c(Path::new(THERMAL))
            } else {
                None
            },
            ..Default::default()
        };
    }
    let busy = !udc.is_empty() && state != "not attached";
    if busy {
        let usb = Path::new(USB);
        let egpu = if charge_phone && role == Role::Sink && configured {
            egpu_present(usb).unwrap_or(true)
        } else {
            false
        };
        return Cable {
            role,
            busy,
            parked,
            egpu,
            configured,
            charge_phone,
            pd_explicit: charge_phone && role == Role::Sink && read(CONTRACT) == "explicit",
            temp_c: if charge_phone && role == Role::Sink && configured {
                hottest_temp_c(Path::new(THERMAL))
            } else {
                None
            },
            ..Default::default()
        };
    }
    let usb = Path::new(USB);
    let egpu = egpu_present(usb).unwrap_or(true);
    if role == Role::Empty {
        return Cable {
            role,
            busy: false,
            parked,
            egpu,
            peripheral_on: read(MODE) == "peripheral",
            configured,
            charge_phone,
            ..Default::default()
        };
    }
    let live = role == Role::Sink && matches!(read(ORIENTATION).as_str(), "1" | "2");
    let mode = if live { read(MODE) } else { String::new() };
    Cable {
        role,
        parked,
        busy,
        egpu,
        jetson: role == Role::Source && !egpu && read(DATA_ROLE) == "dfp" && jetson(usb),
        stalled: state == "not attached" && mode == "peripheral",
        peripheral_off: mode == "none",
        peripheral_on: mode == "peripheral",
        configured,
        charge_phone,
        pd_explicit: false,
        temp_c: None,
    }
}

fn restart_peripheral(
    mode_path: &Path,
    role_check: impl Fn() -> Role,
    settle: Duration,
) -> io::Result<()> {
    fs::write(mode_path, "none\n")?;
    if !settle.is_zero() {
        thread::sleep(settle);
    }
    if role_check() == Role::Sink {
        fs::write(mode_path, "peripheral\n")?;
    }
    Ok(())
}

// The parent supplies a short-lived positive park observation. Re-read the
// physical interlocks here after sudo, before changing a fixed sysfs node.
pub fn apply(name: &str, observed: u64) -> io::Result<()> {
    let voter = Path::new(VOTER);
    let valid = || {
        crate::now_ns()
            .checked_sub(observed)
            .is_some_and(|elapsed| elapsed < 250_000_000)
    };
    let c = observe_with_charging(true, false, false);
    let egpu = egpu_present(Path::new(USB)).unwrap_or(true);
    let allow_busy = matches!(name, "off" | "source" | "sink");
    if !valid()
        || (!allow_busy && c.busy)
        || (egpu && !matches!(name, "release" | "off"))
        || roles() != c.role
    {
        return Err(io::Error::other("USB recovery interlock"));
    }
    match name {
        "release" if c.role == Role::Empty => release_voter(voter),
        "off" => release_voter(voter),
        "hold" | "retry" if c.role == Role::Source && (name == "hold" || c.jetson) => {
            fs::write(voter.join("force_val"), "1\n")?;
            fs::write(voter.join("force_active"), "1\n")
        }
        "device" if c.role == Role::SinkDfp => fs::write(DUAL_ROLE_DATA, "device\n"),
        "reset" if c.role == Role::SinkDfp => fs::write(HARD_RESET, "1\n"),
        "start" if c.peripheral_off => fs::write(MODE, "peripheral\n"),
        "stop" if c.role == Role::Empty && c.peripheral_on => fs::write(MODE, "none\n"),
        "restart" if c.stalled => restart_peripheral(Path::new(MODE), roles, RESTART_SETTLE),
        "restart-phy" if c.role == Role::Sink && c.peripheral_on => {
            restart_peripheral(Path::new(MODE), roles, RESTART_SETTLE)
        }
        "source" if c.role == Role::Sink && c.configured && read(CONTRACT) == "explicit" => {
            fs::write(DUAL_ROLE_POWER, "source\n")
        }
        "sink" if c.role == Role::SourceUfp && !c.configured => {
            fs::write(DUAL_ROLE_POWER, "sink\n")
        }
        _ => Err(io::Error::other("USB roles changed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_boot_jetson_can_wake_despite_a_stale_hold() {
        let mut r = Recovery::default();
        let source = Cable {
            role: Role::Source,
            parked: true,
            ..Default::default()
        };
        for t in [0., 3.] {
            r.step(t, source, |a| a == Action::Hold);
        }
        assert!(r.held());
        let jetson = Cable {
            jetson: true,
            ..source
        };
        assert!(!r.take_jetson_wake(|| source));
        assert!(!r.take_jetson_wake(|| Cable {
            busy: true,
            ..jetson
        }));
        assert!(r.take_jetson_wake(|| jetson));
        r.on_wake();
        let mut actions = Vec::new();
        for t in [10., 11., 12., 14., 16., 18., 20., 22., 24., 28.] {
            r.step(t, jetson, |a| {
                actions.push(a);
                a == Action::Off
            });
        }
        assert_eq!(actions, [Action::Off, Action::Retry]);
        assert!(!r.take_jetson_wake(|| jetson));
    }

    #[test]
    fn dormant_and_unverified_peers_cannot_release_a_stale_hold() {
        let mut r = Recovery::default();
        let c = Cable { role: Role::Source, parked: true, jetson: true, ..Default::default() };
        for t in [0., 3.] {
            r.step(t, c, |_| true);
        }
        assert!(r.take_jetson_wake(|| c));
        r.on_wake();
        let mut now = 4.;
        for blocked in [
            Cable { parked: false, ..c },
            Cable { busy: true, ..c },
            Cable { egpu: true, ..c },
            Cable { configured: true, ..c },
            Cable { jetson: false, ..c },
        ] {
            r.step(now, c, |_| panic!("premature release"));
            r.step(now + 4., blocked, |_| panic!("unsafe release"));
            now += 5.;
        }
        assert!(r.held());
    }

    #[test]
    fn successful_connection_allows_the_next_reboot_without_unplugging() {
        let mut r = Recovery::default();
        let c = Cable {
            role: Role::Source,
            parked: true,
            jetson: true,
            ..Default::default()
        };
        for t in [0., 3.] {
            r.step(t, c, |_| false);
        }
        assert!(r.take_jetson_wake(|| c));
        r.on_wake();
        r.step(
            40.,
            Cable {
                role: Role::Sink,
                busy: true,
                configured: true,
                ..Default::default()
            },
            |_| false,
        );
        for t in [350., 354.] {
            r.step(t, c, |_| false);
        }
        assert!(r.take_jetson_wake(|| c));
        assert!(!r.take_jetson_wake(|| c));
    }

    #[test]
    fn only_parked_reverse_jetson_can_wake_once_per_connection() {
        let mut r = Recovery::default();
        let c = Cable {
            role: Role::Source,
            jetson: true,
            parked: true,
            ..Default::default()
        };
        assert!(!r.take_jetson_wake(|| c));
        for t in [0., 3.] {
            r.step(t, c, |_| false);
        }
        for blocked in [
            Cable { busy: true, ..c },
            Cable { configured: true, ..c },
            Cable { parked: false, ..c },
            Cable { egpu: true, ..c },
            Cable { jetson: false, ..c },
            Cable { role: Role::Other, ..c },
            Cable { role: Role::Sink, ..c },
        ] {
            assert!(!r.take_jetson_wake(|| blocked));
        }
        assert!(r.take_jetson_wake(|| c));
        r.on_wake();
        assert!(!r.take_jetson_wake(|| c));
        let empty = Cable { role: Role::Empty, ..Default::default() };
        for t in [10., 12.] {
            r.step(t, empty, |_| false);
        }
        for t in [13., 16.] {
            r.step(t, c, |_| false);
        }
        assert!(r.take_jetson_wake(|| c));
    }

    #[test]
    fn wake_rearms_one_late_retry_without_reusing_old_jetson_samples() {
        let mut r = Recovery::default();
        let reversed = Cable {
            role: Role::Source,
            parked: true,
            jetson: true,
            ..Default::default()
        };
        let mut actions = Vec::new();
        for t in [0., 3., 4., 6., 8., 10., 300.] {
            r.step(t, reversed, |a| {
                actions.push((t, a));
                false
            });
        }
        assert_eq!(actions, [(3., Action::Hold), (8., Action::Retry)]);
        r.on_wake();
        for t in [400., 402., 404., 410., 600.] {
            r.step(t, reversed, |a| {
                actions.push((t, a));
                false
            });
        }
        assert_eq!(actions[2..], [(404., Action::Retry)]);
    }

    #[test]
    fn retry_requires_continuous_jetson_presence_between_probes() {
        let mut recovery = Recovery::default();
        let source = Cable {
            role: Role::Source,
            parked: true,
            jetson: true,
            ..Default::default()
        };
        let mut actions = Vec::new();
        // The initial hold failed. Observe a disconnect between two 2 s probes.
        for t in [0., 3., 4., 6., 7., 8., 10., 12., 14.] {
            recovery.step(
                t,
                Cable {
                    jetson: t != 7.,
                    ..source
                },
                |a| {
                    actions.push((t, a));
                    a == Action::Retry
                },
            );
        }
        assert_eq!(actions, [(3., Action::Hold), (12., Action::Retry)]);
        assert!(recovery.held());
    }

    #[test]
    fn busy_blocks_port_writes_and_restart_requires_positive_park() {
        let mut recovery = Recovery::default();
        let source = Cable {
            role: Role::Source,
            ..Default::default()
        };
        let mut actions = Vec::new();
        // Busy link blocks Hold even after 3 s.
        recovery.step(0., Cable { busy: true, ..source }, |a| {
            actions.push(a);
            true
        });
        recovery.step(3., Cable { busy: true, ..source }, |a| {
            actions.push(a);
            true
        });
        assert!(actions.is_empty());
        // Once idle, Hold runs without requiring parked (`port.py:update`).
        recovery.step(6., source, |a| {
            actions.push(a);
            true
        });
        assert_eq!(actions, [Action::Hold]);
        // Stalled sink while unparked never triggers Restart (`port.py:recover_jetson`).
        let sink_unparked = Cable {
            role: Role::Sink,
            parked: false,
            stalled: true,
            ..Default::default()
        };
        for t in [8., 10., 22., 30.] {
            recovery.step(t, sink_unparked, |a| {
                actions.push(a);
                true
            });
        }
        assert_eq!(actions, [Action::Hold]);
        // Live/busy traffic resets the unattached timer; once parked and continuously
        // stalled for 12 s, Restart fires at most once.
        let sink = Cable {
            parked: true,
            ..sink_unparked
        };
        recovery.step(32., Cable { busy: true, ..sink }, |a| {
            actions.push(a);
            true
        });
        recovery.step(34., sink, |a| {
            actions.push(a);
            true
        });
        recovery.step(44., sink, |a| {
            actions.push(a);
            true
        });
        assert_eq!(actions, [Action::Hold]);
        let mut attempts = 0;
        for t in [46., 48., 75.] {
            recovery.step(t, sink, |a| {
                assert_eq!(a, Action::Restart);
                attempts += 1;
                false
            });
        }
        assert_eq!(attempts, 1);
    }

    #[test]
    fn unknown_role_egpu_and_unplugged_sink_do_not_request_a_hold() {
        for c in [
            Cable::default(),
            Cable {
                role: Role::Source,
                egpu: true,
                jetson: true,
                ..Default::default()
            },
            Cable {
                role: Role::Sink,
                stalled: false,
                ..Default::default()
            },
        ] {
            let mut recovery = Recovery::default();
            for now in [0., 3., 10., 30.] {
                recovery.step(now, Cable { parked: true, ..c }, |_| {
                    panic!("unexpected USB operation")
                });
            }
        }
    }

    #[test]
    fn stalled_sink_restarts_peripheral_once_without_prior_hold_and_resets_on_wake() {
        let mut recovery = Recovery::default();
        let mut actions = Vec::new();
        let stalled_unparked = Cable {
            role: Role::Sink,
            parked: false,
            stalled: true,
            ..Default::default()
        };
        // Unparked stalled sink never triggers Restart.
        for t in [0., 5., 15., 30.] {
            recovery.step(t, stalled_unparked, |a| {
                actions.push((t, a));
                true
            });
        }
        assert!(actions.is_empty());

        // Parked stalled sink without a prior C-to-C role hold triggers Restart once
        // once stalled >= 12 s (accumulated continuously while stalled; fresh timer after busy).
        let stalled_parked = Cable {
            parked: true,
            ..stalled_unparked
        };
        recovery.step(31., Cable { busy: true, ..stalled_parked }, |a| {
            actions.push((31., a));
            true
        });
        for t in [32., 40., 42., 44., 46., 60.] {
            recovery.step(t, stalled_parked, |a| {
                actions.push((t, a));
                true
            });
        }
        assert_eq!(actions, [(44., Action::Restart)]);

        // Dormancy wake re-arms the single bounded Restart attempt.
        recovery.on_wake();
        for t in [62., 70., 74., 76., 90.] {
            recovery.step(t, stalled_parked, |a| {
                actions.push((t, a));
                true
            });
        }
        assert_eq!(actions, [(44., Action::Restart), (74., Action::Restart)]);
    }

    #[test]
    fn restart_peripheral_cycles_none_then_peripheral_only_while_sink() {
        let dir = tempfile::tempdir().unwrap();
        let mode = dir.path().join("mode");
        fs::write(&mode, "peripheral\n").unwrap();

        restart_peripheral(&mode, || Role::Sink, Duration::ZERO).unwrap();
        assert_eq!(fs::read_to_string(&mode).unwrap(), "peripheral\n");

        // If the cable detached while settling, leave controller in none.
        restart_peripheral(&mode, || Role::Empty, Duration::ZERO).unwrap();
        assert_eq!(fs::read_to_string(&mode).unwrap(), "none\n");
    }

    #[test]
    fn startup_clears_stale_hold_only_once_no_host_is_attached() {
        let mut recovery = Recovery::default();
        let mut actions = Vec::new();

        // While a host is still attached on the gadget, defer stale-hold cleanup.
        assert!(!recovery.clear_stale_hold(true, |a| {
            actions.push(a);
            true
        }));
        assert!(!recovery.cleared());
        assert!(actions.is_empty());

        // Once the host detaches, clear the stale hold exactly once.
        assert!(recovery.clear_stale_hold(false, |a| {
            actions.push(a);
            true
        }));
        assert!(recovery.cleared());
        assert_eq!(actions, [Action::Off]);

        // Subsequent cycles do not re-run cleanup, even after an empty-port reset.
        assert!(!recovery.clear_stale_hold(false, |a| {
            actions.push(a);
            true
        }));
        recovery.step(
            0.,
            Cable {
                role: Role::Empty,
                parked: true,
                ..Default::default()
            },
            |_| panic!("unexpected step action"),
        );
        recovery.step(
            2.,
            Cable {
                role: Role::Empty,
                parked: true,
                ..Default::default()
            },
            |_| panic!("unexpected step action"),
        );
        assert!(recovery.cleared());
        assert!(!recovery.clear_stale_hold(false, |a| {
            actions.push(a);
            true
        }));
        assert_eq!(actions, [Action::Off]);
    }

    #[test]
    fn clean_shutdown_releases_active_hold_and_skips_when_unheld() {
        let mut recovery = Recovery::default();
        let mut actions = Vec::new();
        // No hold active -> shutdown release is a no-op.
        assert!(!recovery.release_on_shutdown(|a| {
            actions.push(a);
            true
        }));
        assert!(actions.is_empty());

        // Establish a hold, then cleanly shut down.
        let source = Cable {
            role: Role::Source,
            parked: true,
            ..Default::default()
        };
        recovery.step(0., source, |_| true);
        recovery.step(3., source, |a| {
            actions.push(a);
            true
        });
        assert!(recovery.held());
        assert!(recovery.release_on_shutdown(|a| {
            actions.push(a);
            true
        }));
        assert!(!recovery.held());
        assert_eq!(actions, [Action::Hold, Action::Off]);

        // Second shutdown call is a no-op.
        assert!(!recovery.release_on_shutdown(|a| {
            actions.push(a);
            true
        }));
        assert_eq!(actions, [Action::Hold, Action::Off]);
    }

    #[test]
    fn roles_from_classifies_sink_dfp_and_source_ufp() {
        assert_eq!(roles_from("source", "dfp"), Role::Source);
        assert_eq!(roles_from("source", "none"), Role::Source);
        assert_eq!(roles_from("source", "ufp"), Role::SourceUfp);
        assert_eq!(roles_from("sink", "ufp"), Role::Sink);
        assert_eq!(roles_from("sink", "dfp"), Role::SinkDfp);
        assert_eq!(roles_from("none", "none"), Role::Empty);
        assert_eq!(roles_from("", ""), Role::Other);
    }

    #[test]
    fn sink_dfp_requests_three_dr_swaps_then_pd_hard_reset_and_settles() {
        let mut recovery = Recovery::default();
        let sink_dfp = Cable {
            role: Role::SinkDfp,
            parked: true,
            ..Default::default()
        };
        let mut actions = Vec::new();
        for t in [0., 2.5, 3., 4., 5., 7., 9., 11., 15., 20.] {
            recovery.step(t, sink_dfp, |a| {
                actions.push((t, a));
                false
            });
        }
        assert_eq!(
            actions,
            [
                (3., Action::Device),
                (5., Action::Device),
                (7., Action::Device),
                (9., Action::Reset),
            ]
        );
        // Unplugging for >= 1.5 s resets asks so the next plug can try again.
        let empty = Cable {
            role: Role::Empty,
            parked: true,
            ..Default::default()
        };
        recovery.step(21., empty, |_| panic!("unexpected action"));
        recovery.step(23., empty, |_| panic!("unexpected action"));
        recovery.step(24., sink_dfp, |_| panic!("too early"));
        recovery.step(27., sink_dfp, |a| {
            actions.push((27., a));
            true
        });
        assert_eq!(actions.last(), Some(&(27., Action::Device)));
    }

    #[test]
    fn sink_dfp_ignores_egpu_and_swaps_while_unparked() {
        let mut recovery = Recovery::default();
        let mut actions = Vec::new();
        for t in [0., 3., 5., 7., 9., 11.] {
            recovery.step(
                t,
                Cable {
                    role: Role::SinkDfp,
                    parked: false,
                    ..Default::default()
                },
                |a| {
                    actions.push((t, a));
                    false
                },
            );
        }
        assert_eq!(
            actions,
            [
                (3., Action::Device),
                (5., Action::Device),
                (7., Action::Device),
                (9., Action::Reset),
            ]
        );
        let mut recovery_egpu = Recovery::default();
        for t in [0., 3., 5., 10.] {
            recovery_egpu.step(
                t,
                Cable {
                    role: Role::SinkDfp,
                    parked: true,
                    egpu: true,
                    ..Default::default()
                },
                |_| panic!("must not swap with eGPU present"),
            );
        }
    }

    #[test]
    fn port_maintenance_runs_unparked_while_jetson_retry_and_restart_require_parked() {
        // 1. Stop on unplug while unparked.
        let mut stop_recovery = Recovery::default();
        let mut stop_actions = Vec::new();
        let empty_on_unparked = Cable {
            role: Role::Empty,
            parked: false,
            peripheral_on: true,
            ..Default::default()
        };
        stop_recovery.step(0., empty_on_unparked, |a| {
            stop_actions.push(a);
            true
        });
        stop_recovery.step(1.5, empty_on_unparked, |a| {
            stop_actions.push(a);
            true
        });
        assert_eq!(stop_actions, [Action::Stop]);

        // 2. Start peripheral on sink while unparked.
        let mut start_recovery = Recovery::default();
        let mut start_actions = Vec::new();
        let sink_off_unparked = Cable {
            role: Role::Sink,
            parked: false,
            peripheral_off: true,
            ..Default::default()
        };
        start_recovery.step(0., sink_off_unparked, |a| {
            start_actions.push(a);
            true
        });
        start_recovery.step(3., sink_off_unparked, |a| {
            start_actions.push(a);
            true
        });
        assert_eq!(start_actions, [Action::Start]);

        // 3. Hold and Release run while unparked.
        let mut hold_recovery = Recovery::default();
        let mut hold_actions = Vec::new();
        let source_unparked = Cable {
            role: Role::Source,
            parked: false,
            ..Default::default()
        };
        hold_recovery.step(0., source_unparked, |a| {
            hold_actions.push(a);
            true
        });
        hold_recovery.step(3., source_unparked, |a| {
            hold_actions.push(a);
            true
        });
        assert!(hold_recovery.held());
        let empty_unparked = Cable {
            role: Role::Empty,
            parked: false,
            ..Default::default()
        };
        hold_recovery.step(4., empty_unparked, |a| {
            hold_actions.push(a);
            true
        });
        hold_recovery.step(9., empty_unparked, |a| {
            hold_actions.push(a);
            true
        });
        assert!(!hold_recovery.held());
        assert_eq!(hold_actions, [Action::Hold, Action::Release]);

        // 4. Retry remains gated on parked even after Hold ran unparked and failed.
        let mut retry_recovery = Recovery::default();
        let mut retry_actions = Vec::new();
        let jetson_unparked = Cable {
            role: Role::Source,
            parked: false,
            jetson: true,
            ..Default::default()
        };
        for t in [0., 3., 5., 7., 9., 12.] {
            retry_recovery.step(t, jetson_unparked, |a| {
                retry_actions.push((t, a));
                a == Action::Retry
            });
        }
        assert_eq!(retry_actions, [(3., Action::Hold)]);
        assert!(!retry_recovery.held());
        retry_recovery.step(
            14.,
            Cable {
                parked: true,
                ..jetson_unparked
            },
            |a| {
                retry_actions.push((14., a));
                a == Action::Retry
            },
        );
        assert_eq!(retry_actions, [(3., Action::Hold), (14., Action::Retry)]);
        assert!(retry_recovery.held());
    }

    #[test]
    fn empty_port_stops_peripheral_mode_once_after_unplug_delay() {
        let mut recovery = Recovery::default();
        let mut actions = Vec::new();
        let empty_on = Cable {
            role: Role::Empty,
            parked: true,
            peripheral_on: true,
            ..Default::default()
        };
        recovery.step(0., empty_on, |a| {
            actions.push((0., a));
            true
        });
        recovery.step(1.0, empty_on, |a| {
            actions.push((1.0, a));
            true
        });
        assert!(actions.is_empty());
        // At >= 1.5 s empty without role hold, stop peripheral once.
        recovery.step(1.5, empty_on, |a| {
            actions.push((1.5, a));
            true
        });
        recovery.step(5.0, empty_on, |a| {
            actions.push((5.0, a));
            true
        });
        assert_eq!(actions, [(1.5, Action::Stop)]);
        // After a new attach and unplug, stop can fire again.
        recovery.step(
            6.0,
            Cable {
                role: Role::Sink,
                parked: true,
                ..Default::default()
            },
            |_| true,
        );
        recovery.step(7.0, empty_on, |a| {
            actions.push((7.0, a));
            true
        });
        recovery.step(8.6, empty_on, |a| {
            actions.push((8.6, a));
            true
        });
        assert_eq!(actions, [(1.5, Action::Stop), (8.6, Action::Stop)]);
    }

    #[test]
    fn release_voter_and_restore_usb_draw_zero_force_val_only_when_port_empty() {
        let dir = tempfile::tempdir().unwrap();
        let voter = dir.path().join("voter");
        fs::create_dir_all(&voter).unwrap();
        fs::write(voter.join("force_active"), "1\n").unwrap();
        fs::write(voter.join("force_val"), "1\n").unwrap();
        let role = dir.path().join("current_pr");
        fs::write(&role, "sink\n").unwrap();

        // Host still attached: do NOT restore draw.
        assert!(!restore_usb_draw(&role, &voter).unwrap());
        assert_eq!(fs::read_to_string(voter.join("force_active")).unwrap(), "1\n");
        assert_eq!(fs::read_to_string(voter.join("force_val")).unwrap(), "1\n");

        // Port empty: restore both force_active and force_val to 0.
        fs::write(&role, "none\n").unwrap();
        assert!(restore_usb_draw(&role, &voter).unwrap());
        assert_eq!(fs::read_to_string(voter.join("force_active")).unwrap(), "0\n");
        assert_eq!(fs::read_to_string(voter.join("force_val")).unwrap(), "0\n");
    }

    #[test]
    fn iphone_pd_charging_respects_thermal_guard_and_hands_back_source_on_drop() {
        let mut recovery = Recovery::default();
        let mut actions = Vec::new();
        let base = Cable {
            role: Role::Sink,
            busy: true,
            configured: true,
            charge_phone: true,
            pd_explicit: true,
            ..Default::default()
        };
        // Hot comma (>= 90 C) waits before requesting PR_Swap.
        recovery.step(0., Cable { temp_c: Some(95.0), ..base }, |a| {
            actions.push(a);
            true
        });
        recovery.step(3.5, Cable { temp_c: Some(95.0), ..base }, |a| {
            actions.push(a);
            true
        });
        assert!(actions.is_empty());
        assert!(!recovery.charging());

        // Cool readings pull smoothed temp below 90 C and trigger PR_Swap.
        for t in [4.0, 4.5, 5.0, 5.5, 6.0, 6.5] {
            recovery.step(t, Cable { temp_c: Some(70.0), ..base }, |a| {
                actions.push(a);
                true
            });
        }
        assert_eq!(actions, [Action::PowerSource]);
        assert!(recovery.charging());

        // While charging as SourceUfp and configured, leave port alone.
        recovery.step(
            7.0,
            Cable {
                role: Role::SourceUfp,
                busy: true,
                configured: true,
                charge_phone: true,
                ..Default::default()
            },
            |a| {
                actions.push(a);
                true
            },
        );
        assert_eq!(actions, [Action::PowerSource]);

        // Link drops while charging -> hand source role back via PowerSink.
        recovery.step(
            8.0,
            Cable {
                role: Role::SourceUfp,
                configured: false,
                charge_phone: true,
                ..Default::default()
            },
            |a| {
                actions.push(a);
                true
            },
        );
        assert_eq!(actions, [Action::PowerSource, Action::PowerSink]);
        assert!(!recovery.charging());
    }

    #[test]
    fn hottest_temp_c_reads_only_monitored_thermal_zones() {
        let dir = tempfile::tempdir().unwrap();
        let z0 = dir.path().join("thermal_zone0");
        let z1 = dir.path().join("thermal_zone1");
        let z2 = dir.path().join("thermal_zone2");
        fs::create_dir_all(&z0).unwrap();
        fs::create_dir_all(&z1).unwrap();
        fs::create_dir_all(&z2).unwrap();
        fs::write(z0.join("type"), "gpu0-usr\n").unwrap();
        fs::write(z0.join("temp"), "78500\n").unwrap();
        fs::write(z1.join("type"), "cpu3-gold-usr\n").unwrap();
        fs::write(z1.join("temp"), "84200\n").unwrap();
        // Unmonitored zone with higher reading must be ignored.
        fs::write(z2.join("type"), "battery\n").unwrap();
        fs::write(z2.join("temp"), "120000\n").unwrap();
        assert_eq!(hottest_temp_c(dir.path()), Some(84.2));
    }

    #[test]
    fn stale_hold_pending_waits_for_off_success_and_clears_on_power_source() {
        let mut r = Recovery::default();
        let jetson = Cable {
            role: Role::Source,
            parked: true,
            jetson: true,
            ..Default::default()
        };
        r.step(0., jetson, |a| a == Action::Hold);
        r.step(3., jetson, |a| a == Action::Hold);
        assert!(r.held());
        assert!(r.take_jetson_wake(|| jetson));
        r.on_wake();

        // First Action::Off fails: held and stale_hold_pending must remain set so it retries.
        let mut actions = Vec::new();
        r.step(10., jetson, |a| {
            actions.push((10., a));
            false
        });
        r.step(13., jetson, |a| {
            actions.push((13., a));
            false
        });
        assert_eq!(actions, [(13., Action::Off)]);
        assert!(r.held());
        assert!(r.stale_hold_pending);

        // Next 3 s window succeeds and clears both flags before ordinary retry.
        r.step(14., jetson, |a| {
            actions.push((14., a));
            a == Action::Off
        });
        r.step(17., jetson, |a| {
            actions.push((17., a));
            a == Action::Off
        });
        assert_eq!(actions, [(13., Action::Off), (17., Action::Off)]);
        assert!(!r.held());
        assert!(!r.stale_hold_pending);

        // PowerSource transition while held (and not busy) clears stale_hold_pending and held on Off success.
        let mut r2 = Recovery::default();
        r2.step(0., jetson, |a| a == Action::Hold);
        r2.step(3., jetson, |a| a == Action::Hold);
        assert!(r2.take_jetson_wake(|| jetson));
        assert!(r2.held() && r2.stale_hold_pending);
        let sink_pd = Cable {
            role: Role::Sink,
            busy: false,
            configured: true,
            charge_phone: true,
            pd_explicit: true,
            ..Default::default()
        };
        let mut p_actions = Vec::new();
        r2.step(4., sink_pd, |a| {
            p_actions.push(a);
            true
        });
        assert!(r2.stale_hold_pending);
        r2.step(7., sink_pd, |a| {
            p_actions.push(a);
            true
        });
        assert_eq!(p_actions, [Action::Off, Action::PowerSource]);
        assert!(!r2.held());
        assert!(!r2.stale_hold_pending);
        assert!(r2.charging());
    }
}
