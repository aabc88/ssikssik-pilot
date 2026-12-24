//! Use a fresh optional Carrot Cruise candidate only inside normal control permissions.
//! Port of `openpilot/selfdrive/controls/lib/carrot_cruise.py`.
use crate::{inputs::Inputs, parameters::Parameters, Error};
use openpilot_control_policy::math::{maximum, minimum};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ParallaxAction {
    pub mode: u8,
    pub section: u8,
    pub acceleration: f64,
    pub curvature: f64,
    pub should_stop: bool,
}

const SECTION: u8 = 1;
const CROSSING: u8 = 3;
const CURVE: u8 = 4;
const STOPPED_LEAD: u8 = 5;

impl ParallaxAction {
    pub fn decel_only(self) -> bool {
        self.mode == 3 && matches!(self.section, CURVE | STOPPED_LEAD)
    }

    pub fn uses_steering(self) -> bool {
        self.mode == 2 || (self.mode == 3 && matches!(self.section, SECTION | CROSSING))
    }

    /// Trim only the output, never the PID inputs, stop request or integral.
    pub fn brake_trim(self, previous: f64, output: f64) -> f64 {
        if !self.decel_only() || self.acceleration >= 0. || !output.is_finite() {
            return 0.;
        }
        (output - self.acceleration)
            .clamp(0., 0.35)
            .min(previous + 0.5 * 0.01)
    }
}

pub fn candidate(
    input: &Inputs,
    enabled: bool,
    params: &mut impl Parameters,
) -> Result<Option<ParallaxAction>, Error> {
    let cs = &input.car;
    let action = input.model.parallax;
    let selected = match action.mode {
        1 | 2 => cs.carrot_cruise,
        3 => {
            (action.uses_steering() || action.decel_only())
                && cs.parallax_section == action.section
                && !cs.steering_pressed
                && !cs.brake_hold
                && !cs.parking_brake
                && cs.drive
                && cs.can_valid
        }
        _ => false,
    };
    if !enabled
        || !selected
        || cs.brake
        || cs.gas
        || cs.soft_hold
        || !input.parallax_fresh
        || !(-3.5..=2.).contains(&action.acceleration)
        || !action.curvature.is_finite()
    {
        return Ok(None);
    }
    if params.integer("SsikssikCruiseMode")? != i32::from(action.mode) {
        return Ok(None);
    }
    if action.mode == 3 && action.section != SECTION {
        let plan = &input.longitudinal;
        if cs.standstill
            || cs.blinker
            || plan.fcw
            || plan.stop
            || plan.traffic_state == 1
            || input.transition.signal_action == 1
            || matches!(plan.signal_observation_color, 1 | 3)
        {
            return Ok(None);
        }
        if action.decel_only()
            && (!(25. ..82.).contains(&(cs.speed * 3.6))
                || !plan.acceleration.is_finite()
                || action.should_stop
                || action.curvature != 0.
                || action.acceleration >= plan.acceleration.min(0.))
        {
            return Ok(None);
        }
    }
    Ok(Some(action))
}

