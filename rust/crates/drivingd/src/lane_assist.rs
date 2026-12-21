//! Bounded highway correction for the admitted Parallax steering channel.
//! Mirrors openpilot/selfdrive/modeld/lane_assist.py at 20 Hz.
use openpilot_modeld::action::Action;

const DT: f64 = 0.05;
const HOLD: f64 = 3.0;

#[derive(Default)]
pub(crate) struct LaneAssist {
    frame: Option<u32>,
    since_blink: f64,
    weight: f64,
    accel: f64,
}

#[derive(Default)]
pub(crate) struct Switch {
    read_at: Option<f64>,
    enabled: bool,
}

impl Switch {
    pub fn update(&mut self, now: f64, read: impl FnOnce() -> bool) -> bool {
        if self.read_at.is_none_or(|t| now - t >= 1. || now < t) {
            self.enabled = read();
            self.read_at = Some(now);
        }
        self.enabled
    }
}

pub(crate) struct Input<'a> {
    pub frame: u32,
    pub eligible: bool,
    pub enabled: bool,
    pub blink: bool,
    pub speed: f64,
    pub lanes: &'a [f32; 264],
    pub probs: &'a [f32; 8],
}

// X_IDXS = 192 * (i/32)^2. Indices 0..=18 lie within 61 m.
// Fit y = c0 + c1*x + c2*x² by eliminating the constant from the normal
// equations. Discard c2 so the head remains responsible for road curvature.
fn fit(lanes: &[f32; 264]) -> (f64, f64, f64) {
    const N: usize = 19;
    let mut widths = [0.; N];
    let (mut sx, mut xx, mut xxx, mut xxxx) = (0., 0., 0., 0.);
    let (mut sy, mut xy, mut xxy) = (0., 0., 0.);
    for (i, w) in widths.iter_mut().enumerate() {
        let x = 192. * (i as f64 / 32.).powi(2);
        let (left, right) = (lanes[66 + 2 * i], lanes[132 + 2 * i]);
        *w = f64::from(right - left);
        let y = f64::from(left + right) * 0.5;
        sx += x;
        xx += x * x;
        xxx += x * x * x;
        xxxx += x * x * x * x;
        sy += y;
        xy += x * y;
        xxy += x * x * y;
    }
    widths.sort_unstable_by(f64::total_cmp);
    let n = N as f64;
    let (a, b, c) = (xx - sx * sx / n, xxx - sx * xx / n, xxxx - xx * xx / n);
    let (u, v) = (xy - sx * sy / n, xxy - xx * sy / n);
    let det = a * c - b * b;
    let (c1, c2) = ((u * c - v * b) / det, (v * a - u * b) / det);
    ((sy - sx * c1 - xx * c2) / n, c1, widths[N / 2])
}

