//! Pure presence-hold and offroad dormancy state machines for `jetlinkd-rs`.
//! Matches `jetlink_repo/jetlink/comma/gadget.py` (`PRESENCE_HOLD`) and
//! `jetlink_repo/jetlink/comma/owner.py` (`DORMANT_HOLD`, `server_sleeps`).
use serde_json::Value;
use std::{fs, io::ErrorKind, path::Path};

/// How long a transient `device_attached()` drop is bridged before gadget teardown
/// (USB3 link recovery passing through "addressed", `gadget.py:188`).
pub const PRESENCE_HOLD_S: f64 = 5.0;

/// Hold USB for five idle minutes after parking before releasing the gadget so
/// the Jetson can suspend (`owner.py:59`).
pub const DORMANT_HOLD_S: f64 = 300.0;

/// Marker file recording this owner's PID while the gadget is intentionally
/// released for offroad dormancy (`gadget.py:160`).
pub const DORMANT_PATH: &str = "/dev/shm/jetlink-dormant";

/// Power-off request written by hardwared (`gadget.py:162`).
pub const SHUTDOWN_REQUEST_PATH: &str = "/dev/shm/jetlink-shutdown";

/// Owner startup timestamps for crash-loop backoff (`gadget.py:165`, `owner.py:87-95`).
pub const STARTS_PATH: &str = "/dev/shm/jetlink/starts.json";
/// Last observed server hello fields (`gadget.py:178`, `owner.py:440-460`), so
/// `sleep_after=0` survives daemon restarts during the same boot.
pub const SERVER_PATH: &str = "/dev/shm/jetlink/server.json";
pub const CRASH_WINDOW_S: f64 = 600.0;
pub const CRASH_FREE: usize = 3;
pub const CRASH_BACKOFF_S: f64 = 10.0;
pub const CRASH_BACKOFF_MAX_S: f64 = 300.0;

/// NCM receive-steering retries per bind (`owner.py:370-388`).
pub const RPS_STEER_TRIES: usize = 6;
pub const RPS_STEER_BACKOFF_S: f64 = 10.0;

/// Bridges brief physical detach glitches for up to `PRESENCE_HOLD_S`.
#[derive(Clone, Debug, Default)]
pub struct PresenceHold {
    last_attached_at: Option<f64>,
}

impl PresenceHold {
    pub fn observe(&mut self, now: f64, attached: bool) -> bool {
        if attached {
            self.last_attached_at = Some(now);
            return true;
        }
        if let Some(last) = self.last_attached_at {
            if now >= last && (now - last) < PRESENCE_HOLD_S {
                return true;
            }
            self.last_attached_at = None;
        }
        false
    }

    pub fn clear(&mut self) {
        self.last_attached_at = None;
    }
}

