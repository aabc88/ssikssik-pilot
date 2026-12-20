use crate::{wire, Error};
use openpilot_cereal::{
    car_capnp::{car_control, car_params, car_state, car_state::GearShifter},
    log_capnp::{event, selfdrive_state},
};
use openpilot_desire::command::CommandReader;
use openpilot_messaging::state::State;
use openpilot_monitoring::{context::*, DriverMonitoring2};
use openpilot_params::Params;

pub const TOPICS: &[&str] = &[
    "driverStateV2",
    "carControl",
    "longitudinalPlan",
    "liveCalibration",
    "carState",
    "selfdriveState",
    "modelV2",
    "radarState",
    "carParams",
];
pub struct Controller {
    pub monitoring: DriverMonitoring2,
    demo: bool,
    rhd_saved: bool,
    enabled: bool,
    frame: u32,
    traffic: TrafficContext,
    inputs: InteractionEdges,
    cancel: CancelPressSequence,
    automatic: AutomaticCancelFilter,
    camera: CameraAvailability,
    touch: SteeringTouchEvidence,
    covered: bool,
    allow_speed_buttons: bool,
    filter_automatic: bool,
    last_fresh: f64,
    bluetooth: CommandReader,
    next_mode_check: f64,
    last_camera_ok: bool,
    paused_camera_gap: bool,
    last_driver_stamp: u64,
    response_pending: bool,
    strict: bool,
    clear: bool,
    session_target: Option<bool>,
    session_write: Option<(bool, std::thread::JoinHandle<()>)>,
}
impl Drop for Controller {
    fn drop(&mut self) {
        if let Some((_, handle)) = self.session_write.take() {
            let _ = handle.join();
        }
    }
}
pub struct Publication {
    pub bytes: Vec<u8>,
    pub frame_id: u32,
}
pub fn monotonic() -> f64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    now.tv_sec as f64 + now.tv_nsec as f64 / 1e9
}
fn setting(params: &Params, key: &str, default: i64) -> Result<i64, Error> {
    Ok(params
        .get(key)?
        .filter(|v| !v.is_empty())
        .and_then(|v| String::from_utf8(v).ok())
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default))
}
fn bool_setting(params: &Params, key: &str, default: bool) -> Result<bool, Error> {
    Ok(match params.get(key)?.filter(|v| !v.is_empty()) {
        Some(v) => v == b"1",
        None => default,
    })
}
fn fresh(now: f64, time: f64) -> bool {
    time.is_finite() && (0. ..0.25).contains(&(now - time))
}
macro_rules! read {
    ($state:expr,$name:literal,$kind:ident) => {{
        let event::$kind(value) = $state.topic($name)?.event()?.which()? else {
            return Err(Error::Contract(concat!("expected ", $name)));
        };
        value?
    }};
}
/// Pause assessment during a confirmed hold; resume on departure or stale data.
fn stationary_pause(
    state: &State,
    now: f64,
    cs: &car_state::Reader<'_>,
    sd: &selfdrive_state::Reader<'_>,
) -> Result<bool, Error> {
    let services = [
        "carState",
        "selfdriveState",
        "carControl",
        "longitudinalPlan",
    ];
    for name in services {
        let topic = state.topic(name)?;
        if !topic.seen || !fresh(now, topic.log_mono_time as f64 / 1e9) {
            return Ok(false);
        }
    }
    if !state.all_checks(&services)? {
        return Ok(false);
    }
    let cc = read!(state, "carControl", CarControl);
    let plan = read!(state, "longitudinalPlan", LongitudinalPlan);
    let stopped = cs.get_can_valid()
        && cs.get_standstill()
        && !cs.get_gas_pressed()
        && matches!(
            cs.get_gear_shifter(),
            Ok(GearShifter::Drive | GearShifter::Low)
        )
        && cs.get_v_ego().is_finite()
        && cs.get_v_ego_raw().is_finite()
        && cs.get_v_ego().abs() < 0.1
        && cs.get_v_ego_raw().abs() < 0.1;
    let target = plan.get_v_target_now();
    if !(stopped
        && sd.get_enabled()
        && sd.get_active()
        && cc.get_long_active()
        && cc.get_actuators()?.get_long_control_state()
            == Ok(car_control::actuators::LongControlState::Stopping)
        && target.is_finite()
        && (0. ..0.1).contains(&target))
    {
        return Ok(false);
    }
    // Existing planner states: e2eStopped=5/red=1; lead=0.
    if plan.get_x_state() == 5 && plan.get_traffic_state() == 1 {
        return Ok(true);
    }
    if plan.get_x_state() != 0 || !plan.get_has_lead() {
        return Ok(false);
    }
    let radar_topic = state.topic("radarState")?;
    if !radar_topic.seen
        || !fresh(now, radar_topic.log_mono_time as f64 / 1e9)
        || !state.all_checks(&["radarState"])?
    {
        return Ok(false);
    }
    let radar = read!(state, "radarState", RadarState);
    let errors = radar.get_radar_errors()?;
    if errors.get_can_error()
        || errors.get_radar_fault()
        || errors.get_wrong_config()
        || errors.get_radar_unavailable_temporary()
    {
        return Ok(false);
    }
    let lead = radar.get_lead_one()?;
    Ok(lead.get_status()
        && lead.get_d_rel().is_finite()
        && lead.get_d_rel() > 0.
        && lead.get_d_rel() <= 40.
        && lead.get_v_lead().is_finite()
        && lead.get_v_lead().abs() < 0.1)
}
const SESSION_DISABLED: &str = "DriverMonitoringSessionDisabled";

/// Tester-only switch. It is not a setting: nothing in Carrot Web, the device
/// UI, backups or profiles can create this file, only a shell. While it
/// exists every drive starts with the same session disable that pressing
/// CANCEL three times gives. Without it the normal policy applies unchanged.
const TEST_DISABLE: &str = "/data/disable_dm_for_testing";

fn apply_test_disable(params: &Params) -> Result<(), Error> {
    if std::path::Path::new(TEST_DISABLE).exists() && !params.get_bool(SESSION_DISABLED)? {
        params.put_bool(SESSION_DISABLED, true)?;
    }
    Ok(())
}

