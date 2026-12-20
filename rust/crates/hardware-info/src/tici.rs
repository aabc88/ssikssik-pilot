use crate::{
    default_network_metered, get_cmdline, get_default_route_iface,
    io::{monotonic, read_integer, read_integer_default, read_text, sudo_read},
    keyfile::{ssid_bytes, Keyfile},
    networks, numeric, qmi, value, wpa_supplicant_cmd, Commands, Error, HardwareInfo,
    HardwarePaths, JsonValue, JsonView, NativeCommands, NetworkStrength, NetworkType, Networks,
    Number, ThermalConfig, ThermalZone,
};
use num_bigint::BigInt;
use num_traits::ToPrimitive;
use std::{
    collections::HashMap,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::Duration,
};

static MODEL: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();

pub struct Tici<C = NativeCommands> {
    pub paths: HardwarePaths,
    pub commands: C,
    pub wpa_timeout: Duration,
    /// None uses Params::for_runtime on every access, matching Params().
    pub params_root: Option<PathBuf>,
    pub params_prefix: String,
}
impl Default for Tici {
    fn default() -> Self {
        Self::with_paths(HardwarePaths::default())
    }
}
impl Tici {
    pub fn with_paths(paths: HardwarePaths) -> Self {
        Self::with_paths_and_commands(paths, NativeCommands)
    }
}
impl<C: Commands> Tici<C> {
    pub fn with_paths_and_commands(paths: HardwarePaths, commands: C) -> Self {
        Self {
            paths,
            commands,
            wpa_timeout: Duration::from_millis(200),
            params_root: None,
            params_prefix: "d".into(),
        }
    }
    pub fn get_modem_state(&self) -> Result<JsonValue, Error> {
        if openpilot_runtime_core::uses_qmi_modem(&self.get_device_type()?) {
            return qmi::query_modem_state(&self.commands, &self.paths.wwan_stats);
        }
        let text = match read_text(&self.paths.modem) {
            Ok(text) => text,
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(JsonValue::parse("{}")?)
            }
            Err(error) => return Err(error),
        };
        match JsonValue::parse(&text) {
            Ok(value) => Ok(value),
            Err(openpilot_logmessaged::JsonError::Syntax { .. }) => Ok(JsonValue::parse("{}")?),
            Err(error) => Err(error.into()),
        }
    }
    pub fn parse_strength(&self, percentage: &JsonValue) -> Result<NetworkStrength, Error> {
        let less = |threshold: i32| -> Result<bool, Error> {
            match percentage.view() {
                JsonView::Integer(value) => {
                    Ok(numeric::integer(value, 10)? < BigInt::from(threshold))
                }
                JsonView::Float(value) => Ok(value < f64::from(threshold)),
                JsonView::Bool(value) => Ok(i32::from(value) < threshold),
                JsonView::Null | JsonView::Text(_) | JsonView::Array(_) | JsonView::Object(_) => {
                    Err(Error::Type(
                        "signal quality cannot be ordered with an integer",
                    ))
                }
            }
        };
        Ok(if less(25)? {
            NetworkStrength::Poor
        } else if less(50)? {
            NetworkStrength::Moderate
        } else if less(75)? {
            NetworkStrength::Good
        } else {
            NetworkStrength::Great
        })
    }
    fn wpa(&self, command: &str) -> Result<std::collections::BTreeMap<String, String>, Error> {
        wpa_supplicant_cmd(&self.paths.wpa_control, command, self.wpa_timeout)
    }
    fn wifi_metered(&self) -> Result<Option<bool>, Error> {
        let status = self.wpa("STATUS")?;
        let Some(ssid) = status.get("ssid").filter(|ssid| !ssid.is_empty()) else {
            return Ok(None);
        };
        let bytes = ssid_bytes(ssid)?;
        let list = bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(";")
            + ";";
        for directory in &self.paths.nm_connections {
            let entries = match std::fs::read_dir(directory) {
                Ok(entries) => entries,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::NotADirectory
                            | std::io::ErrorKind::PermissionDenied
                    ) || error.raw_os_error() == Some(40) =>
                {
                    continue
                }
                Err(error) => return Err(error.into()),
            };
            for entry in entries {
                let entry = entry?;
                if !entry.file_name().as_bytes().ends_with(b".nmconnection") {
                    continue;
                }
                let raw = sudo_read(&self.commands, &entry.path());
                if raw.is_empty() {
                    continue;
                }
                let parsed = (|| {
                    let keyfile = Keyfile::parse(&raw)?;
                    let keyfile_ssid = keyfile.get("wifi", "ssid", "");
                    if keyfile_ssid != ssid && keyfile_ssid != list {
                        return Ok(None);
                    }
                    Ok(Some(keyfile.metered()?))
                })();
                match parsed {
                    Ok(Some(metered)) if metered == BigInt::from(1) => return Ok(Some(true)),
                    Ok(Some(metered)) if metered == BigInt::from(2) => return Ok(Some(false)),
                    Ok(Some(_)) => return Ok(None),
                    Ok(None) | Err(Error::Value(_)) => continue,
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(None)
    }
    fn gsm_metered(&self) -> Result<bool, Error> {
        let params = match &self.params_root {
            Some(root) => openpilot_params::Params::open(root, &self.params_prefix)?,
            None => openpilot_params::Params::for_runtime()?,
        };
        match params.get_bool("GsmMetered") {
            Ok(value) => Ok(value),
            Err(openpilot_params::Error::Io(_)) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
    pub fn booted_at(&self, uptime: f64) -> bool {
        !(sudo_read(&self.commands, &self.paths.encoder_state).contains("Core state: 0")
            && uptime < 120.0)
    }
}
impl<C: Commands> HardwareInfo for Tici<C> {
    fn get_device_type(&self) -> Result<String, Error> {
        let cache = MODEL.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(value) = cache
            .lock()
            .map_err(|_| Error::CachePoisoned)?
            .get(&self.paths.model)
        {
            return Ok(value.clone());
        }
        let model = read_text(&self.paths.model)?;
        let value = model
            .trim_matches('\0')
            .rsplit("comma ")
            .next()
            .unwrap_or("")
            .to_owned();
        cache
            .lock()
            .map_err(|_| Error::CachePoisoned)?
            .insert(self.paths.model.clone(), value.clone());
        Ok(value)
    }
    fn booted(&self) -> Result<bool, Error> {
        let state = sudo_read(&self.commands, &self.paths.encoder_state);
        Ok(!state.contains("Core state: 0") || monotonic()? >= 120.0)
    }
    fn get_os_version(&self) -> Result<Option<String>, Error> {
        Ok(Some(numeric::trim(&read_text(&self.paths.version)?).into()))
    }
    fn get_serial(&self) -> Result<String, Error> {
        get_cmdline(&self.paths.cmdline)?
            .remove("androidboot.serialno")
            .ok_or_else(|| Error::Key("androidboot.serialno".into()))
    }
    fn get_voltage(&self) -> Result<Number, Error> {
        Ok(Number::Integer(read_integer(&self.paths.voltage)?))
    }
    fn get_current(&self) -> Result<Number, Error> {
        Ok(Number::Integer(read_integer(&self.paths.current)?))
    }
    fn get_network_type(&self) -> Result<NetworkType, Error> {
        if let Ok(Some(interface)) = get_default_route_iface(&self.paths.route) {
            if interface.starts_with("wlan") {
                return Ok(NetworkType::WIFI);
            }
            if interface.starts_with("eth") {
                return Ok(NetworkType::ETHERNET);
            }
        }
        let state = self.get_modem_state()?;
        if value::truthy(&value::get(&state, "connected", "null")?) {
            let network = value::get(&state, "network_type", "\"\"")?;
            if network.text_eq("nr") {
                return Ok(NetworkType::CELL_5G);
            }
            if network.text_eq("lte") {
                return Ok(NetworkType::CELL_4G);
            }
            if network.text_eq("utran") || network.text_eq("umts") {
                return Ok(NetworkType::CELL_3G);
            }
            if network.text_eq("gsm") {
                return Ok(NetworkType::CELL_2G);
            }
        }
        Ok(NetworkType::NONE)
    }
    fn get_sim_info(&self) -> Result<JsonValue, Error> {
        let state = self.get_modem_state()?;
        let sim_id = value::get(&state, "iccid", "\"\"")?;
        let mut sim_state = value::get(&state, "sim_state", "null")?;
        if !value::truthy(&sim_state) {
            sim_state = JsonValue::text(if value::truthy(&sim_id) {
                "READY"
            } else {
                "ABSENT"
            });
        }
        let mut mcc_mnc = value::get(&state, "mcc_mnc", "null")?;
        if !value::truthy(&mcc_mnc) {
            mcc_mnc = JsonValue::parse("null")?;
        }
        value::object([
            ("sim_id", sim_id),
            ("mcc_mnc", mcc_mnc),
            ("network_type", JsonValue::parse("[\"Unknown\"]")?),
            ("sim_state", value::array(&[sim_state])?),
            ("data_connected", value::get(&state, "connected", "false")?),
        ])
    }
    fn get_imei(&self, slot: usize) -> Result<JsonValue, Error> {
        if slot != 0 {
            return Ok(JsonValue::text(""));
        }
        value::get(&self.get_modem_state()?, "imei", "\"\"")
    }
    fn get_network_info(&self) -> Result<Option<JsonValue>, Error> {
        if self.get_device_type()? == "mici" {
            return Ok(None);
        }
        let state = self.get_modem_state()?;
        let network = value::get(&state, "network_type", "null")?;
        let technology = if value::truthy(&network) {
            value::upper(&network)?
        } else {
            JsonValue::text("")
        };
        Ok(Some(value::object([
            ("technology", technology),
            ("operator", value::get(&state, "operator", "\"\"")?),
            ("band", value::get(&state, "band", "\"\"")?),
            ("channel", value::get(&state, "channel", "0")?),
            ("extra", value::get(&state, "extra", "\"\"")?),
            ("state", value::get(&state, "state", "\"UNKNOWN\"")?),
        ])?))
    }
    fn get_network_strength(&self, network: NetworkType) -> Result<NetworkStrength, Error> {
        let read = || -> Result<NetworkStrength, Error> {
            match network {
                NetworkType::NONE => Ok(NetworkStrength::Unknown),
                NetworkType::ETHERNET => Ok(NetworkStrength::Great),
                NetworkType::WIFI => {
                    let status = self.wpa("SIGNAL_POLL")?;
                    if let Some(rssi) = status.get("RSSI") {
                        let dbm = numeric::integer(rssi, 10)?;
                        if dbm > BigInt::from(-100) && dbm <= BigInt::from(0) {
                            let percentage =
                                120 + dbm.to_i32().ok_or(Error::Overflow)?.clamp(-100, -20);
                            return self
                                .parse_strength(&JsonValue::parse(&percentage.to_string())?);
                        }
                    }
                    Ok(NetworkStrength::Unknown)
                }
                _ => self.parse_strength(&value::get(
                    &self.get_modem_state()?,
                    "signal_quality",
                    "0",
                )?),
            }
        };
        match read() {
            Ok(strength) => Ok(strength),
            Err(_) => Ok(NetworkStrength::Unknown),
        }
    }
    fn get_network_metered(&self, network: NetworkType) -> Result<bool, Error> {
        if matches!(
            network,
            NetworkType::CELL_2G
                | NetworkType::CELL_3G
                | NetworkType::CELL_4G
                | NetworkType::CELL_5G
        ) {
            return self.gsm_metered();
        }
        if network == NetworkType::WIFI {
            if let Ok(Some(metered)) = self.wifi_metered() {
                return Ok(metered);
            }
        }
        Ok(default_network_metered(network))
    }
    fn get_modem_version(&self) -> Result<JsonValue, Error> {
        let version = value::get(&self.get_modem_state()?, "modem_version", "null")?;
        if value::truthy(&version) {
            Ok(version)
        } else {
            Ok(JsonValue::parse("null")?)
        }
    }
    fn get_modem_temperatures(&self) -> Result<JsonValue, Error> {
        value::get(&self.get_modem_state()?, "temperatures", "[]")
    }
    fn get_current_power_draw(&self) -> Result<Number, Error> {
        Ok(Number::Float(numeric::divide(
            &read_integer_default(&self.paths.power),
            1e6,
        )?))
    }
    fn get_som_power_draw(&self) -> Result<Number, Error> {
        let voltage = read_integer_default(&self.paths.som_voltage);
        let current = read_integer_default(&self.paths.som_current);
        Ok(Number::Float(numeric::divide(&(voltage * current), 1e12)?))
    }
    fn get_thermal_config(&self) -> Result<ThermalConfig, Error> {
        let zone = |name: &str| ThermalZone::with_root(name, 1000.0, &self.paths.thermal);
        let mici = self.get_device_type()? == "mici";
        Ok(ThermalConfig {
            cpu: Some(
                (0..4)
                    .map(|i| zone(&format!("cpu{i}-silver-usr")))
                    .chain((0..4).map(|i| zone(&format!("cpu{i}-gold-usr"))))
                    .collect(),
            ),
            gpu: Some(vec![zone("gpu0-usr"), zone("gpu1-usr")]),
            dsp: Some(zone("compute-hvx-usr")),
            memory: Some(zone("ddr-usr")),
            pmic: Some(vec![zone("pm8998_tz"), zone("pm8005_tz")]),
            intake: mici.then(|| zone("intake")),
            exhaust: mici.then(|| zone("exhaust")),
            gnss: mici.then(|| zone("gnss")),
            bottom_soc: mici.then(|| zone("bottom_soc")),
        })
    }
    fn get_screen_brightness(&self) -> Result<Number, Error> {
        let read = || -> Result<Number, Error> {
            let maximum = numeric::float(numeric::trim(&read_text(&self.paths.max_brightness)?))?;
            let value = numeric::float(&read_text(&self.paths.brightness)?)?;
            let divisor = maximum / 100.0;
            if divisor == 0.0 {
                return Err(Error::ZeroDivision);
            }
            Ok(Number::Integer(numeric::float_integer(value / divisor)?))
        };
        match read() {
            Ok(value) => Ok(value),
            Err(_) => Ok(Number::zero()),
        }
    }
    fn get_gpu_usage_percent(&self) -> Result<Number, Error> {
        let read = || -> Result<Number, Error> {
            let text = read_text(&self.paths.gpu_busy)?;
            let parts: Vec<_> = text
                .split(numeric::whitespace)
                .filter(|s| !s.is_empty())
                .collect();
            let [used, total] = parts.as_slice() else {
                return Err(Error::Value("expected used and total"));
            };
            let used = 100.0 * numeric::integer_float(&numeric::integer(used, 10)?)?;
            let total = numeric::integer_float(&numeric::integer(total, 10)?)?;
            if total == 0.0 {
                return Err(Error::ZeroDivision);
            }
            Ok(Number::Float(used / total))
        };
        match read() {
            Ok(value) => Ok(value),
            Err(_) => Ok(Number::zero()),
        }
    }
    fn get_networks(&self) -> Result<Option<Networks>, Error> {
        let wlan = networks::scan(&self.commands, "wlan0");
        let lte = match self.get_network_info()? {
            Some(info) => networks::parse_lte(&value::get(&info, "extra", "\"\"")?)?,
            None => None,
        };
        Ok(Some(Networks { wlan, lte }))
    }
    fn get_modem_data_usage(&self) -> Result<(JsonValue, JsonValue), Error> {
        let state = self.get_modem_state()?;
        Ok((
            value::get(&state, "tx_bytes", "-1")?,
            value::get(&state, "rx_bytes", "-1")?,
        ))
    }
    fn has_internal_panda(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::Tici;
    use crate::{Commands, Error, HardwareInfo, HardwarePaths, JsonView, NetworkStrength, NetworkType};
    use serde_json::json;
    use std::{
        cell::RefCell,
        ffi::{OsStr, OsString},
        fs,
        path::Path,
        time::Duration,
    };

    struct ScriptedCommands {
        managed: RefCell<Result<String, Error>>,
        sim: RefCell<Result<String, Error>>,
        calls: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl ScriptedCommands {
        fn new(managed: String, sim: String) -> Self {
            Self {
                managed: RefCell::new(Ok(managed)),
                sim: RefCell::new(Ok(sim)),
                calls: RefCell::new(Vec::new()),
            }
        }

        fn failing() -> Self {
            Self {
                managed: RefCell::new(Err(Error::Timeout)),
                sim: RefCell::new(Err(Error::Timeout)),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl Commands for ScriptedCommands {
        fn output(&self, program: &OsStr, args: &[OsString]) -> Result<String, Error> {
            self.calls.borrow_mut().push((
                program.to_string_lossy().into_owned(),
                args.iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect(),
            ));
            Err(Error::Value("unexpected output call"))
        }

        fn output_quiet_timeout(
            &self,
            program: &OsStr,
            args: &[OsString],
            _timeout: Duration,
        ) -> Result<String, Error> {
            let arg_list: Vec<String> = args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            self.calls
                .borrow_mut()
                .push((program.to_string_lossy().into_owned(), arg_list.clone()));
            if arg_list.iter().any(|arg| arg == "GetManagedObjects") {
                match &*self.managed.borrow() {
                    Ok(text) => Ok(text.clone()),
                    Err(_) => Err(Error::Timeout),
                }
            } else if arg_list.iter().any(|arg| arg == "GetAll") {
                match &*self.sim.borrow() {
                    Ok(text) => Ok(text.clone()),
                    Err(_) => Err(Error::Timeout),
                }
            } else {
                Err(Error::Value("unexpected busctl call"))
            }
        }
    }

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn qmi_managed(state: i64, access: i64, signal: i64, sim: &str, unlock: i64, rev: &str) -> String {
        json!({
            "type": "a{oa{sa{sv}}}",
            "data": [{
                "/org/freedesktop/ModemManager1/Modem/0": {
                    "org.freedesktop.ModemManager1.Modem": {
                        "State": {"type": "i", "data": state},
                        "AccessTechnologies": {"type": "u", "data": access},
                        "Sim": {"type": "o", "data": sim},
                        "UnlockRequired": {"type": "u", "data": unlock},
                        "SignalQuality": {"type": "(ub)", "data": [signal, true]},
                        "EquipmentIdentifier": {"type": "s", "data": "351234567890123"},
                        "Revision": {"type": "s", "data": rev}
                    },
                    "org.freedesktop.ModemManager1.Modem.Modem3gpp": {
                        "OperatorName": {"type": "s", "data": "SKTelecom"}
                    }
                }
            }]
        })
        .to_string()
    }

    fn qmi_sim(iccid: &str, mcc_mnc: &str) -> String {
        json!({
            "type": "a{sv}",
            "data": [{
                "SimIdentifier": {"type": "s", "data": iccid},
                "OperatorIdentifier": {"type": "s", "data": mcc_mnc}
            }]
        })
        .to_string()
    }

    #[test]
    fn c3_aliases_use_qmi_even_with_stale_ppp_state() {
        for model in ["C3", "comma c3", "COMMA TICI"] {
            let root = tempfile::tempdir().unwrap();
            let paths = HardwarePaths::under(root.path());
            write_file(&paths.model, &format!("{model}\0"));
            write_file(&paths.modem, r#"{"imei":"stale-ppp"}"#);
            let device = Tici::with_paths_and_commands(paths, ScriptedCommands::failing());
            assert_eq!(device.get_modem_state().unwrap().to_json().unwrap(), "{}");
            assert_eq!(device.commands.calls.borrow().len(), 1, "{model}");
        }
    }

    #[test]
    fn tici_end_to_end_qmi_network_sim_imei_metered_strength_and_usage() {
        let root = tempfile::tempdir().unwrap();
        let paths = HardwarePaths::under(root.path());
        write_file(&paths.model, "comma tici\0");
        write_file(&paths.route, "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\n");
        write_file(&paths.wwan_stats.join("tx_bytes"), "12345\n");
        write_file(&paths.wwan_stats.join("rx_bytes"), "67890\n");

        let params_root = root.path().join("data/params");
        let params = openpilot_params::Params::open(&params_root, "d").unwrap();
        params.put_bool("GsmMetered", true).unwrap();

        let commands = ScriptedCommands::new(
            qmi_managed(11, 1 << 14, 72, "/org/freedesktop/ModemManager1/SIM/0", 1, "EG25G-test"),
            qmi_sim("8982051234567890123", "45005"),
        );
        let mut device = Tici::with_paths_and_commands(paths.clone(), commands);
        device.params_root = Some(params_root);

        assert_eq!(device.get_device_type().unwrap(), "tici");
        assert_eq!(device.get_network_type().unwrap(), NetworkType::CELL_4G);
        assert_eq!(
            device.get_network_strength(NetworkType::CELL_4G).unwrap(),
            NetworkStrength::Good
        );
        assert!(device.get_network_metered(NetworkType::CELL_4G).unwrap());
        params.put_bool("GsmMetered", false).unwrap();
        assert!(!device.get_network_metered(NetworkType::CELL_4G).unwrap());

        assert_eq!(
            device.get_imei(0).unwrap().to_utf8().as_deref(),
            Some("351234567890123")
        );
        assert_eq!(device.get_imei(1).unwrap().to_utf8().as_deref(), Some(""));
        assert_eq!(
            device.get_modem_version().unwrap().to_utf8().as_deref(),
            Some("EG25G-test")
        );
        assert_eq!(
            device.get_modem_temperatures().unwrap().to_json().unwrap(),
            "[]"
        );

        let sim_info = device.get_sim_info().unwrap();
        assert_eq!(
            sim_info.get("sim_id").unwrap().to_utf8().as_deref(),
            Some("8982051234567890123")
        );
        assert_eq!(
            sim_info.get("mcc_mnc").unwrap().to_utf8().as_deref(),
            Some("45005")
        );
        assert_eq!(
            sim_info.get("sim_state").unwrap().to_json().unwrap(),
            r#"["READY"]"#
        );
        assert!(matches!(
            sim_info.get("data_connected").unwrap().view(),
            JsonView::Bool(true)
        ));

        let net_info = device.get_network_info().unwrap().unwrap();
        assert_eq!(
            net_info.get("technology").unwrap().to_utf8().as_deref(),
            Some("LTE")
        );
        assert_eq!(
            net_info.get("operator").unwrap().to_utf8().as_deref(),
            Some("SKTelecom")
        );
        assert_eq!(
            net_info.get("state").unwrap().to_utf8().as_deref(),
            Some("CONNECTED")
        );

        let (tx, rx) = device.get_modem_data_usage().unwrap();
        assert!(matches!(tx.view(), JsonView::Integer("12345")));
        assert!(matches!(rx.view(), JsonView::Integer("67890")));

        // Verify missing wwan_stats yields (-1, -1) and unavailable ModemManager yields null version / NONE network.
        fs::remove_dir_all(&paths.wwan_stats).unwrap();
        let (tx_missing, rx_missing) = device.get_modem_data_usage().unwrap();
        assert!(matches!(tx_missing.view(), JsonView::Integer("-1")));
        assert!(matches!(rx_missing.view(), JsonView::Integer("-1")));

        let offline = Tici::with_paths_and_commands(paths.clone(), ScriptedCommands::failing());
        assert_eq!(offline.get_modem_state().unwrap().to_json().unwrap(), "{}");
        assert_eq!(offline.get_network_type().unwrap(), NetworkType::NONE);
        assert!(matches!(
            offline.get_modem_version().unwrap().view(),
            JsonView::Null
        ));
        assert_eq!(
            offline
                .get_sim_info()
                .unwrap()
                .get("sim_state")
                .unwrap()
                .to_json()
                .unwrap(),
            r#"["ABSENT"]"#
        );
        let (tx_off, rx_off) = offline.get_modem_data_usage().unwrap();
        assert!(matches!(tx_off.view(), JsonView::Integer("-1")));
        assert!(matches!(rx_off.view(), JsonView::Integer("-1")));

        // Verify 3G/2G mapping, disconnected NONE, and SIM PIN propagation through Tici.
        let utran = Tici::with_paths_and_commands(
            paths.clone(),
            ScriptedCommands::new(
                qmi_managed(11, 1 << 5, 40, "/org/freedesktop/ModemManager1/SIM/0", 2, ""),
                qmi_sim("iccid-pin", "45008"),
            ),
        );
        assert_eq!(utran.get_network_type().unwrap(), NetworkType::CELL_3G);
        assert_eq!(
            utran.get_network_strength(NetworkType::CELL_3G).unwrap(),
            NetworkStrength::Moderate
        );
        assert_eq!(
            utran
                .get_sim_info()
                .unwrap()
                .get("sim_state")
                .unwrap()
                .to_json()
                .unwrap(),
            r#"["SIM PIN"]"#
        );
        assert!(matches!(
            utran.get_modem_version().unwrap().view(),
            JsonView::Null
        ));

        let gsm_disconnected = Tici::with_paths_and_commands(
            paths,
            ScriptedCommands::new(
                qmi_managed(8, 1 << 1, 10, "/", 0, "EG25G-test"),
                String::new(),
            ),
        );
        assert_eq!(
            gsm_disconnected.get_network_type().unwrap(),
            NetworkType::NONE
        );
        assert_eq!(
            gsm_disconnected
                .get_network_strength(NetworkType::CELL_2G)
                .unwrap(),
            NetworkStrength::Poor
        );
        assert_eq!(
            gsm_disconnected
                .get_sim_info()
                .unwrap()
                .get("sim_state")
                .unwrap()
                .to_json()
                .unwrap(),
            r#"["ABSENT"]"#
        );
    }

    #[test]
    fn tizi_and_mici_keep_shm_modem_json_without_calling_busctl() {
        for device_type in ["tizi", "mici"] {
            let root = tempfile::tempdir().unwrap();
            let paths = HardwarePaths::under(root.path());
            write_file(&paths.model, &format!("comma {device_type}\0"));
            write_file(&paths.route, "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\n");
            write_file(
                &paths.modem,
                &json!({
                    "state": "CONNECTED",
                    "connected": true,
                    "network_type": "lte",
                    "operator": "Carrier",
                    "signal_quality": 85,
                    "imei": "ppp-imei",
                    "modem_version": "PPP-FW",
                    "sim_state": "READY",
                    "iccid": "ppp-iccid",
                    "mcc_mnc": "45005",
                    "tx_bytes": 111,
                    "rx_bytes": 222
                })
                .to_string(),
            );

            let device = Tici::with_paths_and_commands(paths.clone(), ScriptedCommands::failing());
            assert_eq!(device.get_device_type().unwrap(), device_type);
            assert_eq!(device.get_network_type().unwrap(), NetworkType::CELL_4G);
            assert_eq!(
                device.get_network_strength(NetworkType::CELL_4G).unwrap(),
                NetworkStrength::Great
            );
            assert_eq!(
                device.get_imei(0).unwrap().to_utf8().as_deref(),
                Some("ppp-imei")
            );
            assert_eq!(
                device.get_modem_version().unwrap().to_utf8().as_deref(),
                Some("PPP-FW")
            );
            let (tx, rx) = device.get_modem_data_usage().unwrap();
            assert!(matches!(tx.view(), JsonView::Integer("111")));
            assert!(matches!(rx.view(), JsonView::Integer("222")));
            if device_type == "mici" {
                assert!(device.get_network_info().unwrap().is_none());
            } else {
                let info = device.get_network_info().unwrap().unwrap();
                assert_eq!(
                    info.get("technology").unwrap().to_utf8().as_deref(),
                    Some("LTE")
                );
            }
            assert!(
                device.commands.calls.borrow().is_empty(),
                "{device_type} must never call busctl"
            );

            // Missing or malformed /dev/shm/modem falls back to {} without invoking busctl.
            fs::write(&paths.modem, "{bad-json").unwrap();
            assert_eq!(device.get_modem_state().unwrap().to_json().unwrap(), "{}");
            fs::remove_file(&paths.modem).unwrap();
            assert_eq!(device.get_modem_state().unwrap().to_json().unwrap(), "{}");
            assert!(
                device.commands.calls.borrow().is_empty(),
                "{device_type} must never call busctl on missing/malformed shm json"
            );
        }
    }
}
