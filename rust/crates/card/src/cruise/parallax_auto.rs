//! Select a mode-3 section only. This never issues cruise or steering commands.
use super::{car_state, event, Button, State};
use openpilot_cereal::log_capnp::{LaneChangeDirection, LaneChangeState};

mod assistance;

const SECTION: u8 = 1;
const OFF: u8 = 2;
const READY: u8 = 6;

#[derive(Default)]
pub(super) struct Selector {
    armed: bool,
    pub(super) curves: bool,
    section: Section,
}

#[derive(Default)]
struct Section {
    last: Option<f64>,
    assistance: assistance::Assistance,
    since: f64,
    nearest: Option<f64>,
    exit: Option<Exit>,
    source: Option<i32>,
    active: bool,
}

struct Exit {
    started: f64,
    last: f64,
    distance: f64,
    turning: bool,
    straight_since: Option<f64>,
}

fn fresh<'a>(sm: &'a State, key: &str, now: f64, limit: f64) -> Option<event::Reader<'a>> {
    let t = sm.topic(key).ok()?;
    (t.seen && t.valid && t.alive && (0.0..limit).contains(&(now - t.log_mono_time as f64 * 1e-9)))
        .then(|| t.event().ok())
        .flatten()
}

impl Exit {
    fn new(now: f64) -> Self {
        Self {
            started: now,
            last: now,
            distance: 0.,
            turning: false,
            straight_since: None,
        }
    }

    fn continuing(
        &mut self,
        kind: i32,
        cs: car_state::Reader<'_>,
        sm: &State,
        now: f64,
    ) -> Option<bool> {
        let speed = f64::from(cs.get_v_ego());
        self.distance += speed * (now - self.last);
        self.last = now;
        if now - self.started >= 8. || self.distance >= 65. || cs.get_standstill() || speed < 0.3 {
            return None;
        }
        if matches!(kind, 3 | 4) {
            let event::ModelV2(m) = fresh(sm, "modelV2", now, 0.15)?.which().ok()? else {
                return None;
            };
            let meta = m.ok()?.get_meta().ok()?;
            let dir = if kind == 3 {
                LaneChangeDirection::Left
            } else {
                LaneChangeDirection::Right
            };
            return Some(
                meta.get_lane_change_direction() == Ok(dir)
                    && matches!(
                        meta.get_lane_change_state().ok()?,
                        LaneChangeState::LaneChangeStarting | LaneChangeState::LaneChangeFinishing
                    ),
            );
        }
        let event::LivePose(pose) = fresh(sm, "livePose", now, 0.15)?.which().ok()? else {
            return None;
        };
        let pose = pose.ok()?;
        let angular = pose.get_angular_velocity_device().ok()?;
        if !(pose.get_inputs_o_k()
            && pose.get_sensors_o_k()
            && pose.get_posenet_o_k()
            && angular.get_valid())
        {
            return None;
        }
        let sign = if kind == 1 { 1. } else { -1. };
        Some(self.turn(
            -sign * f64::from(angular.get_z()).to_degrees(),
            sign * f64::from(cs.get_steering_angle_deg()),
            now,
        ))
    }

    fn turn(&mut self, yaw: f64, angle: f64, now: f64) -> bool {
        if !yaw.is_finite() || !angle.is_finite() || yaw < -5. || angle < -20. {
            return false;
        }
        self.turning |= yaw >= 5. && angle >= 15.;
        if !self.turning {
            return now - self.started < 1.5 && self.distance < 12.;
        }
        if yaw.abs() > 3. || angle.abs() > 12. {
            self.straight_since = None;
        } else {
            self.straight_since.get_or_insert(now);
        }
        self.straight_since.is_none_or(|t| now - t < 0.5)
    }
}

