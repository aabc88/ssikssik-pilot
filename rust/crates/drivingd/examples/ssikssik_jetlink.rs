//! JSON-lines replay only. No device, network, Params or GPU access.
use openpilot_jetlink::{
    adapter::Adapter,
    contract::WARPED_BYTES,
    jetson_pick,
    recovery::{Cable, Recovery, Role},
    route_map,
    runtime::CameraGate,
};
use serde_json::{json, Value};
use std::io::{self, BufRead};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut tracker = openpilot_driving_modeld::navigation::Tracker::default();
    let mut gate = CameraGate::default();
    let mut port = Recovery::default();
    let mut outputs = 0;
    let mut adapter = None;
    let mut previous = None;
    let pixels = vec![0; WARPED_BYTES];
    for line in io::stdin().lock().lines() {
        let v: Value = serde_json::from_str(&line?)?;
        let out = match v[0].as_str().unwrap() {
            "nav" => {
                let steps = v[6]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|step| {
                        let command = openpilot_modeld::navigation::valhalla_type(
                            step[0].as_str().unwrap(),
                            step[1].as_str().unwrap(),
                        );
                        (command.unwrap_or(0), step[2].as_f64().unwrap())
                    })
                    .collect::<Vec<_>>();
                let result = tracker.update(
                    v[1].as_u64(),
                    v[2].as_f64().unwrap(),
                    v[3].as_f64().unwrap(),
                    v[4].as_f64().unwrap(),
                    v[5] == true,
                    &steps,
                );
                json!(result.as_slice())
            }
            "catalog" => json!(openpilot_ssikssik::MODELS
                .iter()
                .map(|&(sha, name, bytes)| (sha, name, bytes, jetson_pick::server_fetch(sha)))
                .collect::<Vec<_>>()),
            "gate" => json!(gate.observe(
                v[1].as_f64().unwrap_or(f64::NAN),
                v[2] == true,
                v[3] == true
            )),
            "new" => {
                port = Recovery::default();
                Value::Null
            }
            "port" => {
                let role = match v[2].as_str() {
                    Some("source") => Role::Source,
                    Some("sink") => Role::Sink,
                    _ => Role::Empty,
                };
                let mut actions = vec![];
                port.step(
                    v[1].as_f64().unwrap(),
                    Cable {
                        role,
                        parked: v[3] == true,
                        busy: v[4] == true,
                        egpu: v[5] == true,
                        jetson: v[6] == true,
                        stalled: v[7] == true,
                        ..Cable::default()
                    },
                    |action| {
                        actions.push(action.name());
                        true
                    },
                );
                json!(actions)
            }
            "model" => {
                let spec = jetson_pick::navigation_pick(v[1].as_str().unwrap())?
                    .unwrap()
                    .spec;
                outputs = spec.output_count()?;
                adapter = Some(Adapter::for_spec(&spec)?);
                previous = None;
                json!(spec.sha256)
            }
            "output" => {
                let seed = v[1].as_u64().unwrap() as usize;
                let raw: Vec<f32> = (0..outputs)
                    .map(|i| (((i * 37 + seed * 101) % 509) as f32 - 254.) / 128.)
                    .collect();
                let p = adapter.as_mut().unwrap().parse(
                    &raw,
                    openpilot_jetlink::Deadline::after(std::time::Duration::from_secs(1))?,
                )?;
                let heads: &[&[f32]] = &[
                    p.plan.as_flattened(),
                    p.plan_std.as_flattened(),
                    &p.pose.mean,
                    &p.pose.std,
                    &p.wide_euler.mean,
                    &p.wide_euler.std,
                    &p.road_transform.mean,
                    &p.road_transform.std,
                    &p.lanes.mean,
                    &p.lanes.std,
                    &p.edges.mean,
                    &p.edges.std,
                    &p.leads.mean,
                    &p.leads.std,
                    &p.lane_prob,
                    &p.lead_prob,
                    &p.meta,
                    &p.desire_state,
                    &p.desire_prediction,
                    &p.direct_action.unwrap(),
                ];
                json!(heads.concat())
            }
            "frame" => {
                let navigation: Vec<f32> = serde_json::from_value(v[4].clone())?;
                let packed = adapter.as_mut().unwrap().prepare_session(
                    &pixels,
                    serde_json::from_value(v[1].clone())?,
                    serde_json::from_value(v[2].clone())?,
                    serde_json::from_value(v[3].clone())?,
                    navigation.as_slice().try_into()?,
                    None,
                    59,
                )?;
                let map = v[5].as_u64().map(|b| vec![b as u8; 65536]);
                let flag = route_map::flags(previous.as_deref(), map.as_deref(), v[6] == true);
                previous = map;
                json!([flag, packed])
            }
            _ => return Err("unknown command".into()),
        };
        println!("{out}");
    }
    Ok(())
}