impl LaneAssist {
    pub fn apply(&mut self, action: &mut Action, input: Input<'_>) {
        let Input {
            frame,
            eligible,
            enabled,
            blink,
            speed,
            lanes,
            probs,
        } = input;
        // Capture the NOO-adjusted head before eligibility checks or fade.
        action.head_curvature = action.parallax_curvature;
        action.lane_assist_on = enabled;
        match self.frame.replace(frame) {
            None => self.since_blink = HOLD,
            Some(prev) if prev.checked_add(1) != Some(frame) => {
                self.weight = 0.;
                self.accel = 0.;
                self.since_blink = 0.;
            }
            _ => {}
        }
        if blink {
            self.since_blink = 0.;
        }
        let steering = action.parallax_mode == 2
            || (action.parallax_mode == 3 && matches!(action.parallax_section, 1 | 3));
        if !eligible
            || !steering
            || !speed.is_finite()
            || !probs[3].is_finite()
            || !probs[5].is_finite()
            || !lanes[66..198].iter().step_by(2).all(|y| y.is_finite())
        {
            self.weight = 0.;
            self.accel = 0.;
            return;
        }
        if !blink {
            self.since_blink += DT;
        }
        let mut target = 0.;
        let prob = f64::from(probs[3].max(probs[5]));
        if enabled && speed > 20. && self.since_blink >= HOLD && prob > 0.5 {
            let (offset, slope, width) = fit(lanes);
            let error = offset + slope * speed * 2.5;
            if error.is_finite() && offset.abs() <= 1.5 && (2.8..=4.5).contains(&width) {
                target = ((speed - 20.) / 2.).min(1.) * ((prob - 0.5) / 0.2).min(1.);
                let accel = (0.3 * error).clamp(-0.3, 0.3);
                self.accel += (accel - self.accel) * DT / (0.2 + DT);
            }
        }
        let step = DT / if target > self.weight { 2. } else { 0.5 };
        self.weight = target.clamp(self.weight - step, self.weight + step);
        if self.weight == 0. {
            self.accel = 0.;
        } else {
            action.parallax_curvature += self.weight * self.accel / speed.max(1.).powi(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn lines(center: f64, width: f64) -> [f32; 264] {
        let mut lanes = [0.; 264];
        for i in 0..33 {
            let x = 192. * (i as f64 / 32.).powi(2);
            let y = center + 0.003 * x + 0.002 * x * x;
            lanes[66 + 2 * i] = (y - width / 2.) as f32;
            lanes[132 + 2 * i] = (y + width / 2.) as f32;
        }
        lanes
    }
    fn sample(lanes: &[f32; 264], frame: u32) -> Input<'_> {
        Input {
            frame,
            eligible: true,
            enabled: true,
            blink: false,
            speed: 25.,
            lanes,
            probs: &[0.9; 8],
        }
    }
    fn action() -> Action {
        Action {
            parallax_mode: 2,
            desired_curvature: 0.02,
            ..Default::default()
        }
    }
    #[test]
    fn preference_is_sampled_once_per_second_and_fades_without_changing_the_head() {
        let mut switch = Switch::default();
        assert!(switch.update(0., || true));
        assert!(switch.update(0.999, || panic!("early read")));
        assert!(!switch.update(1., || false));
        let mut assist = LaneAssist::default();
        let lanes = lines(0.3, 3.6);
        for frame in 0..=53 {
            let mut a = Action {
                parallax_curvature: 0.002,
                ..action()
            };
            let enabled = frame < 40 || frame == 53;
            assist.apply(
                &mut a,
                Input {
                    enabled,
                    eligible: frame != 53,
                    ..sample(&lanes, frame)
                },
            );
            assert_eq!(a.lane_assist_on, enabled);
            assert_eq!(a.head_curvature, 0.002);
            assert_eq!(a.desired_curvature, 0.02);
            if frame == 40 {
                assert!(a.parallax_curvature > a.head_curvature);
            }
            if frame >= 51 {
                assert_eq!(a.parallax_curvature, a.head_curvature);
            }
        }
    }
    #[test]
    fn matches_python_speed_confidence_and_dropout_trace() {
        // lane_assist.py LaneAssist.update on the same float32 lane samples.
        let mut lanes = lines(-0.3, 3.6);
        for i in 0..33 {
            let x = 192. * (i as f64 / 32.).powi(2);
            let y = -0.3 + 0.002 * x + 0.001 * x * x;
            lanes[66 + 2 * i] = (y - 1.8) as f32;
            lanes[132 + 2 * i] = (y + 1.8) as f32;
        }
        let mut assist = LaneAssist::default();
        for frame in 0..=64 {
            let mut a = action();
            let mut probs = [0.1; 8];
            probs[5] = match frame {
                0..=29 => 0.6,
                30..=53 => 0.95,
                _ => 0.4,
            };
            assist.apply(
                &mut a,
                Input {
                    speed: if frame < 20 { 21. } else { 27. },
                    probs: &probs,
                    ..sample(&lanes, frame)
                },
            );
            let reference = match frame {
                0 => -6.632646125608448e-7,
                14 => -3.1996410810494444e-5,
                20 => -2.1185328705988882e-5,
                29 => -3.45637009074085e-5,
                30 => -3.616312746042964e-5,
                48 => -6.622083085240245e-5,
                54 => -6.111622369132549e-5,
                60 => -2.0372074563775172e-5,
                64 => 0.,
                _ => continue,
            };
            assert!(
                (a.parallax_curvature - reference).abs() < 1e-10,
                "frame {frame}"
            );
        }
    }

    #[test]
    fn removes_curve_and_limits_acceleration() {
        for center in [-1.4, 0.2, 1.4] {
            let lanes = lines(center, 3.6);
            let mut assist = LaneAssist::default();
            for frame in 0..80 {
                let mut a = action();
                assist.apply(&mut a, sample(&lanes, frame));
                let expected = (0.3 * (center + 0.003 * 25. * 2.5)).clamp(-0.3, 0.3)
                    * (1. - 0.8f64.powi(frame as i32 + 1))
                    * ((frame + 1) as f64 / 40.).min(1.);
                assert!((a.parallax_curvature * 625. - expected).abs() < 1e-6);
                assert_eq!(a.desired_curvature, 0.02);
            }
        }
    }
    #[test]
    fn only_admitted_steering_and_sane_lanes() {
        let mut assist = LaneAssist::default();
        let mut lanes = lines(0.3, 3.6);
        for (frame, (mode, section, on)) in [
            (2, 0, true),
            (0, 0, false),
            (1, 0, false),
            (3, 1, true),
            (3, 3, true),
            (3, 4, false),
            (3, 5, false),
            (3, 6, false),
        ]
        .into_iter()
        .enumerate()
        {
            let mut a = Action {
                parallax_mode: mode,
                parallax_section: section,
                ..action()
            };
            assist.apply(&mut a, sample(&lanes, frame as u32));
            assert_eq!(a.parallax_curvature > 0., on);
        }
        lanes[196] = f32::NAN;
        let good = lines(0.3, 3.6);
        for (i, s) in [
            sample(&lanes, 8),
            sample(&lines(1.7, 3.6), 9),
            sample(&lines(0., 4.8), 10),
            Input {
                speed: 20.,
                ..sample(&good, 11)
            },
            Input {
                probs: &[0.5; 8],
                ..sample(&good, 12)
            },
            Input {
                eligible: false,
                ..sample(&good, 13)
            },
        ]
        .into_iter()
        .enumerate()
        {
            let mut a = action();
            assist.apply(&mut a, s);
            assert_eq!(a.parallax_curvature, 0., "case {i}");
        }
    }
    #[test]
    fn blinker_fade_gap_and_immediate_disengagement() {
        let lanes = lines(0.4, 3.6);
        let mut assist = LaneAssist::default();
        for frame in (0..115).chain(116..181) {
            let mut a = action();
            assist.apply(
                &mut a,
                Input {
                    blink: frame == 40,
                    eligible: frame != 110,
                    ..sample(&lanes, frame)
                },
            );
            match frame {
                40 => assert!((assist.weight - 0.9).abs() < 1e-8),
                51..=100 | 110 | 116..=174 => assert_eq!(a.parallax_curvature, 0.),
                101 | 111 | 176 => assert!(a.parallax_curvature > 0.),
                _ => {}
            }
        }
    }
}
