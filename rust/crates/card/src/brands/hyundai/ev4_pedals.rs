//! Remember pedal transitions between the 100 Hz input and 50 Hz camera SCC ticks.
const GAS_TOK_MAX_TICKS: u8 = 40; // 0.40 s at 100 Hz, matching cruise.rs _gas_tok_timer
const GAS_TOK_RECOVERY_TICKS: u8 = 40; // 0.40 s window for ACCMode 1 to resume after release
const GAS_TOK_RECOVERY_JERK_UPPER: f64 = 5.0; // CANFD_JERK_LIMIT_MAX

#[derive(Default)]
pub struct Ev4Pedals {
    brake_pending: bool,
    release_ticks: u8,
    gas_ticks: u8,
    last_active_value: f64,
    recovery_cap: f64,
    recovery_ticks: u8,
}

impl Ev4Pedals {
    pub fn clear_gas_tok(&mut self) {
        self.gas_ticks = 0;
        self.last_active_value = 0.;
        self.recovery_cap = 0.;
        self.recovery_ticks = 0;
    }

    pub fn observe(&mut self, speed: f64, valid: bool, gas: bool, brake: bool) {
        self.brake_pending |= brake && speed > super::stopping::MOVING_SPEED;
        if self.brake_pending || brake || !valid || !speed.is_finite() || speed <= 5. {
            self.release_ticks = 0;
            self.clear_gas_tok();
        } else if gas {
            if self.gas_ticks == 0 {
                self.recovery_cap = if self.recovery_ticks > 0 {
                    self.last_active_value.max(self.recovery_cap)
                } else {
                    self.last_active_value
                };
                self.recovery_ticks = 0;
            }
            self.gas_ticks = self.gas_ticks.saturating_add(1).min(GAS_TOK_MAX_TICKS + 1);
            if self.gas_ticks > GAS_TOK_MAX_TICKS {
                self.last_active_value = 0.;
                self.recovery_cap = 0.;
            }
            self.release_ticks = 20; // Up to 200 ms for re-engagement.
        } else {
            if self.gas_ticks > 0 && self.gas_ticks <= GAS_TOK_MAX_TICKS && self.recovery_cap > 0. {
                self.recovery_ticks = GAS_TOK_RECOVERY_TICKS;
            } else {
                self.recovery_ticks = self.recovery_ticks.saturating_sub(1);
                if self.recovery_ticks == 0 {
                    self.recovery_cap = 0.;
                }
            }
            self.gas_ticks = 0;
            self.release_ticks = self.release_ticks.saturating_sub(1);
        }
    }

    pub fn take_brake(&mut self) -> bool {
        std::mem::take(&mut self.brake_pending)
    }

    /// After a brief (<= 0.40 s) gas-tok tap while actively accelerating, resume at
    /// `min(pre_tap_value, accel)` instead of crawling up from 0.0 at 1.0 m/s^3.
    pub fn gas_tok_resume(&mut self, previous: f64, accel: f64, jerk_u: f64) -> (Option<f64>, f64) {
        if !previous.is_finite() || !accel.is_finite() || !self.recovery_cap.is_finite() {
            self.clear_gas_tok();
            return (None, jerk_u);
        }
        if self.recovery_ticks == 0 || self.recovery_cap <= 0. {
            return (None, jerk_u);
        }
        let cap = self.recovery_cap;
        self.recovery_cap = 0.;
        self.recovery_ticks = 0;
        if accel <= 0. {
            self.last_active_value = 0.;
            return (None, jerk_u);
        }
        let target = cap.min(accel);
        if previous < target {
            (Some(target), jerk_u.max(GAS_TOK_RECOVERY_JERK_UPPER))
        } else {
            (None, jerk_u)
        }
    }

    pub fn record_active(&mut self, value: f64) {
        self.last_active_value = if value.is_finite() && value > 0. {
            value
        } else {
            0.
        };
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

    #[test]
    fn brief_gas_tok_restores_pre_tap_accel_capped_by_plan() {
        let mut p = Ev4Pedals::default();
        p.record_active(1.16);
        for _ in 0..6 {
            p.observe(15., true, true, false);
        }
        p.observe(15., true, false, false);
        // Capped by planner accel (1.04 < 1.16)
        assert_eq!(p.gas_tok_resume(0., 1.04, 1.), (Some(1.04), 5.));
        // One-shot restore
        assert_eq!(p.gas_tok_resume(1.04, 1.06, 1.), (None, 1.));

        // Capped by pre-tap value (1.00 < 1.20)
        p.record_active(1.00);
        for _ in 0..4 {
            p.observe(16., true, true, false);
        }
        p.observe(16., true, false, false);
        assert_eq!(p.gas_tok_resume(0., 1.20, 1.), (Some(1.00), 5.));

        // Consecutive rapid tap keeps recovery_cap
        p.observe(16., true, false, false);
        p.record_active(0.4);
        for _ in 0..3 {
            p.observe(16., true, true, false);
        }
        p.observe(16., true, false, false);
        assert_eq!(p.gas_tok_resume(0., 1.00, 1.), (Some(0.4), 5.));
    }

    #[test]
    fn long_hold_brake_decel_and_invalid_clear_gas_tok_recovery() {
        // Long hold (>0.40 s) clears recovery
        let mut p = Ev4Pedals::default();
        p.record_active(1.16);
        for _ in 0..41 {
            p.observe(15., true, true, false);
        }
        p.observe(15., true, false, false);
        assert_eq!(p.gas_tok_resume(0., 1.04, 1.), (None, 1.));

        // Brake clears recovery
        let mut p = Ev4Pedals::default();
        p.record_active(1.16);
        for _ in 0..4 {
            p.observe(15., true, true, false);
        }
        p.observe(15., true, false, true);
        p.observe(15., true, false, false);
        assert_eq!(p.gas_tok_resume(0., 1.04, 1.), (None, 1.));

        // Deceleration on release clears recovery
        let mut p = Ev4Pedals::default();
        p.record_active(1.16);
        for _ in 0..4 {
            p.observe(15., true, true, false);
        }
        p.observe(15., true, false, false);
        assert_eq!(p.gas_tok_resume(0., -0.5, 1.), (None, 1.));

        // Non-finite input clears recovery
        let mut p = Ev4Pedals::default();
        p.record_active(1.16);
        p.observe(15., true, true, false);
        p.observe(15., true, false, false);
        assert_eq!(p.gas_tok_resume(0., f64::NAN, 1.), (None, 1.));
    }
}
