//! Robot face view (`selfdrive/ui/onroad/robot_face.py`).
//!
//! When `RobotFaceUI` is enabled (or `RobotFaceTest` is non-zero), replaces the
//! onroad road view and offroad home view on both BIG_UI (`big.rs`) and compact
//! C4 (`compact.rs`) with an expressive two-eye robot face while keeping
//! `Settings` (and onboarding on C4) reachable and drawing each layout's safety
//! alerts on top while onroad.
mod paint;
#[cfg(test)]
mod tests;

use crate::{
    cache::TimedCache,
    context::Context,
    onroad::alert::Alerts,
    params::{store::Mutation, Read},
    state::messages,
};
use openpilot_cereal::{
    car_capnp::car_state::GearShifter,
    log_capnp::{onroad_event::EventName, LaneChangeDirection, LaneChangeState},
};
use openpilot_messaging::state::State;
use openpilot_ui_framework::{
    canvas::Canvas,
    draw::Draw,
    geometry::Rect,
    widget::{Frame, RenderResult, Widget, WidgetState},
    Error,
};

pub use paint::{
    compute_scales, eye_geometry, eye_palette, eye_transform, lean_offset, EyeGeometry, EyePalette,
    EyeTransform,
};

pub const HARD_BRAKE_AEGO: f64 = -3.0;
pub const HARD_ACCEL_AEGO: f64 = 2.0;
pub const LEAD_CLOSE_TTC_SEC: f64 = 2.0;
pub const LEAD_CLOSE_VREL_MIN: f64 = 1.0;
pub const LEAD_CLOSE_DREL_MAX: f64 = 50.0;
pub const TRAFFIC_JAM_V_MAX: f64 = 2.78;
pub const TRAFFIC_JAM_DREL_MAX: f64 = 30.0;
pub const TRAFFIC_JAM_BLINK_PERIOD: f64 = 4.0;
pub const SHARP_CURVE_LAT_ACCEL: f64 = 2.0;
pub const CUT_IN_DREL_MAX: f64 = 25.0;
pub const LEAD_DEPART_V_MIN: f64 = 1.5;
pub const LEAD_DEPART_V_STOP: f64 = 0.5;
pub const TRANSIENT_SEC: f64 = 3.0;
pub const TRANSIENT_SHORT_SEC: f64 = 2.0;
pub const TEST_PREVIEW_SEC: f64 = 10.0;
pub const BLINK_PERIOD_SEC: f64 = 2.2;
pub const BLINK_DURATION_SEC: f64 = 0.12;
pub const ENGAGE_FLASH_SEC: f64 = 0.8;
pub const BREATHE_PERIOD_SEC: f64 = 2.5;
pub const SPARKLE_COUNT: usize = 3;
pub const SPARKLE_PERIOD_SEC: f64 = 3.0;
pub const CHEVRON_SWEEP_SEC: f64 = 1.2;
pub const CHEVRON_COUNT: usize = 3;
pub const CHEVRON_FADE: f64 = 0.1;
pub const LEAN_MAX_PX: f64 = 180.0;
pub const LEAN_PER_LAT_ACCEL: f64 = 70.0;
pub const MOTION_SCALE_MIN: f64 = 0.5;
pub const LAT_ACCEL_SHOW_MIN: f64 = 0.5;
pub const LANE_FLOW_PER_METER: f64 = 0.18;
pub const HUD_GAP_REFRESH_SEC: f64 = 0.5;
pub const HUD_SCALE_MIN: f64 = 0.6;
pub const REFERENCE_HEIGHT: f64 = 1080.0;
pub const SCALE_MIN: f64 = 0.1;
pub const SCALE_MAX: f64 = 2.0;
pub const MS_TO_KPH: f64 = 3.6;
pub const MS_TO_MPH: f64 = 2.23694;
pub const KPH_TO_MPH: f64 = 0.621371;

/// Expression IDs matching `RobotFaceTest` parameter values (0 = live).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum FaceState {
    #[default]
    Idle = 1,
    Engaged = 2,
    Disengaged = 3,
    BlinkerLeft = 4,
    BlinkerRight = 5,
    LaneChangeLeft = 6,
    LaneChangeRight = 7,
    Departing = 8,
    Hello = 9,
    HardBrake = 10,
    DmAlert = 11,
    DmClear = 12,
    Clamp = 13,
    Waiting = 14,
    Reverse = 15,
    HardAccel = 16,
    LeadClose = 17,
    TrafficJam = 18,
    Parked = 19,
    BlindSpot = 20,
    LeadDeparted = 21,
    CutIn = 22,
    GasOverride = 23,
    SharpCurve = 24,
    Hazard = 25,
}

