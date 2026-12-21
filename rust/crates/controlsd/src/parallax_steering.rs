//! Only select the lateral candidate. Keep the longitudinal decision independent.
use crate::{carrot_cruise::ParallaxAction, inputs::Inputs};

#[derive(Default)]
pub(crate) struct Selection {
    sign: f64,
    exit_until: f64,
    hold_until: f64,
}

impl Selection {
    pub(crate) fn select(
        &mut self,
        i: &Inputs,
        candidate: Option<ParallaxAction>,
        lateral: bool,
    ) -> bool {
        if !lateral {
            *self = Self::default();
            return false;
        }
        let now = i.now;
        let turning = i.model.turn_sign != 0;
        if turning {
            self.sign = f64::from(i.model.turn_sign);
            self.exit_until = now + 6.;
        }
        if i.car.steering_pressed || i.model.lane_change_active {
            self.hold_until = self.hold_until.max(now + 0.75);
        }
        let Some(action) = candidate.filter(|a| a.uses_steering()) else {
            return false;
        };
        if !turning
            && now < self.exit_until
            && self.sign * i.model.desired_curvature <= 0.
            && self.sign * action.curvature > 0.003
        {
            self.hold_until = self.hold_until.max(self.exit_until);
        }
        now >= self.hold_until
    }
}

pub(crate) fn target(i: &Inputs, raw: f64, previous: f64) -> f64 {
    let speed = i.car.speed;
    if speed <= 20. || i.car.blinker || i.model.lane_change || i.model.maneuver {
        return raw;
    }
    let accel = raw.abs().max(previous.abs()) * speed * speed;
    let weight = ((speed - 20.) / 2.)
        .min(1.)
        .min(((0.8 - accel) / 0.4).max(0.));
    raw + weight * (-0.01_f64 / 0.10).exp() * (previous - raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn driver_and_lane_change_hold_even_without_candidate() {
        for driver in [true, false] {
            let mut s = Selection::default();
            let mut i = Inputs::default();
            let a = Some(ParallaxAction {
                mode: 2,
                ..Default::default()
            });
            i.now = 1.;
            i.car.steering_pressed = driver;
            i.model.lane_change_active = !driver;
            assert!(!s.select(&i, None, true));
            i.car.steering_pressed = false;
            i.model.lane_change_active = false;
            i.now = 1.74;
            assert!(!s.select(&i, a, true));
            i.now = 1.75;
            assert!(s.select(&i, a, true));
        }
    }
    #[test]
    fn exit_hold_resets_and_filter_fades() {
        for sign in [-1, 1] {
            let mut s = Selection::default();
            let mut i = Inputs::default();
            i.model.turn_sign = sign;
            let a = Some(ParallaxAction {
                mode: 2,
                curvature: 0.005 * f64::from(sign),
                ..Default::default()
            });
            assert!(s.select(&i, a, true));
            i.model.turn_sign = 0;
            i.now = 5.9;
            assert!(!s.select(&i, a, true));
            assert!(!s.select(&i, a, false));
            assert!(s.select(&i, a, true));
            i.car.speed = 25.;
            assert!(target(&i, 0.0005, 0.) < 0.0001);
            assert_eq!(target(&i, 0.003, 0.), 0.003);
            i.car.blinker = true;
            assert_eq!(target(&i, 0.0005, 0.), 0.0005);
        }
    }
}