/// Does the far end suspend when the gadget disappears, by its hello's
/// `sleep_after`? Missing/unknown/invalid values default to `true` (`owner.py:119-128`).
pub fn server_sleeps(value: Option<&Value>) -> bool {
    let Some(value) = value else {
        return true;
    };
    if value.is_null() {
        return true;
    }
    if let Some(number) = value.as_f64() {
        return number > 0.0;
    }
    if let Some(flag) = value.as_bool() {
        return flag;
    }
    if let Some(text) = value.as_str() {
        return text.trim().parse::<f64>().map_or(true, |n| n > 0.0);
    }
    true
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DormancyInput<'a> {
    pub offroad: bool,
    pub in_park: bool,
    pub ios_composite: bool,
    pub server_sleeps: bool,
    pub active_client: bool,
    pub jetson_wake: bool,
    pub shutdown_requested: bool,
    pub model_selection: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DormancyAction {
    None,
    GoDormant,
    Wake,
}

#[derive(Clone, Debug, Default)]
pub struct Dormancy {
    was_offroad: bool,
    idle_since: Option<f64>,
    dormant: bool,
    last_model: Option<String>,
}

impl Dormancy {
    /// The existing USB owner is still live. Retry without restarting the idle clock.
    pub fn defer_suspend(&mut self) {
        self.dormant = false;
    }

    pub fn is_dormant(&self) -> bool {
        self.dormant
    }

    pub fn step(&mut self, now: f64, input: DormancyInput<'_>) -> DormancyAction {
        let model_changed = match (&self.last_model, input.model_selection) {
            (Some(previous), Some(current)) => previous != current,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if let Some(current) = input.model_selection {
            if self.last_model.as_deref() != Some(current) {
                self.last_model = Some(current.to_owned());
            }
        } else {
            self.last_model = None;
        }

        let must_stay_awake = !input.offroad
            || input.in_park
            || input.ios_composite
            || !input.server_sleeps
            || input.active_client
            || input.jetson_wake
            || input.shutdown_requested
            || model_changed;

        if must_stay_awake {
            self.was_offroad = input.offroad;
            self.idle_since = Some(now);
            if self.dormant {
                self.dormant = false;
                return DormancyAction::Wake;
            }
            return DormancyAction::None;
        }

        // Time spent onroad without a USB borrower must not shorten the offroad hold.
        if !self.was_offroad {
            self.was_offroad = true;
            self.idle_since = Some(now);
            return DormancyAction::None;
        }

        if self.dormant {
            return DormancyAction::None;
        }

        let since = *self.idle_since.get_or_insert(now);
        if now >= since && (now - since) >= DORMANT_HOLD_S {
            self.dormant = true;
            DormancyAction::GoDormant
        } else {
            DormancyAction::None
        }
    }
}

pub fn set_dormant_marker(path: &Path, on: bool) -> bool {
    if on {
        if let Err(error) = write_atomic_json(path, &Value::from(std::process::id())) {
            eprintln!(
                "jetlink: could not write dormant marker {}: {error}",
                path.display()
            );
            return false;
        }
    } else if let Err(error) = fs::remove_file(path) {
        if error.kind() != ErrorKind::NotFound {
            eprintln!(
                "jetlink: could not remove dormant marker {}: {error}",
                path.display()
            );
            return false;
        }
    }
    true
}

pub fn shutdown_requested(path: &Path) -> bool {
    pending_shutdown(path).is_some()
}

/// Read the pending Jetson shutdown reason from `/dev/shm/jetlink-shutdown`, if present
/// (`gadget.py:465-475`).
pub fn pending_shutdown(path: &Path) -> Option<String> {
    if !path.exists() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Some(String::new()),
    };
    let Some(obj) = value.as_object() else {
        return Some(String::new());
    };
    let reason = match obj.get("reason") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    };
    Some(reason)
}

/// Atomically queue a Jetson power-off request (`gadget.py:453-462`).
pub fn request_shutdown(path: &Path, reason: &str) -> std::io::Result<()> {
    write_atomic_json(path, &serde_json::json!({"reason": reason}))
}

/// Consume/remove `/dev/shm/jetlink-shutdown` once handled (`gadget.py:477-478`).
pub fn finish_shutdown(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        if error.kind() != ErrorKind::NotFound {
            eprintln!(
                "jetlink: could not remove shutdown request {}: {error}",
                path.display()
            );
        }
    }
}

/// Read the persisted peer metadata record from `/dev/shm/jetlink/server.json`,
/// if present and a JSON object (`gadget.py:178`, `owner.py:440-460`).
pub fn read_server_record(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.is_object().then_some(value)
}

/// Atomically persist the peer metadata record (`sleep_after`, `device`, etc.)
/// so restarts retain whether the far end suspends on UDC release.
pub fn write_server_record(path: &Path, peer: &Value) {
    if !peer.is_object() {
        return;
    }
    if let Err(error) = write_atomic_json(path, peer) {
        eprintln!(
            "jetlink: could not record server info in {}: {error}",
            path.display()
        );
    }
}

/// Resolve whether the far end suspends when the gadget is released from the
/// persisted server record, defaulting to `true` when absent/unreadable.
pub fn persisted_server_sleeps(path: &Path) -> bool {
    let record = read_server_record(path);
    server_sleeps(record.as_ref().and_then(|value| value.get("sleep_after")))
}

fn write_atomic_json(path: &Path, value: &Value) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("record path has no parent"))?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".jetlink-")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    serde_json::to_writer(&mut tmp, value)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    tmp.flush()?;
    tmp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn read_starts(path: &Path) -> Vec<f64> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|v| v.as_f64().filter(|n| n.is_finite()))
        .collect()
}

/// Backoff duration in seconds for `died` unclean starts inside `CRASH_WINDOW_S`
/// (`owner.py:151-153`): 0 for <3, then 10, 20, 40, 80, 160, 300 s.
#[must_use]
pub fn backoff_seconds(died: usize) -> f64 {
    if died < CRASH_FREE {
        0.0
    } else {
        let exp = (died - CRASH_FREE).min(16) as i32;
        (CRASH_BACKOFF_S * 2f64.powi(exp)).min(CRASH_BACKOFF_MAX_S)
    }
}

