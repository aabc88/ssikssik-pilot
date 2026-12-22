use crate::{
    parameters::{write_onroad, Parameters},
    Error,
};
use openpilot_process_supervision::ProcessState;

#[derive(Clone, Copy, Debug, Default)]
pub struct Input {
    pub started: bool,
    pub ignition: bool,
    pub not_car: bool,
    pub device_checks: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitAction {
    Uninstall,
    Reboot,
    Shutdown,
}

pub trait Runtime {
    fn start(&mut self) -> Result<(), Error>;
    fn cleanup_finished(&mut self) -> Result<(), Error>;
    fn poll(&mut self) -> Result<Input, Error>;
    fn initial_not_car(&self) -> Result<bool, Error>;
    fn stop_monitoring(&mut self) -> Result<(), Error>;
    fn memory_params_root(&self) -> &std::path::Path {
        std::path::Path::new(crate::parameters::DEFAULT_MEMORY_PARAMS_ROOT)
    }
    fn xiaoge_ready(&mut self, started: bool, controls_ready: bool) -> Result<bool, Error>;
    fn ensure_running(
        &mut self,
        started: bool,
        not_car: bool,
        ignore: &[String],
    ) -> Result<(), Error>;
    fn states(&mut self) -> Result<Vec<ProcessState>, Error>;
    fn publish(&mut self, states: &[ProcessState]) -> Result<(), Error>;
    fn watchdog(&mut self) -> Result<(), Error>;
    fn timestamp(&mut self) -> String;
    fn log_running(&mut self, states: &[ProcessState], print: bool) -> Result<(), Error>;
    fn warning(&mut self, message: &str) -> Result<(), Error>;
    fn stop(&mut self, block: bool) -> Result<(), Error>;
    fn capture_exception(&mut self, error: &Error) -> Result<(), Error>;
    fn exit(&mut self, action: ExitAction) -> Result<(), Error>;
}
#[derive(Default)]
pub struct Environment {
    pub no_board: bool,
    pub block: String,
    pub prepare_only: bool,
}
impl Environment {
    pub fn capture() -> Self {
        Self {
            no_board: std::env::var_os("NOBOARD").is_some(),
            block: std::env::var("BLOCK").unwrap_or_default(),
            prepare_only: std::env::var_os("PREPAREONLY").is_some(),
        }
    }
}

pub fn ignore_list(params: &impl Parameters, env: &Environment) -> Result<Vec<String>, Error> {
    let mut ignore = Vec::new();
    let dongle = params.get("DongleId")?;
    if dongle
        .as_deref()
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .is_none_or(|value| {
            value == openpilot_registration::UNREGISTERED_DONGLE_ID || value.is_empty()
        })
    {
        ignore.extend(["manage_athenad".into(), "uploader".into()]);
    }
    if env.no_board {
        ignore.push("pandad".into());
    }
    ignore.extend(
        env.block
            .split(',')
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
    );
    if params.boolean("HardwareC3xLite")? {
        // C3X Lite has no microphone or speaker. carrot also leaves loggerd
        // out here, which left Lite drives without rlog/qlog for problem
        // reports; loggerd itself records no audio on Lite (it never waits
        // for audio that cannot come), so it runs.
        ignore.extend(["micd".into(), "soundd".into()]);
        params.put_bool("RecordAudio", false)?;
    }
    Ok(ignore)
}

pub fn manager_thread(
    params: &impl Parameters,
    runtime: &mut impl Runtime,
    env: &Environment,
) -> Result<(), Error> {
    runtime.start()?;
    let ignore = ignore_list(params, env)?;
    write_onroad(params, false)?;
    runtime.ensure_running(false, runtime.initial_not_car()?, &ignore)?;
    let mut started_prev = false;
    let mut ignition_prev = false;
    let mut print_timer = 0;
    loop {
        let input = runtime.poll()?;
        if input.started && !started_prev {
            params.clear(openpilot_params::CLEAR_ON_ONROAD_TRANSITION)?;
        } else if !input.started && started_prev {
            params.clear(openpilot_params::CLEAR_ON_OFFROAD_TRANSITION)?;
            crate::parameters::remove_temporary_nav_destination(runtime.memory_params_root())?;
        }
        if input.ignition && !ignition_prev {
            // Drain the old monitor's asynchronous session-disable writes first.
            runtime.stop_monitoring()?;
            params.clear(openpilot_params::CLEAR_ON_IGNITION_ON)?;
            crate::parameters::configure_dongle_monitoring_session(params)?;
        }
        if input.started != started_prev {
            write_onroad(params, input.started)?;
        }
        started_prev = input.started;
        ignition_prev = input.ignition;
        let ready = runtime.xiaoge_ready(input.started, params.boolean("ControlsReady")?)?;
        let mut not_run = ignore.clone();
        if !ready {
            not_run.push("xiaoge_data".into());
        }
        runtime.ensure_running(input.started, input.not_car, &not_run)?;
        // State production and transport remain one native operation. Diagnostics do
        // not affect transition state and print every tenth iteration.
        let states = runtime.states()?;
        print_timer = (print_timer + 1) % 10;
        runtime.log_running(&states, print_timer == 0)?;
        runtime.publish(&states)?;
        if input.device_checks {
            // Source explicitly catches every watchdog write exception.
            match runtime.watchdog() {
                Ok(()) | Err(_) => {}
            }
        }
        let mut shutdown = false;
        for key in ["DoUninstall", "DoShutdown", "DoReboot"] {
            if params.boolean(key)? {
                shutdown = true;
                params.put(
                    "LastManagerExitReason",
                    format!("{key} {}", runtime.timestamp()).as_bytes(),
                )?;
                runtime.warning(&format!("Shutting down manager - {key} set"))?;
            }
        }
        if shutdown {
            return Ok(());
        }
    }
}

pub fn run(
    params: &impl Parameters,
    runtime: &mut impl Runtime,
    env: &Environment,
) -> Result<(), Error> {
    if env.prepare_only {
        return Ok(());
    }
    let mut capture_error = None;
    let manager_error = match manager_thread(params, runtime, env) {
        Ok(()) => None,
        Err(Error::Interrupted) => Some(Error::Interrupted),
        Err(error) => {
            if let Err(err) = runtime.capture_exception(&error) {
                eprintln!("manager capture_exception failed: {err}");
                capture_error = Some(err);
            }
            Some(error)
        }
    };
    // Source cleanup is two complete ordered passes, including disabled entries.
    let mut cleanup_error = None;
    for result in [
        runtime.stop(false),
        runtime.stop(true),
        runtime.cleanup_finished(),
    ] {
        if let Err(err) = result {
            eprintln!("manager cleanup failed: {err}");
            if cleanup_error.is_none() {
                cleanup_error = Some(err);
            }
        }
    }
    if matches!(manager_error, Some(Error::Interrupted)) {
        return Err(Error::Interrupted);
    }
    let action = if params.boolean("DoUninstall")? {
        Some(ExitAction::Uninstall)
    } else if params.boolean("DoReboot")? {
        Some(ExitAction::Reboot)
    } else if params.boolean("DoShutdown")? {
        Some(ExitAction::Shutdown)
    } else {
        None
    };
    if let Some(action) = action {
        runtime.exit(action)?;
        return Ok(());
    }
    if let Some(error) = manager_error.or(cleanup_error).or(capture_error) {
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_params::Params;
    use std::{collections::VecDeque, path::PathBuf};

    struct FakeRuntime {
        params: Params,
        memory_root: PathBuf,
        polls: VecDeque<Input>,
        observed_temp_nav: Vec<Option<Vec<u8>>>,
    }

    impl Runtime for FakeRuntime {
        fn start(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn cleanup_finished(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn poll(&mut self) -> Result<Input, Error> {
            self.polls
                .pop_front()
                .ok_or(Error::Contract("unexpected extra poll"))
        }
        fn initial_not_car(&self) -> Result<bool, Error> {
            Ok(false)
        }
        fn stop_monitoring(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn memory_params_root(&self) -> &std::path::Path {
            &self.memory_root
        }
        fn xiaoge_ready(&mut self, _started: bool, _controls_ready: bool) -> Result<bool, Error> {
            Ok(false)
        }
        fn ensure_running(
            &mut self,
            _started: bool,
            _not_car: bool,
            _ignore: &[String],
        ) -> Result<(), Error> {
            let current = Params::for_runtime_at(&self.memory_root)?
                .get("NavDestinationTemporary")?;
            self.observed_temp_nav.push(current);
            if self.polls.is_empty() {
                self.params.put_bool("DoShutdown", true)?;
            }
            Ok(())
        }
        fn states(&mut self) -> Result<Vec<ProcessState>, Error> {
            Ok(Vec::new())
        }
        fn publish(&mut self, _states: &[ProcessState]) -> Result<(), Error> {
            Ok(())
        }
        fn watchdog(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn timestamp(&mut self) -> String {
            "2026-12-16 00:00:00.000000".into()
        }
        fn log_running(&mut self, _states: &[ProcessState], _print: bool) -> Result<(), Error> {
            Ok(())
        }
        fn warning(&mut self, _message: &str) -> Result<(), Error> {
            Ok(())
        }
        fn stop(&mut self, _block: bool) -> Result<(), Error> {
            Ok(())
        }
        fn capture_exception(&mut self, _error: &Error) -> Result<(), Error> {
            Ok(())
        }
        fn exit(&mut self, _action: ExitAction) -> Result<(), Error> {
            Ok(())
        }
    }

    #[test]
    fn offroad_transition_removes_temporary_nav_destination() {
        let root = tempfile::tempdir().unwrap();
        let params_root = root.path().join("params");
        let memory_root = root.path().join("memory_params");
        let params = Params::open(&params_root, "d").unwrap();
        let memory = Params::for_runtime_at(&memory_root).unwrap();
        let dest = br#"{"latitude":37.5,"longitude":127.0}"#.to_vec();
        memory.put("NavDestinationTemporary", &dest).unwrap();

        let mut runtime = FakeRuntime {
            params: params.clone(),
            memory_root: memory_root.clone(),
            polls: VecDeque::from([
                Input {
                    started: false,
                    ..Input::default()
                },
                Input {
                    started: true,
                    ..Input::default()
                },
                Input {
                    started: false,
                    ..Input::default()
                },
            ]),
            observed_temp_nav: Vec::new(),
        };

        manager_thread(&params, &mut runtime, &Environment::default()).unwrap();

        assert_eq!(
            runtime.observed_temp_nav,
            vec![
                Some(dest.clone()),
                Some(dest.clone()),
                Some(dest),
                None,
            ]
        );
        assert_eq!(
            Params::for_runtime_at(&memory_root)
                .unwrap()
                .get("NavDestinationTemporary")
                .unwrap(),
            None
        );
    }

    #[test]
    fn ignition_on_transition_applies_dongle_monitoring_session_policy() {
        for (dongle_id, auto_disabled) in [
            (Some("c12f3d0cc306ec8d"), true),
            (Some("e0c2c7a8e704c70d"), true),
            (Some("c12f3d0cc306ec8e"), false),
            (Some("UnregisteredDevice"), false),
            (None, false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let params_root = root.path().join("params");
            let memory_root = root.path().join("memory_params");
            let params = Params::open(&params_root, "d").unwrap();
            if let Some(id) = dongle_id {
                params.put("DongleId", id.as_bytes()).unwrap();
            }
            params.put("DriverMonitoringSessionDisabled", b"1").unwrap();

            let mut runtime = FakeRuntime {
                params: params.clone(),
                memory_root: memory_root.clone(),
                polls: VecDeque::from([
                    Input {
                        ignition: false,
                        ..Input::default()
                    },
                    Input {
                        ignition: true,
                        ..Input::default()
                    },
                ]),
                observed_temp_nav: Vec::new(),
            };

            manager_thread(&params, &mut runtime, &Environment::default()).unwrap();

            assert_eq!(
                Parameters::boolean(&params, "DriverMonitoringSessionDisabled").unwrap(),
                auto_disabled,
                "dongle_id={dongle_id:?}"
            );
        }
    }

    #[test]
    fn fatal_manager_thread_error_reports_stops_and_returns_err() {
        struct FailingRuntime {
            memory_root: PathBuf,
            captured: Vec<String>,
            stops: Vec<bool>,
            cleaned: bool,
            exited: bool,
        }
        impl Runtime for FailingRuntime {
            fn start(&mut self) -> Result<(), Error> {
                Err(Error::Unavailable("pandad".into()))
            }
            fn cleanup_finished(&mut self) -> Result<(), Error> {
                self.cleaned = true;
                Ok(())
            }
            fn poll(&mut self) -> Result<Input, Error> {
                unreachable!()
            }
            fn initial_not_car(&self) -> Result<bool, Error> {
                Ok(false)
            }
            fn stop_monitoring(&mut self) -> Result<(), Error> {
                Ok(())
            }
            fn memory_params_root(&self) -> &std::path::Path {
                &self.memory_root
            }
            fn xiaoge_ready(&mut self, _: bool, _: bool) -> Result<bool, Error> {
                Ok(false)
            }
            fn ensure_running(&mut self, _: bool, _: bool, _: &[String]) -> Result<(), Error> {
                Ok(())
            }
            fn states(&mut self) -> Result<Vec<ProcessState>, Error> {
                Ok(Vec::new())
            }
            fn publish(&mut self, _: &[ProcessState]) -> Result<(), Error> {
                Ok(())
            }
            fn watchdog(&mut self) -> Result<(), Error> {
                Ok(())
            }
            fn timestamp(&mut self) -> String {
                "2026-12-18 00:00:00.000000".into()
            }
            fn log_running(&mut self, _: &[ProcessState], _: bool) -> Result<(), Error> {
                Ok(())
            }
            fn warning(&mut self, _: &str) -> Result<(), Error> {
                Ok(())
            }
            fn stop(&mut self, block: bool) -> Result<(), Error> {
                self.stops.push(block);
                Ok(())
            }
            fn capture_exception(&mut self, error: &Error) -> Result<(), Error> {
                self.captured.push(error.to_string());
                Ok(())
            }
            fn exit(&mut self, _: ExitAction) -> Result<(), Error> {
                self.exited = true;
                Ok(())
            }
        }

        let root = tempfile::tempdir().unwrap();
        let params = Params::open(&root.path().join("params"), "d").unwrap();
        let mut runtime = FailingRuntime {
            memory_root: root.path().join("memory_params"),
            captured: Vec::new(),
            stops: Vec::new(),
            cleaned: false,
            exited: false,
        };
        let err = run(&params, &mut runtime, &Environment::default()).unwrap_err();
        assert!(matches!(err, Error::Unavailable(ref name) if name == "pandad"));
        assert_eq!(runtime.captured, vec!["native daemon unavailable: pandad"]);
        assert_eq!(runtime.stops, vec![false, true]);
        assert!(runtime.cleaned);
        assert!(!runtime.exited);
    }

    #[test]
    fn capture_exception_and_stop_failures_do_not_skip_cleanup() {
        struct FailingCleanupRuntime {
            memory_root: PathBuf,
            stops: Vec<bool>,
            cleaned: bool,
            fail_capture: bool,
            fail_first_stop: bool,
        }
        impl Runtime for FailingCleanupRuntime {
            fn start(&mut self) -> Result<(), Error> {
                Err(Error::Unavailable("pandad".into()))
            }
            fn cleanup_finished(&mut self) -> Result<(), Error> {
                self.cleaned = true;
                Ok(())
            }
            fn poll(&mut self) -> Result<Input, Error> {
                unreachable!()
            }
            fn initial_not_car(&self) -> Result<bool, Error> {
                Ok(false)
            }
            fn stop_monitoring(&mut self) -> Result<(), Error> {
                Ok(())
            }
            fn memory_params_root(&self) -> &std::path::Path {
                &self.memory_root
            }
            fn xiaoge_ready(&mut self, _: bool, _: bool) -> Result<bool, Error> {
                Ok(false)
            }
            fn ensure_running(&mut self, _: bool, _: bool, _: &[String]) -> Result<(), Error> {
                Ok(())
            }
            fn states(&mut self) -> Result<Vec<ProcessState>, Error> {
                Ok(Vec::new())
            }
            fn publish(&mut self, _: &[ProcessState]) -> Result<(), Error> {
                Ok(())
            }
            fn watchdog(&mut self) -> Result<(), Error> {
                Ok(())
            }
            fn timestamp(&mut self) -> String {
                "2026-12-20 00:00:00.000000".into()
            }
            fn log_running(&mut self, _: &[ProcessState], _: bool) -> Result<(), Error> {
                Ok(())
            }
            fn warning(&mut self, _: &str) -> Result<(), Error> {
                Ok(())
            }
            fn stop(&mut self, block: bool) -> Result<(), Error> {
                self.stops.push(block);
                if !block && self.fail_first_stop {
                    return Err(Error::Contract("stop(false) failed"));
                }
                Ok(())
            }
            fn capture_exception(&mut self, _: &Error) -> Result<(), Error> {
                if self.fail_capture {
                    return Err(Error::Contract("capture failed"));
                }
                Ok(())
            }
            fn exit(&mut self, _: ExitAction) -> Result<(), Error> {
                Ok(())
            }
        }

        let root = tempfile::tempdir().unwrap();
        let params = Params::open(&root.path().join("params"), "d").unwrap();
        let mut runtime = FailingCleanupRuntime {
            memory_root: root.path().join("memory_params"),
            stops: Vec::new(),
            cleaned: false,
            fail_capture: true,
            fail_first_stop: true,
        };
        let err = run(&params, &mut runtime, &Environment::default()).unwrap_err();
        assert!(matches!(err, Error::Unavailable(ref name) if name == "pandad"));
        assert_eq!(runtime.stops, vec![false, true]);
        assert!(runtime.cleaned);
    }
}
