//! Remember pedal transitions between the 100 Hz input and 50 Hz camera SCC ticks.
#[derive(Default)]
pub struct Ev4Pedals {
    brake_pending: bool,
    release_ticks: u8,
}

impl Ev4Pedals {
    pub fn observe(&mut self, speed: f64, valid: bool, gas: bool, brake: bool) {
        self.brake_pending |= brake && speed > super::stopping::MOVING_SPEED;
        self.release_ticks =
            if self.brake_pending || brake || !valid || !speed.is_finite() || speed <= 5. {
                0
            } else if gas {
                20 // Up to 200 ms for re-engagement.
            } else {
                self.release_ticks.saturating_sub(1)
            };
    }

    pub fn take_brake(&mut self) -> bool {
        std::mem::take(&mut self.brake_pending)
    }

    pub fn limit_raw(&mut self, raw: f64, value: f64) -> f64 {
        if self.release_ticks > 0 && raw > 0. && raw > value {
            // Continue until the existing jerk ramp catches up. Never delay braking.
            self.release_ticks = 20;
            value.max(0.)
        } else {
            raw
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_tick_brake_survives_until_next_packet() {
        let mut p = Ev4Pedals::default();
        p.observe(10., true, true, false);
        p.observe(10., true, false, true);
        p.observe(10., true, false, false);
        assert!(p.take_brake());
        assert!(!p.take_brake());
        assert_eq!(p.limit_raw(0.7, 0.02), 0.7);
    }

    #[test]
    fn only_reduce_positive_demand_during_recovery() {
        let mut p = Ev4Pedals::default();
        p.observe(8., true, true, false);
        for _ in 0..7 {
            p.observe(8., true, false, false);
        }
        assert_eq!(p.limit_raw(0.69, 0.02), 0.02);
        assert_eq!(p.limit_raw(-0.29, -0.02), -0.29);
        assert_eq!(p.limit_raw(0.1, -0.02), 0.);
        assert_eq!(p.limit_raw(0.1, 0.2), 0.1);
        for _ in 0..20 {
            p.observe(8., true, false, false);
        }
        assert_eq!(p.limit_raw(0.69, 0.02), 0.69);
    }
}
