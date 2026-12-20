//! Optional mode-3 sections. Observation here never initiates a departure.
use super::{car_state, event, fresh, LaneChangeState, State, READY};
use openpilot_cereal::log_capnp::{longitudinal_plan, model_data_v2, radar_state};

pub(super) const CROSSING: u8 = 3;
pub(super) const CURVE: u8 = 4;
pub(super) const STOPPED_LEAD: u8 = 5;

#[derive(Default)]
pub(super) struct Assistance {
    crossing: Crossing,
    approach: Approach,
}

struct Observations<'a> {
    cs: car_state::Reader<'a>,
    plan: longitudinal_plan::Reader<'a>,
    model: model_data_v2::Reader<'a>,
    lead: radar_state::lead_data::Reader<'a>,
    sm: &'a State,
    now: f64,
    frame: u64,
}

impl Assistance {
    pub(super) fn update(
        &mut self,
        cs: car_state::Reader<'_>,
        sm: &State,
        now: f64,
        plan: longitudinal_plan::Reader<'_>,
        lateral: bool,
        curves: bool,
    ) -> Option<u8> {
        if plan.get_fcw() || cs.get_left_blinker() || cs.get_right_blinker() {
            return None;
        }
        let frame = fresh(sm, "modelV2", now, 0.15)?;
        let event::ModelV2(m) = frame.which().ok()? else {
            return None;
        };
        let model = m.ok()?;
        if model.get_meta().ok()?.get_lane_change_state() != Ok(LaneChangeState::Off) {
            return None;
        }
        let event::RadarState(r) = fresh(sm, "radarState", now, 0.15)?.which().ok()? else {
            return None;
        };
        let obs = Observations {
            cs,
            plan,
            model,
            lead: r.ok()?.get_lead_one().ok()?,
            sm,
            now,
            frame: frame.get_log_mono_time(),
        };
        let crossing = self.crossing.update(&obs, lateral).unwrap_or_else(|| {
            self.crossing = Crossing::default();
            READY
        });
        if self.crossing.green.is_some() {
            self.approach = Approach::default();
            Some(crossing)
        } else {
            self.approach.update(&obs, curves)
        }
    }
}

#[derive(Default)]
struct Crossing {
    red: Option<f64>,
    green: Option<f64>,
    started: Option<f64>,
    last: f64,
    distance: f64,
    straight: Option<f64>,
}