impl FaceState {
    pub const fn from_test_code(code: i32) -> Option<Self> {
        match code {
            1 => Some(Self::Idle),
            2 => Some(Self::Engaged),
            3 => Some(Self::Disengaged),
            4 => Some(Self::BlinkerLeft),
            5 => Some(Self::BlinkerRight),
            6 => Some(Self::LaneChangeLeft),
            7 => Some(Self::LaneChangeRight),
            8 => Some(Self::Departing),
            9 => Some(Self::Hello),
            10 => Some(Self::HardBrake),
            11 => Some(Self::DmAlert),
            12 => Some(Self::DmClear),
            13 => Some(Self::Clamp),
            14 => Some(Self::Waiting),
            15 => Some(Self::Reverse),
            16 => Some(Self::HardAccel),
            17 => Some(Self::LeadClose),
            18 => Some(Self::TrafficJam),
            19 => Some(Self::Parked),
            20 => Some(Self::BlindSpot),
            21 => Some(Self::LeadDeparted),
            22 => Some(Self::CutIn),
            23 => Some(Self::GasOverride),
            24 => Some(Self::SharpCurve),
            25 => Some(Self::Hazard),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Idle => "평소",
            Self::Engaged => "인게이지",
            Self::Disengaged => "디스인게이지",
            Self::BlinkerLeft => "왼쪽 방향지시등",
            Self::BlinkerRight => "오른쪽 방향지시등",
            Self::LaneChangeLeft => "차선 변경 ←",
            Self::LaneChangeRight => "차선 변경 →",
            Self::Departing => "출발",
            Self::Hello => "출발 인사",
            Self::HardBrake => "급제동",
            Self::DmAlert => "운전자 주의",
            Self::DmClear => "주의 해제",
            Self::Clamp => "클램프 보정 작동",
            Self::Waiting => "신호 대기",
            Self::Reverse => "후진",
            Self::HardAccel => "급가속",
            Self::LeadClose => "앞차 근접",
            Self::TrafficJam => "정체",
            Self::Parked => "주차",
            Self::BlindSpot => "사각지대 차량",
            Self::LeadDeparted => "앞차 출발",
            Self::CutIn => "끼어들기",
            Self::GasOverride => "가속 페달 개입",
            Self::SharpCurve => "급커브",
            Self::Hazard => "비상등",
        }
    }
}

/// Cached `RobotFaceUI` / `RobotFaceTest` parameter snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RobotFaceParams {
    pub enabled: bool,
    pub test: i32,
}

impl RobotFaceParams {
    pub const fn is_active(self) -> bool {
        self.enabled || self.test != 0
    }
}

/// `layouts/main.py`: robot face replaces Home and Onroad whenever active,
/// while keeping Settings visible so the user can always toggle it off.
pub const fn replaces_main_content(face_mode: bool, is_settings: bool) -> bool {
    face_mode && !is_settings
}

pub fn read_params(params: &impl Read) -> Result<RobotFaceParams, crate::Error> {
    let enabled = params.boolean("RobotFaceUI")?;
    let test = match params.integer("RobotFaceTest") {
        Ok(value) => value.clamp(0, 25),
        Err(crate::Error::Parameter(_)) => 0,
        Err(error) => return Err(error),
    };
    Ok(RobotFaceParams { enabled, test })
}

/// Per-frame vehicle and driving signals consumed by the robot face.
#[derive(Clone, Copy, Debug, Default)]
pub struct Signals {
    pub v_ego: f64,
    pub a_ego: f64,
    pub standstill: bool,
    pub left_blinker: bool,
    pub right_blinker: bool,
    pub reverse: bool,
    pub parked: bool,
    pub lead_close: bool,
    pub traffic_jam: bool,
    pub engaged: bool,
    pub dm_alert: bool,
    pub clamp_active: bool,
    pub lane_changing: bool,
    pub lane_change_dir: i8,
    pub curvature: f64,
    pub lat_accel: f64,
    pub v_ego_display: f64,
    pub v_cruise_kph: f64,
    pub gas_pressed: bool,
    pub hazard: bool,
    pub blind_spot: bool,
    pub blind_spot_dir: i8,
    pub sharp_curve: bool,
    pub lead_present: bool,
    pub lead_d_rel: f64,
    pub lead_v_lead: f64,
}