/// Record this daemon startup in `starts.json` and return `(wait_seconds, unclean_count)`
/// (`owner.py:145-154`).
pub fn note_start(path: &Path, now: f64) -> (f64, usize) {
    let mut starts: Vec<f64> = read_starts(path)
        .into_iter()
        .filter(|&t| {
            let age = now - t;
            (0.0..CRASH_WINDOW_S).contains(&age)
        })
        .collect();
    let died = starts.len();
    starts.push(now);
    if let Err(error) = write_atomic_json(path, &serde_json::json!(starts)) {
        eprintln!(
            "jetlink: could not record owner starts in {}: {error}",
            path.display()
        );
    }
    (backoff_seconds(died), died)
}

/// Remove a clean stop's own startup timestamp from `starts.json` (`owner.py:156-158`).
pub fn forget_start(path: &Path, started: f64) {
    let remaining: Vec<f64> = read_starts(path)
        .into_iter()
        .filter(|&t| t != started)
        .collect();
    if let Err(error) = write_atomic_json(path, &serde_json::json!(remaining)) {
        eprintln!(
            "jetlink: could not update owner starts in {}: {error}",
            path.display()
        );
    }
}

/// Steers NCM cable RX onto core 6 (`RPS_CPUS=40`) once a drive starts, retrying up to
/// `RPS_STEER_TRIES` (6) times per bind at `RPS_STEER_BACKOFF_S` (10 s) intervals
/// (`owner.py:370-388`).
#[derive(Clone, Debug, Default)]
pub struct RpsSteerer {
    steered: bool,
    tries: usize,
    next_attempt: f64,
}

impl RpsSteerer {
    pub fn reset(&mut self) {
        self.steered = false;
        self.tries = 0;
        self.next_attempt = 0.0;
    }

    pub fn is_steered(&self) -> bool {
        self.steered
    }

    pub fn tries(&self) -> usize {
        self.tries
    }

    pub fn step(
        &mut self,
        now: f64,
        offroad: bool,
        net_ready: bool,
        mut apply: impl FnMut() -> bool,
    ) -> bool {
        if offroad || self.steered || !net_ready || self.tries >= RPS_STEER_TRIES {
            return false;
        }
        if now < self.next_attempt {
            return false;
        }
        self.next_attempt = now + RPS_STEER_BACKOFF_S;
        self.tries += 1;
        self.steered = apply();
        self.steered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn presence_hold_bridges_transient_drop_and_expires_at_five_seconds() {
        let mut hold = PresenceHold::default();
        assert!(!hold.observe(10.0, false));
        assert!(hold.observe(10.0, true));
        assert!(hold.observe(12.5, false));
        assert!(hold.observe(14.99, false));
        // Re-attaching refreshes the hold window.
        assert!(hold.observe(15.0, true));
        assert!(hold.observe(19.9, false));
        // At 5.0 s elapsed since last attached, presence expires.
        assert!(!hold.observe(20.0, false));
        assert!(!hold.observe(20.5, false));
        // Clearing drops any active hold immediately.
        assert!(hold.observe(30.0, true));
        hold.clear();
        assert!(!hold.observe(30.1, false));
        // Backwards clock sample fails closed.
        assert!(hold.observe(40.0, true));
        assert!(!hold.observe(39.0, false));
    }

    #[test]
    fn server_sleeps_matches_owner_policy() {
        assert!(server_sleeps(None));
        assert!(server_sleeps(Some(&Value::Null)));
        assert!(server_sleeps(Some(&json!(300))));
        assert!(server_sleeps(Some(&json!(1.0))));
        assert!(server_sleeps(Some(&json!("60"))));
        assert!(server_sleeps(Some(&json!("invalid"))));
        assert!(server_sleeps(Some(&json!(true))));
        assert!(!server_sleeps(Some(&json!(0))));
        assert!(!server_sleeps(Some(&json!(0.0))));
        assert!(!server_sleeps(Some(&json!(-5))));
        assert!(!server_sleeps(Some(&json!("0"))));
        assert!(!server_sleeps(Some(&json!(false))));
    }

    #[test]
    fn server_record_persists_sleep_after_zero_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jetlink/server.json");

        // Absent record defaults to sleeping (matches owner.py).
        assert!(read_server_record(&path).is_none());
        assert!(persisted_server_sleeps(&path));

        // Persisting sleep_after=0 keeps the gadget bound across daemon restarts.
        let stay_awake = json!({"device": "Orin-sm87", "sleep_after": 0});
        write_server_record(&path, &stay_awake);
        assert_eq!(read_server_record(&path), Some(stay_awake));
        assert!(!persisted_server_sleeps(&path));

        // Persisting sleep_after=300 re-enables dormancy.
        let sleeps = json!({"device": "Orin-sm87", "sleep_after": 300});
        write_server_record(&path, &sleeps);
        assert!(persisted_server_sleeps(&path));

        // Non-object writes are ignored and corrupt records fail closed to true.
        write_server_record(&path, &json!("invalid"));
        assert_eq!(read_server_record(&path), Some(sleeps));
        fs::write(&path, "not-json").unwrap();
        assert!(read_server_record(&path).is_none());
        assert!(persisted_server_sleeps(&path));
    }