impl Crossing {
    // None discards the entire crossing, including the red/green observations.
    fn update(&mut self, obs: &Observations<'_>, lateral: bool) -> Option<u8> {
        let plan = obs.plan;
        let cs = obs.cs;
        let now = obs.now;
        let speed = f64::from(cs.get_v_ego());
        if plan.get_signal_detection_suspended() || plan.get_has_lead() || obs.lead.get_status() {
            return None;
        }
        let action = plan.get_signal_assist_action();
        let color = plan.get_signal_observation_color();
        let traffic = plan.get_traffic_state();
        if traffic == 1 || action == 1 || matches!(color, 1 | 3) {
            self.green = None;
            self.started = None;
            if cs.get_standstill()
                && speed.abs() < 0.1
                && traffic == 1
                && plan.get_x_state() == 5
                && color == 1
                && action == 1
            {
                self.red = Some(now);
            } else if !cs.get_standstill() || color == 3 {
                self.red = None;
            }
            return Some(READY);
        }
        if self.green.is_none() {
            if self.red.is_none_or(|t| now - t > 3.)
                || action != 3
                || traffic != 2
                || color != 2
                || speed >= 5. / 3.6
            {
                return Some(READY);
            }
            self.red = None;
            self.green = Some(now);
        }
        if self.started.is_none() {
            if now - self.green? > 4. || action == 2 || (cs.get_standstill() && action != 3) {
                return None;
            }
            if cs.get_standstill() || speed < 5. / 3.6 || plan.get_should_stop() {
                return Some(READY);
            }
            self.started = Some(now);
            self.last = now;
            self.distance = 0.;
            self.straight = None;
        }
        let event::LivePose(pose) = fresh(obs.sm, "livePose", now, 0.15)?.which().ok()? else {
            return None;
        };
        let pose = pose.ok()?;
        let angular = pose.get_angular_velocity_device().ok()?;
        let yaw = f64::from(angular.get_z()).to_degrees().abs();
        let angle = f64::from(cs.get_steering_angle_deg()).abs();
        self.distance += speed * (now - self.last);
        self.last = now;
        let elapsed = now - self.started?;
        if cs.get_standstill()
            || speed < 0.3
            || plan.get_should_stop()
            || !lateral
            || !pose.get_inputs_o_k()
            || !pose.get_sensors_o_k()
            || !pose.get_posenet_o_k()
            || !angular.get_valid()
            || !(yaw <= 8. && angle <= 25.)
            || elapsed >= 9.
            || self.distance >= 65.
        {
            return None;
        }
        if self.distance < 35. || yaw > 3. || angle > 12. {
            self.straight = None;
        } else if now - *self.straight.get_or_insert(now) >= 0.5 {
            return None;
        }
        Some(if elapsed >= 0.2 { CROSSING } else { READY })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Curve(bool),
    StoppedLead(i32),
}

#[derive(Default)]
struct Approach {
    frame: Option<u64>,
    key: Option<Target>,
    since: u64,
    forecast_since: Option<u64>,
}

impl Approach {
    fn update(&mut self, obs: &Observations<'_>, curves: bool) -> Option<u8> {
        let frame = obs.frame;
        let speed = f64::from(obs.cs.get_v_ego());
        if self.frame != Some(frame) {
            if self
                .frame
                .is_none_or(|t| frame <= t || frame - t >= 150_000_000)
            {
                self.key = None;
                self.forecast_since = None;
            }
            self.frame = Some(frame);
            if predicts_braking(obs.model, speed)? {
                self.forecast_since.get_or_insert(frame);
            } else {
                self.forecast_since = None;
            }
        }
        let plan = obs.plan;
        let kph = speed * 3.6;
        if self.forecast_since.is_none()
            || !(25. ..82.).contains(&kph)
            || plan.get_should_stop()
            || plan.get_signal_assist_action() != 0
            || plan.get_traffic_state() == 1
            || matches!(plan.get_signal_observation_color(), 1 | 3)
        {
            self.key = None;
            return Some(READY);
        }
        let key = Self::target(obs, curves, speed);
        if key != self.key {
            self.key = key;
            self.since = frame;
        }
        if key.is_some()
            && frame - self.since >= 250_000_000
            && frame - self.forecast_since? >= 500_000_000
        {
            match key {
                Some(Target::StoppedLead(_)) => return Some(STOPPED_LEAD),
                Some(Target::Curve(_)) => return Some(CURVE),
                None => (),
            }
        }
        Some(READY)
    }

    fn target(obs: &Observations<'_>, curves: bool, speed: f64) -> Option<Target> {
        let lead = obs.lead;
        if lead.get_status() {
            let id = lead.get_radar_track_id();
            let distance = lead.get_d_rel();
            let relative = f64::from(lead.get_v_rel());
            let velocity = f64::from(lead.get_v_lead());
            return (lead.get_radar()
                && id >= 0
                && distance > 4.
                && distance <= 80.
                && velocity.abs() < 2.
                && relative > -speed - 3.
                && relative < -2.
                && (speed + relative - velocity).abs() < 3.)
                .then_some(Target::StoppedLead(id));
        }
        if !curves || obs.plan.get_has_lead() {
            return None;
        }
        let event::CarrotMan(nav) = fresh(obs.sm, "carrotMan", obs.now, 0.3)?.which().ok()? else {
            return None;
        };
        let limit = f64::from(nav.ok()?.get_v_turn_speed());
        (limit.abs() > 0. && limit.abs() <= speed * 3.6 + 5.).then_some(Target::Curve(limit > 0.))
    }
}

// Verify all samples, including those after the prediction window. Keep the
// original grid and interpolate only the two required points without allocating.
fn predicts_braking(model: model_data_v2::Reader<'_>, speed: f64) -> Option<bool> {
    let velocity = model.get_velocity().ok()?;
    let times = velocity.get_t().ok()?;
    let values = velocity.get_x().ok()?;
    let n = times.len();
    if n < 3 || n != values.len() || times.get(0) != 0. || times.get(n - 1) < 5. {
        return Some(false);
    }
    let initial = f64::from(values.get(0));
    if !initial.is_finite() || (initial - speed).abs() >= 5. / 3.6 {
        return Some(false);
    }
    let mut prev_t = 0.;
    let mut prev_v = initial;
    let mut loss = [0.; 2];
    for i in 1..n {
        let t = f64::from(times.get(i));
        let v = f64::from(values.get(i));
        if !t.is_finite() || !v.is_finite() || t <= prev_t {
            return Some(false);
        }
        for (slot, point) in loss.iter_mut().zip([3., 5.]) {
            if prev_t < point && point <= t {
                let fraction = (point - prev_t) / (t - prev_t);
                *slot = initial - (prev_v + fraction * (v - prev_v));
            }
        }
        prev_t = t;
        prev_v = v;
    }
    Some(loss[0] >= 4. / 3.6 && loss[1] >= 8. / 3.6)
}

#[cfg(test)]
mod tests {
    use super::super::{Selector, SECTION};
    use super::*;
    use capnp::message::Builder;

