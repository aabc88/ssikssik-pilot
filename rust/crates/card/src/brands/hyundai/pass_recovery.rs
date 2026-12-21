//! EV4 only. Mirror opendbc/car/hyundai/pass_recovery.py.
#[derive(Default, Clone, Copy)]
pub enum Phase {
    #[default]
    Missing,
    Starting(i8),
    Off,
    Other,
}

#[derive(Default)]
pub struct Recovery {
    armed: i8,
    side: i8,
    last_seen: u64,
    since: u64,
    driver: bool,
}

impl Recovery {
    pub fn update(
        &mut self,
        now: u64,
        active: bool,
        phase: Phase,
        measured: f64,
        driver: f64,
        target: f64,
    ) -> (f64, f64) {
        if !active || now < self.last_seen || now < self.since {
            *self = Self::default();
            return (target, 250.);
        }
        match phase {
            Phase::Starting(side) => {
                self.armed = side;
                self.last_seen = now;
            }
            Phase::Off if self.armed != 0 => {
                if now - self.last_seen <= 150_000_000 {
                    self.side = self.armed;
                    self.since = now;
                    self.driver = false;
                }
                self.armed = 0;
            }
            Phase::Other => self.armed = 0,
            _ => (),
        }
        if self.side == 0 || now - self.since >= 2_000_000_000 {
            self.side = 0;
            return (target, 250.);
        }
        let sign = f64::from(self.side);
        if sign * driver < 0. {
            self.since = now;
            self.driver = true;
        }
        // Suppress only motion into the cancelled side, before the ordinary angle limits.
        let blend = ((now - self.since) as f64 * 1e-9 - 1.).max(0.);
        let angle = if sign * (target - measured) > 0. {
            measured + blend * (target - measured)
        } else {
            target
        };
        (
            angle,
            if self.driver {
                25. + 225. * blend
            } else {
                250.
            },
        )
    }
}

#[test]
fn abort_yields_but_completion_does_not() {
    for side in [1, -1] {
        let mut g = Recovery::default();
        let target = 4. * f64::from(side);
        g.update(0, true, Phase::Starting(side), 0., 0., target);
        assert_eq!(g.update(10, true, Phase::Off, 0., 0., target), (0., 250.));
        assert_eq!(
            g.update(80, true, Phase::Off, 0., -target, target),
            (0., 25.)
        );
        assert_eq!(
            g.update(90, true, Phase::Off, 0., 0., -target),
            (-target, 25.)
        );
        assert_eq!(
            g.update(1_500_000_080, true, Phase::Off, 0., 0., target),
            (target / 2., 137.5)
        );
        assert_eq!(
            g.update(2_000_000_080, true, Phase::Off, 0., 0., target),
            (target, 250.)
        );
        g.update(3_000_000_000, true, Phase::Starting(side), 0., 0., target);
        g.update(3_010_000_000, true, Phase::Other, 0., 0., target);
        assert_eq!(
            g.update(3_020_000_000, true, Phase::Off, 0., 0., target),
            (target, 250.)
        );
    }
}
