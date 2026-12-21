use super::*;
use crate::{
    callbacks::{self, AlertParams},
    car_specific::CarSpecificParams,
    controller::{
        car_frame::CarFrame,
        config::{Config, Mode},
        effects::Personality,
    },
};
use openpilot_cereal::car_capnp::car_params;
use openpilot_logging::Fields;
use openpilot_messaging::state::Options;
use openpilot_msgq::VisionStream;

#[derive(Default)]
struct Params {
    disengage_on_accelerator: bool,
    jetlink_usb: bool,
    jetlink_fault: bool,
    vehicle_navi_route_drive: bool,
    atc_pre_lane_change: bool,
    atc_pre_lane_change_distance: Option<i32>,
    now: f64,
    timestamp_ns: Option<u64>,
    usb_gpu_reads: usize,
    writes: Vec<(String, bool)>,
    removed: Vec<String>,
    offroad: Vec<String>,
    events: Vec<(String, Fields)>,
    durable: ImpactStore,
    volatile: ImpactStore,
}
impl AlertParams for Params {
    fn text(&mut self, _: &str) -> Result<Option<String>, callbacks::Error> {
        Ok(None)
    }
    fn integer(&mut self, name: &str) -> Result<i32, callbacks::Error> {
        if name == "AtcPreLaneChangeDistance" {
            return Ok(self.atc_pre_lane_change_distance.unwrap_or(0));
        }
        Ok(2)
    }
    fn boolean(&mut self, name: &str) -> Result<bool, callbacks::Error> {
        if matches!(name, "UsbGpuLoading" | "UsbGpuActive") {
            self.usb_gpu_reads += 1;
        }
        Ok(match name {
            "DisengageOnAccelerator" => self.disengage_on_accelerator,
            "SsikssikJetlinkUSB" => self.jetlink_usb,
            "VehicleNaviRouteDrive" => self.vehicle_navi_route_drive,
            "AtcPreLaneChange" => self.atc_pre_lane_change,
            _ => false,
        })
    }
}
impl CarSpecificParams for Params {
    type Error = callbacks::Error;
    fn get_bool(&mut self, _: &str) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn put_bool(&mut self, key: &str, value: bool) -> Result<(), Self::Error> {
        self.writes.push((key.into(), value));
        Ok(())
    }
}
impl Effects for Params {
    fn jetlink_fault_active(&mut self) -> bool {
        self.jetlink_fault
    }
    fn impact_update(
        &mut self,
        impact: &mut openpilot_impact_dashcam::ImpactDashcam,
        now: f64,
        allowed: bool,
        trigger: bool,
        quiet: Option<bool>,
        details: serde_json::Value,
    ) -> Result<(), Error> {
        impact.update(
            now,
            allowed,
            trigger,
            quiet,
            details,
            &mut self.durable,
            &mut self.volatile,
        )?;
        Ok(())
    }
    fn presence(&mut self, _: &str) -> Result<bool, Error> {
        Ok(false)
    }
    fn wide_camera(&mut self) -> Result<bool, Error> {
        Ok(false)
    }
    fn personality(&mut self) -> Result<Personality, Error> {
        Ok(Personality::standard())
    }
    fn remove(&mut self, key: &str) -> Result<(), Error> {
        self.removed.push(key.into());
        Ok(())
    }
    fn offroad(&mut self, key: &str, _: Option<&str>) -> Result<(), Error> {
        self.offroad.push(key.into());
        Ok(())
    }
    fn event(&mut self, name: &str, fields: Fields) -> Result<(), Error> {
        self.events.push((name.into(), fields));
        Ok(())
    }
    fn monotonic(&mut self) -> f64 {
        self.now
    }
    fn timestamp(&mut self) -> Result<u64, Error> {
        Ok(self.timestamp_ns.unwrap_or((self.now * 1e9) as u64))
    }
    fn available_streams(&mut self) -> Result<Vec<VisionStream>, Error> {
        Ok(vec![])
    }
}
fn fixture() -> (Controller, Params, State) {
    let mut cp = capnp::message::Builder::new_default();
    cp.init_root::<car_params::Builder>();
    let config = Config::read(cp.get_root_as_reader().unwrap()).unwrap();
    let mode = Mode {
        replay: false,
        simulation: false,
        testing_closet: false,
        device_type: "tici".into(),
        nvme_present: false,
        branch: "dev-md".into(),
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../openpilot/selfdrive/ui/translations");
    let language = openpilot_ui_framework::multilang::Multilang::new(&root, Some("en")).unwrap();
    let mut params = Params {
        now: 1.,
        ..Params::default()
    };
    let mut controller = Controller::new(config, (mode, language), &mut params).unwrap();
    controller.events.clear();
    params.removed.clear();
    let state = State::new(
        &["driverMonitoringState"],
        Options {
            ignore_frequency: vec!["driverMonitoringState".into()],
            ..Options::default()
        },
    )
    .unwrap();
    (controller, params, state)
}
fn packet(now: f64, disabled: bool, locked: bool) -> Vec<u8> {
    let mut m = capnp::message::Builder::new_default();
    let mut root = m.init_root::<log_capnp::event::Builder>();
    root.set_valid(true);
    root.set_log_mono_time((now * 1e9) as u64);
    let mut dm = root.init_driver_monitoring_state();
    dm.set_dm2_disabled(disabled);
    dm.set_lockout(locked);
    dm.set_alert_level(log_capnp::driver_monitoring_state::AlertLevel::Two);
    dm.init_vision_policy_state()
        .set_uncertain_offroad_alert_percent(100);
    capnp::serialize::write_message_to_words(&m)
}
#[test]
fn dm_published_mode_overrides_retired_disable_setting_and_persists_lock_and_release() {
    let (mut c, mut effects, mut state) = fixture();
    state.update(1., &[packet(1., false, true)]).unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(c.events.names().contains(&E::TooDistracted));
    assert_eq!(effects.writes, vec![("DriverTooDistracted".into(), true)]);
    effects.now = 1.05;
    state.update(1.05, &[packet(1.05, false, false)]).unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert_eq!(
        effects.writes.last(),
        Some(&("DriverTooDistracted".into(), false))
    );
}
#[test]
fn disabling_dm_clears_uncertainty_once_and_suppresses_attention_events() {
    let (mut c, mut effects, mut state) = fixture();
    state.update(1., &[packet(1., false, false)]).unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(c.dm_uncertain_alerted);
    c.events.clear();
    state.update(1.05, &[packet(1.05, true, true)]).unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(!c.dm_uncertain_alerted);
    assert!(c.events.names().is_empty());
    assert_eq!(effects.removed, vec!["Offroad_DriverMonitoringUncertain"]);
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert_eq!(effects.removed.len(), 1);
}
#[test]
fn stale_dm_lockout_cannot_write_persistent_state() {
    let (mut c, mut effects, mut state) = fixture();
    effects.now = 2.;
    state.update(2., &[packet(1., false, true)]).unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(effects.writes.is_empty());
}
#[test]
fn driver_camera_is_not_a_controls_readiness_dependency_but_dm_service_is() {
    let (c, _, _) = fixture();
    let (names, options) = c.subscription();
    assert!(!names.contains(&"driverCameraState"));
    assert!(names.contains(&"driverMonitoringState"));
    assert!(!options
        .ignore_alive
        .iter()
        .any(|s| s == "driverMonitoringState"));
    for wide in [false, true] {
        for retired in [0, 1, 2] {
            for simulation in [false, true] {
                assert!(!crate::helpers::camera_packets(wide, retired, simulation)
                    .contains(&"driverCameraState"));
            }
        }
    }
}
#[test]
fn healthy_fallback_excuses_only_the_driver_model_process() {
    let (mut c, mut effects, _) = fixture();
    let mut names = super::super::BASE_TOPICS.to_vec();
    names.push("roadCameraState");
    let ignore: Vec<_> = names
        .iter()
        .filter(|s| **s != "driverMonitoringState")
        .map(|s| s.to_string())
        .collect();
    let mut state = State::new(
        &names,
        Options {
            ignore_alive: ignore.clone(),
            ignore_valid: ignore.clone(),
            ignore_frequency: names.iter().map(|s| s.to_string()).collect(),
            ..Options::default()
        },
    )
    .unwrap();
    let mut dm = capnp::message::Builder::new_default();
    let mut root = dm.init_root::<log_capnp::event::Builder>();
    root.set_valid(true);
    root.set_log_mono_time(1_000_000_000);
    root.init_driver_monitoring_state()
        .set_camera_unavailable(true);
    let mut manager = capnp::message::Builder::new_default();
    let mut root = manager.init_root::<log_capnp::event::Builder>();
    root.set_valid(true);
    let mut p = root.init_manager_state().init_processes(1).get(0);
    p.set_name("dmonitoringmodeld");
    p.set_running(false);
    p.set_should_be_running(true);
    let bytes = vec![
        capnp::serialize::write_message_to_words(&dm),
        capnp::serialize::write_message_to_words(&manager),
    ];
    state.update(1., &bytes).unwrap();
    state.update(1.01, &bytes).unwrap();
    let cs = crate::controller::car_frame::CarFrame::initial().unwrap();
    c.health_events(cs.state().unwrap(), &state, false, &mut effects)
        .unwrap();
    assert!(!c.events.names().contains(&E::ProcessNotRunning));
    c.events.clear();
    let mut root = dm.get_root::<log_capnp::event::Builder>().unwrap();
    root.set_valid(false);
    state
        .update(1.02, &[capnp::serialize::write_message_to_words(&dm)])
        .unwrap();
    c.health_events(cs.state().unwrap(), &state, false, &mut effects)
        .unwrap();
    assert!(c.events.names().contains(&E::ProcessNotRunning));
}
#[test]
fn unhealthy_startup_keeps_ten_second_model_allowance() {
    let (mut controller, mut effects, _) = fixture();
    controller.initialized = false;
    let (names, options) = controller.subscription();
    let names: Vec<String> = names.into_iter().map(str::to_owned).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut state = State::new(&refs, options).unwrap();
    for frame in 0..602 {
        state.update(frame as f64 * 0.01, &[]).unwrap();
    }
    let cs = crate::controller::car_frame::CarFrame::initial().unwrap();
    controller
        .data_sample(cs.state().unwrap(), &mut state, &mut effects)
        .unwrap();
    assert!(
        !controller.initialized,
        "unhealthy model startup must retain the final-source ten-second allowance"
    );
}

#[test]
fn initialized_event_omits_error_and_ignored_topics_when_healthy() {
    let (mut controller, mut effects, _) = fixture();
    controller.initialized = false;
    effects.events.clear();
    let ignore = vec!["alertDebug".to_owned(), "roadCameraState".to_owned()];
    let mut state = State::new(
        &["modelV2", "alertDebug", "roadCameraState"],
        Options {
            ignore_alive: ignore.clone(),
            ignore_frequency: ignore.clone(),
            ignore_valid: ignore,
            ..Options::default()
        },
    )
    .unwrap();
    state
        .mirror(&[openpilot_messaging::state::Mirror {
            name: "modelV2",
            event: None,
            valid: true,
            alive: true,
            receive_time: 1.0,
            log_mono_time: 1_000_000_000,
        }])
        .unwrap();
    let mut cs = capnp::message::Builder::new_default();
    cs.init_root::<openpilot_cereal::car_capnp::car_state::Builder>()
        .set_can_valid(true);
    let cs = cs.get_root_as_reader().unwrap();
    controller.data_sample(cs, &mut state, &mut effects).unwrap();
    assert!(controller.initialized);
    assert_eq!(effects.events.len(), 1);
    let (name, fields) = &effects.events[0];
    assert_eq!(name, "selfdrived.initialized");
    assert!(!fields.contains_key("error"));
    assert_eq!(
        fields.get("timeout"),
        Some(&openpilot_logging::Value::Bool(false))
    );
    let empty = openpilot_logging::Value::Array(vec![]);
    for key in ["invalid", "not_alive", "not_freq_ok"] {
        assert_eq!(fields.get(key), Some(&empty), "unexpected {key}");
    }
}

#[test]
fn initialized_event_marks_error_and_filters_ignored_topics_on_timeout() {
    let (mut controller, mut effects, _) = fixture();
    controller.initialized = false;
    effects.events.clear();
    let ignore = vec!["alertDebug".to_owned(), "roadCameraState".to_owned()];
    let mut state = State::new(
        &["modelV2", "alertDebug", "roadCameraState"],
        Options {
            ignore_alive: ignore.clone(),
            ignore_frequency: ignore.clone(),
            ignore_valid: ignore,
            ..Options::default()
        },
    )
    .unwrap();
    let mut tick = 0u64;
    while state.frame() <= 1000 {
        state.update(tick as f64 * 0.01, &[]).unwrap();
        tick += 1;
    }
    let mut cs = capnp::message::Builder::new_default();
    cs.init_root::<openpilot_cereal::car_capnp::car_state::Builder>()
        .set_can_valid(false);
    let cs = cs.get_root_as_reader().unwrap();
    controller.data_sample(cs, &mut state, &mut effects).unwrap();
    assert!(controller.initialized);
    assert_eq!(effects.events.len(), 1);
    let (name, fields) = &effects.events[0];
    assert_eq!(name, "selfdrived.initialized");
    assert_eq!(
        fields.get("error"),
        Some(&openpilot_logging::Value::Bool(true))
    );
    assert_eq!(
        fields.get("timeout"),
        Some(&openpilot_logging::Value::Bool(true))
    );
    let only_model = openpilot_logging::Value::Array(vec![openpilot_logging::Value::Text(
        "modelV2".into(),
    )]);
    for key in ["invalid", "not_alive", "not_freq_ok"] {
        assert_eq!(fields.get(key), Some(&only_model), "unexpected {key}");
    }
}

#[test]
fn radar_warning_input_is_optional_and_meb_distance_delay_is_separate() {
    let (controller, _, _) = fixture();
    let (names, options) = controller.subscription();
    assert!(names.contains(&"liveTracks"));
    for ignores in [
        &options.ignore_alive,
        &options.ignore_valid,
        &options.ignore_frequency,
    ] {
        assert!(ignores.iter().any(|n| n == "liveTracks"));
    }
    for (brand, flags, delay, expected) in [
        ("volkswagen", 16, 0.8, 0.),
        ("volkswagen", 0, 0.8, 0.8),
        ("hyundai", 16, 0.3, 0.3),
    ] {
        let mut cp = capnp::message::Builder::new_default();
        let mut value = cp.init_root::<car_params::Builder>();
        value.set_brand(brand);
        value.set_flags(flags);
        value.set_radar_delay(delay);
        let config = Config::read(cp.get_root_as_reader().unwrap()).unwrap();
        assert!((config.front_radar_delay - expected).abs() < 1e-7);
    }
}

#[derive(Default)]
struct ImpactStore(std::collections::BTreeMap<String, Vec<u8>>);
impl openpilot_impact_dashcam::Store for ImpactStore {
    fn get(&mut self, key: &str) -> std::io::Result<Option<Vec<u8>>> {
        Ok(self.0.get(key).cloned())
    }
    fn put(&mut self, key: &str, value: &[u8]) -> std::io::Result<()> {
        self.0.insert(key.into(), value.into());
        Ok(())
    }
    fn remove(&mut self, key: &str) -> std::io::Result<()> {
        self.0.remove(key);
        Ok(())
    }
}
#[test]
fn impact_imu_runtime_gate_rejects_invalid_pose_replay_and_stale_sensors() {
    use openpilot_impact_dashcam::ImpactDashcam;
    for blocked in 0..7 {
        let (mut c, mut p, _) = fixture();
        c.initialized = true;
        c.impact = Some(ImpactDashcam::new(&mut p.durable, &mut p.volatile).unwrap());
        match blocked {
            1 => c.mode.replay = true,
            2 => c.mode.simulation = true,
            3 => c.config.not_car = true,
            4 => c.config.passive = true,
            _ => {}
        }
        let names = [
            "accelerometer",
            "livePose",
            "liveCalibration",
            "deviceState",
        ];
        let mut s = State::new(
            &names,
            Options {
                ignore_frequency: names.iter().map(|n| (*n).into()).collect(),
                ..Options::default()
            },
        )
        .unwrap();
        for (now, stamp) in [(1., 1.), (1.01, 1.01)] {
            p.now = now;
            let mut sensor = capnp::message::Builder::new_default();
            let mut e = sensor.init_root::<log_capnp::event::Builder>();
            e.set_valid(true);
            e.set_log_mono_time((now * 1e9) as u64);
            let mut a = e.init_accelerometer();
            a.set_timestamp((if blocked == 6 { stamp - 1. } else { stamp } * 1e9) as i64);
            a.set_source(log_capnp::sensor_event_data::SensorSource::Lsm6ds3);
            let mut v = a.init_acceleration().init_v(3);
            v.set(0, 9.81);
            v.set(1, 0.);
            v.set(2, -16.);
            let mut pose_message = capnp::message::Builder::new_default();
            let mut e = pose_message.init_root::<log_capnp::event::Builder>();
            e.set_valid(true);
            e.set_log_mono_time((now * 1e9) as u64);
            let mut pose = e.init_live_pose();
            pose.set_timestamp((now * 1e9) as u64);
            pose.set_inputs_o_k(true);
            pose.set_sensors_o_k(true);
            pose.set_posenet_o_k(true);
            pose.init_orientation_n_e_d().set_valid(blocked != 5);
            let mut calibration = capnp::message::Builder::new_default();
            let mut e = calibration.init_root::<log_capnp::event::Builder>();
            e.set_valid(true);
            let mut cal = e.init_live_calibration();
            cal.set_cal_status(log_capnp::live_calibration_data::Status::Calibrated);
            cal.init_rpy_calib(3);
            let mut device = capnp::message::Builder::new_default();
            let mut e = device.init_root::<log_capnp::event::Builder>();
            e.set_valid(true);
            e.init_device_state().set_started(true);
            s.update(
                now,
                &[sensor, pose_message, calibration, device]
                    .iter()
                    .map(capnp::serialize::write_message_to_words)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
            let car = crate::controller::car_frame::CarFrame::initial().unwrap();
            c.update_impact(car.state().unwrap(), &s, &mut p).unwrap();
        }
        assert_eq!(
            c.impact.as_ref().unwrap().pending,
            blocked == 0,
            "gate {blocked}"
        );
    }
}

#[test]
fn road_camera_imu_and_radar_loss_and_recovery_are_observable() {
    let (mut c, mut effects, _) = fixture();
    c.camera_packets = vec!["roadCameraState".into()];
    let (names, mut options) = c.subscription();
    options.ignore_frequency = names.iter().map(|name| name.to_string()).collect();
    let mut state = State::new(&names, options).unwrap();
    let car = crate::controller::car_frame::CarFrame::initial().unwrap();
    let mut events = |now: f64, failure: bool| {
        let mut batch = vec![];
        for name in [
            "roadCameraState",
            "accelerometer",
            "gyroscope",
            "radarState",
        ] {
            if failure && name != "radarState" {
                continue;
            }
            let mut msg = capnp::message::Builder::new_default();
            let mut root = msg.init_root::<log_capnp::event::Builder>();
            root.set_log_mono_time((now * 1e9) as u64);
            root.set_valid(!failure);
            match name {
                "roadCameraState" => {
                    root.init_road_camera_state();
                }
                "accelerometer" => {
                    root.init_accelerometer();
                }
                "gyroscope" => {
                    root.init_gyroscope();
                }
                _ => root
                    .init_radar_state()
                    .init_radar_errors()
                    .set_radar_fault(failure),
            }
            batch.push(capnp::serialize::write_message_to_words(&msg));
        }
        effects.now = now;
        state.update(now, &batch).unwrap();
        c.events.clear();
        c.health_events(car.state().unwrap(), &state, false, &mut effects)
            .unwrap();
        c.motion_events(car.state().unwrap(), &state, &mut effects)
            .unwrap();
        [E::CameraMalfunction, E::SensorDataInvalid, E::RadarFault]
            .map(|e| c.events.names().contains(&e))
    };
    events(1., false);
    assert_eq!(events(1.01, false), [false; 3]);
    assert_eq!(events(1.02, true), [false, false, true]);
    for i in 3..=1001 {
        events(1. + i as f64 * 0.01, true);
    }
    assert_eq!(events(11.02, true), [true; 3]);
    assert_eq!(events(11.03, false), [false; 3]);
}

#[test]
fn pedal_events_follow_edges_standstill_and_accelerator_setting() {
    use openpilot_cereal::car_capnp::car_state;
    let (mut c, mut effects, _) = fixture();
    c.initialized = true;
    let (names, options) = c.subscription();
    let mut state = State::new(&names, options).unwrap();
    state.update(1., &[packet(1., false, false)]).unwrap();
    // Drive update_events with actual consecutive CarState messages. Separate
    // the pedal decision from unrelated missing services in this fixture.
    for gas_mode in [false, true] {
        effects.disengage_on_accelerator = gas_mode;
        for pedal in ["brake", "regen", "gas"] {
            c.previous = CarFrame::initial().unwrap();
            for (pressed, stopped, expected) in [
                (false, true, false),
                (true, true, pedal != "gas" || gas_mode),
                (true, true, false),
                (true, false, pedal != "gas"),
                (false, false, false),
                (true, false, pedal != "gas" || gas_mode),
            ] {
                let mut msg = capnp::message::Builder::new_default();
                let mut cs = msg.init_root::<car_state::Builder>();
                cs.set_can_valid(true);
                cs.set_standstill(stopped);
                cs.set_brake_pressed(pressed && pedal == "brake");
                cs.set_regen_braking(pressed && pedal == "regen");
                cs.set_gas_pressed(pressed && pedal == "gas");
                let frame = CarFrame::read(capnp::serialize::write_message_to_words(&msg)).unwrap();
                c.update_events(frame.state().unwrap(), &state, false, &mut effects)
                    .unwrap();
                assert_eq!(
                    c.events.names().contains(&E::PedalPressed),
                    expected,
                    "{pedal} pressed={pressed} stopped={stopped} gas_mode={gas_mode}"
                );
                c.previous = frame;
            }
        }
    }
}

#[test]
fn single_imu_loss_during_override_requires_fresh_enable_after_cancel() {
    use crate::state::{EventType, State as DriveState};
    for missing_gyro in [false, true] {
        let (mut c, mut effects, _) = fixture();
        let (names, options) = c.subscription();
        let mut state = State::new(&names, options).unwrap();
        let car = CarFrame::initial().unwrap();
        let mut tick = |frame: usize, extra: &[E], expected| {
            let now = 1. + frame as f64 * 0.01;
            let mut batch = vec![];
            for gyro in [true, false] {
                if gyro == missing_gyro && (1..=1002).contains(&frame) {
                    continue;
                }
                let mut msg = capnp::message::Builder::new_default();
                let mut root = msg.init_root::<log_capnp::event::Builder>();
                root.set_valid(true);
                root.set_log_mono_time((now * 1e9) as u64);
                if gyro {
                    root.init_gyroscope();
                } else {
                    root.init_accelerometer();
                }
                batch.push(capnp::serialize::write_message_to_words(&msg));
            }
            effects.now = now;
            state.update(now, &batch).unwrap();
            c.events.clear();
            c.motion_events(car.state().unwrap(), &state, &mut effects)
                .unwrap();
            assert_eq!(
                c.events.names().contains(&E::SensorDataInvalid),
                (1001..=1002).contains(&frame)
            );
            for name in extra {
                c.events.add(*name, false);
            }
            let categories = c
                .events
                .names()
                .iter()
                .flat_map(|name| c.events.categories(*name).map(|item| item.category))
                .collect::<Vec<_>>();
            c.state_machine.update(&categories);
            assert_eq!(c.state_machine.state, expected, "frame {frame}");
            if frame == 1002 {
                assert!(c
                    .state_machine
                    .current_alert_types
                    .contains(&EventType::UserDisable));
            }
        };
        tick(0, &[E::ButtonEnable], DriveState::Enabled);
        for frame in 1..=1000 {
            tick(frame, &[E::SteerOverride], DriveState::Overriding);
        }
        tick(1001, &[E::SteerOverride], DriveState::SoftDisabling);
        tick(1002, &[E::ButtonCancel, E::CanError], DriveState::Disabled);
        tick(1003, &[], DriveState::Disabled);
        tick(1004, &[E::ButtonEnable], DriveState::Enabled);
    }
}

#[test]
fn sleep_warning_emits_only_when_updated_without_active_alert() {
    use log_capnp::driver_monitoring_state::{AlertLevel, MonitoringPolicy};

    let sleep_packet = |now: f64, disabled: bool, level: AlertLevel, warning: bool| {
        let mut msg = capnp::message::Builder::new_default();
        let mut root = msg.init_root::<log_capnp::event::Builder>();
        root.set_valid(true);
        root.set_log_mono_time((now * 1e9) as u64);
        let mut dm = root.init_driver_monitoring_state();
        dm.set_dm2_disabled(disabled);
        dm.set_active_policy(MonitoringPolicy::Vision);
        dm.set_alert_level(level);
        dm.init_vision_policy_state()
            .init_always_on_sleep()
            .set_warning(warning);
        capnp::serialize::write_message_to_words(&msg)
    };

    let (mut c, mut effects, mut state) = fixture();

    // Fresh updated packet with warning=true and AlertLevel::None emits E::SleepWarning.
    state
        .update(1.0, &[sleep_packet(1.0, false, AlertLevel::None, true)])
        .unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(c.events.names().contains(&E::SleepWarning));

    // Same warning latched on a tick with no new driverMonitoringState (!updated) is suppressed.
    c.events.clear();
    effects.now = 1.01;
    state.update(1.01, &[]).unwrap();
    assert!(!state.topic("driverMonitoringState").unwrap().updated);
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(!c.events.names().contains(&E::SleepWarning));

    // Active distraction alert suppresses E::SleepWarning even when updated and warning=true.
    for (i, level) in [AlertLevel::One, AlertLevel::Two, AlertLevel::Three]
        .into_iter()
        .enumerate()
    {
        c.events.clear();
        let now = 1.05 + i as f64 * 0.05;
        effects.now = now;
        state
            .update(now, &[sleep_packet(now, false, level, true)])
            .unwrap();
        c.driver_monitoring(&state, &mut effects).unwrap();
        assert!(
            !c.events.names().contains(&E::SleepWarning),
            "level {level:?} must suppress SleepWarning"
        );
    }

    // Disabled DM suppresses E::SleepWarning.
    c.events.clear();
    effects.now = 1.25;
    state
        .update(1.25, &[sleep_packet(1.25, true, AlertLevel::None, true)])
        .unwrap();
    c.driver_monitoring(&state, &mut effects).unwrap();
    assert!(!c.events.names().contains(&E::SleepWarning));
}

#[test]
fn big_model_settling_skips_param_reads_after_model_startup_complete() {
    let build_state = |c: &Controller, invalid: &str| -> State {
        let (names, _) = c.subscription();
        let active = [
            "pandaStates",
            "radarState",
            "livePose",
            "roadCameraState",
            "liveTorqueParameters",
        ];
        let ignore_other: Vec<String> = names
            .iter()
            .filter(|name| !active.contains(name))
            .map(|name| (*name).to_owned())
            .collect();
        let mut state = State::new(
            &names,
            Options {
                ignore_alive: ignore_other.clone(),
                ignore_valid: ignore_other,
                ignore_frequency: names.iter().map(|name| (*name).to_owned()).collect(),
                ..Options::default()
            },
        )
        .unwrap();
        let mut batch = Vec::new();
        for name in active {
            let mut msg = capnp::message::Builder::new_default();
            let mut root = msg.init_root::<log_capnp::event::Builder>();
            root.set_log_mono_time(1_000_000_000);
            root.set_valid(name != invalid);
            match name {
                "pandaStates" => {
                    root.init_panda_states(0);
                }
                "radarState" => {
                    root.init_radar_state();
                }
                "livePose" => {
                    let mut pose = root.init_live_pose();
                    pose.set_inputs_o_k(true);
                    pose.set_sensors_o_k(true);
                    pose.set_posenet_o_k(true);
                }
                "liveTorqueParameters" => {
                    root.init_live_torque_parameters();
                }
                _ => {
                    root.init_road_camera_state();
                }
            }
            batch.push(capnp::serialize::write_message_to_words(&msg));
        }
        state.update(1.0, &batch).unwrap();
        state
    };

    let mut car_msg = capnp::message::Builder::new_default();
    car_msg
        .init_root::<car_state::Builder>()
        .set_can_valid(true);
    let car = CarFrame::read(capnp::serialize::write_message_to_words(&car_msg)).unwrap();

    for healthy in [true, false] {
        let (mut c, mut effects, _) = fixture();
        c.model_startup_complete = true;
        effects.usb_gpu_reads = 0;
        let state = build_state(&c, if healthy { "" } else { "radarState" });
        c.health_events(car.state().unwrap(), &state, false, &mut effects)
            .unwrap();
        assert_eq!(
            effects.usb_gpu_reads, 0,
            "healthy={healthy}: must not read UsbGpu params after model_startup_complete"
        );
        assert!(!c.events.names().contains(&E::SelfdriveInitializing));
        assert_eq!(
            c.events.names().contains(&E::CommIssue),
            !healthy,
            "healthy={healthy}"
        );
    }

    // Before model_startup_complete is latched, big_model_settling reads both params.
    let (mut c, mut effects, _) = fixture();
    c.model_startup_complete = false;
    effects.usb_gpu_reads = 0;
    let state = build_state(&c, "radarState");
    c.health_events(car.state().unwrap(), &state, false, &mut effects)
        .unwrap();
    assert_eq!(effects.usb_gpu_reads, 2);

    // Pose and radar may be ready one torqued publication before torque is valid.
    let (mut c, mut effects, _) = fixture();
    c.big_model_loading = true;
    effects.now = 100.;
    let pending = build_state(&c, "liveTorqueParameters");
    c.health_events(car.state().unwrap(), &pending, false, &mut effects)
        .unwrap();
    assert!(!c.model_startup_complete);
    assert!(c.events.names().contains(&E::SelfdriveInitializing));
    assert!(!c.events.names().contains(&E::CommIssue));
    c.events.clear();
    effects.now += 5.;
    c.health_events(car.state().unwrap(), &pending, false, &mut effects)
        .unwrap();
    assert!(c.events.names().contains(&E::CommIssue));
    c.events.clear();
    let ready = build_state(&c, "");
    c.health_events(car.state().unwrap(), &ready, false, &mut effects)
        .unwrap();
    assert!(c.model_startup_complete);
}

#[test]
fn cutin_events_enforces_speed_floor_track_id_crossing_and_memory() {
    let (mut c, mut effects, _) = fixture();
    c.enabled = true;
    let mut state = State::new(
        &["radarState"],
        Options {
            ignore_frequency: vec!["radarState".into()],
            ..Options::default()
        },
    )
    .unwrap();

    let car_with_speed = |v_ego: f32| -> CarFrame {
        let mut msg = capnp::message::Builder::new_default();
        msg.init_root::<car_state::Builder>().set_v_ego(v_ego);
        CarFrame::read(capnp::serialize::write_message_to_words(&msg)).unwrap()
    };

    let radar_packet =
        |now: f64, track: Option<(i32, f32, f32, f32, f32)>| -> Vec<u8> {
            let mut msg = capnp::message::Builder::new_default();
            let mut root = msg.init_root::<log_capnp::event::Builder>();
            root.set_valid(true);
            root.set_log_mono_time((now * 1e9) as u64);
            let mut radar = root.init_radar_state();
            if let Some((track_id, d_rel, y_rel, v_rel, v_lat)) = track {
                {
                    let mut list = radar.reborrow().init_leads_cut_in(1);
                    let mut lead = list.reborrow().get(0);
                    lead.set_radar_track_id(track_id);
                    lead.set_d_rel(d_rel);
                    lead.set_y_rel(y_rel);
                    lead.set_v_rel(v_rel);
                    lead.set_v_lat(v_lat);
                    lead.set_status(true);
                }
                let mut lead_two = radar.init_lead_two();
                lead_two.set_radar_track_id(track_id);
                lead_two.set_d_rel(d_rel);
                lead_two.set_y_rel(y_rel);
                lead_two.set_v_rel(v_rel);
                lead_two.set_v_lat(v_lat);
                lead_two.set_status(true);
            }
            capnp::serialize::write_message_to_words(&msg)
        };

    let mut run_cutin =
        |now: f64, v_ego: f32, track: Option<(i32, f32, f32, f32, f32)>| -> bool {
            effects.now = now;
            state.update(now, &[radar_packet(now, track)]).unwrap();
            c.events.clear();
            let car = car_with_speed(v_ego);
            c.cutin_events(car.state().unwrap(), &state, &mut effects)
                .unwrap();
            c.events.names().contains(&E::RadarCutin)
        };

    // 1. Speed floor: v_ego < 15 km/h suppresses cut-in alert.
    assert!(!run_cutin(1.0, (14.9 / 3.6) as f32, Some((77, 30.0, -1.2, -1.0, 1.5))));
    // 2. track_id == 0 (forced-SCC fallback) is rejected.
    assert!(!run_cutin(1.1, 20.0, Some((0, 30.0, -1.2, -1.0, 1.5))));
    // 3. Crossing traffic |v_lat| > 4.0 m/s is rejected.
    assert!(!run_cutin(1.2, 20.0, Some((77, 30.0, -1.2, -1.0, -5.5))));
    // 4. Valid cut-in at speed >= 15 km/h triggers once, then 3.0s memory deduplicates.
    assert!(run_cutin(10.0, 20.0, Some((77, 30.0, -1.2, -1.0, 1.5))));
    assert!(!run_cutin(10.5, 20.0, None));
    assert!(!run_cutin(11.5, 20.0, Some((77, 30.5, 0.9, -1.2, 1.2))));
    assert!(!run_cutin(12.0, 20.0, None));
    // After > 3.0s since last seen at t=11.5 (15.0 - 11.5 = 3.5 > 3.0), alerts again.
    assert!(run_cutin(15.0, 20.0, Some((77, 30.8, 1.1, -1.0, 1.0))));
}

#[test]
fn lane_events_latches_overtake_notices_gates_atc_audio_and_uses_timestamp() {
    use openpilot_cereal::log_capnp::{LaneChangeDirection as LCD, LaneChangeState as LCS};

    let build_lane_state = || -> State {
        State::new(
            &["modelV2", "carrotMan"],
            Options {
                ignore_frequency: vec!["modelV2".into(), "carrotMan".into()],
                ..Options::default()
            },
        )
        .unwrap()
    };

    let send_lane = |state: &mut State,
                     now: f64,
                     model_valid: bool,
                     lc_state: LCS,
                     dir: LCD,
                     auto_dir: LCD,
                     keep_right: bool,
                     atc_lc: bool,
                     atc_type: &str| {
        let mut m = capnp::message::Builder::new_default();
        let mut root = m.init_root::<log_capnp::event::Builder>();
        root.set_valid(model_valid);
        root.set_log_mono_time((now * 1e9) as u64);
        let mut meta = root.init_model_v2().init_meta();
        meta.set_lane_change_state(lc_state);
        meta.set_lane_change_direction(dir);
        meta.set_auto_overtake_direction(auto_dir);
        meta.set_keep_right_lane_change(keep_right);
        meta.set_atc_lane_change(atc_lc);

        let mut cm = capnp::message::Builder::new_default();
        let mut croot = cm.init_root::<log_capnp::event::Builder>();
        croot.set_valid(true);
        croot.set_log_mono_time((now * 1e9) as u64);
        croot.init_carrot_man().set_atc_type(atc_type);

        state
            .update(
                now,
                &[
                    capnp::serialize::write_message_to_words(&m),
                    capnp::serialize::write_message_to_words(&cm),
                ],
            )
            .unwrap();
    };

    let car = CarFrame::initial().unwrap();

    // 1. All three lane notices latch on start, suppress AudioLaneChange, persist through
    // finishing, and clear on Off.
    for (dir, auto_dir, keep_right, atc_type, expected) in [
        (LCD::Left, LCD::Left, false, "fork left", E::AutoOvertake),
        (LCD::Right, LCD::Right, false, "fork right", E::AutoOvertakeReturn),
        (LCD::Right, LCD::None, true, "fork right", E::KeepRightLane),
    ] {
        let (mut c, mut effects, _) = fixture();
        let mut state = build_lane_state();

        send_lane(&mut state, 1.0, true, LCS::Off, dir, auto_dir, keep_right, true, atc_type);
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, None);

        send_lane(
            &mut state,
            1.05,
            true,
            LCS::PreLaneChange,
            dir,
            auto_dir,
            keep_right,
            true,
            atc_type,
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, None);
        assert!(!c.events.names().contains(&E::AudioLaneChange));

        send_lane(
            &mut state,
            1.1,
            true,
            LCS::LaneChangeStarting,
            dir,
            auto_dir,
            keep_right,
            true,
            atc_type,
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, Some(expected));
        assert!(c.lane_notice_chime);
        assert!(c.events.names().contains(&expected));
        assert!(!c.events.names().contains(&E::LaneChange));
        assert!(
            !c.events.names().contains(&E::AudioLaneChange),
            "lane notice {expected:?} must suppress AudioLaneChange"
        );

        send_lane(
            &mut state,
            1.15,
            true,
            LCS::LaneChangeFinishing,
            dir,
            auto_dir,
            keep_right,
            true,
            atc_type,
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, Some(expected));
        assert!(c.events.names().contains(&expected));

        send_lane(&mut state, 1.2, true, LCS::Off, dir, auto_dir, keep_right, true, atc_type);
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, None);
        assert!(!c.lane_notice_chime);
    }

    // 2. Late/contradictory origin during an active manual change must not relabel it.
    {
        let (mut c, mut effects, _) = fixture();
        let mut state = build_lane_state();
        send_lane(&mut state, 1.0, true, LCS::Off, LCD::Right, LCD::None, false, false, "");
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        send_lane(
            &mut state,
            1.05,
            true,
            LCS::LaneChangeStarting,
            LCD::Right,
            LCD::None,
            false,
            false,
            "",
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, None);
        assert!(c.events.names().contains(&E::LaneChange));

        send_lane(
            &mut state,
            1.1,
            true,
            LCS::LaneChangeStarting,
            LCD::Right,
            LCD::Right,
            false,
            false,
            "",
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, None);
        assert!(c.events.names().contains(&E::LaneChange));
    }

    // 3. Recovery after invalid modelV2 and skipping directly to Finishing restore banner silently.
    {
        let (mut c, mut effects, _) = fixture();
        let mut state = build_lane_state();
        send_lane(
            &mut state,
            1.0,
            false,
            LCS::LaneChangeStarting,
            LCD::Right,
            LCD::None,
            true,
            true,
            "fork right",
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, None);
        assert!(!c.lane_notice_chime);

        send_lane(
            &mut state,
            1.05,
            true,
            LCS::LaneChangeStarting,
            LCD::Right,
            LCD::None,
            true,
            true,
            "fork right",
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, Some(E::KeepRightLane));
        assert!(!c.lane_notice_chime);
        assert!(!c.events.names().contains(&E::AudioLaneChange));

        // Direct PreLaneChange -> LaneChangeFinishing also restores silently.
        send_lane(&mut state, 1.1, true, LCS::PreLaneChange, LCD::Right, LCD::None, true, true, "");
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        send_lane(
            &mut state,
            1.15,
            true,
            LCS::LaneChangeFinishing,
            LCD::Right,
            LCD::None,
            true,
            true,
            "",
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, Some(E::KeepRightLane));
        assert!(!c.lane_notice_chime);
    }

    // 4. keepRightLaneChange on a Left move must not latch KeepRightLane.
    {
        let (mut c, mut effects, _) = fixture();
        let mut state = build_lane_state();
        send_lane(&mut state, 1.0, true, LCS::Off, LCD::Left, LCD::None, true, false, "");
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        send_lane(
            &mut state,
            1.05,
            true,
            LCS::LaneChangeStarting,
            LCD::Left,
            LCD::None,
            true,
            false,
            "",
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert_eq!(c.lane_notice, None);
        assert!(c.events.names().contains(&E::LaneChange));
    }

    // 5. Ordinary ATC lane start without overtake notice emits AudioLaneChange, and
    // turn left uses effects.timestamp()? rather than (monotonic * 1e9) as u64.
    {
        let (mut c, mut effects, _) = fixture();
        let mut state = build_lane_state();
        effects.now = 1.0;
        effects.timestamp_ns = Some(987_654_321_012);
        send_lane(
            &mut state,
            1.0,
            true,
            LCS::PreLaneChange,
            LCD::Right,
            LCD::None,
            false,
            true,
            "fork right",
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();

        send_lane(
            &mut state,
            1.05,
            true,
            LCS::LaneChangeStarting,
            LCD::Right,
            LCD::None,
            false,
            true,
            "fork right",
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert!(c.events.names().contains(&E::AudioLaneChange));
        assert!(c.events.names().contains(&E::LaneChange));

        send_lane(
            &mut state,
            1.1,
            true,
            LCS::Off,
            LCD::None,
            LCD::None,
            false,
            false,
            "turn left",
        );
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects).unwrap();
        assert!(c.events.names().contains(&E::AudioTurn));
        assert_eq!(c.atc_turn_start, 987_654_321_012);
        assert_eq!(c.atc_turn_direction, LCD::Left);
    }
}

#[test]
fn controller_step_disables_to_zero_authority_on_fault_and_never_auto_reengages_on_recovery() {
    use crate::controller::effects::Publications;
    use openpilot_cereal::car_capnp::car_state::GearShifter;
    use openpilot_cereal::log_capnp::selfdrive_state::OpenpilotState;

    #[derive(Default)]
    struct Capture {
        selfdrive_state: Option<Vec<u8>>,
        onroad_events: Option<Vec<u8>>,
    }
    impl Publications for Capture {
        fn send(&mut self, topic: &str, bytes: &[u8]) -> Result<(), Error> {
            match topic {
                "selfdriveState" => self.selfdrive_state = Some(bytes.to_vec()),
                "onroadEvents" => self.onroad_events = Some(bytes.to_vec()),
                _ => {}
            }
            Ok(())
        }
    }

    let decode_state = |capture: &Capture| -> (bool, bool, OpenpilotState, bool) {
        let bytes = capture.selfdrive_state.as_ref().expect("selfdriveState published");
        let reader = capnp::serialize::read_message(
            std::io::Cursor::new(bytes),
            capnp::message::ReaderOptions::new(),
        )
        .unwrap();
        let event = reader.get_root::<log_capnp::event::Reader<'_>>().unwrap();
        match event.which().unwrap() {
            log_capnp::event::Which::SelfdriveState(s) => {
                let s = s.unwrap();
                (
                    s.get_enabled(),
                    s.get_active(),
                    s.get_state().unwrap(),
                    s.get_engageable(),
                )
            }
            _ => panic!("expected selfdriveState event"),
        }
    };

    let decode_events = |capture: &Capture| -> Vec<E> {
        let bytes = capture.onroad_events.as_ref().expect("onroadEvents published");
        let reader = capnp::serialize::read_message(
            std::io::Cursor::new(bytes),
            capnp::message::ReaderOptions::new(),
        )
        .unwrap();
        let event = reader.get_root::<log_capnp::event::Reader<'_>>().unwrap();
        match event.which().unwrap() {
            log_capnp::event::Which::OnroadEvents(list) => list
                .unwrap()
                .iter()
                .map(|item| item.get_name().unwrap())
                .collect(),
            _ => panic!("expected onroadEvents event"),
        }
    };

    let mut cp = capnp::message::Builder::new_default();
    {
        let mut params = cp.init_root::<car_params::Builder>();
        params.set_brand("hyundai");
        params.set_pcm_cruise(false);
    }
    let config = Config::read(cp.get_root_as_reader().unwrap()).unwrap();
    let mode = Mode {
        replay: false,
        simulation: false,
        testing_closet: false,
        device_type: "mici".into(),
        nvme_present: false,
        branch: "dev-md".into(),
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../openpilot/selfdrive/ui/translations");
    let language = openpilot_ui_framework::multilang::Multilang::new(&root, Some("en")).unwrap();
    let mut effects = Params {
        now: 1.0,
        ..Params::default()
    };
    let mut c = Controller::new(config, (mode, language), &mut effects).unwrap();
    c.initialized = true;
    c.startup_event = None;
    c.events.clear();

    let live = [
        "pandaStates",
        "radarState",
        "deviceState",
        "liveCalibration",
        "livePose",
        "modelV2",
        "roadCameraState",
        "driverMonitoringState",
        "accelerometer",
        "gyroscope",
    ];
    let mut state = {
        let (names, _) = c.subscription();
        let ignore_other: Vec<String> = names
            .iter()
            .filter(|name| !live.contains(name))
            .map(|name| (*name).to_owned())
            .collect();
        State::new(
            &names,
            Options {
                ignore_alive: ignore_other.clone(),
                ignore_valid: ignore_other,
                ignore_frequency: names.iter().map(|name| (*name).to_owned()).collect(),
                ..Options::default()
            },
        )
        .unwrap()
    };

    let mut pubs = Capture::default();
    let mut frame_idx = 0u64;
    let mut step_drive = |can_valid: bool, button_enable: bool, radar_fault: bool| {
        frame_idx += 1;
        let now = 1.0 + frame_idx as f64 * 0.01;
        effects.now = now;
        let stamp = (now * 1e9) as u64;

        let mut batch = Vec::with_capacity(live.len());
        for name in live {
            let mut msg = capnp::message::Builder::new_default();
            let mut root = msg.init_root::<log_capnp::event::Builder>();
            root.set_log_mono_time(stamp);
            root.set_valid(!(radar_fault && name == "radarState"));
            match name {
                "pandaStates" => {
                    root.init_panda_states(0);
                }
                "radarState" => {
                    root.init_radar_state()
                        .init_radar_errors()
                        .set_radar_fault(radar_fault);
                }
                "deviceState" => {
                    let mut dev = root.init_device_state();
                    dev.set_started(true);
                    dev.set_free_space_percent(50.0);
                }
                "liveCalibration" => {
                    let mut cal = root.init_live_calibration();
                    cal.set_cal_status(log_capnp::live_calibration_data::Status::Calibrated);
                    cal.init_rpy_calib(3);
                }
                "livePose" => {
                    let mut pose = root.init_live_pose();
                    pose.set_inputs_o_k(true);
                    pose.set_sensors_o_k(true);
                    pose.set_posenet_o_k(true);
                }
                "modelV2" => {
                    root.init_model_v2();
                }
                "roadCameraState" => {
                    root.init_road_camera_state();
                }
                "driverMonitoringState" => {
                    root.init_driver_monitoring_state();
                }
                "accelerometer" => {
                    root.init_accelerometer();
                }
                _ => {
                    root.init_gyroscope();
                }
            }
            batch.push(capnp::serialize::write_message_to_words(&msg));
        }
        state.update(now, &batch).unwrap();

        let mut car_msg = capnp::message::Builder::new_default();
        {
            let mut cs = car_msg.init_root::<car_state::Builder>();
            cs.set_can_valid(can_valid);
            cs.set_v_ego(20.0);
            cs.set_gear_shifter(GearShifter::Drive);
            cs.set_button_enable(button_enable);
            cs.reborrow().init_cruise_state().set_available(true);
        }
        let mut car = CarFrame::read(capnp::serialize::write_message_to_words(&car_msg)).unwrap();
        car.timestamp = Some(stamp);

        c.step((&car, &mut state, false), &mut effects, &mut pubs)
            .unwrap();
        (decode_state(&pubs), decode_events(&pubs))
    };

    // 1. Engage cleanly via ButtonEnable.
    assert_eq!(
        step_drive(true, true, false).0,
        (true, true, OpenpilotState::Enabled, true)
    );
    assert_eq!(
        step_drive(true, false, false).0,
        (true, true, OpenpilotState::Enabled, true)
    );

    // 2. Immediate-disable fault (CAN invalid) drops to zero authority immediately.
    let (fault_state, fault_events) = step_drive(false, false, false);
    assert_eq!(fault_state, (false, false, OpenpilotState::Disabled, false));
    assert!(fault_events.contains(&E::CanError));

    // 3. Clearing the fault MUST NOT auto-reengage even over multiple healthy frames.
    for _ in 0..5 {
        assert_eq!(
            step_drive(true, false, false).0,
            (false, false, OpenpilotState::Disabled, true)
        );
    }

    // 4. Explicit fresh ButtonEnable re-engages cleanly.
    assert_eq!(
        step_drive(true, true, false).0,
        (true, true, OpenpilotState::Enabled, true)
    );

    // 5. Soft-disable fault (RadarFault) enters SoftDisabling, times out to Disabled with
    // zero authority after 300 ticks, and fault recovery still requires an explicit enable.
    for _ in 0..300 {
        let (st, events) = step_drive(true, false, true);
        assert_eq!(st, (true, true, OpenpilotState::SoftDisabling, false));
        assert!(events.contains(&E::RadarFault));
    }
    assert_eq!(
        step_drive(true, false, true).0,
        (false, false, OpenpilotState::Disabled, false)
    );
    assert_eq!(
        step_drive(true, false, false).0,
        (false, false, OpenpilotState::Disabled, true)
    );
}

#[test]
fn jetlink_usb_on_uses_swap_machine_without_fault_file_override_and_off_uses_fault_file() {
    use openpilot_messaging::state::Mirror;

    let build_controller = |fingerprint: &str, jetlink_usb: bool| -> (Controller, Params) {
        let mut cp = capnp::message::Builder::new_default();
        cp.init_root::<car_params::Builder<'_>>()
            .set_car_fingerprint(fingerprint);
        let config = Config::read(cp.get_root_as_reader().unwrap()).unwrap();
        let mode = Mode {
            replay: false,
            simulation: false,
            testing_closet: false,
            device_type: "mici".into(),
            nvme_present: false,
            branch: "dev-md".into(),
        };
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../openpilot/selfdrive/ui/translations");
        let language =
            openpilot_ui_framework::multilang::Multilang::new(&root, Some("en")).unwrap();
        let mut effects = Params {
            jetlink_usb,
            now: 1.0,
            timestamp_ns: Some(1_000_000_000),
            ..Params::default()
        };
        let mut c = Controller::new(config, (mode, language), &mut effects).unwrap();
        c.initialized = false;
        c.startup_event = None;
        c.events.clear();
        (c, effects)
    };

    let build_jetlink_state = |jetlink_state: &str, jetlink_big: bool| -> State {
        let mut state = State::new(
            &["modelV2", "carControl", "controlsState", "alertDebug"],
            Options::default(),
        )
        .unwrap();
        let mut model_msg = capnp::message::Builder::new_default();
        {
            let mut root = model_msg.init_root::<log_capnp::event::Builder<'_>>();
            root.set_valid(true);
            root.set_log_mono_time(950_000_000);
            let mut model = root.init_model_v2();
            model.set_jetlink_state(jetlink_state);
            model.set_jetlink_big(jetlink_big);
            model.set_timestamp_eof(900_000_000);
            model.set_frame_drop_perc(0.0);
        }
        let model_bytes = capnp::serialize::write_message_to_words(&model_msg);
        let mut cc_msg = capnp::message::Builder::new_default();
        {
            let mut root = cc_msg.init_root::<log_capnp::event::Builder<'_>>();
            root.set_valid(true);
            root.set_log_mono_time(950_000_000);
            root.init_car_control();
        }
        let cc_bytes = capnp::serialize::write_message_to_words(&cc_msg);
        state
            .mirror(&[
                Mirror {
                    name: "modelV2",
                    event: Some(&model_bytes),
                    valid: true,
                    alive: true,
                    receive_time: 0.95,
                    log_mono_time: 950_000_000,
                },
                Mirror {
                    name: "carControl",
                    event: Some(&cc_bytes),
                    valid: true,
                    alive: true,
                    receive_time: 0.95,
                    log_mono_time: 950_000_000,
                },
            ])
            .unwrap();
        state
    };

    let car = CarFrame::initial().unwrap();

    // 1. SsikssikJetlinkUSB enabled on KIA_EV4: handback emits JetlinkFallback even if
    //    /dev/shm/carrot-jetlink-fault is active (else-if prevents CommIssue override).
    let (mut c, mut effects) = build_controller("KIA_EV4", true);
    assert!(c.jetlink_swaps.is_some());
    c.enabled = true;
    c.jetlink_swaps.as_mut().unwrap().running = true;
    effects.jetlink_fault = true;
    let state = build_jetlink_state("retrying", false);
    c.update_events(car.state().unwrap(), &state, false, &mut effects)
        .unwrap();
    assert!(c.events.names().contains(&E::JetlinkFallback));
    assert!(!c.events.names().contains(&E::CommIssue));

    // 2. SsikssikJetlinkUSB enabled on non-EV4: handback emits CommIssue.
    let (mut other, mut other_effects) = build_controller("HYUNDAI_IONIQ_5", true);
    other.enabled = true;
    other.jetlink_swaps.as_mut().unwrap().running = true;
    other
        .update_events(car.state().unwrap(), &state, false, &mut other_effects)
        .unwrap();
    assert!(other.events.names().contains(&E::CommIssue));
    assert!(!other.events.names().contains(&E::JetlinkFallback));

    // 3. SsikssikJetlinkUSB disabled: jetlink_swaps is None and jetlink_fault_active emits CommIssue.
    let (mut disabled, mut disabled_effects) = build_controller("KIA_EV4", false);
    assert!(disabled.jetlink_swaps.is_none());
    disabled_effects.jetlink_fault = false;
    disabled
        .update_events(car.state().unwrap(), &state, false, &mut disabled_effects)
        .unwrap();
    assert!(!disabled.events.names().contains(&E::CommIssue));
    disabled_effects.jetlink_fault = true;
    disabled
        .update_events(car.state().unwrap(), &state, false, &mut disabled_effects)
        .unwrap();
    assert!(disabled.events.names().contains(&E::CommIssue));
}

#[test]
fn ev4_route_notice_controller_params_cycle_runtime_settings_and_freshness_gating() {
    use crate::runtime::settings::Settings;
    use std::sync::{Arc, Mutex};

    let make_controller = |fingerprint: &str| -> (Controller, Params) {
        let mut cp = capnp::message::Builder::new_default();
        cp.init_root::<car_params::Builder<'_>>()
            .set_car_fingerprint(fingerprint);
        let config = Config::read(cp.get_root_as_reader().unwrap()).unwrap();
        let mode = Mode {
            replay: false,
            simulation: false,
            testing_closet: false,
            device_type: "mici".into(),
            nvme_present: false,
            branch: "dev-md".into(),
        };
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../openpilot/selfdrive/ui/translations");
        let language =
            openpilot_ui_framework::multilang::Multilang::new(&root, Some("en")).unwrap();
        let mut effects = Params {
            now: 1.0,
            ..Params::default()
        };
        let mut c = Controller::new(config, (mode, language), &mut effects).unwrap();
        c.events.clear();
        (c, effects)
    };

    // Non-EV4 never instantiates route_notice and params_cycle leaves distance None.
    let (mut non_ev4, mut non_ev4_effects) = make_controller("HYUNDAI_IONIQ_5");
    assert!(non_ev4.route_notice.is_none());
    non_ev4_effects.vehicle_navi_route_drive = true;
    non_ev4_effects.atc_pre_lane_change_distance = Some(2000);
    non_ev4.params_cycle(&mut non_ev4_effects).unwrap();
    assert_eq!(non_ev4.route_notice_distance, None);

    // EV4 instantiates route_notice and params_cycle maps/clamps distance accurately.
    let (mut c, mut effects) = make_controller("KIA_EV4");
    assert!(c.route_notice.is_some());
    assert_eq!(c.route_notice_distance, None);

    effects.vehicle_navi_route_drive = false;
    effects.atc_pre_lane_change = false;
    effects.atc_pre_lane_change_distance = Some(2000);
    c.params_cycle(&mut effects).unwrap();
    assert_eq!(c.route_notice_distance, None);

    effects.vehicle_navi_route_drive = true;
    effects.atc_pre_lane_change = true;
    c.params_cycle(&mut effects).unwrap();
    assert_eq!(c.route_notice_distance, Some(0));

    effects.atc_pre_lane_change = false;
    effects.atc_pre_lane_change_distance = Some(-50);
    c.params_cycle(&mut effects).unwrap();
    assert_eq!(c.route_notice_distance, Some(0));

    effects.atc_pre_lane_change_distance = Some(5000);
    c.params_cycle(&mut effects).unwrap();
    assert_eq!(c.route_notice_distance, Some(3500));

    effects.atc_pre_lane_change_distance = Some(2000);
    c.params_cycle(&mut effects).unwrap();
    assert_eq!(c.route_notice_distance, Some(2000));

    // Shared runtime_settings overrides route_notice_distance when lane_events refreshes it.
    let shared = Arc::new(Mutex::new(Settings {
        metric: true,
        experimental: false,
        personality: Personality::standard(),
        route_notice_distance: Some(2000),
    }));
    c.route_notice_distance = None;
    c.runtime_settings = Some(Arc::clone(&shared));

    let make_car = || -> CarFrame {
        let mut msg = capnp::message::Builder::new_default();
        {
            let mut cs = msg.init_root::<car_state::Builder<'_>>();
            cs.set_can_valid(true);
            cs.set_vehicle_navi_mainline(true);
            cs.set_vehicle_navi_turn_source(1);
            cs.set_vehicle_navi_turn_info(4);
            cs.set_vehicle_navi_turn_distance(1987.0);
            cs.set_vehicle_navi_current_lane(3);
            cs.set_vehicle_navi_lane_count(5);
            cs.set_vehicle_navi_mapped_lane_count(5);
        }
        CarFrame::read(capnp::serialize::write_message_to_words(&msg)).unwrap()
    };

    let make_packets = |now: f64, carrot_valid: bool| -> Vec<Vec<u8>> {
        let mut m = capnp::message::Builder::new_default();
        {
            let mut root = m.init_root::<log_capnp::event::Builder<'_>>();
            root.set_valid(true);
            root.set_log_mono_time((now * 1e9) as u64);
            root.init_model_v2();
        }
        let mut cm = capnp::message::Builder::new_default();
        {
            let mut root = cm.init_root::<log_capnp::event::Builder<'_>>();
            root.set_valid(carrot_valid);
            root.set_log_mono_time((now * 1e9) as u64);
            let mut nav = root.init_carrot_man();
            nav.set_external_route_active(false);
            nav.set_vehicle_navi_atc_active(true);
            nav.set_atc_type("fork right prepare");
            nav.set_x_turn_info(4);
            nav.set_x_dist_to_turn(1987);
        }
        vec![
            capnp::serialize::write_message_to_words(&m),
            capnp::serialize::write_message_to_words(&cm),
        ]
    };

    let car = make_car();
    let new_state = || {
        State::new(
            &["modelV2", "carrotMan"],
            Options {
                ignore_frequency: vec!["modelV2".into(), "carrotMan".into()],
                ..Options::default()
            },
        )
        .unwrap()
    };

    // 1. Disabled controller never emits CheckExitLane.
    let mut state = new_state();
    c.enabled = false;
    for i in 0..20 {
        let now = 1.0 + i as f64 * 0.05;
        effects.now = now;
        state.update(now, &make_packets(now, true)).unwrap();
        c.events.clear();
        c.lane_events(car.state().unwrap(), &state, &mut effects)
            .unwrap();
        assert!(!c.events.names().contains(&E::CheckExitLane));
    }
    assert_eq!(c.route_notice_distance, Some(2000));

    // 2. Stale carrotMan (age > 0.25s) and invalid carrotMan suppress CheckExitLane.
    for (stale, carrot_valid) in [(true, true), (false, false)] {
        let (mut ctrl, mut eff) = make_controller("KIA_EV4");
        ctrl.enabled = true;
        ctrl.route_notice_distance = Some(2000);
        let mut st = new_state();
        for i in 0..20 {
            let t = 2.0 + i as f64 * 0.05;
            st.update(t, &make_packets(t, carrot_valid)).unwrap();
            eff.now = if stale { t + 0.30 } else { t };
            ctrl.events.clear();
            ctrl.lane_events(car.state().unwrap(), &st, &mut eff)
                .unwrap();
            assert!(
                !ctrl.events.names().contains(&E::CheckExitLane),
                "stale={stale} carrot_valid={carrot_valid}"
            );
        }
    }

    // 3. Enabled + fresh + valid carrotMan + SharedSettings distance emits CheckExitLane once after >=0.5s.
    let (mut ctrl, mut eff) = make_controller("KIA_EV4");
    ctrl.enabled = true;
    ctrl.runtime_settings = Some(Arc::clone(&shared));
    let mut st = new_state();
    let mut fired = 0usize;
    for i in 0..25 {
        let now = 5.0 + i as f64 * 0.05;
        eff.now = now;
        st.update(now, &make_packets(now, true)).unwrap();
        ctrl.events.clear();
        ctrl.lane_events(car.state().unwrap(), &st, &mut eff)
            .unwrap();
        if ctrl.events.names().contains(&E::CheckExitLane) {
            fired += 1;
        }
    }
    assert_eq!(fired, 1);
}