impl Controller {
    pub fn new(params: &Params) -> Result<Self, Error> {
        apply_test_disable(params)?;
        let now = monotonic();
        let mut monitoring = DriverMonitoring2::new(
            params.get_bool("IsRhdDetected")?,
            params.get_bool("AlwaysOnDM")?,
            setting(params, "DriverMonitoringMode", 0)? == 1,
        );
        monitoring.monitor.too_distracted = params.get_bool("DriverTooDistracted")?;
        Ok(Self {
            monitoring,
            demo: params.get_bool("IsDriverViewEnabled")?,
            rhd_saved: params.get_bool("IsRhdDetected")?,
            enabled: bool_setting(params, "DriverMonitoringEnabled", true)?
                && !params.get_bool(SESSION_DISABLED)?,
            frame: 0,
            traffic: TrafficContext::default(),
            inputs: InteractionEdges::default(),
            cancel: CancelPressSequence::default(),
            automatic: AutomaticCancelFilter::default(),
            camera: CameraAvailability::default(),
            touch: SteeringTouchEvidence::default(),
            covered: false,
            allow_speed_buttons: false,
            filter_automatic: true,
            last_fresh: f64::NEG_INFINITY,
            next_mode_check: now + 0.5,
            last_camera_ok: false,
            paused_camera_gap: false,
            last_driver_stamp: 0,
            response_pending: false,
            strict: true,
            clear: false,
            session_target: None,
            session_write: None,
            bluetooth: CommandReader::new(
                std::path::Path::new("/dev/shm/carrot-bluetooth"),
                "attention",
                now,
            ),
        })
    }
    fn spawn_session_write(&mut self, params: &Params, disabled: bool) {
        // Serialize opposite gestures: a delayed disable must not overwrite a newer resume.
        if self.session_write.is_some() {
            return;
        }
        let params = params.clone();
        match std::thread::Builder::new()
            .name("dm-param-write".into())
            .spawn(move || {
                if let Err(error) = params.put_bool(SESSION_DISABLED, disabled) {
                    eprintln!(
                        "dmonitoringd: async {SESSION_DISABLED}={disabled} write failed: {error}"
                    );
                }
            }) {
            Ok(handle) => self.session_write = Some((disabled, handle)),
            Err(error) => eprintln!("dmonitoringd: spawn async param write failed: {error}"),
        }
    }
    fn session_disabled(&mut self, params: &Params) -> Result<bool, Error> {
        let Some(target) = self.session_target else {
            return Ok(params.get_bool(SESSION_DISABLED)?);
        };
        let mut superseded = false;
        if let Some((writing, handle)) = self.session_write.take() {
            if !handle.is_finished() {
                self.session_write = Some((writing, handle));
                return Ok(target);
            }
            let _ = handle.join();
            superseded = writing != target;
        }
        // Use the local gesture immediately. Retry missing writes every two seconds,
        // or as soon as an older write for the opposite gesture completes.
        if params.get_bool(SESSION_DISABLED)? == target {
            self.session_target = None;
        } else if superseded || self.frame.is_multiple_of(40) {
            self.spawn_session_write(params, target);
        }
        Ok(target)
    }
    pub fn configure_car_params(
        &mut self,
        cp: car_params::Reader<'_>,
        params: &Params,
    ) -> Result<(), Error> {
        let hyundai = cp.get_brand()?.to_str().ok() == Some("hyundai");
        self.covered = hyundai
            && setting(params, "EnableCornerRadar", 0)? > 0
            && cp.get_ext_flags() & ((1 << 12) | (1 << 13) | (1 << 14)) != 0;
        self.allow_speed_buttons =
            cp.get_openpilot_longitudinal_control() || setting(params, "SpeedFromPCM", 2)? == 0;
        let filter = !hyundai || !cp.get_openpilot_longitudinal_control();
        if filter != self.filter_automatic {
            self.automatic = AutomaticCancelFilter::default();
        }
        self.filter_automatic = filter;
        Ok(())
    }
    pub fn refresh(&mut self, params: &Params) -> Result<(), Error> {
        let now = monotonic();
        if now >= self.next_mode_check {
            self.monitoring
                .set_experimental(setting(params, "DriverMonitoringMode", 0)? == 1);
            self.next_mode_check = now + 0.5;
        }
        if self.session_target.is_some() || self.frame.is_multiple_of(40) {
            apply_test_disable(params)?;
            let setting_enabled = bool_setting(params, "DriverMonitoringEnabled", true)?;
            let session_disabled = self.session_disabled(params)?;
            let enabled = setting_enabled && !session_disabled;
            if enabled && !self.enabled {
                self.monitoring = DriverMonitoring2::new(
                    params.get_bool("IsRhdDetected")?,
                    params.get_bool("AlwaysOnDM")?,
                    setting(params, "DriverMonitoringMode", 0)? == 1,
                );
                self.monitoring.monitor.too_distracted = params.get_bool("DriverTooDistracted")?;
                self.strict = true;
                self.clear = false;
                self.response_pending = false;
                self.traffic = TrafficContext::default();
                self.inputs = InteractionEdges::default();
                self.cancel = CancelPressSequence::default();
                self.automatic = AutomaticCancelFilter::default();
                self.camera = CameraAvailability::default();
                self.last_camera_ok = false;
                self.paused_camera_gap = false;
                self.touch = SteeringTouchEvidence::default();
            }
            self.enabled = enabled;
            self.monitoring.monitor.always_on = params.get_bool("AlwaysOnDM")?;
            self.demo = params.get_bool("IsDriverViewEnabled")?;
            self.rhd_saved = params.get_bool("IsRhdDetected")?;
        }
        Ok(())
    }
    pub fn control_packet(&mut self, bytes: &[u8], now: f64) -> Result<(), Error> {
        let message = capnp::serialize::read_message(
            std::io::Cursor::new(bytes),
            capnp::message::ReaderOptions::new(),
        )?;
        let root = message.get_root::<event::Reader>()?;
        if self.filter_automatic && fresh(now, root.get_log_mono_time() as f64 / 1e9) {
            if let event::CarControl(cc) = root.which()? {
                self.automatic.record(
                    root.get_log_mono_time() as f64 / 1e9,
                    cc?.get_cruise_control()?.get_cancel(),
                );
            }
        }
        Ok(())
    }
    pub fn car_packet(&mut self, bytes: &[u8], now: f64, params: &Params) -> Result<(), Error> {
        let message = capnp::serialize::read_message(
            std::io::Cursor::new(bytes),
            capnp::message::ReaderOptions::new(),
        )?;
        let root = message.get_root::<event::Reader>()?;
        let event::CarState(cs) = root.which()? else {
            return Err(Error::Contract("expected carState input queue"));
        };
        let cs = cs?;
        let time = root.get_log_mono_time() as f64 / 1e9;
        if !(root.get_valid() && cs.get_can_valid() && fresh(now, time)) {
            self.cancel.reset_input_stream();
            self.automatic.reset_input_stream();
            self.last_fresh = f64::NEG_INFINITY;
            return Ok(());
        }
        let gap = time - self.last_fresh;
        if self.last_fresh.is_finite() && !(0. ..0.25).contains(&gap) {
            self.cancel.reset_input_stream();
            self.automatic.reset_input_stream();
        }
        self.last_fresh = time;
        let raw: Vec<_> = cs
            .get_button_events()?
            .iter()
            .map(|b| Ok((button_name(b.get_type()?).to_owned(), b.get_pressed())))
            .collect::<Result<_, Error>>()?;
        let physical = if self.filter_automatic {
            self.automatic.filter_buttons(time, raw)
        } else {
            raw
        };
        if self.cancel.update(time, &physical)
            && bool_setting(params, "DriverMonitoringEnabled", true)?
            && !std::path::Path::new(TEST_DISABLE).exists()
        {
            // Only toggle a session pause. Never write or override the persistent setting.
            let disabled = self
                .session_target
                .unwrap_or(params.get_bool(SESSION_DISABLED)?);
            if self.enabled || disabled {
                let target = !disabled;
                self.session_target = Some(target);
                if target {
                    self.enabled = false;
                }
                // refresh() rebuilds all monitoring state on re-enable.
                self.spawn_session_write(params, target);
            }
        }
        let buttons: Vec<_> = physical
            .into_iter()
            .filter(|(kind, _)| self.allow_speed_buttons || !InteractionEdges::speed_button(kind))
            .collect();
        self.response_pending |= self.inputs.update(
            time,
            cs.get_gas_pressed(),
            cs.get_brake_pressed(),
            cs.get_steering_pressed(),
            &buttons,
        );
        Ok(())
    }
    pub fn prepare(&mut self, state: &State) -> Result<Option<Publication>, Error> {
        self.prepare_at(state, runtime_clock(state))
    }
    pub fn prepare_at(&mut self, state: &State, now: f64) -> Result<Option<Publication>, Error> {
        // Dispatcher always publishes, including camera absence and disabled/paused periods.
        let valid = state.all_checks(&["carState", "selfdriveState"])?
            && replay_fresh(state, &["carState", "selfdriveState"], now)
            && state.topic("carState")?.seen
            && read!(state, "carState", CarState).get_can_valid();
        if now - self.last_fresh >= 0.25 {
            self.cancel.reset_input_stream();
            self.automatic.reset_input_stream();
        }
        if self.bluetooth.read(valid && self.enabled, now).is_some() {
            self.inputs.last_response = Some(now);
            self.response_pending = true;
        }
        let response = std::mem::take(&mut self.response_pending);
        let mut paused = false;
        let mut parked = false;
        if state.topic("carState")?.seen && state.topic("selfdriveState")?.seen {
            let cs = read!(state, "carState", CarState);
            let sd = read!(state, "selfdriveState", SelfdriveState);
            let current = valid
                && ["carState", "selfdriveState"].iter().all(|name| {
                    state
                        .topic(name)
                        .is_ok_and(|t| fresh(now, t.log_mono_time as f64 / 1e9))
                });
            paused = !self.demo
                && current
                && cs.get_soft_hold_active() > 0
                && cs.get_standstill()
                && !cs.get_gas_pressed()
                && matches!(
                    cs.get_gear_shifter(),
                    Ok(GearShifter::Drive | GearShifter::Low)
                )
                && cs.get_v_ego().is_finite()
                && cs.get_v_ego_raw().is_finite()
                && cs.get_v_ego().abs() < 0.1
                && cs.get_v_ego_raw().abs() < 0.1;
            paused = paused || (!self.demo && valid && stationary_pause(state, now, &cs, &sd)?);
            parked = !self.demo
                && current
                && cs.get_gear_shifter() == Ok(GearShifter::Park)
                && cs.get_standstill()
                && cs.get_v_ego_raw() == 0.
                && cs.get_v_ego().is_finite()
                && cs.get_v_ego().abs() < 0.01
                && !sd.get_enabled()
                && !sd.get_active();
        }
        let camera_ok = if !self.enabled && !self.demo {
            self.last_camera_ok = false;
            self.paused_camera_gap = false;
            false
        } else if self.enabled && paused {
            self.paused_camera_gap = true;
            self.last_camera_ok
        } else {
            let topic = state.topic("driverStateV2")?;
            let stamp = topic.log_mono_time;
            let usable = wire::camera_usable(
                state,
                self.monitoring.monitor.wheel_on_right,
                self.demo,
                now,
            )?;
            let ok = if !usable || (topic.updated && stamp <= self.last_driver_stamp) {
                // A repeated or reordered inference must not advance the policy.
                self.paused_camera_gap = false;
                self.camera.update(now, false)
            } else if !topic.updated {
                // Polling without a new sample cannot finish camera recovery.
                self.last_camera_ok
            } else {
                // A stalled dispatcher can miss the entire camera timeout.
                // Start a fresh health interval even if the new frame is current.
                if !self.paused_camera_gap && stamp - self.last_driver_stamp >= 500_000_000 {
                    self.camera = CameraAvailability::default();
                }
                self.paused_camera_gap = false;
                self.last_driver_stamp = stamp;
                self.camera.update(now, true)
            };
            self.last_camera_ok = ok;
            ok
        };
        if self.enabled && !paused {
            let (strict, clear) = self.road_context(state, now)?;
            let (held, edge, touch_stamp) = if state.topic("carState")?.seen {
                let cs = read!(state, "carState", CarState);
                let touch = cs.get_steering_touch()?;
                let stamp = touch.get_sample_mono_time();
                let (held, edge) = self.touch.update(
                    now,
                    touch.get_available(),
                    touch.get_valid(),
                    stamp,
                    touch.get_touched(),
                    valid,
                );
                (held, edge, stamp)
            } else {
                let (held, edge) = self.touch.update(now, false, false, 0, false, false);
                (held, edge, 0)
            };
            if edge {
                self.inputs.last_response = Some(
                    self.inputs
                        .last_response
                        .unwrap_or(f64::NEG_INFINITY)
                        .max(touch_stamp as f64 / 1e9),
                );
            }
            self.monitoring
                .configure_context(now, camera_ok, strict, clear);
            if valid {
                if let Some(time) = self.inputs.last_response {
                    self.monitoring.record_interaction(time);
                }
                if !camera_ok {
                    let cs = read!(state, "carState", CarState);
                    let sd = read!(state, "selfdriveState", SelfdriveState);
                    let response = held || response || edge;
                    self.monitoring.run_without_camera(
                        response,
                        sd.get_enabled(),
                        cs.get_v_ego() < 2.8,
                        !matches!(
                            cs.get_gear_shifter(),
                            Ok(GearShifter::Drive | GearShifter::Low)
                        ),
                    );
                }
            }
            if camera_ok && state.topic("driverStateV2")?.updated && (valid || self.demo) {
                self.monitoring
                    .run_step(&wire::input(state, wire::driver(state)?, self.demo)?)?;
            }
            self.monitoring.update_parked_reset(now, parked);
        } else if paused {
            self.monitoring.update_parked_reset(now, false);
        } else if self.demo && camera_ok && state.topic("driverStateV2")?.updated {
            self.monitoring
                .run_step(&wire::input(state, wire::driver(state)?, true)?)?;
        }
        let disabled = !self.enabled || paused;
        let mut blank = DriverMonitoring2::new(self.rhd_saved, false, self.monitoring.experimental);
        blank.monitor.active_policy = openpilot_monitoring::Policy::Wheeltouch;
        blank.monitor.wheel_on_right = blank.monitor.wheel_on_right_default;
        let packet_monitor = if !(self.enabled || self.demo && camera_ok) {
            &blank
        } else {
            &self.monitoring
        };
        let bytes = packet_monitor.state_packet(
            if !self.enabled {
                true
            } else {
                valid || (self.demo && camera_ok)
            },
            (now * 1e9) as u64,
            disabled,
            if paused {
                false
            } else if !self.enabled {
                self.demo && !camera_ok
            } else {
                !camera_ok
            },
            (self.traffic.strict_until - now).max(0.),
        )?;
        let frame_id = self.frame;
        self.frame = self.frame.wrapping_add(1);
        Ok(Some(Publication { bytes, frame_id }))
    }
    fn road_context(&mut self, state: &State, now: f64) -> Result<(bool, bool), Error> {
        if !state.all_checks(&["modelV2", "radarState"])?
            || !replay_fresh(state, &["modelV2", "radarState"], now)
            || !state.topic("radarState")?.seen
            || !state.topic("modelV2")?.seen
            || !state.topic("carState")?.seen
        {
            self.strict = true;
            self.clear = false;
            self.traffic.update(now, &[], false, false, self.covered);
            return Ok((true, false));
        }
        let radar = read!(state, "radarState", RadarState);
        let errors = radar.get_radar_errors()?;
        let healthy = !(errors.get_can_error()
            || errors.get_radar_fault()
            || errors.get_wrong_config()
            || errors.get_radar_unavailable_temporary());
        if healthy && !state.topic("radarState")?.updated {
            return Ok((self.strict, self.clear));
        }
        let mut objects = Vec::new();
        let mut add = |p: openpilot_cereal::log_capnp::radar_state::lead_data::Reader<'_>| {
            if p.get_status() {
                objects.push(ObjectObservation {
                    x: p.get_d_rel() as f64,
                    y: p.get_d_path() as f64,
                    speed: p.get_v_lead() as f64,
                    relative_speed: p.get_v_rel() as f64,
                });
            }
        };
        add(radar.get_lead_one()?);
        add(radar.get_lead_two()?);
        add(radar.get_lead_left()?);
        add(radar.get_lead_right()?);
        for list in [
            radar.get_leads_center()?,
            radar.get_leads_left()?,
            radar.get_leads_right()?,
            radar.get_leads_left2()?,
            radar.get_leads_right2()?,
            radar.get_leads_cut_in()?,
        ] {
            for lead in list.iter() {
                add(lead);
            }
        }
        let cs = read!(state, "carState", CarState);
        let model = read!(state, "modelV2", ModelV2);
        let z = model.get_orientation_rate()?.get_z()?;
        let probs = model.get_lane_line_probs()?;
        let straight = cs.get_steering_angle_deg().abs() < 5.
            && cs.get_a_ego().abs() < 0.5
            && z.len() >= 10
            && z.iter().take(10).all(|v| v.abs() < 0.01)
            && probs.len() == 4
            && probs.get(1).min(probs.get(2)) > 0.8
            && !cs.get_left_blinker()
            && !cs.get_right_blinker();
        let result = self
            .traffic
            .update(now, &objects, healthy, straight, self.covered);
        self.strict = result.0;
        self.clear = result.1;
        Ok(result)
    }
    pub fn after_publish(&mut self, frame_id: u32, params: &Params) -> Result<(), Error> {
        if frame_id.is_multiple_of(6000)
            && !self.demo
            && self.enabled
            && self.last_camera_ok
            && self.monitoring.monitor.wheelpos_offsetter.filtered_stat.n > 300
        {
            params.put_bool("IsRhdDetected", self.monitoring.monitor.wheel_on_right)?;
        }
        Ok(())
    }
}
fn button_name(kind: openpilot_cereal::car_capnp::car_state::button_event::Type) -> &'static str {
    use openpilot_cereal::car_capnp::car_state::button_event::Type::*;
    match kind {
        AccelCruise => "accelCruise",
        DecelCruise => "decelCruise",
        ResumeCruise => "resumeCruise",
        SetCruise => "setCruise",
        GapAdjustCruise => "gapAdjustCruise",
        Cancel => "cancel",
        MainCruise => "mainCruise",
        Lkas => "lkas",
        LfaButton => "lfaButton",
        _ => "other",
    }
}