    #[derive(Default)]
    struct Scene {
        speed: f32,
        standstill: bool,
        yaw: f64,
        angle: f32,
        signal: u8,
        suspended: bool,
        forecast: bool,
        malformed: bool,
        radar_id: Option<i32>,
        turn: i32,
        indicator: bool,
        stale_radar: bool,
        stale_pose: bool,
    }

    impl Scene {
        fn step(&self, selector: &mut Selector, sm: &mut State, tick: u64) -> u8 {
            let stamp = 10_000_000_000 + tick * 50_000_000;
            let now = stamp as f64 * 1e-9;
            let mut car = Builder::new_default();
            let mut cs = car.init_root::<car_state::Builder>();
            cs.set_can_valid(true);
            cs.set_gear_shifter(car_state::GearShifter::Drive);
            cs.set_v_ego(self.speed);
            cs.set_standstill(self.standstill);
            cs.set_steering_angle_deg(self.angle);
            cs.set_left_blinker(self.indicator);
            let messages = [0, 1, 2, 3, 4, 5].map(|index| {
                let mut message = Builder::new_default();
                let mut ev = message.init_root::<event::Builder>();
                ev.set_valid(true);
                let stale = (index == 3 && self.stale_radar) || (index == 4 && self.stale_pose);
                ev.set_log_mono_time(if stale { stamp - 200_000_000 } else { stamp });
                match index {
                    0 => {
                        let mut cc = ev.init_car_control();
                        cc.set_enabled(true);
                        cc.set_long_active(true);
                        cc.set_lat_active(true);
                    }
                    1 => {
                        let mut p = ev.init_longitudinal_plan();
                        p.set_signal_detection_suspended(self.suspended);
                        if self.signal == 1 {
                            p.set_traffic_state(1);
                            p.set_x_state(5);
                            p.set_signal_assist_action(1);
                            p.set_signal_observation_color(1);
                            p.set_should_stop(true);
                        } else if self.signal == 2 {
                            p.set_traffic_state(2);
                            p.set_x_state(2);
                            p.set_signal_assist_action(3);
                            p.set_signal_observation_color(2);
                        }
                    }
                    2 => {
                        let mut velocity = ev.init_model_v2().init_velocity();
                        let mut t = velocity.reborrow().init_t(4);
                        for (i, time) in [0., 2., if self.malformed { 2. } else { 4. }, 6.]
                            .into_iter()
                            .enumerate()
                        {
                            t.set(i as u32, time);
                        }
                        let mut v = velocity.init_x(4);
                        for (i, speed) in [15., 14., 13., 11.].into_iter().enumerate() {
                            v.set(i as u32, if self.forecast { speed } else { 15. });
                        }
                    }
                    3 => {
                        let mut lead = ev.init_radar_state().init_lead_one();
                        if let Some(id) = self.radar_id {
                            lead.set_status(true);
                            lead.set_radar(true);
                            lead.set_radar_track_id(id);
                            lead.set_d_rel(70.);
                            lead.set_v_rel(-14.8);
                            lead.set_v_lead(0.2);
                        }
                    }
                    4 => {
                        let mut pose = ev.init_live_pose();
                        pose.set_inputs_o_k(true);
                        pose.set_posenet_o_k(true);
                        pose.set_sensors_o_k(true);
                        let mut angular = pose.init_angular_velocity_device();
                        angular.set_valid(true);
                        angular.set_z(self.yaw.to_radians() as _);
                    }
                    _ => ev.init_carrot_man().set_v_turn_speed(self.turn),
                }
                capnp::serialize::write_message_to_words(&message)
            });
            sm.update(now, &messages).unwrap();
            selector.state(cs.into_reader(), sm, now, false)
        }
    }

    fn setup() -> (Selector, State) {
        let mut selector = Selector::default();
        selector.toggle();
        (
            selector,
            State::new(&crate::core::SERVICES, Default::default()).unwrap(),
        )
    }