    #[test]
    fn dormancy_holds_300s_offroad_and_wakes_on_onroad_model_change_or_shutdown() {
        let mut dormancy = Dormancy::default();
        let base = DormancyInput {
            offroad: true,
            in_park: false,
            ios_composite: false,
            server_sleeps: true,
            active_client: false,
            jetson_wake: false,
            shutdown_requested: false,
            model_selection: Some("sha-a"),
        };

        // Start onroad for 500 s; entering offroad must start a fresh 300 s timer.
        assert_eq!(
            dormancy.step(
                0.0,
                DormancyInput {
                    offroad: false,
                    ..base
                }
            ),
            DormancyAction::None
        );
        assert_eq!(
            dormancy.step(
                500.0,
                DormancyInput {
                    offroad: false,
                    ..base
                }
            ),
            DormancyAction::None
        );
        assert_eq!(dormancy.step(501.0, base.clone()), DormancyAction::None);
        assert_eq!(dormancy.step(800.9, base.clone()), DormancyAction::None);
        assert!(!dormancy.is_dormant());
        assert_eq!(
            dormancy.step(801.0, base.clone()),
            DormancyAction::GoDormant
        );
        assert!(dormancy.is_dormant());
        // Staying idle while dormant emits None.
        assert_eq!(dormancy.step(850.0, base.clone()), DormancyAction::None);

        // Going onroad wakes immediately.
        assert_eq!(
            dormancy.step(
                851.0,
                DormancyInput {
                    offroad: false,
                    ..base
                }
            ),
            DormancyAction::Wake
        );
        assert!(!dormancy.is_dormant());

        // Re-enter offroad dormancy, then wake on model selection change.
        assert_eq!(dormancy.step(900.0, base.clone()), DormancyAction::None);
        assert_eq!(
            dormancy.step(1200.0, base.clone()),
            DormancyAction::GoDormant
        );
        assert_eq!(
            dormancy.step(
                1205.0,
                DormancyInput {
                    model_selection: Some("sha-b"),
                    ..base
                }
            ),
            DormancyAction::Wake
        );
        assert!(!dormancy.is_dormant());

        // Re-enter dormancy with sha-b, then wake on shutdown request.
        let base_b = DormancyInput {
            model_selection: Some("sha-b"),
            ..base
        };
        assert_eq!(
            dormancy.step(1505.0, base_b.clone()),
            DormancyAction::GoDormant
        );
        assert_eq!(
            dormancy.step(
                1510.0,
                DormancyInput {
                    shutdown_requested: true,
                    ..base_b
                }
            ),
            DormancyAction::Wake
        );
        assert!(!dormancy.is_dormant());

        // Never goes dormant when sleep_after == 0, iOS composite, in_park, or client active.
        for blocked in [
            DormancyInput {
                server_sleeps: false,
                ..base_b.clone()
            },
            DormancyInput {
                ios_composite: true,
                ..base_b.clone()
            },
            DormancyInput {
                in_park: true,
                ..base_b.clone()
            },
            DormancyInput {
                active_client: true,
                ..base_b.clone()
            },
        ] {
            let mut d = Dormancy::default();
            assert_eq!(d.step(0.0, blocked.clone()), DormancyAction::None);
            assert_eq!(d.step(1000.0, blocked), DormancyAction::None);
            assert!(!d.is_dormant());
        }
    }

    #[test]
    fn late_jetson_wakes_to_one_normal_idle_window() {
        let mut d = Dormancy::default();
        let idle = DormancyInput {
            offroad: true,
            server_sleeps: true,
            ..Default::default()
        };
        assert_eq!(d.step(0., idle), DormancyAction::None);
        assert_eq!(d.step(300., idle), DormancyAction::GoDormant);
        assert_eq!(
            d.step(500., DormancyInput { jetson_wake: true, ..idle }),
            DormancyAction::Wake
        );
        assert_eq!(d.step(799., idle), DormancyAction::None);
        assert_eq!(d.step(800., idle), DormancyAction::GoDormant);
    }