pub fn runtime_clock(state: &State) -> f64 {
    if std::env::var_os("REPLAY").is_some() {
        let route = ["driverStateV2", "modelV2", "carState", "selfdriveState"]
            .iter()
            .filter_map(|name| state.topic(name).ok().map(|t| t.log_mono_time))
            .max()
            .unwrap_or(0) as f64
            / 1e9;
        if route.is_finite() && route > 0. {
            return route;
        }
    }
    monotonic()
}

fn replay_fresh(state: &State, names: &[&str], now: f64) -> bool {
    std::env::var_os("REPLAY").is_none()
        || names.iter().all(|name| {
            state.topic(name).is_ok_and(|t| {
                let age = now - t.log_mono_time as f64 / 1e9;
                age >= 0. && age < 10. / t.service.frequency
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::log_capnp::driver_monitoring_state::AlertLevel;
    use openpilot_messaging::state::Options;

    fn packet(stamp: u64, fill: impl FnOnce(event::Builder<'_>)) -> Vec<u8> {
        let mut msg = capnp::message::Builder::new_default();
        let mut root = msg.init_root::<event::Builder>();
        root.set_log_mono_time(stamp);
        root.set_valid(true);
        fill(root);
        capnp::serialize::write_message_to_words(&msg)
    }

    #[test]
    fn driver_attention_delay_recovery_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put_bool("DriverMonitoringEnabled", true).unwrap();
        let new_controller = || {
            let mut dm = Controller::new(&params).unwrap();
            dm.bluetooth = CommandReader::new(dir.path(), "attention", 0.);
            dm
        };
        let mut dm = new_controller();
        let mut state = State::new(
            TOPICS,
            Options {
                simulation: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut step =
            |dm: &mut Controller, frame: u32, yaw: f32, face: f32, wheel: f32, lag_ms: u64| {
                let stamp = 10_000_000_000 + u64::from(frame) * 50_000_000;
                let now = stamp as f64 / 1e9;
                state
                    .update(
                        now,
                        &[
                            packet(stamp, |r| {
                                let mut car = r.init_car_state();
                                car.set_can_valid(true);
                                car.set_v_ego(20.);
                                car.set_gear_shifter(GearShifter::Drive);
                            }),
                            packet(stamp, |r| r.init_selfdrive_state().set_enabled(true)),
                            packet(stamp, |r| {
                                r.init_live_calibration().init_rpy_calib(3);
                            }),
                            packet(stamp, |r| {
                                r.init_model_v2()
                                    .init_meta()
                                    .init_disengage_predictions()
                                    .init_brake_disengage_probs(1);
                            }),
                            packet(stamp - lag_ms * 1_000_000, |r| {
                                let mut d = r.init_driver_state_v2();
                                d.set_frame_id(frame);
                                d.set_wheel_on_right_prob(wheel);
                                let mut left = d.init_left_driver_data();
                                left.set_face_prob(face);
                                left.set_left_eye_prob(1.);
                                left.set_right_eye_prob(1.);
                                left.reborrow().init_face_orientation(3).set(1, yaw);
                                left.reborrow().init_face_orientation_std(3);
                                left.reborrow().init_face_position(2);
                                left.init_face_position_std(2);
                            }),
                        ],
                    )
                    .unwrap();
                let bytes = dm.prepare_at(&state, now).unwrap().unwrap().bytes;
                let reader =
                    capnp::serialize::read_message(&bytes[..], Default::default()).unwrap();
                let root = reader.get_root::<event::Reader>().unwrap();
                assert!(root.get_valid());
                let event::DriverMonitoringState(data) = root.which().unwrap() else {
                    panic!("unexpected topic")
                };
                let data = data.unwrap();
                let vision = data.get_vision_policy_state().unwrap();
                (
                    data.get_camera_unavailable(),
                    vision.get_face_detected(),
                    vision.get_is_distracted(),
                    data.get_alert_level().unwrap(),
                )
            };
        for frame in 0..=40 {
            let out = step(&mut dm, frame, 0., 1., 0., 0);
            assert_eq!(out.0, frame < 40);
        }
        assert_eq!(
            step(&mut dm, 41, 0., 1., 0., 0),
            (false, true, false, AlertLevel::None)
        );
        for frame in 42..=171 {
            step(&mut dm, frame, 1., 1., 0., 0);
        }
        assert_eq!(
            step(&mut dm, 172, 1., 1., 0., 0),
            (false, true, true, AlertLevel::One)
        );
        assert!(!step(&mut dm, 173, 0., 0., 0., 0).1);
        // A new transport receipt must not renew the old model timestamp.
        assert!(step(&mut dm, 174, 0., 1., 0., 500).0);
        for frame in 175..=215 {
            assert_eq!(step(&mut dm, frame, 0., 1., 0., 0).0, frame < 215);
        }
        assert!(step(&mut dm, 216, 0., 1., f32::NAN, 0).0);
        assert!(dm
            .monitoring
            .monitor
            .wheelpos_offsetter
            .filtered_stat
            .mean
            .is_finite());
        for frame in 217..=257 {
            assert_eq!(step(&mut dm, frame, 0., 1., 0., 0).0, frame < 257);
        }
        // Redelivery and reordering are both younger than the age timeout.
        assert!(step(&mut dm, 258, 0., 1., 0., 50).0);
        for frame in 259..=299 {
            assert_eq!(step(&mut dm, frame, 0., 1., 0., 0).0, frame < 299);
        }
        assert!(step(&mut dm, 300, 0., 1., 0., 100).0);
        for frame in 301..=341 {
            assert_eq!(step(&mut dm, frame, 0., 1., 0., 0).0, frame < 341);
        }
        // No controller poll during the 500ms gap. The first fresh frame
        // alone is insufficient to restore the camera policy.
        for frame in 351..=391 {
            assert_eq!(step(&mut dm, frame, 0., 1., 0., 0).0, frame < 391);
        }
        // Disable and reactivate at a settings refresh boundary. A recently
        // healthy camera still has to re-establish availability.
        params.put_bool("DriverMonitoringEnabled", false).unwrap();
        dm.frame = 400;
        dm.refresh(&params).unwrap();
        assert!(!dm.enabled);
        params.put_bool("DriverMonitoringEnabled", true).unwrap();
        dm.refresh(&params).unwrap();
        assert!(dm.enabled);
        assert!(step(&mut dm, 392, 0., 1., 0., 0).0);
        dm = new_controller();
        assert!(step(&mut dm, 393, 0., 1., 0., 500).0);
        assert!(step(&mut dm, 394, 0., 1., 0., 0).0);
    }

    fn decode_dm(bytes: &[u8]) -> (bool, bool) {
        let reader = capnp::serialize::read_message(bytes, Default::default()).unwrap();
        let root = reader.get_root::<event::Reader>().unwrap();
        let event::DriverMonitoringState(data) = root.which().unwrap() else {
            panic!("unexpected topic");
        };
        let data = data.unwrap();
        (data.get_dm2_disabled(), data.get_camera_unavailable())
    }

    fn driver_packet(stamp: u64, frame: u32) -> Vec<u8> {
        packet(stamp, |r| {
            let mut d = r.init_driver_state_v2();
            d.set_frame_id(frame);
            let mut left = d.init_left_driver_data();
            left.set_face_prob(1.);
            left.set_left_eye_prob(1.);
            left.set_right_eye_prob(1.);
            left.reborrow().init_face_orientation(3);
            left.reborrow().init_face_orientation_std(3);
            left.reborrow().init_face_position(2);
            left.init_face_position_std(2);
        })
    }

    fn base_packets(stamp: u64, speed: f32, soft_hold: i16, can_valid: bool) -> Vec<Vec<u8>> {
        vec![
            packet(stamp, |r| {
                let mut car = r.init_car_state();
                car.set_can_valid(can_valid);
                car.set_v_ego(speed);
                car.set_v_ego_raw(speed);
                car.set_standstill(speed == 0.);
                car.set_soft_hold_active(soft_hold);
                car.set_gear_shifter(GearShifter::Drive);
            }),
            packet(stamp, |r| {
                let mut sd = r.init_selfdrive_state();
                sd.set_enabled(true);
                sd.set_active(true);
            }),
            packet(stamp, |r| {
                r.init_live_calibration().init_rpy_calib(3);
            }),
            packet(stamp, |r| {
                r.init_model_v2()
                    .init_meta()
                    .init_disengage_predictions()
                    .init_brake_disengage_probs(1);
            }),
        ]
    }

    #[test]
    fn stationary_pause_departure_preserves_camera_continuity_without_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put_bool("DriverMonitoringEnabled", true).unwrap();
        let mut dm = Controller::new(&params).unwrap();
        dm.bluetooth = CommandReader::new(dir.path(), "attention", 0.);
        let mut state = State::new(
            TOPICS,
            Options {
                simulation: true,
                ..Default::default()
            },
        )
        .unwrap();

        // Establish healthy camera (2.0s = 40 frames of 50ms).
        for frame in 0..=40u32 {
            let stamp = 10_000_000_000 + u64::from(frame) * 50_000_000;
            let now = stamp as f64 / 1e9;
            let mut msgs = base_packets(stamp, 20., 0, true);
            msgs.push(driver_packet(stamp, frame));
            state.update(now, &msgs).unwrap();
            let (disabled, cam_unavail) =
                decode_dm(&dm.prepare_at(&state, now).unwrap().unwrap().bytes);
            assert!(!disabled);
            assert_eq!(cam_unavail, frame < 40);
        }

        // Enter stationary soft-hold pause for 1.0s (>= 0.5s) while camera keeps publishing.
        for frame in 41..=60u32 {
            let stamp = 10_000_000_000 + u64::from(frame) * 50_000_000;
            let now = stamp as f64 / 1e9;
            let mut msgs = base_packets(stamp, 0., 1, true);
            msgs.push(driver_packet(stamp, frame));
            state.update(now, &msgs).unwrap();
            let (disabled, cam_unavail) =
                decode_dm(&dm.prepare_at(&state, now).unwrap().unwrap().bytes);
            assert!(disabled);
            assert!(!cam_unavail);
        }

        // Case 1: Depart on a tick WITHOUT a new driverStateV2 update -> no 1-frame glitch.
        let depart1_stamp = 10_000_000_000 + 61 * 50_000_000;
        let depart1_now = depart1_stamp as f64 / 1e9;
        state
            .update(depart1_now, &base_packets(depart1_stamp, 5., 0, true))
            .unwrap();
        let (disabled, cam_unavail) =
            decode_dm(&dm.prepare_at(&state, depart1_now).unwrap().unwrap().bytes);
        assert!(!disabled);
        assert!(!cam_unavail);

        // Case 2: Next tick arrives WITH a fresh driverStateV2 update -> no 2s fallback.
        let depart2_stamp = 10_000_000_000 + 62 * 50_000_000;
        let depart2_now = depart2_stamp as f64 / 1e9;
        let mut msgs = base_packets(depart2_stamp, 10., 0, true);
        msgs.push(driver_packet(depart2_stamp, 62));
        state.update(depart2_now, &msgs).unwrap();
        let (disabled, cam_unavail) =
            decode_dm(&dm.prepare_at(&state, depart2_now).unwrap().unwrap().bytes);
        assert!(!disabled);
        assert!(!cam_unavail);

        // Pause again for 1.0s, then depart immediately with a fresh driverStateV2 frame.
        for frame in 63..=82u32 {
            let stamp = 10_000_000_000 + u64::from(frame) * 50_000_000;
            let now = stamp as f64 / 1e9;
            let mut msgs = base_packets(stamp, 0., 1, true);
            msgs.push(driver_packet(stamp, frame));
            state.update(now, &msgs).unwrap();
            let (disabled, cam_unavail) =
                decode_dm(&dm.prepare_at(&state, now).unwrap().unwrap().bytes);
            assert!(disabled);
            assert!(!cam_unavail);
        }
        let depart3_stamp = 10_000_000_000 + 83 * 50_000_000;
        let depart3_now = depart3_stamp as f64 / 1e9;
        let mut msgs = base_packets(depart3_stamp, 10., 0, true);
        msgs.push(driver_packet(depart3_stamp, 83));
        state.update(depart3_now, &msgs).unwrap();
        let (disabled, cam_unavail) =
            decode_dm(&dm.prepare_at(&state, depart3_now).unwrap().unwrap().bytes);
        assert!(!disabled);
        assert!(!cam_unavail);
    }

    #[test]
    fn reenable_after_demo_mode_resets_last_camera_ok() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put_bool("DriverMonitoringEnabled", false).unwrap();
        params.put_bool("IsDriverViewEnabled", true).unwrap();
        let mut dm = Controller::new(&params).unwrap();
        dm.bluetooth = CommandReader::new(dir.path(), "attention", 0.);
        let mut state = State::new(
            TOPICS,
            Options {
                simulation: true,
                ..Default::default()
            },
        )
        .unwrap();

        // Warm up camera to healthy while in disabled + demo (Driver View) mode.
        for frame in 0..=40u32 {
            let stamp = 10_000_000_000 + u64::from(frame) * 50_000_000;
            let now = stamp as f64 / 1e9;
            let mut msgs = base_packets(stamp, 0., 0, true);
            msgs.push(driver_packet(stamp, frame));
            state.update(now, &msgs).unwrap();
            let (disabled, cam_unavail) =
                decode_dm(&dm.prepare_at(&state, now).unwrap().unwrap().bytes);
            assert!(disabled);
            assert_eq!(cam_unavail, frame < 40);
        }
        assert!(dm.last_camera_ok);

        // Transition demo -> enabled at a refresh boundary.
        params.put_bool("DriverMonitoringEnabled", true).unwrap();
        params.put_bool("IsDriverViewEnabled", false).unwrap();
        dm.frame = 80;
        dm.refresh(&params).unwrap();
        assert!(dm.enabled);
        assert!(!dm.demo);
        assert!(!dm.last_camera_ok);

        // A tick without a new driverStateV2 update must NOT inherit demo's last_camera_ok=true.
        let stamp = 10_000_000_000 + 41 * 50_000_000;
        let now = stamp as f64 / 1e9;
        state.update(now, &base_packets(stamp, 20., 0, true)).unwrap();
        let (disabled, cam_unavail) =
            decode_dm(&dm.prepare_at(&state, now).unwrap().unwrap().bytes);
        assert!(!disabled);
        assert!(cam_unavail);
    }

    fn triple_cancel(dm: &mut Controller, params: &Params, start: u64) {
        for i in 0..6 {
            let stamp = start + i * 50_000_000;
            let bytes = packet(stamp, |r| {
                let mut car = r.init_car_state();
                car.set_can_valid(true);
                let mut btn = car.init_button_events(1).get(0);
                btn.set_type(car_state::button_event::Type::Cancel);
                btn.set_pressed(i % 2 == 0);
            });
            dm.car_packet(&bytes, stamp as f64 / 1e9, params).unwrap();
        }
    }

    fn finish_write(dm: &mut Controller) {
        dm.session_write.take().unwrap().1.join().unwrap();
    }

    #[test]
    fn triple_cancel_only_toggles_session_and_resumes_with_fresh_state() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put_bool("DriverMonitoringEnabled", true).unwrap();
        let mut dm = Controller::new(&params).unwrap();
        dm.bluetooth = CommandReader::new(dir.path(), "attention", 0.);
        dm.filter_automatic = false;
        triple_cancel(&mut dm, &params, 10_000_000_000);
        assert!(!dm.enabled);
        assert_eq!(dm.session_target, Some(true));
        finish_write(&mut dm);
        assert!(params.get_bool("DriverMonitoringEnabled").unwrap());
        assert!(params.get_bool(SESSION_DISABLED).unwrap());
        dm.frame = 1;
        dm.refresh(&params).unwrap();
        assert_eq!(dm.session_target, None);
        assert!(!dm.enabled);
        assert!(!Controller::new(&params).unwrap().enabled);

        dm.last_camera_ok = true;
        triple_cancel(&mut dm, &params, 10_300_000_000);
        assert_eq!(dm.session_target, Some(false));
        finish_write(&mut dm);
        dm.refresh(&params).unwrap();
        assert!(dm.enabled);
        assert!(!dm.last_camera_ok);
        assert_eq!(dm.session_target, None);
        assert!(!params.get_bool(SESSION_DISABLED).unwrap());
        assert!(params.get_bool("DriverMonitoringEnabled").unwrap());
    }

    #[test]
    fn triple_cancel_never_overrides_persistent_off() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put_bool("DriverMonitoringEnabled", false).unwrap();
        for disabled in [true, false] {
            params.put_bool(SESSION_DISABLED, disabled).unwrap();
            let mut dm = Controller::new(&params).unwrap();
            triple_cancel(&mut dm, &params, 10_000_000_000);
            dm.refresh(&params).unwrap();
            assert!(!dm.enabled);
            assert!(dm.session_write.is_none());
            assert_eq!(dm.session_target, None);
            assert_eq!(params.get_bool(SESSION_DISABLED).unwrap(), disabled);
            assert!(!params.get_bool("DriverMonitoringEnabled").unwrap());
        }
    }

    #[test]
    fn rapid_second_gesture_supersedes_unobserved_disable() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put_bool("DriverMonitoringEnabled", true).unwrap();
        let mut dm = Controller::new(&params).unwrap();
        dm.frame = 1;
        triple_cancel(&mut dm, &params, 10_000_000_000);
        triple_cancel(&mut dm, &params, 10_300_000_000);
        assert_eq!(dm.session_target, Some(false));
        let start = std::time::Instant::now();
        while !dm.session_write.as_ref().unwrap().1.is_finished() {
            assert!(start.elapsed().as_secs() < 5, "timed out waiting for session write");
            std::thread::yield_now();
        }
        dm.refresh(&params).unwrap();
        assert!(dm.enabled);
        finish_write(&mut dm);
        dm.refresh(&params).unwrap();
        assert_eq!(dm.session_target, None);
        assert!(!params.get_bool(SESSION_DISABLED).unwrap());
    }

    #[test]
    fn absent_param_files_use_params_keys_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        // Fresh params dir: DriverMonitoringEnabled defaults to "1" (true),
        // SpeedFromPCM defaults to "2" (so stock-long speed buttons stay disabled).
        let mut dm = Controller::new(&params).unwrap();
        assert!(dm.enabled);
        dm.frame = 40;
        dm.refresh(&params).unwrap();
        assert!(dm.enabled);

        let mut cp_msg = capnp::message::Builder::new_default();
        {
            let mut cp = cp_msg.init_root::<car_params::Builder>();
            cp.set_brand("hyundai");
            cp.set_openpilot_longitudinal_control(false);
        }
        dm.configure_car_params(cp_msg.get_root_as_reader().unwrap(), &params)
            .unwrap();
        assert!(!dm.allow_speed_buttons);

        // Explicit SpeedFromPCM=0 enables speed buttons on stock-long cars.
        params.put("SpeedFromPCM", b"0").unwrap();
        dm.configure_car_params(cp_msg.get_root_as_reader().unwrap(), &params)
            .unwrap();
        assert!(dm.allow_speed_buttons);

        // Empty param files also fall back to params_keys.h defaults.
        params.put("DriverMonitoringEnabled", b"").unwrap();
        params.put("SpeedFromPCM", b"").unwrap();
        dm.configure_car_params(cp_msg.get_root_as_reader().unwrap(), &params)
            .unwrap();
        assert!(!dm.allow_speed_buttons);
        let restarted = Controller::new(&params).unwrap();
        assert!(restarted.enabled);
    }

    #[test]
    fn triple_cancel_nonblocking_write_holds_gate_until_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put_bool("DriverMonitoringEnabled", true).unwrap();
        let mut dm = Controller::new(&params).unwrap();
        for disabled in [true, false] {
            dm.session_target = Some(disabled);
            dm.frame = 1;
            dm.refresh(&params).unwrap();
            assert_eq!(dm.enabled, !disabled);
            assert_eq!(dm.session_target, Some(disabled));
            assert!(dm.session_write.is_none());

            dm.frame = 40;
            dm.refresh(&params).unwrap();
            assert_eq!(dm.enabled, !disabled);
            finish_write(&mut dm);
            assert_eq!(params.get_bool(SESSION_DISABLED).unwrap(), disabled);
            assert!(params.get_bool("DriverMonitoringEnabled").unwrap());

            dm.frame = 41;
            dm.refresh(&params).unwrap();
            assert_eq!(dm.enabled, !disabled);
            assert_eq!(dm.session_target, None);
        }
    }

    #[test]
    fn steering_touch_invalid_frame_dropout_does_not_fire_false_edge_on_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put_bool("DriverMonitoringEnabled", true).unwrap();
        let mut dm = Controller::new(&params).unwrap();
        dm.bluetooth = CommandReader::new(dir.path(), "attention", 0.);
        let mut state = State::new(
            TOPICS,
            Options {
                simulation: true,
                ..Default::default()
            },
        )
        .unwrap();

        let touch_packets = |stamp: u64, can_valid: bool, touched: bool| {
            vec![
                packet(stamp, |r| {
                    let mut car = r.init_car_state();
                    car.set_can_valid(can_valid);
                    car.set_v_ego(20.);
                    car.set_gear_shifter(GearShifter::Drive);
                    let mut touch = car.init_steering_touch();
                    touch.set_available(true);
                    touch.set_valid(true);
                    touch.set_sample_mono_time(stamp);
                    touch.set_touched(touched);
                }),
                packet(stamp, |r| r.init_selfdrive_state().set_enabled(true)),
                packet(stamp, |r| {
                    r.init_live_calibration().init_rpy_calib(3);
                }),
                packet(stamp, |r| {
                    r.init_model_v2()
                        .init_meta()
                        .init_disengage_predictions()
                        .init_brake_disengage_probs(1);
                }),
            ]
        };

        // Frame 0: valid carState, steering not touched -> touch.previous = Some(false).
        let t0 = 10_000_000_000u64;
        state.update(t0 as f64 / 1e9, &touch_packets(t0, true, false)).unwrap();
        dm.prepare_at(&state, t0 as f64 / 1e9).unwrap();
        assert_eq!(dm.inputs.last_response, None);

        // Frame 1: invalid carState dropout (can_valid = false) -> must clear touch.previous.
        let t1 = 10_050_000_000u64;
        state.update(t1 as f64 / 1e9, &touch_packets(t1, false, false)).unwrap();
        dm.prepare_at(&state, t1 as f64 / 1e9).unwrap();
        assert_eq!(dm.inputs.last_response, None);

        // Frame 2: reconnect valid while already touched -> must NOT trigger a false edge.
        let t2 = 10_100_000_000u64;
        state.update(t2 as f64 / 1e9, &touch_packets(t2, true, true)).unwrap();
        dm.prepare_at(&state, t2 as f64 / 1e9).unwrap();
        assert_eq!(dm.inputs.last_response, None);

        // Frame 3 -> 4: valid release followed by valid touch DOES fire a genuine edge.
        let t3 = 10_150_000_000u64;
        state.update(t3 as f64 / 1e9, &touch_packets(t3, true, false)).unwrap();
        dm.prepare_at(&state, t3 as f64 / 1e9).unwrap();
        assert_eq!(dm.inputs.last_response, None);

        let t4 = 10_200_000_000u64;
        state.update(t4 as f64 / 1e9, &touch_packets(t4, true, true)).unwrap();
        dm.prepare_at(&state, t4 as f64 / 1e9).unwrap();
        assert_eq!(dm.inputs.last_response, Some(t4 as f64 / 1e9));
    }
}
