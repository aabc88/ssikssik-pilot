use crate::{
    host::{hardware_json, Config},
    Error,
};
use openpilot_hardware_info::HardwareInfo;
use openpilot_logging::{
    log_site,
    producer::{Factory, Logger},
    record::{Level, Record},
    Value as LogValue,
};
use openpilot_messaging::runtime::PubMaster;
use serde_json::{json, Value};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};

pub fn log_event(logger: &mut Logger, name: &str, fields: Value) -> Result<(), Error> {
    let LogValue::Object(fields) = LogValue::from_json(fields)? else {
        return Err(Error::Contract("event fields must be object"));
    };
    logger.emit(log_site!(), Record::event(name, vec![], fields)?)?;
    Ok(())
}
pub fn log_error(
    logger: &mut Logger,
    name: &str,
    error: &dyn std::fmt::Display,
) -> Result<(), Error> {
    logger.emit(
        log_site!(),
        Record::text(Level::Error, name.into()).with_exception(error.to_string()),
    )?;
    Ok(())
}
pub fn sleep(stop: &AtomicBool, duration: Duration) {
    let end = std::time::Instant::now() + duration;
    while !stop.load(Ordering::Relaxed) {
        let Some(remaining) = end.checked_duration_since(std::time::Instant::now()) else {
            break;
        };
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}
pub(crate) trait ModemManagerRestarter {
    fn restart_modem_manager(&mut self) -> Result<(), Error>;
}

pub(crate) fn run_with_timeout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<(), Error> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let now = Instant::now();
        if now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("{program} timed out after {timeout:?}"),
            )
            .into());
        }
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    };
    if !status.success() {
        return Err(std::io::Error::other(format!("{program} exited with {status}")).into());
    }
    Ok(())
}

pub(crate) struct NativeModemManagerRestarter {
    pub(crate) timeout: Duration,
}

impl ModemManagerRestarter for NativeModemManagerRestarter {
    fn restart_modem_manager(&mut self) -> Result<(), Error> {
        run_with_timeout(
            "sudo",
            &["-n", "systemctl", "restart", "--no-block", "ModemManager"],
            self.timeout,
        )
    }
}

pub(crate) trait NetworkLog {
    fn event(&mut self, name: &str, fields: Value) -> Result<(), Error>;
    fn error(&mut self, name: &str, error: &dyn std::fmt::Display) -> Result<(), Error>;
}

impl NetworkLog for Logger {
    fn event(&mut self, name: &str, fields: Value) -> Result<(), Error> {
        log_event(self, name, fields)
    }

    fn error(&mut self, name: &str, error: &dyn std::fmt::Display) -> Result<(), Error> {
        log_error(self, name, error)
    }
}

pub(crate) struct NetworkPollState {
    board: bool,
    agnos: bool,
    previous_temperatures: Value,
    modem_version: Value,
    modem_missing_count: u64,
}

impl NetworkPollState {
    pub(crate) fn new(board: bool, agnos: bool) -> Self {
        Self {
            board,
            agnos,
            previous_temperatures: json!([]),
            modem_version: Value::Null,
            modem_missing_count: 0,
        }
    }

    pub(crate) fn poll_step(
        &mut self,
        hardware: &dyn HardwareInfo,
        restarter: &mut impl ModemManagerRestarter,
        log: &mut impl NetworkLog,
    ) -> Result<Option<Value>, Error> {
        let result = (|| -> Result<Value, Error> {
            let network_type = hardware.get_network_type()?;
            let mut temperatures = hardware_json(hardware.get_modem_temperatures()?)?;
            if temperatures.as_array().is_some_and(Vec::is_empty) {
                temperatures = self.previous_temperatures.clone();
            }
            if self.agnos && self.modem_version.is_null() {
                self.modem_version = hardware_json(hardware.get_modem_version()?)?;
                if !self.modem_version.is_null() {
                    log.event("modem version", json!({"version": self.modem_version}))?;
                } else if self.board
                    && openpilot_runtime_core::uses_qmi_modem(&hardware.get_device_type()?)
                {
                    self.modem_missing_count += 1;
                    if self.modem_missing_count == 4 {
                        log.event("restarting ModemManager", json!({}))?;
                        restarter.restart_modem_manager()?;
                    }
                }
            }
            let (tx, rx) = hardware.get_modem_data_usage()?;
            let info = hardware.get_network_info()?;
            let strength = hardware.get_network_strength(network_type)?;
            let metered = hardware.get_network_metered(network_type)?;
            let mut value = json!({
                "networkType": network_type.0,
                "networkStrength": strength.ordinal(),
                "networkMetered": metered,
                "modemTempC": temperatures,
                "networkStats": {
                    "wwanTx": hardware_json(tx)?,
                    "wwanRx": hardware_json(rx)?,
                },
            });
            if let Some(info) = info {
                value["networkInfo"] = hardware_json(info)?;
            }
            Ok(value)
        })();
        match result {
            Ok(value) => {
                self.previous_temperatures = value["modemTempC"].clone();
                Ok(Some(value))
            }
            Err(error) => {
                log.error("Error getting hardware state", &error)?;
                Ok(None)
            }
        }
    }
}