/// Pure expression state machine and animation state, independent of `Context`.
#[derive(Clone, Debug)]
pub struct Engine {
    pub face_state: FaceState,
    pub sig: Signals,
    engaged_prev: Option<bool>,
    dm_prev: Option<bool>,
    standstill_prev: Option<bool>,
    depart_time: f64,
    dm_clear_time: f64,
    disengage_time: f64,
    pub(crate) engage_time: f64,
    greeted: bool,
    hello_time: f64,
    lead_present_prev: Option<bool>,
    lead_v_prev: Option<f64>,
    cut_in_time: f64,
    lead_depart_time: f64,
    test_prev: i32,
    pub(crate) test_since: Option<f64>,
    pub gap_level: i32,
    gap_next_refresh: f64,
    v_ego_cluster_seen: bool,
    pub(crate) lane_flow: f64,
    lane_flow_time: Option<f64>,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        Self {
            face_state: FaceState::Idle,
            sig: Signals::default(),
            engaged_prev: None,
            dm_prev: None,
            standstill_prev: None,
            depart_time: -1e9,
            dm_clear_time: -1e9,
            disengage_time: -1e9,
            engage_time: -1e9,
            greeted: false,
            hello_time: -1e9,
            lead_present_prev: None,
            lead_v_prev: None,
            cut_in_time: -1e9,
            lead_depart_time: -1e9,
            test_prev: 0,
            test_since: None,
            gap_level: 3,
            gap_next_refresh: 0.0,
            v_ego_cluster_seen: false,
            lane_flow: 0.0,
            lane_flow_time: None,
        }
    }

    /// Reads `LongitudinalPersonality` every `HUD_GAP_REFRESH_SEC` seconds.
    pub fn refresh_gap(&mut self, now: f64, params: &impl Read) {
        if now < self.gap_next_refresh {
            return;
        }
        self.gap_next_refresh = now + HUD_GAP_REFRESH_SEC;
        if let Ok(personality) = params.integer("LongitudinalPersonality") {
            self.gap_level = (personality + 1).clamp(1, 4);
        }
    }

    /// Tracks the 10-second preview timeout when `RobotFaceTest != 0` and
    /// `RobotFaceUI` is off. Returns `true` when `RobotFaceTest` should be reset to 0.
    pub fn check_test_timeout(&mut self, snap: RobotFaceParams, now: f64) -> bool {
        if snap.test != self.test_prev {
            self.test_prev = snap.test;
            self.test_since = (snap.test != 0).then_some(now);
        }
        if snap.enabled || snap.test == 0 {
            self.test_since = None;
            return false;
        }
        let since = *self.test_since.get_or_insert(now);
        if now - since < TEST_PREVIEW_SEC {
            return false;
        }
        self.test_prev = 0;
        self.test_since = None;
        true
    }

    /// Reads vehicle/model/radar/event signals from SubMaster state.
    pub fn read_signals(&mut self, state: &State, engaged: bool) -> Signals {
        let mut sig = Signals {
            engaged,
            ..Signals::default()
        };

        if let Ok(cs) = messages::car_state(state) {
            sig.v_ego = f64::from(cs.get_v_ego());
            sig.standstill = cs.get_standstill();
            sig.left_blinker = cs.get_left_blinker();
            sig.right_blinker = cs.get_right_blinker();
            sig.hazard = sig.left_blinker && sig.right_blinker;
            sig.gas_pressed = cs.get_gas_pressed();

            let left_bs = cs.get_left_blindspot();
            let right_bs = cs.get_right_blindspot();
            sig.blind_spot = left_bs || right_bs;
            sig.blind_spot_dir = if left_bs && !right_bs {
                -1
            } else if right_bs && !left_bs {
                1
            } else {
                0
            };

            if let Ok(gear) = cs.get_gear_shifter() {
                sig.reverse = gear == GearShifter::Reverse;
                sig.parked = gear == GearShifter::Park;
            }

            sig.a_ego = f64::from(cs.get_a_ego());

            let v_ego_cluster = f64::from(cs.get_v_ego_cluster());
            self.v_ego_cluster_seen |= v_ego_cluster != 0.0;
            sig.v_ego_display = if self.v_ego_cluster_seen {
                v_ego_cluster
            } else {
                sig.v_ego
            };

            let v_cruise_cluster = f64::from(cs.get_v_cruise_cluster());
            if v_cruise_cluster != 0.0 {
                sig.v_cruise_kph = v_cruise_cluster;
            }
        }

        if let Ok(events) = messages::onroad_events(state) {
            sig.dm_alert = events.iter().any(|ev| {
                matches!(
                    ev.get_name(),
                    Ok(EventName::DriverDistracted1
                        | EventName::DriverDistracted2
                        | EventName::DriverDistracted3
                        | EventName::DriverUnresponsive1
                        | EventName::DriverUnresponsive2
                        | EventName::DriverUnresponsive3
                        | EventName::TooDistracted)
                )
            });
        }

        if let Ok(controls) = messages::controls_state(state) {
            sig.clamp_active = controls.get_clamp_steer_active();
            if sig.v_cruise_kph == 0.0 {
                sig.v_cruise_kph = f64::from(controls.get_deprecated().get_v_cruise());
            }
            sig.curvature = f64::from(controls.get_curvature());
        }

        if let Ok(model) = messages::model(state) {
            if sig.curvature == 0.0 {
                if let Ok(action) = model.get_action() {
                    sig.curvature = f64::from(action.get_desired_curvature());
                }
            }
            if let Ok(meta) = model.get_meta() {
                sig.lane_changing = matches!(
                    meta.get_lane_change_state(),
                    Ok(lane_state) if lane_state != LaneChangeState::Off
                );
                sig.lane_change_dir = match meta.get_lane_change_direction() {
                    Ok(LaneChangeDirection::Left) => -1,
                    Ok(LaneChangeDirection::Right) => 1,
                    _ if sig.left_blinker => -1,
                    _ if sig.right_blinker => 1,
                    _ => 0,
                };
            }
        }

        if sig.v_ego.is_finite() && sig.curvature.is_finite() {
            sig.lat_accel = sig.v_ego * sig.v_ego * sig.curvature;
            sig.sharp_curve = sig.lat_accel.abs() >= SHARP_CURVE_LAT_ACCEL;
        }

        if let Ok(radar) = messages::radar_state(state) {
            if let Ok(lead) = radar.get_lead_one() {
                let d_rel = f64::from(lead.get_d_rel());
                let v_rel = f64::from(lead.get_v_rel());
                let present =
                    lead.get_status() && d_rel.is_finite() && d_rel > 0.0 && d_rel < LEAD_CLOSE_DREL_MAX;
                sig.lead_present = present;
                if present {
                    sig.lead_d_rel = d_rel;
                    sig.lead_v_lead = f64::from(lead.get_v_lead());
                }
                if present && v_rel < -LEAD_CLOSE_VREL_MIN {
                    let ttc = d_rel / -v_rel;
                    if ttc.is_finite() && ttc < LEAD_CLOSE_TTC_SEC {
                        sig.lead_close = true;
                    }
                }
                if present
                    && d_rel < TRAFFIC_JAM_DREL_MAX
                    && sig.v_ego > 0.1
                    && sig.v_ego < TRAFFIC_JAM_V_MAX
                {
                    sig.traffic_jam = true;
                }
            }
        }

        sig
    }

    pub fn update_transitions(&mut self, sig: Signals, started: bool, now: f64) {
        match (self.engaged_prev, sig.engaged) {
            (None, engaged) => self.engaged_prev = Some(engaged),
            (Some(true), false) => {
                self.disengage_time = now;
                self.engaged_prev = Some(false);
            }
            (Some(false), true) => {
                self.engage_time = now;
                self.engaged_prev = Some(true);
            }
            (_, engaged) => self.engaged_prev = Some(engaged),
        }

        match (self.dm_prev, sig.dm_alert) {
            (None, alert) => self.dm_prev = Some(alert),
            (Some(true), false) => {
                self.dm_clear_time = now;
                self.dm_prev = Some(false);
            }
            (_, alert) => self.dm_prev = Some(alert),
        }

        match (self.standstill_prev, sig.standstill) {
            (None, standstill) => self.standstill_prev = Some(standstill),
            (Some(true), false) => {
                self.depart_time = now;
                if !self.greeted {
                    self.hello_time = now;
                    self.greeted = true;
                }
                self.standstill_prev = Some(false);
            }
            (_, standstill) => self.standstill_prev = Some(standstill),
        }

        if !started {
            self.greeted = false;
        }

        match (self.lead_present_prev, sig.lead_present) {
            (None, present) => self.lead_present_prev = Some(present),
            (Some(false), true) if sig.lead_d_rel < CUT_IN_DREL_MAX => {
                self.cut_in_time = now;
                self.lead_present_prev = Some(true);
            }
            (_, present) => self.lead_present_prev = Some(present),
        }

        if sig.lead_present {
            if self
                .lead_v_prev
                .is_some_and(|prev| prev < LEAD_DEPART_V_STOP)
                && sig.lead_v_lead >= LEAD_DEPART_V_MIN
                && sig.v_ego < 0.1
            {
                self.lead_depart_time = now;
            }
            self.lead_v_prev = Some(sig.lead_v_lead);
        } else {
            self.lead_v_prev = None;
        }
    }

    pub fn pick_state(&self, sig: Signals, started: bool, now: f64) -> FaceState {
        if !started {
            return FaceState::Idle;
        }
        if sig.dm_alert {
            return FaceState::DmAlert;
        }
        if sig.a_ego < HARD_BRAKE_AEGO {
            return FaceState::HardBrake;
        }
        if now - self.cut_in_time < TRANSIENT_SHORT_SEC {
            return FaceState::CutIn;
        }
        if sig.reverse {
            return FaceState::Reverse;
        }
        if sig.lead_close {
            return FaceState::LeadClose;
        }
        if sig.blind_spot {
            return FaceState::BlindSpot;
        }
        if sig.lane_changing {
            if sig.lane_change_dir < 0 {
                return FaceState::LaneChangeLeft;
            }
            if sig.lane_change_dir > 0 {
                return FaceState::LaneChangeRight;
            }
            if sig.left_blinker {
                return FaceState::LaneChangeLeft;
            }
            if sig.right_blinker {
                return FaceState::LaneChangeRight;
            }
            return FaceState::LaneChangeLeft;
        }
        if sig.hazard {
            return FaceState::Hazard;
        }
        if sig.left_blinker {
            return FaceState::BlinkerLeft;
        }
        if sig.right_blinker {
            return FaceState::BlinkerRight;
        }
        if sig.gas_pressed && sig.engaged {
            return FaceState::GasOverride;
        }
        if sig.a_ego > HARD_ACCEL_AEGO {
            return FaceState::HardAccel;
        }
        if sig.sharp_curve {
            return FaceState::SharpCurve;
        }
        if sig.clamp_active {
            return FaceState::Clamp;
        }
        if now - self.lead_depart_time < TRANSIENT_SEC {
            return FaceState::LeadDeparted;
        }
        if now - self.hello_time < TRANSIENT_SEC {
            return FaceState::Hello;
        }
        if now - self.depart_time < TRANSIENT_SEC {
            return FaceState::Departing;
        }
        if now - self.dm_clear_time < TRANSIENT_SEC {
            return FaceState::DmClear;
        }
        if now - self.disengage_time < TRANSIENT_SEC {
            return FaceState::Disengaged;
        }
        if sig.parked {
            return FaceState::Parked;
        }
        if sig.traffic_jam {
            return FaceState::TrafficJam;
        }
        if (sig.standstill || sig.v_ego < 0.1) && !sig.engaged {
            return FaceState::Waiting;
        }
        if sig.engaged {
            return FaceState::Engaged;
        }
        FaceState::Idle
    }

    pub fn update(&mut self, sig: Signals, started: bool, snap: RobotFaceParams, now: f64) {
        self.sig = sig;
        self.update_transitions(sig, started, now);
        if snap.test != 0 {
            self.face_state = FaceState::from_test_code(snap.test).unwrap_or(FaceState::Idle);
        } else {
            self.face_state = self.pick_state(sig, started, now);
        }
    }

    pub fn advance_lane_flow(&mut self, now: f64) {
        let dt = match self.lane_flow_time {
            Some(prev) => (now - prev).clamp(0.0, 0.1),
            None => 0.0,
        };
        self.lane_flow_time = Some(now);
        if self.face_state == FaceState::Engaged {
            self.lane_flow = (self.lane_flow
                + dt * self.sig.v_ego.max(0.0) * LANE_FLOW_PER_METER)
                .rem_euclid(1.0);
        }
    }

    pub fn paint(
        &mut self,
        draw: &mut dyn Draw,
        rect: Rect,
        now: f64,
        started: bool,
        is_metric: bool,
        snap: RobotFaceParams,
    ) -> Result<(), Error> {
        paint::render(self, draw, rect, now, started, is_metric, snap)
    }
}