pub fn longitudinal_targets(
    action: Option<ParallaxAction>,
    speed: f64,
    accel: f64,
    velocity: f64,
    stop: bool,
) -> (f64, f64, bool) {
    // Keep stronger braking, speed constraints, stop requests and existing jerk controls.
    let Some(action) = action.filter(|a| !a.decel_only()) else {
        return (accel, velocity, stop);
    };
    let target = minimum(accel, action.acceleration);
    let velocity = if target < accel {
        minimum(velocity, maximum(0., speed + 0.05 * target))
    } else {
        velocity
    };
    (target, velocity, stop || action.should_stop)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ModeParams {
        mode: i32,
        reads: usize,
    }

    impl Parameters for ModeParams {
        fn integer(&mut self, key: &'static str) -> Result<i32, Error> {
            assert_eq!(key, "SsikssikCruiseMode");
            self.reads += 1;
            Ok(self.mode)
        }
        fn float(&mut self, _: &'static str) -> Result<f64, Error> {
            Ok(0.)
        }
        fn boolean(&mut self, _: &'static str) -> Result<bool, Error> {
            Ok(false)
        }
        fn string(&mut self, _: &'static str) -> Result<Option<String>, Error> {
            Ok(None)
        }
        fn put_integer(&mut self, _: &'static str, _: i32) -> Result<(), Error> {
            Ok(())
        }
        fn put_boolean(&mut self, _: &'static str, _: bool) -> Result<(), Error> {
            Ok(())
        }
    }

    fn ready_input() -> Inputs {
        let mut input = Inputs::default();
        input.car.carrot_cruise = true;
        input.parallax_fresh = true;
        input.model.parallax = ParallaxAction {
            section: 0,
            mode: 2,
            acceleration: -0.6,
            curvature: 0.002,
            should_stop: false,
        };
        input
    }

    #[test]
    fn auto_needs_a_valid_section_and_no_driver_override() {
        let mut input = ready_input();
        let mut params = ModeParams { mode: 3, reads: 0 };
        input.model.parallax.mode = 3;
        input.car.carrot_cruise = false;
        input.car.drive = true;
        input.car.can_valid = true;
        assert!(candidate(&input, true, &mut params).unwrap().is_none());
        input.car.parallax_section = SECTION;
        assert!(candidate(&input, true, &mut params).unwrap().is_none());
        input.model.parallax.section = SECTION;
        assert!(candidate(&input, true, &mut params).unwrap().is_some());
        input.car.steering_pressed = true;
        assert!(candidate(&input, true, &mut params).unwrap().is_none());
        input.car.steering_pressed = false;
        input.car.can_valid = false;
        assert!(candidate(&input, true, &mut params).unwrap().is_none());
    }

    #[test]
    fn mode_three_rejects_late_replies_and_only_steers_requested_axes() {
        let mut params = ModeParams { mode: 3, reads: 0 };
        for section in 0..=7 {
            let mut input = ready_input();
            input.car.carrot_cruise = false;
            input.car.can_valid = true;
            input.car.drive = true;
            input.car.speed = 15.;
            input.car.parallax_section = section;
            let action = ParallaxAction {
                mode: 3,
                section,
                acceleration: -0.7,
                ..Default::default()
            };
            input.model.parallax = action;
            let steer = matches!(section, SECTION | CROSSING);
            let decel = matches!(section, CURVE | STOPPED_LEAD);
            assert_eq!(
                candidate(&input, true, &mut params).unwrap().is_some(),
                steer || decel
            );
            assert_eq!(action.uses_steering(), steer);
            assert_eq!(action.decel_only(), decel);
            input.car.parallax_section = if section == SECTION { CURVE } else { SECTION };
            assert!(candidate(&input, true, &mut params).unwrap().is_none());
        }
    }

    #[test]
    fn trim_requires_a_clear_non_stopping_plan_and_stronger_braking() {
        let mut params = ModeParams { mode: 3, reads: 0 };
        for condition in [
            "brake_hold",
            "parking",
            "standstill",
            "blinker",
            "fcw",
            "stop",
            "red",
            "veto",
            "mixed",
            "slow",
            "fast",
            "nan",
            "stronger",
            "px_stop",
            "curvature",
            "accelerating",
        ] {
            let mut input = ready_input();
            input.car.can_valid = true;
            input.car.drive = true;
            input.car.speed = 15.;
            input.car.parallax_section = CURVE;
            input.model.parallax = ParallaxAction {
                mode: 3,
                section: CURVE,
                acceleration: -0.6,
                ..Default::default()
            };
            assert!(candidate(&input, true, &mut params).unwrap().is_some());
            match condition {
                "brake_hold" => input.car.brake_hold = true,
                "parking" => input.car.parking_brake = true,
                "standstill" => input.car.standstill = true,
                "blinker" => input.car.blinker = true,
                "fcw" => input.longitudinal.fcw = true,
                "stop" => input.longitudinal.stop = true,
                "red" => input.longitudinal.traffic_state = 1,
                "veto" => input.transition.signal_action = 1,
                "mixed" => input.longitudinal.signal_observation_color = 3,
                "slow" => input.car.speed = 24.9 / 3.6,
                "fast" => input.car.speed = 82. / 3.6,
                "nan" => input.longitudinal.acceleration = f64::NAN,
                "stronger" => input.longitudinal.acceleration = -1.,
                "px_stop" => input.model.parallax.should_stop = true,
                "curvature" => input.model.parallax.curvature = 0.01,
                "accelerating" => input.model.parallax.acceleration = 0.,
                _ => unreachable!(),
            }
            assert!(
                candidate(&input, true, &mut params).unwrap().is_none(),
                "{condition}"
            );
        }
    }

    #[test]
    fn controls_gate_matches_carrot_parallax_conditions() {
        for condition in [
            "off",
            "mode0",
            "mode3",
            "brake",
            "gas",
            "hold",
            "stale",
            "accel_low",
            "accel_high",
            "accel_nan",
            "curv_nan",
            "curv_inf",
            "no_long",
            "changed",
            "good_mode1",
            "good_mode2",
        ] {
            let mut input = ready_input();
            let mut enabled = true;
            let mut mode_param = 2;
            match condition {
                "off" => input.car.carrot_cruise = false,
                "mode0" => input.model.parallax.mode = 0,
                "mode3" => input.model.parallax.mode = 3,
                "brake" => input.car.brake = true,
                "gas" => input.car.gas = true,
                "hold" => input.car.soft_hold = true,
                "stale" => input.parallax_fresh = false,
                "accel_low" => input.model.parallax.acceleration = -3.51,
                "accel_high" => input.model.parallax.acceleration = 2.01,
                "accel_nan" => input.model.parallax.acceleration = f64::NAN,
                "curv_nan" => input.model.parallax.curvature = f64::NAN,
                "curv_inf" => input.model.parallax.curvature = f64::INFINITY,
                "no_long" => enabled = false,
                "changed" => mode_param = 0,
                "good_mode1" => {
                    input.model.parallax.mode = 1;
                    mode_param = 1;
                }
                "good_mode2" => {}
                _ => unreachable!(),
            }
            let mut params = ModeParams {
                mode: mode_param,
                reads: 0,
            };
            let result = candidate(&input, enabled, &mut params).unwrap();
            let expected = matches!(condition, "good_mode1" | "good_mode2");
            assert_eq!(result.is_some(), expected, "condition={condition}");
            if !expected && condition != "changed" {
                assert_eq!(
                    params.reads, 0,
                    "condition={condition} must short-circuit before reading SsikssikCruiseMode"
                );
            }
        }
    }

    #[test]
    fn longitudinal_limits_and_nan_accel_semantics() {
        let mut action = ParallaxAction {
            section: 0,
            mode: 2,
            acceleration: -1.,
            curvature: 0.,
            should_stop: false,
        };
        assert_eq!(
            longitudinal_targets(None, 10., 0.4, 11., false),
            (0.4, 11., false)
        );
        assert_eq!(
            longitudinal_targets(Some(action), 10., 0.4, 11., false),
            (-1., 9.95, false)
        );
        assert_eq!(
            longitudinal_targets(Some(action), 10., -2., 8., true),
            (-2., 8., true)
        );
        action.should_stop = true;
        assert_eq!(
            longitudinal_targets(Some(action), 0., 0.1, 0.01, false),
            (-1., 0., true)
        );

        // NaN planner accel must be preserved (matches Python min(nan, px) -> nan).
        let (target, velocity, stop) =
            longitudinal_targets(Some(action), 10., f64::NAN, 11., false);
        assert!(target.is_nan());
        assert_eq!(velocity, 11.);
        assert!(stop);
    }
}
