use crate::{
    clock::{self, Clock},
    timezone::{self, Internet, Services},
    wire, Error,
};
use openpilot_messaging::{
    runtime::{PubMaster, SubMaster},
    state::Options,
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Default)]
pub struct State {
    pub last_timezone_attempt: u64,
    last_gps_stamp: u64,
}
impl State {
    fn accept_update(&mut self, gps: wire::Gps, now: u64) -> bool {
        if !gps.updated || gps.log_mono_time <= self.last_gps_stamp || gps.log_mono_time > now {
            return false;
        }
        // A loss notification also supersedes an older fix. A future packet
        // must not prevent the next correctly timestamped fix from being used.
        self.last_gps_stamp = gps.log_mono_time;
        gps.usable(now)
    }

    /// Called after clocks publication, preserving the original side-effect order.
    pub fn step(
        &mut self,
        gps: wire::Gps,
        host: &mut Host<'_>,
        stop: &AtomicBool,
    ) -> Result<bool, Error> {
        let usable = self.accept_update(gps, host.clock.monotonic()?);
        let priority = timezone::priority(&timezone::current(&mut host.services)?);
        if priority < timezone::priority("wifi") {
            let interval = if priority == 0 {
                30_000_000_000
            } else {
                300_000_000_000
            };
            let now = host.clock.monotonic()?;
            if now.saturating_sub(self.last_timezone_attempt) > interval {
                self.last_timezone_attempt = host.clock.monotonic()?;
                let zone = host
                    .internet
                    .lookup_until_stopped(host.services.paths, stop);
                if stop.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                if let Some(zone) = zone {
                    timezone::apply(&zone, "wifi", &mut host.services)?;
                } else if usable && gps.usable(host.clock.monotonic()?) {
                    timezone::apply(
                        &timezone::from_gps(gps.longitude)?,
                        "gps",
                        &mut host.services,
                    )?;
                }
            }
        }
        // Timezone lookup may have outlasted the GPS freshness window.
        if !usable || !gps.usable(host.clock.monotonic()?) {
            return Ok(false);
        }
        let epoch = gps.epoch();
        let local = host.clock.local(epoch)?;
        let (minimum, maximum) = clock::bounds(host.clock, &host.services.paths.systemd)?;
        if local < minimum || local > maximum {
            return Ok(false);
        }
        crate::set_time(epoch, host.clock, &mut host.services)?;
        host.clock.sleep(Duration::from_secs(10), stop);
        Ok(true)
    }
}
pub struct Host<'a> {
    pub clock: &'a dyn Clock,
    pub services: Services<'a>,
    pub internet: &'a Internet,
}
pub fn run(host: &mut Host<'_>, cycles: Option<u64>, stop: &AtomicBool) -> Result<(), Error> {
    timezone::migrate(&mut host.services)?;
    let service = if host.services.params.get_bool("UbloxAvailable")? {
        "gpsLocationExternal"
    } else {
        "gpsLocation"
    };
    let mut publisher = PubMaster::for_runtime(&["clocks"])?;
    let mut subscriber = SubMaster::for_runtime(&[service], Options::default())?;
    let mut state = State::default();
    let mut remaining = cycles;
    while !stop.load(Ordering::Relaxed) {
        subscriber.update(Duration::from_secs(1))?;
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let monotonic = host.clock.monotonic()?;
        let valid = clock::valid(host.clock, &host.services.paths.systemd)?;
        let wall = host.clock.wall_nanos()?;
        publisher.send("clocks", &wire::clocks(wall, monotonic, valid))?;
        state.step(wire::gps(&subscriber.state, service)?, host, stop)?;
        if let Some(count) = &mut remaining {
            *count -= 1;
            if *count == 0 {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Commands;
    use chrono::NaiveDateTime;
    use openpilot_logging::producer::{Factory, Logger};
    use openpilot_params::Params;
    use std::{
        ffi::OsString,
        os::unix::process::ExitStatusExt,
        process::ExitStatus,
        sync::atomic::AtomicUsize,
    };
    use tempfile::TempDir;

    struct FakeClock {
        wall_nanos: u64,
        monotonic_seq: Vec<u64>,
        monotonic_idx: AtomicUsize,
        sleeps: AtomicUsize,
    }
    impl FakeClock {
        fn new(wall_secs: u64, monotonic_seq: Vec<u64>) -> Self {
            Self {
                wall_nanos: wall_secs * 1_000_000_000,
                monotonic_seq,
                monotonic_idx: AtomicUsize::new(0),
                sleeps: AtomicUsize::new(0),
            }
        }
    }
    impl Clock for FakeClock {
        fn wall_nanos(&self) -> Result<u64, Error> {
            Ok(self.wall_nanos)
        }
        fn monotonic(&self) -> Result<u64, Error> {
            let idx = self.monotonic_idx.fetch_add(1, Ordering::Relaxed);
            Ok(*self
                .monotonic_seq
                .get(idx)
                .or_else(|| self.monotonic_seq.last())
                .expect("nonempty monotonic sequence"))
        }
        fn local(&self, epoch: f64) -> Result<NaiveDateTime, Error> {
            Ok(clock::datetime(epoch)?.naive_utc())
        }
        fn sleep(&self, _duration: Duration, _stop: &AtomicBool) {
            self.sleeps.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[derive(Default)]
    struct RecordingCommands {
        calls: Vec<Vec<OsString>>,
    }
    impl Commands for RecordingCommands {
        fn replace_zone(&mut self, zone: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
            self.calls.push(vec![zone.into(), dest.into()]);
            let tmp = dest.with_extension("tmp");
            std::fs::copy(zone, &tmp)?;
            std::fs::rename(tmp, dest)
        }
        fn run(&mut self, args: &[OsString]) -> Result<ExitStatus, std::io::Error> {
            self.calls.push(args.to_vec());
            Ok(ExitStatus::from_raw(0))
        }
    }

    fn test_fixture(zones: &[&str]) -> Result<(TempDir, Params, Logger, timezone::Paths), Error> {
        let dir = TempDir::new()?;
        let zoneinfo = dir.path().join("zoneinfo");
        for zone in zones {
            let path = zoneinfo.join(zone);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, format!("TZif2{zone}"))?;
        }
        std::fs::create_dir(dir.path().join("etc"))?;
        let paths = timezone::Paths {
            localtime: dir.path().join("etc/localtime"),
            zoneinfo,
            systemd: dir.path().join("missing-systemd"),
        };
        let params = Params::open(&dir.path().join("params"), "test")?;
        let logger = Factory::new(format!("ipc://{}/log.sock", dir.path().display()))?.logger();
        Ok((dir, params, logger, paths))
    }

    #[test]
    fn loss_rejects_delayed_fixes_and_a_future_stamp_cannot_block_recovery() {
        let mut clock = State::default();
        let fix = |stamp, has_fix| wire::Gps {
            updated: true,
            log_mono_time: stamp,
            has_fix,
            longitude: 0.,
            unix_timestamp_millis: 1_800_000_000_000,
        };
        assert!(clock.accept_update(fix(10, true), 10));
        assert!(!clock.accept_update(fix(20, false), 20));
        for stamp in [10, 15, 20, 9999] {
            assert!(!clock.accept_update(fix(stamp, true), 21));
        }
        assert!(clock.accept_update(fix(22, true), 22));
    }

    #[test]
    fn step_rejects_stale_fix_after_slow_timezone_lookup() -> Result<(), Error> {
        let (_dir, params, mut logger, paths) = test_fixture(&["Etc/GMT-9"])?;
        let mut commands = RecordingCommands::default();
        let internet = Internet {
            endpoint: String::new(),
            timeout: Duration::from_millis(100),
        };
        // Monotonic clock is fresh (0.5 s old) before lookup, then advances past 2.0 s
        // by the time internet lookup returns None.
        let clock = FakeClock::new(
            1_760_000_060,
            vec![
                40_500_000_000,
                40_500_000_000,
                40_500_000_000,
                42_500_000_000,
                42_500_000_000,
            ],
        );
        let gps = wire::Gps {
            updated: true,
            log_mono_time: 40_000_000_000,
            has_fix: true,
            longitude: 135.0,
            unix_timestamp_millis: 1_760_000_000_000,
        };
        let stop = AtomicBool::new(false);
        let mut state = State::default();
        let applied = {
            let mut host = Host {
                clock: &clock,
                services: Services {
                    params: &params,
                    logger: &mut logger,
                    commands: &mut commands,
                    paths: &paths,
                },
                internet: &internet,
            };
            state.step(gps, &mut host, &stop)?
        };
        assert!(!applied);
        assert_eq!(state.last_timezone_attempt, 40_500_000_000);
        assert!(commands.calls.is_empty());
        assert_eq!(params.get("TimezoneName")?, None);
        assert_eq!(params.get("TimezoneSource")?, None);
        assert_eq!(clock.sleeps.load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[test]
    fn set_time_skips_under_ten_seconds_and_runs_at_or_above_ten_seconds() -> Result<(), Error> {
        let (_dir, params, mut logger, paths) = test_fixture(&[])?;
        let mut commands = RecordingCommands::default();
        let clock = FakeClock::new(1_760_000_000, vec![1]);
        {
            let mut services = Services {
                params: &params,
                logger: &mut logger,
                commands: &mut commands,
                paths: &paths,
            };
            crate::set_time(1_760_000_009.9, &clock, &mut services)?;
            crate::set_time(1_759_999_990.1, &clock, &mut services)?;
        }
        assert!(commands.calls.is_empty());

        {
            let mut services = Services {
                params: &params,
                logger: &mut logger,
                commands: &mut commands,
                paths: &paths,
            };
            crate::set_time(1_760_000_010.5, &clock, &mut services)?;
        }
        assert_eq!(
            commands.calls,
            vec![vec![
                OsString::from("date"),
                OsString::from("-s"),
                OsString::from("@1760000010"),
            ]]
        );
        Ok(())
    }

    #[test]
    fn step_rejects_dates_outside_min_and_max_bounds() -> Result<(), Error> {
        let (_dir, params, mut logger, paths) = test_fixture(&[])?;
        params.put("TimezoneSource", b"wifi")?;
        let mut commands = RecordingCommands::default();
        let internet = Internet {
            endpoint: String::new(),
            timeout: Duration::from_millis(100),
        };
        let clock = FakeClock::new(1_760_000_060, vec![10_000_000_000]);
        let stop = AtomicBool::new(false);

        // Before min_date (2025-02-21T00:00:00Z = 1_740_096_000) and after MAX_DATE (2035-01-01T00:00:00Z = 2_051_222_400).
        for out_of_range_ms in [1_740_095_999_000_i64, 2_051_222_401_000_i64] {
            let mut state = State::default();
            let gps = wire::Gps {
                updated: true,
                log_mono_time: 10_000_000_000,
                has_fix: true,
                longitude: 0.0,
                unix_timestamp_millis: out_of_range_ms,
            };
            let applied = {
                let mut host = Host {
                    clock: &clock,
                    services: Services {
                        params: &params,
                        logger: &mut logger,
                        commands: &mut commands,
                        paths: &paths,
                    },
                    internet: &internet,
                };
                state.step(gps, &mut host, &stop)?
            };
            assert!(!applied);
        }
        assert!(commands.calls.is_empty());
        assert_eq!(clock.sleeps.load(Ordering::Relaxed), 0);

        let mut state = State::default();
        let in_range = wire::Gps {
            updated: true,
            log_mono_time: 10_000_000_000,
            has_fix: true,
            longitude: 0.0,
            unix_timestamp_millis: 1_760_000_000_000,
        };
        let applied = {
            let mut host = Host {
                clock: &clock,
                services: Services {
                    params: &params,
                    logger: &mut logger,
                    commands: &mut commands,
                    paths: &paths,
                },
                internet: &internet,
            };
            state.step(in_range, &mut host, &stop)?
        };
        assert!(applied);
        assert_eq!(
            commands.calls,
            vec![vec![
                OsString::from("date"),
                OsString::from("-s"),
                OsString::from("@1760000000"),
            ]]
        );
        assert_eq!(clock.sleeps.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn startup_migrates_legacy_zone_and_tolerates_invalid_link() -> Result<(), Error> {
        let (_dir, params, mut logger, paths) = test_fixture(&["UTC"])?;
        let mut commands = RecordingCommands::default();
        let mut services = Services {
            params: &params,
            logger: &mut logger,
            commands: &mut commands,
            paths: &paths,
        };
        std::os::unix::fs::symlink(paths.zoneinfo.join("UTC"), &paths.localtime)?;
        timezone::migrate(&mut services)?;
        assert!(!paths.localtime.is_symlink());
        assert_eq!(std::fs::read(&paths.localtime)?, b"TZif2UTC");
        std::fs::remove_file(&paths.localtime)?;
        std::os::unix::fs::symlink(paths.zoneinfo.join("Missing"), &paths.localtime)?;
        timezone::migrate(&mut services)?;
        assert!(paths.localtime.is_symlink());
        assert_eq!(params.get("TimezoneSource")?, None);
        assert_eq!(commands.calls.len(), 1);
        Ok(())
    }

    #[test]
    fn timezone_apply_enforces_priority_and_blocks_downgrades() -> Result<(), Error> {
        let (_dir, params, mut logger, paths) =
            test_fixture(&["Etc/GMT-9", "Asia/Seoul", "UTC"])?;
        let mut commands = RecordingCommands::default();

        let mut apply_case = |zone: &str, source: &str| -> Result<bool, Error> {
            let mut services = Services {
                params: &params,
                logger: &mut logger,
                commands: &mut commands,
                paths: &paths,
            };
            timezone::apply(zone, source, &mut services)
        };

        assert!(apply_case("Etc/GMT-9", "gps")?);
        assert_eq!(params.get("TimezoneName")?.as_deref(), Some(b"Etc/GMT-9".as_slice()));
        assert_eq!(params.get("TimezoneSource")?.as_deref(), Some(b"gps".as_slice()));

        assert!(apply_case("Asia/Seoul", "wifi")?);
        assert_eq!(params.get("TimezoneName")?.as_deref(), Some(b"Asia/Seoul".as_slice()));
        assert_eq!(params.get("TimezoneSource")?.as_deref(), Some(b"wifi".as_slice()));

        assert!(!apply_case("Etc/GMT-9", "gps")?);
        assert_eq!(params.get("TimezoneName")?.as_deref(), Some(b"Asia/Seoul".as_slice()));
        assert_eq!(params.get("TimezoneSource")?.as_deref(), Some(b"wifi".as_slice()));

        assert!(apply_case("UTC", "app")?);
        assert_eq!(params.get("TimezoneName")?.as_deref(), Some(b"UTC".as_slice()));
        assert_eq!(params.get("TimezoneSource")?.as_deref(), Some(b"app".as_slice()));

        assert!(!apply_case("Asia/Seoul", "wifi")?);
        assert!(!apply_case("Etc/GMT-9", "gps")?);
        assert_eq!(params.get("TimezoneName")?.as_deref(), Some(b"UTC".as_slice()));
        assert_eq!(params.get("TimezoneSource")?.as_deref(), Some(b"app".as_slice()));

        assert!(apply_case("Asia/Seoul", "app")?);
        assert_eq!(params.get("TimezoneName")?.as_deref(), Some(b"Asia/Seoul".as_slice()));
        assert_eq!(params.get("TimezoneSource")?.as_deref(), Some(b"app".as_slice()));

        assert!(!apply_case("Mars/Olympus", "app")?);
        assert_eq!(params.get("TimezoneName")?.as_deref(), Some(b"Asia/Seoul".as_slice()));
        // Each successful change replaces the file once. Blocked sources never write.
        assert_eq!(commands.calls.len(), 4);
        assert_eq!(std::fs::read(&paths.localtime)?, b"TZif2Asia/Seoul");
        assert!(!paths.localtime.is_symlink());
        Ok(())
    }
}