enum FaceAlerts {
    Big(Box<Alerts>),
    Compact(Box<crate::mici::onroad::alert::Alerts>),
    #[cfg(test)]
    Custom(Box<dyn Widget>),
}

impl FaceAlerts {
    fn render_for_state(
        &mut self,
        started: bool,
        rect: Rect,
        frame: &Frame<'_>,
        draw: &mut dyn Draw,
    ) -> Result<(), Error> {
        match self {
            Self::Big(alerts) => {
                if started {
                    alerts.set_rect(rect);
                    alerts.render(frame, draw)?;
                }
            }
            Self::Compact(alerts) => {
                if started {
                    alerts.set_rect(rect);
                    alerts.render(frame, draw)?;
                } else {
                    alerts.clear();
                }
            }
            #[cfg(test)]
            Self::Custom(alerts) => {
                if started {
                    alerts.set_rect(rect);
                    alerts.render(frame, draw)?;
                }
            }
        }
        Ok(())
    }
}

/// Robot face widget with cached params, tap callback support, and per-layout
/// safety alert overlay (BIG_UI `Alerts` or C4 `mici::onroad::alert::Alerts`).
pub struct RobotFace {
    state: WidgetState,
    context: Context,
    alerts: FaceAlerts,
    params: TimedCache<RobotFaceParams>,
    pub engine: Engine,
}