pub fn network(
    config: &Config,
    sender: SyncSender<Value>,
    stop: &AtomicBool,
    factory: &Factory,
) -> Result<(), Error> {
    let hardware = config.hardware();
    let mut logger = factory.logger();
    let mut state = NetworkPollState::new(config.board, config.agnos);
    let mut restarter = NativeModemManagerRestarter {
        timeout: Duration::from_secs(5),
    };
    let mut modem_service = crate::modem_service::ModemService::new();
    let mut count = 0_u64;
    while !stop.load(Ordering::Relaxed) {
        if config.board && count.is_multiple_of(4) {
            match modem_service.update() {
                Ok(true) => log_event(&mut logger, "cellular switch applied", json!({}))?,
                Ok(false) => {}
                Err(error) => {
                    log_error(&mut logger, "Error applying the cellular switch", &error)?;
                }
            }
        }
        if count.is_multiple_of(20) {
            if let Some(value) = state.poll_step(hardware.as_ref(), &mut restarter, &mut logger)? {
                match sender.try_send(value) {
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
        }
        count += 1;
        sleep(stop, Duration::from_millis(500));
    }
    Ok(())
}
/// Linux input_event is two native longs, two u16 fields and an i32 value.
/// Supported runtime targets (x86_64/aarch64 Linux) both use 64-bit longs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Touch {
    pub sec: i64,
    pub usec: i64,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}
impl Touch {
    pub fn decode(bytes: &[u8; 24]) -> Self {
        Self {
            sec: i64::from_ne_bytes(bytes[0..8].try_into().unwrap_or([0; 8])),
            usec: i64::from_ne_bytes(bytes[8..16].try_into().unwrap_or([0; 8])),
            kind: u16::from_ne_bytes([bytes[16], bytes[17]]),
            code: u16::from_ne_bytes([bytes[18], bytes[19]]),
            value: i32::from_ne_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
        }
    }
}
pub fn touch(config: &Config, stop: &AtomicBool) -> Result<(), Error> {
    let mut publisher = PubMaster::for_runtime(&["touch"])?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(
            config
                .root
                .join("dev/input/by-path/platform-894000.i2c-event"),
        )?;
    let mut frame = Vec::new();
    let mut count = 0_u64;
    while !stop.load(Ordering::Relaxed) {
        if count.is_multiple_of(2) {
            let mut bytes = [0; 24];
            let length = match file.read(&mut bytes) {
                Ok(length) => length,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => 0,
                Err(error) => return Err(error.into()),
            };
            if length != 0 {
                if length != bytes.len() {
                    return Err(Error::Contract("partial Linux input_event"));
                }
                let event = Touch::decode(&bytes);
                if event.kind != 0 || event.code != 0 || event.value != 0 {
                    frame.push(event);
                } else {
                    let mut message = capnp::message::Builder::new_default();
                    let mut root =
                        message.init_root::<openpilot_cereal::log_capnp::event::Builder>();
                    root.set_valid(true);
                    root.set_log_mono_time((crate::monotonic() * 1e9) as u64);
                    let mut list = root.init_touch(
                        u32::try_from(frame.len())
                            .map_err(|_| Error::Contract("touch frame too long"))?,
                    );
                    for (index, value) in frame.drain(..).enumerate() {
                        let mut item = list.reborrow().get(index as u32);
                        item.set_sec(value.sec);
                        item.set_usec(value.usec);
                        item.set_type(
                            u8::try_from(value.kind)
                                .map_err(|_| Error::Contract("touch type exceeds UInt8"))?,
                        );
                        item.set_code(i32::from(value.code));
                        item.set_value(value.value);
                    }
                    publisher.send("touch", &capnp::serialize::write_message_to_words(&message))?;
                }
                continue;
            }
        }
        count += 1;
        sleep(stop, Duration::from_millis(500));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        run_with_timeout, ModemManagerRestarter, NetworkLog, NetworkPollState, Touch,
    };
    use crate::Error;
    use openpilot_hardware_info::{
        Error as HwError, HardwareInfo, JsonValue, NetworkStrength, NetworkType,
    };
    use serde_json::{json, Value};
    use std::{
        cell::{Cell, RefCell},
        collections::VecDeque,
        time::{Duration, Instant},
    };

    struct MockHardware {
        device_type: String,
        versions: RefCell<VecDeque<Option<String>>>,
        temperatures: RefCell<VecDeque<Result<String, ()>>>,
        version_calls: Cell<usize>,
    }

    impl MockHardware {
        fn new(device_type: &str, version: Option<&str>) -> Self {
            Self {
                device_type: device_type.into(),
                versions: RefCell::new(VecDeque::from([version.map(str::to_owned)])),
                temperatures: RefCell::new(VecDeque::new()),
                version_calls: Cell::new(0),
            }
        }

        fn with_versions(device_type: &str, versions: Vec<Option<&str>>) -> Self {
            Self {
                device_type: device_type.into(),
                versions: RefCell::new(
                    versions
                        .into_iter()
                        .map(|v| v.map(str::to_owned))
                        .collect(),
                ),
                temperatures: RefCell::new(VecDeque::new()),
                version_calls: Cell::new(0),
            }
        }
    }

    impl HardwareInfo for MockHardware {
        fn get_device_type(&self) -> Result<String, HwError> {
            Ok(self.device_type.clone())
        }

        fn get_network_type(&self) -> Result<NetworkType, HwError> {
            Ok(NetworkType::CELL_4G)
        }

        fn get_network_strength(&self, _network: NetworkType) -> Result<NetworkStrength, HwError> {
            Ok(NetworkStrength::Good)
        }

        fn get_modem_version(&self) -> Result<JsonValue, HwError> {
            self.version_calls.set(self.version_calls.get() + 1);
            let next = {
                let mut versions = self.versions.borrow_mut();
                if versions.len() > 1 {
                    versions.pop_front().flatten()
                } else {
                    versions.front().cloned().flatten()
                }
            };
            match next {
                Some(version) => Ok(JsonValue::text(&version)),
                None => Ok(JsonValue::parse("null")?),
            }
        }

        fn get_modem_temperatures(&self) -> Result<JsonValue, HwError> {
            let next = self.temperatures.borrow_mut().pop_front();
            match next {
                Some(Ok(json_text)) => Ok(JsonValue::parse(&json_text)?),
                Some(Err(())) => Err(HwError::Timeout),
                None => Ok(JsonValue::parse("[]")?),
            }
        }

        fn get_modem_data_usage(&self) -> Result<(JsonValue, JsonValue), HwError> {
            Ok((JsonValue::parse("100")?, JsonValue::parse("200")?))
        }
    }

    #[derive(Default)]
    struct MockRestarter {
        calls: usize,
        fail: Option<fn() -> Error>,
    }

    impl ModemManagerRestarter for MockRestarter {
        fn restart_modem_manager(&mut self) -> Result<(), Error> {
            self.calls += 1;
            if let Some(make_err) = self.fail {
                return Err(make_err());
            }
            Ok(())
        }
    }

    #[derive(Default)]
    struct MockLog {
        events: Vec<(String, Value)>,
        errors: Vec<(String, String)>,
    }

    impl NetworkLog for MockLog {
        fn event(&mut self, name: &str, fields: Value) -> Result<(), Error> {
            self.events.push((name.into(), fields));
            Ok(())
        }

        fn error(&mut self, name: &str, error: &dyn std::fmt::Display) -> Result<(), Error> {
            self.errors.push((name.into(), error.to_string()));
            Ok(())
        }
    }

    #[test]
    fn input_event_preserves_signed_values_and_native_field_widths() {
        // Given one native Linux input_event from an owned fixture.
        let mut bytes = [0; 24];
        bytes[..8].copy_from_slice(&123_i64.to_ne_bytes());
        bytes[8..16].copy_from_slice(&456_i64.to_ne_bytes());
        bytes[16..18].copy_from_slice(&3_u16.to_ne_bytes());
        bytes[18..20].copy_from_slice(&65535_u16.to_ne_bytes());
        bytes[20..].copy_from_slice(&(-17_i32).to_ne_bytes());
        // When decoding the kernel ABI record without a pointer cast.
        let actual = Touch::decode(&bytes);
        // Then the signed payload and full input code survive decoding.
        assert_eq!(
            actual,
            Touch {
                sec: 123,
                usec: 456,
                kind: 3,
                code: 65535,
                value: -17
            }
        );
    }

    #[test]
    fn modem_manager_restart_fires_once_on_fourth_miss_for_tici() {
        for model in ["tici", "C3", "comma c3", "COMMA TICI"] {
            check_modem_restart(model);
        }
    }

    fn check_modem_restart(model: &str) {
        let hardware = MockHardware::new(model, None);
        let mut restarter = MockRestarter::default();
        let mut log = MockLog::default();
        let mut state = NetworkPollState::new(true, true);

        for tick in 1..=8 {
            let result = state
                .poll_step(&hardware, &mut restarter, &mut log)
                .unwrap();
            assert!(result.is_some(), "tick {tick} should produce state");
            let expected_restarts = usize::from(tick >= 4);
            assert_eq!(
                restarter.calls, expected_restarts,
                "restart count at tick {tick}"
            );
        }
        assert_eq!(
            log.events,
            vec![("restarting ModemManager".to_owned(), json!({}))]
        );
        assert!(log.errors.is_empty());
    }

    #[test]
    fn modem_manager_restart_suppressed_for_other_devices_non_board_and_non_agnos() {
        let cases = [
            (true, true, "tizi"),
            (true, true, "C3X"),
            (true, true, "mici"),
            (true, true, "pc"),
            (false, true, "tici"),
            (true, false, "tici"),
        ];
        for (board, agnos, device_type) in cases {
            let hardware = MockHardware::new(device_type, None);
            let mut restarter = MockRestarter::default();
            let mut log = MockLog::default();
            let mut state = NetworkPollState::new(board, agnos);

            for _ in 0..8 {
                let result = state
                    .poll_step(&hardware, &mut restarter, &mut log)
                    .unwrap();
                assert!(result.is_some());
            }
            assert_eq!(
                restarter.calls, 0,
                "board={board} agnos={agnos} device={device_type} must not restart ModemManager"
            );
            assert!(log.events.is_empty());
            assert!(log.errors.is_empty());
            if !agnos {
                assert_eq!(hardware.version_calls.get(), 0);
            }
        }
    }

    #[test]
    fn modem_version_present_logs_once_and_never_restarts() {
        let hardware = MockHardware::new("tici", Some("EG25G-test"));
        let mut restarter = MockRestarter::default();
        let mut log = MockLog::default();
        let mut state = NetworkPollState::new(true, true);

        for _ in 0..8 {
            assert!(state
                .poll_step(&hardware, &mut restarter, &mut log)
                .unwrap()
                .is_some());
        }
        assert_eq!(hardware.version_calls.get(), 1);
        assert_eq!(restarter.calls, 0);
        assert_eq!(
            log.events,
            vec![("modem version".to_owned(), json!({"version": "EG25G-test"}))]
        );
        assert!(log.errors.is_empty());

        // Delayed recovery after the 4th-miss restart logs the version once on tick 5.
        let recovering = MockHardware::with_versions(
            "tici",
            vec![None, None, None, None, Some("EG25G-recovered"), Some("EG25G-recovered")],
        );
        let mut restarter = MockRestarter::default();
        let mut log = MockLog::default();
        let mut state = NetworkPollState::new(true, true);
        for _ in 0..6 {
            assert!(state
                .poll_step(&recovering, &mut restarter, &mut log)
                .unwrap()
                .is_some());
        }
        assert_eq!(recovering.version_calls.get(), 5);
        assert_eq!(restarter.calls, 1);
        assert_eq!(
            log.events,
            vec![
                ("restarting ModemManager".to_owned(), json!({})),
                (
                    "modem version".to_owned(),
                    json!({"version": "EG25G-recovered"}),
                ),
            ]
        );
    }

    #[test]
    fn restart_timeout_and_nonzero_failure_log_error_without_killing_worker_or_retrying() {
        let failure_modes: [fn() -> Error; 2] = [
            || {
                Error::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "sudo timed out after 5s",
                ))
            },
            || Error::Io(std::io::Error::other("sudo exited with exit status: 1")),
        ];
        for fail in failure_modes {
            let hardware = MockHardware::new("tici", None);
            let mut restarter = MockRestarter {
                calls: 0,
                fail: Some(fail),
            };
            let mut log = MockLog::default();
            let mut state = NetworkPollState::new(true, true);

            for tick in 1..=8 {
                let result = state
                    .poll_step(&hardware, &mut restarter, &mut log)
                    .unwrap();
                if tick == 4 {
                    assert!(result.is_none(), "tick 4 failure must return Ok(None)");
                } else {
                    assert!(result.is_some(), "tick {tick} must recover and keep polling");
                }
            }
            assert_eq!(restarter.calls, 1, "must not retry restart on ticks 5..=8");
            assert_eq!(
                log.events,
                vec![("restarting ModemManager".to_owned(), json!({}))]
            );
            assert_eq!(log.errors.len(), 1);
            assert_eq!(log.errors[0].0, "Error getting hardware state");
        }
    }

    #[test]
    fn previous_temperatures_retained_when_modem_returns_empty_list() {
        let hardware = MockHardware::new("tici", Some("EG25G-test"));
        *hardware.temperatures.borrow_mut() = VecDeque::from([
            Ok("[41.5, 42.0]".into()),
            Ok("[]".into()),
            Ok("[44.0]".into()),
            Err(()),
            Ok("[]".into()),
        ]);
        let mut restarter = MockRestarter::default();
        let mut log = MockLog::default();
        let mut state = NetworkPollState::new(true, true);

        let t1 = state
            .poll_step(&hardware, &mut restarter, &mut log)
            .unwrap()
            .unwrap();
        assert_eq!(t1["modemTempC"], json!([41.5, 42.0]));

        let t2 = state
            .poll_step(&hardware, &mut restarter, &mut log)
            .unwrap()
            .unwrap();
        assert_eq!(t2["modemTempC"], json!([41.5, 42.0]));

        let t3 = state
            .poll_step(&hardware, &mut restarter, &mut log)
            .unwrap()
            .unwrap();
        assert_eq!(t3["modemTempC"], json!([44.0]));

        let t4 = state
            .poll_step(&hardware, &mut restarter, &mut log)
            .unwrap();
        assert!(t4.is_none());
        assert_eq!(log.errors.len(), 1);

        let t5 = state
            .poll_step(&hardware, &mut restarter, &mut log)
            .unwrap()
            .unwrap();
        assert_eq!(t5["modemTempC"], json!([44.0]));
    }

    #[test]
    fn run_with_timeout_handles_exit_zero_exit_one_and_timeout_kill() {
        run_with_timeout("/bin/sh", &["-c", "exit 0"], Duration::from_secs(2)).unwrap();

        let err = run_with_timeout("/bin/sh", &["-c", "exit 1"], Duration::from_secs(2))
            .unwrap_err();
        match err {
            Error::Io(io_err) => assert_ne!(io_err.kind(), std::io::ErrorKind::TimedOut),
            other => panic!("expected Error::Io, got {other:?}"),
        }

        let start = Instant::now();
        let timeout_err = run_with_timeout(
            "/bin/sh",
            &["-c", "exec sleep 5"],
            Duration::from_millis(60),
        )
        .unwrap_err();
        match timeout_err {
            Error::Io(io_err) => assert_eq!(io_err.kind(), std::io::ErrorKind::TimedOut),
            other => panic!("expected timed-out Error::Io, got {other:?}"),
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "timeout kill took too long: {:?}",
            start.elapsed()
        );
    }
}