    #[test]
    fn sc7_denial_keeps_owner_live_and_restarts_hold_on_ignition() {
        let mut d = Dormancy::default();
        let idle = DormancyInput {
            offroad: true,
            server_sleeps: true,
            ..Default::default()
        };
        assert_eq!(d.step(0., idle), DormancyAction::None);
        assert_eq!(d.step(300., idle), DormancyAction::GoDormant);
        d.defer_suspend();
        assert!(!d.is_dormant());
        assert_eq!(d.step(310., idle), DormancyAction::GoDormant);
        d.defer_suspend();
        assert_eq!(d.step(311., DormancyInput::default()), DormancyAction::None);
        assert_eq!(d.step(312., idle), DormancyAction::None);
        assert_eq!(d.step(611., idle), DormancyAction::None);
        assert_eq!(d.step(612., idle), DormancyAction::GoDormant);
    }

    #[test]
    fn dormant_marker_writes_pid_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("jetlink-dormant");
        let shutdown = dir.path().join("jetlink-shutdown");
        assert!(!marker.exists());
        assert!(!shutdown_requested(&shutdown));

        assert!(!set_dormant_marker(dir.path(), true));
        assert!(set_dormant_marker(&marker, true));
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            std::process::id().to_string()
        );
        set_dormant_marker(&marker, false);
        assert!(!marker.exists());
        // Removing a missing marker is a no-op.
        set_dormant_marker(&marker, false);

        fs::write(&shutdown, "{}").unwrap();
        assert!(shutdown_requested(&shutdown));
        assert_eq!(pending_shutdown(&shutdown).as_deref(), Some(""));
        request_shutdown(&shutdown, "low-battery").unwrap();
        assert_eq!(pending_shutdown(&shutdown).as_deref(), Some("low-battery"));
        finish_shutdown(&shutdown);
        assert!(pending_shutdown(&shutdown).is_none());
        assert!(!shutdown_requested(&shutdown));
    }

    #[test]
    fn crash_loop_backoff_tracks_unclean_starts_and_forgets_clean_stops() {
        let dir = tempfile::tempdir().unwrap();
        let starts = dir.path().join("jetlink/starts.json");

        // First three unclean starts have zero backoff.
        assert_eq!(note_start(&starts, 100.0), (0.0, 0));
        assert_eq!(note_start(&starts, 110.0), (0.0, 1));
        assert_eq!(note_start(&starts, 120.0), (0.0, 2));

        // 4th..9th unclean starts back off 10, 20, 40, 80, 160, 300, 300 s.
        assert_eq!(note_start(&starts, 130.0), (10.0, 3));
        assert_eq!(note_start(&starts, 140.0), (20.0, 4));
        assert_eq!(note_start(&starts, 150.0), (40.0, 5));
        assert_eq!(note_start(&starts, 160.0), (80.0, 6));
        assert_eq!(note_start(&starts, 170.0), (160.0, 7));
        assert_eq!(note_start(&starts, 180.0), (300.0, 8));
        assert_eq!(note_start(&starts, 190.0), (300.0, 9));

        // Clean stop removes its own timestamp so it doesn't count against next start.
        forget_start(&starts, 190.0);
        assert_eq!(note_start(&starts, 200.0), (300.0, 9));

        // Entries older than CRASH_WINDOW_S (600 s) expire.
        assert_eq!(note_start(&starts, 900.0), (0.0, 0));
        forget_start(&starts, 900.0);
        assert_eq!(note_start(&starts, 905.0), (0.0, 0));
    }

    #[test]
    fn rps_steerer_retries_up_to_six_times_onroad_and_resets_on_rebind() {
        let mut steerer = RpsSteerer::default();
        let mut calls = 0;

        // Offroad or net not ready does nothing.
        assert!(!steerer.step(0.0, true, true, || {
            calls += 1;
            true
        }));
        assert!(!steerer.step(0.0, false, false, || {
            calls += 1;
            true
        }));
        assert_eq!(calls, 0);

        // Fails 6 times onroad spaced 10 s apart, then stops retrying.
        for i in 0..8 {
            let t = i as f64 * 10.0;
            assert!(!steerer.step(t, false, true, || {
                calls += 1;
                false
            }));
        }
        assert_eq!(calls, 6);
        assert_eq!(steerer.tries(), 6);
        assert!(!steerer.is_steered());

        // Rebind resets tries and succeeds once core 6 is online.
        steerer.reset();
        assert!(steerer.step(100.0, false, true, || {
            calls += 1;
            true
        }));
        assert_eq!(calls, 7);
        assert!(steerer.is_steered());
        // Already steered: no more calls.
        assert!(!steerer.step(200.0, false, true, || {
            calls += 1;
            true
        }));
        assert_eq!(calls, 7);
    }
}