impl Section {
    fn maneuver(&mut self, cs: car_state::Reader<'_>, sm: &State, now: f64) -> Option<i32> {
        let event::CarrotMan(nav) = fresh(sm, "carrotMan", now, 0.3)?.which().ok()? else {
            return None;
        };
        let nav = nav.ok()?;
        if !(nav.get_external_route_active() || nav.get_vehicle_navi_atc_active()) {
            return None;
        }
        let kind = nav.get_x_turn_info();
        let atc = nav.get_atc_type().ok()?.to_str().ok()?;
        let dist = f64::from(nav.get_x_dist_to_turn());
        let previous = self
            .nearest
            .filter(|_| self.active && self.source == Some(kind));
        let same_exit = self.exit.is_some() && self.source == Some(kind) && dist <= 15.;
        let approach = (f64::from(cs.get_v_ego()) * 6.).clamp(35., 120.);
        let limit = previous.map_or(approach, |d| approach.max(d + 10.));
        if !same_exit
            && (1..=4).contains(&kind)
            && dist > 0.
            && dist <= limit
            && matches!(
                atc,
                "none"
                    | "turn left"
                    | "turn right"
                    | "fork left"
                    | "fork right"
                    | "atc left"
                    | "atc right"
            )
        {
            self.nearest = Some(previous.map_or(dist, |d| d.min(dist)));
            self.exit = None;
            return Some(kind);
        }
        let nearest = self.nearest?;
        let source = self.source?;
        if self.active
            && nearest <= 15.
            && !atc.contains("canceled")
            && (self.exit.is_some() || dist <= 0. || kind != source || dist > nearest + 10.)
        {
            let exit = self.exit.get_or_insert_with(|| Exit::new(now));
            return exit.continuing(source, cs, sm, now)?.then_some(source);
        }
        None
    }

    fn select(&mut self, source: i32, now: f64) -> u8 {
        if self.source != Some(source) {
            self.source = Some(source);
            self.since = now;
        }
        self.active |= now - self.since >= 0.2;
        if self.active {
            SECTION
        } else {
            READY
        }
    }

    fn update(
        &mut self,
        cs: car_state::Reader<'_>,
        sm: &State,
        now: f64,
        blocked: bool,
        curves: bool,
    ) -> Option<u8> {
        if self.last.is_some_and(|t| !(0.0..0.15).contains(&(now - t))) {
            *self = Self::default();
        }
        self.last = Some(now);
        if blocked
            || !cs.get_can_valid()
            || cs.get_gear_shifter().ok()? != car_state::GearShifter::Drive
            || !cs.get_v_ego().is_finite()
            || (cs.get_v_ego() < 0.
                && !(cs.get_standstill() && cs.get_v_ego() >= -0.002 && cs.get_v_ego_raw() == 0.))
            || cs.get_gas_pressed()
            || cs.get_brake_pressed()
            || cs.get_brake_hold_active()
            || cs.get_parking_brake()
            || cs.get_steering_pressed()
            || cs
                .get_button_events()
                .ok()?
                .iter()
                .any(|b| b.get_type() == Ok(Button::Cancel))
        {
            return None;
        }
        let event::CarControl(cc) = fresh(sm, "carControl", now, 0.15)?.which().ok()? else {
            return None;
        };
        let cc = cc.ok()?;
        if !cc.get_enabled() || !cc.get_long_active() {
            return None;
        }
        let event::LongitudinalPlan(plan) =
            fresh(sm, "longitudinalPlan", now, 0.15)?.which().ok()?
        else {
            return None;
        };
        let plan = plan.ok()?;
        let source = self.maneuver(cs, sm, now).or_else(|| {
            if plan.get_traffic_state() == 1 && matches!(plan.get_x_state(), 3 | 5) {
                self.nearest = None;
                self.exit = None;
                Some(0) // red-light stop, separate from navigation directions 1..4
            } else {
                None
            }
        });
        // Navigation takes priority. Still watch a real red stop while the
        // signal section is selected so that a later departure can qualify.
        let extra = if matches!(source, None | Some(0)) {
            self.assistance
                .update(cs, sm, now, plan, cc.get_lat_active(), curves)
        } else {
            None
        };
        if extra.is_none() {
            self.assistance = assistance::Assistance::default();
        }
        if let Some(source) = source {
            return Some(self.select(source, now));
        }
        self.nearest = None;
        self.exit = None;
        self.source = None;
        self.active = false;
        Some(extra.unwrap_or(READY))
    }
}