    #[test]
    fn forecast_and_independent_target_must_persist_and_reconfirm() {
        for radar in [false, true] {
            let (mut selector, mut sm) = setup();
            selector.curves = !radar;
            let mut scene = Scene {
                speed: 15.,
                forecast: true,
                radar_id: radar.then_some(42),
                turn: -50,
                ..Default::default()
            };
            let expected = if radar { STOPPED_LEAD } else { CURVE };
            for tick in 0..10 {
                assert_eq!(scene.step(&mut selector, &mut sm, tick), READY);
            }
            assert_eq!(scene.step(&mut selector, &mut sm, 10), expected);
            scene.radar_id = radar.then_some(43);
            scene.turn = 50;
            for tick in 11..16 {
                assert_eq!(scene.step(&mut selector, &mut sm, tick), READY);
            }
            assert_eq!(scene.step(&mut selector, &mut sm, 16), expected);
            scene.stale_radar = true;
            assert_eq!(scene.step(&mut selector, &mut sm, 17), READY);
            scene.stale_radar = false;
            assert_eq!(scene.step(&mut selector, &mut sm, 18), READY);
        }
    }

    #[test]
    fn no_braking_on_prediction_alone_or_invalid_confirmation() {
        for failure in [
            "disabled",
            "missing",
            "fast_curve",
            "bad_time",
            "flat",
            "indicator",
            "invalid_track",
        ] {
            let (mut selector, mut sm) = setup();
            selector.curves = failure != "disabled";
            let mut scene = Scene {
                speed: 15.,
                forecast: true,
                turn: -50,
                ..Default::default()
            };
            match failure {
                "disabled" => (),
                "missing" => scene.turn = 0,
                "fast_curve" => scene.turn = 61,
                "bad_time" => scene.malformed = true,
                "flat" => scene.forecast = false,
                "indicator" => scene.indicator = true,
                "invalid_track" => scene.radar_id = Some(-1),
                _ => unreachable!(),
            }
            for tick in 0..16 {
                assert_eq!(scene.step(&mut selector, &mut sm, tick), READY, "{failure}");
            }
        }
    }

    #[test]
    fn crossing_needs_red_stop_confirmed_green_and_motion_then_expires() {
        for failure in [
            "no_red",
            "no_green",
            "suspend",
            "stale_pose",
            "yaw",
            "blinker",
            "distance",
            "time",
            "straight",
        ] {
            let (mut selector, mut sm) = setup();
            let mut scene = Scene {
                speed: -0.00001,
                standstill: true,
                signal: if failure == "no_red" { 0 } else { 1 },
                ..Default::default()
            };
            for tick in 0..6 {
                scene.step(&mut selector, &mut sm, tick);
            }
            assert_eq!(
                scene.step(&mut selector, &mut sm, 6),
                if failure == "no_red" { READY } else { SECTION }
            );
            scene.signal = if failure == "no_green" { 0 } else { 2 };
            for tick in 7..10 {
                assert_eq!(scene.step(&mut selector, &mut sm, tick), READY);
            }
            scene.signal = 0;
            scene.standstill = false;
            scene.speed = match failure {
                "time" => 2.,
                "distance" => 12.,
                _ => 6.,
            };
            if failure == "distance" {
                scene.angle = 17.;
            }
            for tick in 10..14 {
                assert_eq!(scene.step(&mut selector, &mut sm, tick), READY);
            }
            scene.step(&mut selector, &mut sm, 14);
            let confirmed = !matches!(failure, "no_red" | "no_green");
            assert_eq!(
                scene.step(&mut selector, &mut sm, 15),
                if confirmed { CROSSING } else { READY },
                "{failure}"
            );
            let end = match failure {
                "time" => 190,
                "distance" => 119,
                "straight" => 137,
                _ => 16,
            };
            for tick in 16..end {
                assert_eq!(
                    scene.step(&mut selector, &mut sm, tick),
                    CROSSING,
                    "{failure} {tick}"
                );
            }
            scene.stale_pose = failure == "stale_pose";
            scene.suspended = failure == "suspend";
            scene.yaw = if failure == "yaw" { 9. } else { 0. };
            scene.indicator = failure == "blinker";
            assert_eq!(scene.step(&mut selector, &mut sm, end), READY, "{failure}");
            scene.stale_pose = false;
            scene.suspended = false;
            scene.yaw = 0.;
            scene.indicator = false;
            for tick in end + 1..end + 10 {
                assert_eq!(scene.step(&mut selector, &mut sm, tick), READY, "{failure}");
            }
        }
    }
}
