//! EV4 GT only. Mirror controls/lib/ev4_recovery.py.
#[derive(Default)]
pub struct Recovery {
    pending: bool,
    start: u64,
    last: u64,
    anchor: f64,
}

impl Recovery {
    pub fn update(
        &mut self,
        now: u64,
        speed: f64,
        angle: f64,
        temporary: bool,
        invalid: bool,
        pressed: bool,
    ) -> bool {
        if temporary && speed.abs() <= 30. / 3.6 {
            self.pending = true;
        }
        if !self.pending {
            return true;
        }
        if temporary || invalid || !angle.is_finite() || now == 0 {
            self.start = 0;
            self.last = 0;
            return false;
        }
        // steeringRateDeg can stay zero during unwind. Compare measured angles directly.
        if self.start == 0 || !matches!(now.checked_sub(self.last), Some(1..=30_000_000)) {
            self.start = now;
            self.anchor = angle;
        }
        self.last = now;
        let moving = pressed || angle.abs() > 150. || (angle - self.anchor).abs() > 10.;
        // Bound extra inhibition. Existing handover and safety gates still apply.
        if now - self.start >= if moving { 350_000_000 } else { 200_000_000 } {
            self.pending = false;
        }
        !self.pending
    }
}

#[test]
fn recovery_only_delays_low_speed_reentry() {
    let mut g = Recovery::default();
    assert!(g.update(1, 10., 0., true, false, false));
    for (angle, ticks) in [(0., 20), (155., 35)] {
        assert!(!g.update(1, 5., 0., true, false, false));
        for i in 0..=ticks {
            assert_eq!(
                g.update((i + 1) * 10_000_000, 5., angle, false, false, false),
                i == ticks
            );
        }
    }
}