impl Selector {
    pub(super) fn toggle(&mut self) {
        self.armed = !self.armed;
        self.section = Section::default();
    }
    pub(super) fn state(
        &mut self,
        cs: car_state::Reader<'_>,
        sm: &State,
        now: f64,
        blocked: bool,
    ) -> u8 {
        if !self.armed {
            return OFF;
        }
        self.section
            .update(cs, sm, now, blocked, self.curves)
            .unwrap_or_else(|| {
                self.section = Section::default();
                READY
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fresh_route_or_red_stop_required_and_cancellation_is_immediate() {
        for use_nav in [false, true] {
            let mut sm = State::new(&crate::core::SERVICES, Default::default()).unwrap();
            let mut car = capnp::message::Builder::new_default();
            let mut cs = car.init_root::<car_state::Builder>();
            cs.set_can_valid(true);
            cs.set_gear_shifter(car_state::GearShifter::Drive);
            cs.set_v_ego(15.);
            let cs = cs.into_reader();
            let mut s = Selector::default();
            assert_eq!(s.state(cs, &sm, 10., false), OFF);
            s.toggle();
            for tick in 0..=6 {
                let stamp = 10_000_000_000u64 + tick * 50_000_000;
                let now = stamp as f64 * 1e-9;
                let messages = [0, 1, 2].map(|i| {
                    let mut message = capnp::message::Builder::new_default();
                    let mut ev = message.init_root::<event::Builder>();
                    ev.set_valid(true);
                    ev.set_log_mono_time(stamp);
                    match i {
                        0 => {
                            let mut cc = ev.init_car_control();
                            cc.set_enabled(true);
                            cc.set_long_active(true);
                        }
                        1 => {
                            let mut lp = ev.init_longitudinal_plan();
                            lp.set_traffic_state(if use_nav { 0 } else { 1 });
                            lp.set_x_state(3);
                        }
                        _ => {
                            let mut nav = ev.init_carrot_man();
                            nav.set_external_route_active(use_nav);
                            nav.set_x_turn_info(2);
                            nav.set_x_dist_to_turn(90);
                            nav.set_atc_type("turn right");
                        }
                    }
                    capnp::serialize::write_message_to_words(&message)
                });
                sm.update(now, &messages).unwrap();
                let result = s.state(cs, &sm, now, false);
                if tick < 4 {
                    assert_eq!(result, READY);
                }
                if tick >= 5 {
                    assert_eq!(result, SECTION);
                }
            }
            assert_eq!(s.state(cs, &sm, 10.31, true), READY);
            assert_eq!(s.state(cs, &sm, 10.32, false), READY);
            assert_eq!(s.state(cs, &sm, 10.6, false), READY);
        }
    }

    #[test]
    fn off_on_boot_and_debounce_after_rearming() {
        let mut s = Selector::default();
        assert!(!s.armed);
        s.toggle();
        assert_eq!(s.section.select(1, 0.), READY);
        assert_eq!(s.section.select(1, 0.19), READY);
        assert_eq!(s.section.select(1, 0.2), SECTION);
        s.toggle();
        assert!(!s.section.active);
        s.toggle();
        assert_eq!(s.section.select(0, 2.), READY);
    }
    #[test]
    fn exit_requires_motion_then_releases_at_straight_or_countersteer() {
        let mut e = Exit::new(0.);
        assert!(e.turn(0., 0., 1.4));
        assert!(!e.turn(0., 0., 1.5));
        assert!(e.turn(6., 20., 1.6));
        assert!(e.turn(0., 5., 2.));
        assert!(!e.turn(0., 5., 2.5));
        assert!(!e.turn(-6., 16., 2.6));
    }
}
