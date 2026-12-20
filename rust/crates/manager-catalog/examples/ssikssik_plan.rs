//! Offline policy replay. No Params files, device nodes, IPC or processes.
use openpilot_manager_catalog::{
    catalog, hda1_ccnc, Bt2Schedule, Error, GpsPaths, ImportConfig, Parameters, State,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::{self, BufRead};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    device: String,
    #[serde(default)]
    os_modem: bool,
    webcam: bool,
    external: bool,
    connect: bool,
    bodyteleop: bool,
    frames: Vec<Frame>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    now: u64,
    started: bool,
    not_car: bool,
    brand: String,
    flags: u32,
    tty: bool,
    quectel: bool,
    jetlink: bool,
    waiting: bool,
    running: bool,
    params: BTreeMap<String, i32>,
}

struct Params(BTreeMap<String, i32>);
impl Parameters for Params {
    fn get_bool(&mut self, key: &str) -> Result<bool, Error> {
        Ok(self.get_int(key)? == 1)
    }
    fn get_bool_default(&mut self, key: &str) -> Result<bool, Error> {
        self.get_bool(key)
    }
    fn get_int(&mut self, key: &str) -> Result<i32, Error> {
        Ok(self.0.get(key).copied().unwrap_or_default())
    }
    fn put_bool(&mut self, key: &str, value: bool) -> Result<(), Error> {
        self.0.insert(key.to_owned(), i32::from(value));
        Ok(())
    }
}
impl GpsPaths for Frame {
    fn exists(&mut self, path: &str) -> bool {
        match path {
            "/dev/ttyHS0" => self.tty,
            "/persist/comma/use-quectel-gps" => self.quectel,
            _ => panic!("unexpected GPS probe {path}"),
        }
    }
}

fn replay(input: Scenario) -> Result<serde_json::Value, Error> {
    let pc = matches!(input.device.as_str(), "linux" | "darwin");
    let mut entries = catalog(ImportConfig {
        pc,
        tici: !pc,
        mici: input.device == "mici",
        original_tici: openpilot_runtime_core::uses_qmi_modem(&input.device),
        os_modem: input.os_modem,
        webcam: input.webcam,
        carrot_web_external: input.external,
        connect: input.connect,
        darwin: input.device == "darwin",
        bodyteleop_available: input.bodyteleop,
        bt2_waiting: input.frames.first().is_some_and(|f| f.waiting),
    });
    let mut schedule = Bt2Schedule::default();
    let mut decisions = Vec::new();
    for mut frame in input.frames {
        let mut params = Params(std::mem::take(&mut frame.params));
        let state = State {
            started: frame.started,
            not_car: frame.not_car,
            jetlink_available: frame.jetlink,
            hda1_ccnc: hda1_ccnc(&frame.brand, frame.flags),
            bt2_due: schedule.due(frame.now, frame.started, frame.running, frame.waiting),
        };
        let mut run = Vec::new();
        for entry in &mut entries {
            if entry.enabled && entry.predicate.evaluate(state, &mut params, &mut frame)? {
                run.push(entry.name);
            }
        }
        decisions.push(json!([run, params.get_bool("UbloxAvailable")?]));
    }
    Ok(json!({
        "entries":entries.iter().map(|e| (e.name,e.enabled,e.restart_if_crash)).collect::<Vec<_>>(),
        "decisions":decisions,
    }))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for line in io::stdin().lock().lines() {
        println!("{}", replay(serde_json::from_str(&line?)?)?);
    }
    Ok(())
}