impl RobotFace {
    pub fn new(context: Context) -> Self {
        let alerts = FaceAlerts::Big(Box::new(Alerts::new(context.clone())));
        Self::with_face_alerts(context, alerts)
    }

    pub fn new_compact(context: Context, canvas: &mut Canvas) -> Result<Self, Error> {
        let fps = context.target_fps();
        let alerts = FaceAlerts::Compact(Box::new(crate::mici::onroad::alert::Alerts::new(
            context.clone(),
            canvas,
            fps,
        )?));
        Ok(Self::with_face_alerts(context, alerts))
    }

    #[cfg(test)]
    pub(crate) fn with_custom_alerts(context: Context, alerts: Box<dyn Widget>) -> Self {
        Self::with_face_alerts(context, FaceAlerts::Custom(alerts))
    }

    fn with_face_alerts(context: Context, alerts: FaceAlerts) -> Self {
        Self {
            state: WidgetState::default(),
            context,
            alerts,
            params: TimedCache::new(RobotFaceParams::default()),
            engine: Engine::new(),
        }
    }

    pub fn is_face_mode(&mut self) -> bool {
        let now = (self.context.now_monotonic)();
        let params = &self.context.params;
        self.params
            .refresh(now, || read_params(params.as_ref()))
            .is_active()
    }
}

