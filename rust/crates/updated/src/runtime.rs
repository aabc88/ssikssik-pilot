use crate::{
    common,
    process::args,
    report,
    signals::{UserRequest, Wake},
    updater::Updater,
    Error,
};
use openpilot_logging::{
    log_site,
    record::{Level, Record},
};
use std::{
    fs::{File, OpenOptions},
    time::Duration,
};

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct Cycle {
    pub wait_seconds: u64,
    pub warmup: bool,
    pub failed_count: u64,
}
pub struct LoopState {
    pub first_run: bool,
    pub failed_count: u64,
}
impl Default for LoopState {
    fn default() -> Self {
        Self {
            first_run: true,
            failed_count: 0,
        }
    }
}
fn check_delay(failed_count: u64) -> u64 {
    if failed_count == 0 {
        return 5400;
    }
    (300_u64 << (failed_count - 1).min(5)).min(5400)
}
impl LoopState {
    pub fn cycle(&mut self, updater: &mut Updater<'_>, wake: &Wake) -> Result<Cycle, Error> {
        let request_snapshot = wake.take_cycle_request()?;
        let request = request_snapshot.request();
        if !updater.params.updates_allowed()? {
            // Never queue an onroad request for the next offroad transition.
            wake.clear_request_if_unchanged(request_snapshot)?;
            return Ok(Cycle {
                wait_seconds: 60,
                warmup: false,
                failed_count: self.failed_count,
            });
        }
        let attempt = (|| -> Result<bool, Error> {
            updater.init_overlay()?;
            updater.set_params(false, self.failed_count, None)?;
            if !openpilot_timed::clock::valid(
                updater.context.clock,
                &updater.context.paths.system("/lib/systemd/systemd"),
            )? || self.first_run
            {
                self.first_run = false;
                return Ok(true);
            }
            updater.params.put("UpdaterState", b"checking...")?;
            updater.check_for_update()?;
            // Periodic checks and SIGUSR1 are metadata only, regardless of
            // network metering or the age of the last successful download.
            if request == UserRequest::Fetch
                && updater.params.updates_allowed()?
                && updater.fetch_update()?
            {
                updater
                    .params
                    .put_date("UpdaterLastFetchTime", updater.context.now()?)?;
            }
            self.failed_count = 0;
            Ok(false)
        })();
        let storage_short = matches!(attempt, Err(Error::Storage { .. }));
        let failure = match attempt {
            Ok(true) => {
                return Ok(Cycle {
                    wait_seconds: 60,
                    warmup: true,
                    failed_count: self.failed_count,
                })
            }
            Ok(false) => None,
            Err(Error::Interrupted) => {
                if wake.stopped() {
                    // Discard incomplete packs when the disposable overlay is rebuilt.
                    common::unlink_missing_ok(&updater.context.paths.overlay_init())?;
                    return Err(Error::Interrupted);
                }
                // Offroad -> onroad (or DisableUpdates) interrupted the transfer;
                // stay alive without incrementing failure count, deleting .overlay_init,
                // reporting an exception, or triggering backoff.
                let _ = updater.params.put("UpdaterState", b"idle");
                let _ = updater.set_params(false, self.failed_count, None);
                wake.clear_request_if_unchanged(request_snapshot)?;
                return Ok(Cycle {
                    wait_seconds: 60,
                    warmup: false,
                    failed_count: self.failed_count,
                });
            }
            Err(error) => {
                self.failed_count = self.failed_count.saturating_add(1);
                let text = match &error {
                    Error::Command {
                        command,
                        code,
                        output,
                    } => {
                        report::event(
                            updater.context.logger,
                            "update process failed",
                            serde_json::json!({"cmd":command,"output":output,"returncode":code}),
                        )?;
                        format!("command failed: {}\n{output}", python_arguments(command))
                    }
                    Error::Storage { .. } => {
                        report::info(updater.context.logger, &error.to_string())?;
                        error.to_string()
                    }
                    _ => {
                        report::exception(
                            updater.context.logger,
                            "uncaught updated exception, shouldn't happen",
                            &error,
                        )?;
                        error.to_string()
                    }
                };
                common::unlink_missing_ok(&updater.context.paths.overlay_init())?;
                Some(text)
            }
        };
        let params_result = (|| {
            updater.params.put("UpdaterState", b"idle")?;
            updater.set_params(
                self.failed_count == 0,
                self.failed_count,
                failure.as_deref(),
            )
        })();
        if let Err(error) = params_result {
            if matches!(error, Error::Interrupted) {
                return Err(error);
            }
            report::exception(
                updater.context.logger,
                "uncaught updated exception while setting params, shouldn't happen",
                &error,
            )?;
        }
        wake.clear_request_if_unchanged(request_snapshot)?;
        Ok(Cycle {
            wait_seconds: if storage_short {
                5400
            } else {
                check_delay(self.failed_count)
            },
            warmup: false,
            failed_count: self.failed_count,
        })
    }
}
fn python_arguments(args: &[String]) -> String {
    format!(
        "[{}]",
        args.iter()
            .map(|arg| {
                let quote = if arg.contains('\'') && !arg.contains('"') {
                    '"'
                } else {
                    '\''
                };
                format!(
                    "{quote}{}{quote}",
                    arg.replace('\\', "\\\\")
                        .replace(quote, &format!("\\{quote}"))
                        .replace('\n', "\\n")
                        .replace('\r', "\\r")
                        .replace('\t', "\\t")
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    )
}
pub fn acquire_lock(updater: &mut Updater<'_>) -> Result<Option<File>, Error> {
    if updater.params.boolean("DisableUpdates")? {
        updater.context.logger.emit(
            log_site!(),
            Record::text(
                Level::Warning,
                "updates are disabled by the DisableUpdates param".into(),
            ),
        )?;
        return Ok(None);
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&updater.context.paths.lock)?;
    lock.try_lock()
        .map_err(|_| Error::Contract("couldn't get overlay lock; is another instance running?"))?;
    Ok(Some(lock))
}
pub fn run(updater: &mut Updater<'_>, wake: &Wake, cycles: Option<u64>) -> Result<(), Error> {
    let Some(_lock) = acquire_lock(updater)? else {
        return Ok(());
    };
    updater.context.commands.run(
        &args(&[
            "ionice",
            "-c",
            "2",
            "-n",
            "7",
            "-p",
            &std::process::id().to_string(),
        ]),
        None,
    )?;
    if updater.context.paths.staging.join("old_openpilot").is_dir() {
        report::event(
            updater.context.logger,
            "update installed",
            serde_json::json!({}),
        )?;
    }
    if updater.params.date("InstallDate")?.is_none() {
        updater
            .params
            .put_date("InstallDate", updater.context.now()?)?;
    }
    if common::read_standalone_ready(&updater.context.paths.finalized()).is_none() {
        common::set_consistent_flag(
            updater.context.paths,
            &updater.context.paths.finalized(),
            false,
        )?;
    }
    updater.params.put("UpdaterState", b"idle")?;
    let mut state = LoopState::default();
    let mut count = 0;
    while !wake.stopped() {
        let cycle = match state.cycle(updater, wake) {
            Ok(cycle) => cycle,
            Err(Error::Interrupted) => break,
            Err(error) => return Err(error),
        };
        count += 1;
        if cycles.is_some_and(|limit| count >= limit) {
            break;
        }
        wake.sleep(Duration::from_secs(cycle.wait_seconds))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        common::test_support::{
            test_env, write_ready_marker, FakeAgnos, FakeClock, FakeCommands, FakeHardware,
        },
        updater::Context,
    };
    use std::{
        fs,
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc,
        },
        time::Instant,
    };

    #[test]
    fn startup_preserves_overlay_consistent_when_standalone_ready_is_valid() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, params, mut logger) = test_env(temp.path());
        params.put_bool("IsOffroad", true).unwrap();
        params.put_bool("IsOnroad", false).unwrap();
        let old = "1".repeat(40);
        let new = "2".repeat(40);
        let finalized = paths.finalized();
        write_ready_marker(&finalized, &old, &new, "nonce42");
        common::set_consistent_flag(&paths, &finalized, true).unwrap();

        let finalized_path = finalized.clone();
        let old_clone = old.clone();
        let new_clone = new.clone();
        let mut commands = FakeCommands::new(move |argv, cwd| {
            let is_finalized = cwd == Some(finalized_path.as_path());
            match argv {
                [g, r, h] if g == "git" && r == "rev-parse" && h == "HEAD" => Ok(format!(
                    "{}\n",
                    if is_finalized { &new_clone } else { &old_clone }
                )),
                [g, r, a, h]
                    if g == "git" && r == "rev-parse" && a == "--abbrev-ref" && h == "HEAD" =>
                {
                    Ok("main\n".into())
                }
                [g, s, ..] if g == "git" && s == "show" => Ok("1770000000\n".into()),
                _ => Ok(String::new()),
            }
        });
        let hardware = FakeHardware::new("mici", Some("20.8"));
        let clock = FakeClock::default();
        let mut agnos = FakeAgnos::default();
        let wake = Wake::default();
        let mut updater = Updater::new(
            params,
            Context {
                paths: &paths,
                commands: &mut commands,
                hardware: &hardware,
                agnos: &mut agnos,
                clock: &clock,
                logger: &mut logger,
                is_agnos: false,
            },
        );
        run(&mut updater, &wake, Some(1)).unwrap();
        assert!(common::get_consistent_flag(&finalized));
        assert!(finalized.join(".runtime-update-ready.json").is_file());
        assert!(updater.params.boolean("UpdateAvailable").unwrap());
    }

    #[test]
    fn startup_clears_overlay_consistent_when_standalone_ready_missing_or_corrupt() {
        for corrupt_marker in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let (paths, params, mut logger) = test_env(temp.path());
            params.put_bool("IsOffroad", true).unwrap();
            params.put_bool("IsOnroad", false).unwrap();
            let finalized = paths.finalized();
            fs::create_dir_all(&finalized).unwrap();
            common::set_consistent_flag(&paths, &finalized, true).unwrap();
            if corrupt_marker {
                fs::write(finalized.join(".runtime-update-ready.json"), b"{corrupt").unwrap();
            }

            let hash = "1".repeat(40);
            let mut commands = FakeCommands::new(move |argv, _| match argv {
                [g, r, h] if g == "git" && r == "rev-parse" && h == "HEAD" => {
                    Ok(format!("{hash}\n"))
                }
                [g, r, a, h]
                    if g == "git" && r == "rev-parse" && a == "--abbrev-ref" && h == "HEAD" =>
                {
                    Ok("main\n".into())
                }
                [g, s, ..] if g == "git" && s == "show" => Ok("1770000000\n".into()),
                _ => Ok(String::new()),
            });
            let hardware = FakeHardware::new("mici", Some("20.8"));
            let clock = FakeClock::default();
            let mut agnos = FakeAgnos::default();
            let wake = Wake::default();
            let mut updater = Updater::new(
                params,
                Context {
                    paths: &paths,
                    commands: &mut commands,
                    hardware: &hardware,
                    agnos: &mut agnos,
                    clock: &clock,
                    logger: &mut logger,
                    is_agnos: false,
                },
            );
            run(&mut updater, &wake, Some(1)).unwrap();
            assert!(!common::get_consistent_flag(&finalized));
            assert!(!updater.params.boolean("UpdateAvailable").unwrap());
        }
    }

    #[test]
    fn failed_checks_back_off_to_the_normal_interval() {
        assert_eq!(
            [0, 1, 2, 3, 4, 5, 6, u64::MAX].map(check_delay),
            [5400, 300, 600, 1200, 2400, 4800, 5400, 5400]
        );
    }

    #[test]
    fn cycle_preserves_mid_cycle_sighup_and_fetches_on_next_cycle() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, params, mut logger) = test_env(temp.path());
        params.put_bool("IsOffroad", true).unwrap();
        params.put_bool("IsOnroad", false).unwrap();
        fs::create_dir_all(paths.base.join("rust")).unwrap();
        fs::write(paths.base.join("rust/runtime-manifest.json"), b"{}").unwrap();

        let old = "1".repeat(40);
        let new = "2".repeat(40);
        let wake = Arc::new(Wake::default());
        let wake_for_cmd = Arc::clone(&wake);
        let sent_mid_cycle = Arc::new(AtomicBool::new(false));
        let sent_flag = Arc::clone(&sent_mid_cycle);
        let fetch_count = Arc::new(AtomicUsize::new(0));
        let fetch_counter = Arc::clone(&fetch_count);
        let old_clone = old.clone();
        let new_clone = new.clone();
        let mut commands = FakeCommands::new(move |argv, _| match argv {
            [g, l, h, o] if g == "git" && l == "ls-remote" && h == "--heads" && o == "origin" => {
                if !sent_flag.swap(true, Ordering::SeqCst) {
                    wake_for_cmd.send(UserRequest::Fetch).unwrap();
                }
                Ok(format!("{new_clone}\trefs/heads/main\n"))
            }
            [g, f, ..] if g == "git" && f == "fetch" => {
                fetch_counter.fetch_add(1, Ordering::SeqCst);
                Ok(String::new())
            }
            [g, r, h] if g == "git" && r == "rev-parse" && h == "HEAD" => {
                Ok(format!("{old_clone}\n"))
            }
            [g, r, v, h]
                if g == "git" && r == "rev-parse" && v == "--verify" && h == "HEAD^{commit}" =>
            {
                Ok(format!("{new_clone}\n"))
            }
            [g, r, a, h]
                if g == "git" && r == "rev-parse" && a == "--abbrev-ref" && h == "HEAD" =>
            {
                Ok("main\n".into())
            }
            [g, s, ..] if g == "git" && s == "show" => Ok("1770000000\n".into()),
            _ => Ok(String::new()),
        });
        let hardware = FakeHardware::new("mici", Some("20.8"));
        let clock = FakeClock::default();
        let mut agnos = FakeAgnos::default();
        let mut updater = Updater::new(
            params,
            Context {
                paths: &paths,
                commands: &mut commands,
                hardware: &hardware,
                agnos: &mut agnos,
                clock: &clock,
                logger: &mut logger,
                is_agnos: false,
            },
        );
        let mut state = LoopState {
            first_run: false,
            failed_count: 0,
        };

        // First cycle snapshots UserRequest::None, skips fetch even offroad,
        // and must NOT wipe the mid-cycle UserRequest::Fetch.
        let first = state.cycle(&mut updater, &wake).unwrap();
        assert!(!first.warmup);
        assert_eq!(first.failed_count, 0);
        assert!(sent_mid_cycle.load(Ordering::SeqCst));
        assert_eq!(fetch_count.load(Ordering::SeqCst), 0);
        assert_eq!(wake.request().unwrap(), UserRequest::Fetch);
        let started = Instant::now();
        wake.sleep(Duration::from_secs(30)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));

        // Second cycle observes the preserved Fetch request and runs git fetch + stage-update.
        let second = state.cycle(&mut updater, &wake).unwrap();
        assert!(!second.warmup);
        assert_eq!(second.failed_count, 0);
        assert_eq!(fetch_count.load(Ordering::SeqCst), 1);
        assert_eq!(wake.request().unwrap(), UserRequest::None);
        updater.params.remove("UpdaterLastFetchTime").unwrap();
        updater.params.remove("IsOnroad").unwrap();
        wake.send(UserRequest::Fetch).unwrap();
        state.cycle(&mut updater, &wake).unwrap();
        assert_eq!(fetch_count.load(Ordering::SeqCst), 1);
        assert_eq!(wake.request().unwrap(), UserRequest::None);
        for (offroad, onroad, disabled, request) in [
            (true, false, false, UserRequest::None),
            (true, false, false, UserRequest::Check),
            (false, false, false, UserRequest::Fetch),
            (true, true, false, UserRequest::Fetch),
            (true, false, true, UserRequest::Fetch),
            (true, false, false, UserRequest::None),
        ] {
            updater.params.put_bool("IsOffroad", offroad).unwrap();
            updater.params.put_bool("IsOnroad", onroad).unwrap();
            updater.params.put_bool("DisableUpdates", disabled).unwrap();
            wake.send(request).unwrap();
            let result = state.cycle(&mut updater, &wake).unwrap();
            assert_eq!(result.failed_count, 0);
            assert_eq!(fetch_count.load(Ordering::SeqCst), 1);
            assert_eq!(wake.request().unwrap(), UserRequest::None);
            assert!(updater
                .params
                .date("UpdaterLastFetchTime")
                .unwrap()
                .is_none());
        }
        drop(updater);
        assert!(commands
            .calls
            .iter()
            .any(|(argv, _)| argv.iter().any(|arg| arg == "--stage-update")));
    }

    #[test]
    fn onroad_interrupt_preserves_overlay_and_skips_failure_backoff_and_fetch_time() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, params, mut logger) = test_env(temp.path());
        params.put_bool("IsOffroad", true).unwrap();
        params.put_bool("IsOnroad", false).unwrap();
        fs::create_dir_all(&paths.base).unwrap();
        let overlay_init = paths.overlay_init();
        fs::write(&overlay_init, b"init").unwrap();

        let wake = Wake::default();
        wake.send(UserRequest::Fetch).unwrap();
        let mut commands = FakeCommands::new(|argv, _| match argv {
            [g, l, ..] if g == "git" && l == "ls-remote" => Err(Error::Interrupted),
            [g, r, h] if g == "git" && r == "rev-parse" && h == "HEAD" => {
                Ok(format!("{}\n", "1".repeat(40)))
            }
            [g, r, a, h]
                if g == "git" && r == "rev-parse" && a == "--abbrev-ref" && h == "HEAD" =>
            {
                Ok("main\n".into())
            }
            [g, s, ..] if g == "git" && s == "show" => Ok("1770000000\n".into()),
            _ => Ok(String::new()),
        });
        let hardware = FakeHardware::new("mici", Some("20.8"));
        let clock = FakeClock::default();
        let mut agnos = FakeAgnos::default();
        let mut updater = Updater::new(
            params,
            Context {
                paths: &paths,
                commands: &mut commands,
                hardware: &hardware,
                agnos: &mut agnos,
                clock: &clock,
                logger: &mut logger,
                is_agnos: false,
            },
        );
        let mut state = LoopState {
            first_run: false,
            failed_count: 0,
        };
        let cycle = state.cycle(&mut updater, &wake).unwrap();
        assert_eq!(cycle.wait_seconds, 60);
        assert_eq!(cycle.failed_count, 0);
        assert_eq!(state.failed_count, 0);
        assert!(overlay_init.is_file());
        assert!(updater
            .params
            .text("LastUpdateException", updater.context.logger)
            .unwrap()
            .is_none());
        assert!(updater
            .params
            .date("UpdaterLastFetchTime")
            .unwrap()
            .is_none());
        assert_eq!(wake.request().unwrap(), UserRequest::None);
    }

    #[test]
    fn skipped_prebuilt_fetch_does_not_bump_last_fetch_time() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, params, mut logger) = test_env(temp.path());
        params.put_bool("IsOffroad", true).unwrap();
        params.put_bool("IsOnroad", false).unwrap();
        fs::create_dir_all(paths.base.join("rust/bin")).unwrap();
        fs::write(paths.base.join("rust/runtime-manifest.json"), b"{}\n").unwrap();
        fs::write(paths.base.join("rust/bin/openpilot-runtime-install"), b"").unwrap();
        fs::create_dir_all(paths.merged()).unwrap();

        let c1 = "1".repeat(40);
        let c2 = "2".repeat(40);
        let c1_clone = c1.clone();
        let c2_clone = c2.clone();
        let mut commands = FakeCommands::new(move |argv, _| {
            if argv.iter().any(|a| a == "--resolve-prebuilt") {
                return Ok(String::new());
            }
            if argv.iter().any(|a| a == "--check-prebuilt") {
                return Ok(format!("{c2_clone}\n"));
            }
            if argv == ["git", "ls-remote", "--heads", "origin"] {
                return Ok(format!("{c2_clone}\trefs/heads/main\n"));
            }
            if argv == ["git", "rev-parse", "--abbrev-ref", "HEAD"] {
                return Ok("main\n".into());
            }
            if argv == ["git", "rev-parse", "HEAD"] {
                return Ok(format!("{c1_clone}\n"));
            }
            if argv == ["git", "rev-parse", "--verify", "FETCH_HEAD^{commit}"] {
                return Ok(format!("{c2_clone}\n"));
            }
            if argv.first().map(String::as_str) == Some("git")
                && argv.get(1).map(String::as_str) == Some("show")
            {
                return Ok("1770000000\n".into());
            }
            Ok(String::new())
        });
        let hardware = FakeHardware::new("mici", Some("20.8"));
        let clock = FakeClock::default();
        let mut agnos = FakeAgnos::default();
        let wake = Wake::default();
        wake.send(UserRequest::Fetch).unwrap();
        let mut updater = Updater::new(
            params,
            Context {
                paths: &paths,
                commands: &mut commands,
                hardware: &hardware,
                agnos: &mut agnos,
                clock: &clock,
                logger: &mut logger,
                is_agnos: false,
            },
        );
        let mut state = LoopState {
            first_run: false,
            failed_count: 0,
        };
        let cycle = state.cycle(&mut updater, &wake).unwrap();
        assert_eq!(cycle.failed_count, 0);
        assert!(updater
            .params
            .date("UpdaterLastFetchTime")
            .unwrap()
            .is_none());
    }
}
