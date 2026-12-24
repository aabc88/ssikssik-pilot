use crate::Error;
use openpilot_logging::producer::Logger;
use openpilot_params::Params;
use openpilot_web_upload::{Fields, Value as WireValue};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) fn strip(value: &str) -> &str {
    value.trim_matches(|character: char| {
        character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
    })
}
pub fn param_text(
    params: Option<&Params>,
    key: &str,
    default: &str,
    logger: &mut Logger,
) -> String {
    params
        .and_then(|params| {
            openpilot_params_typed::get_string(params, key, logger)
                .ok()
                .flatten()
        })
        .map(|value| strip(&value).to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.into())
}
pub fn git_text(repo: &Path, args: &[&str], default: &str) -> String {
    let run = || -> std::io::Result<Option<String>> {
        let mut child = Command::new("git")
            .args(args)
            .current_dir(repo)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                let output = child.wait_with_output()?;
                if !status.success() || std::str::from_utf8(&output.stderr).is_err() {
                    return Ok(None);
                }
                return Ok(String::from_utf8(output.stdout)
                    .ok()
                    .map(|value| strip(&value).to_owned())
                    .filter(|s| !s.is_empty()));
            }
            if start.elapsed() >= Duration::from_secs(4) {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(5));
        }
    };
    run().ok().flatten().unwrap_or_else(|| default.into())
}
pub fn device_serial(
    params: Option<&Params>,
    environment: &BTreeMap<String, String>,
    hardware_serial: &str,
    logger: &mut Logger,
) -> String {
    for key in ["HardwareSerial", "DeviceSerial", "Serial", "CarrotSerial"] {
        let value = param_text(params, key, "", logger);
        if !value.is_empty() {
            return value;
        }
    }
    for key in ["CARROT_DEVICE_SERIAL", "DEVICE_SERIAL", "SERIAL"] {
        let value = strip(environment.get(key).map_or("", String::as_str));
        if !value.is_empty() {
            return value.into();
        }
    }
    let serial = strip(hardware_serial);
    if serial.is_empty() {
        "unknown".into()
    } else {
        serial.into()
    }
}
pub fn serial_from_cmdline(line: &str) -> Option<&str> {
    line.split(' ')
        .filter_map(|field| {
            let mut parts = field.split('=');
            match (parts.next(), parts.next(), parts.next()) {
                (Some("androidboot.serialno"), Some(value), None) => Some(value),
                _ => None,
            }
        })
        .next_back()
}
pub fn hardware_serial() -> String {
    if !Path::new("/TICI").is_file() {
        return String::new();
    }
    fs::read_to_string("/proc/cmdline")
        .ok()
        .and_then(|line| serial_from_cmdline(&line).map(str::to_owned))
        .unwrap_or_default()
}
pub fn upload_metadata(
    params: Option<&Params>,
    repo: &Path,
    environment: &BTreeMap<String, String>,
    serial: &str,
    logger: &mut Logger,
) -> Value {
    json!({"carName":param_text(params,"CarName","none",logger),"dongleId":param_text(params,"DongleId","unknown",logger),"serial":device_serial(params,environment,serial,logger),"branch":git_text(repo,&["branch","--show-current"],"unknown"),"commit":git_text(repo,&["rev-parse","--short","HEAD"],"unknown"),"commitDate":git_text(repo,&["show","-s","--date=format:%Y-%m-%d %H:%M:%S","--format=%cd","HEAD"],"unknown")})
}
pub fn fields(value: &Value) -> Result<Fields, Error> {
    serde_json::from_value::<WireValue>(value.clone())
        .map_err(Error::from)
        .and_then(|value| match value {
            WireValue::Object(fields) => Ok(fields),
            _ => Err(Error::Runtime("metadata must be an object".into())),
        })
}
pub fn runtime_paths() -> (PathBuf, PathBuf) {
    let repo = env::var_os("CARROT_REPO_DIR")
        .map_or_else(|| PathBuf::from("/data/openpilot"), PathBuf::from);
    let data =
        env::var_os("CARROT_DATA_DIR").map_or_else(|| PathBuf::from("/data/carrot"), PathBuf::from);
    (repo, data.join("state/web_settings.json"))
}