impl Widget for RobotFace {
    fn state(&self) -> &WidgetState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut WidgetState {
        &mut self.state
    }

    fn update(&mut self, _frame: &Frame<'_>, _draw: &mut dyn Draw) -> Result<(), Error> {
        let now = (self.context.now_monotonic)();
        let params = &self.context.params;
        let mut snap = *self
            .params
            .refresh(now, || read_params(params.as_ref()));
        if self.engine.check_test_timeout(snap, now) {
            let _ = self.context.params.put_nonblocking(Mutation {
                key: "RobotFaceTest".into(),
                value: b"0".to_vec(),
            });
            snap.test = 0;
            self.params.store_pending(snap, now);
        }
        self.engine.refresh_gap(now, self.context.params.as_ref());

        let (started, engaged) = {
            let ui = self.context.ui.borrow();
            (ui.started, ui.engaged)
        };
        let sig = {
            let sm = self.context.messages.borrow();
            self.engine.read_signals(&sm.state, engaged)
        };
        self.engine.update(sig, started, snap, now);
        Ok(())
    }

    fn paint(&mut self, frame: &Frame<'_>, draw: &mut dyn Draw) -> Result<RenderResult, Error> {
        let now = (self.context.now_monotonic)();
        let (started, is_metric) = {
            let ui = self.context.ui.borrow();
            (ui.started, ui.realtime.value.is_metric)
        };
        let rect = self.state.rect;
        let snap = self.params.value;
        self.engine
            .paint(draw, rect, now, started, is_metric, snap)?;
        self.alerts.render_for_state(started, rect, frame, draw)?;
        Ok(RenderResult::None)
    }
}
