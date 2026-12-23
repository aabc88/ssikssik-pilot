//! Laneless path clamp and EV4 narrow-road curve damping.
use crate::{inputs::Inputs, parameters::Parameters, Error};

#[derive(Default)]
pub(crate) struct Path {
    visible: [bool; 2],
    hold_until: f64,
    correcting: bool,
    pub(crate) last: Option<f64>,
    /// Current-cycle slew clock only (EV4 `ev4Inputs.clamp`). Cleared on cycles
    /// where clamp does not run so stale history is never republished.
    pub(crate) cycle_clamp: Option<f64>,
    correction: f64,
    pub alert: bool,
    cooldown: f64,
    pub narrow: crate::narrow_curve::Narrow,
}

// Clamp to measured endpoints. Invalid geometry never provides a boundary.
pub(crate) fn at(x: &[f64], y: &[f64], distance: f64) -> Option<f64> {
    if x.len() != y.len() || x.len() < 2 || !distance.is_finite() || !x[0].is_finite() {
        return None;
    }
    // A hairpin can turn back beyond the lookahead. Validate just the
    // forward prefix to the first crossing, never interpolate across a fold.
    let mut i = 1;
    loop {
        if !x[i].is_finite() || x[i] <= x[i - 1] {
            return None;
        }
        if x[i] >= distance || i + 1 == x.len() {
            break;
        }
        i += 1;
    }
    let a = ((distance - x[i - 1]) / (x[i] - x[i - 1])).clamp(0., 1.);
    let v = y[i - 1] + a * (y[i] - y[i - 1]);
    v.is_finite().then_some(v)
}

pub(crate) fn setting(p: &mut impl Parameters, key: &'static str, default: f64) -> Result<f64, Error> {
    Ok(p.string(key)?
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite())
        .unwrap_or(default))
}

pub(crate) fn flag(p: &mut impl Parameters, key: &'static str, default: bool) -> Result<bool, Error> {
    Ok(match p.string(key)? {
        Some(v) => {
            let t = v.trim();
            if let Ok(n) = t.parse::<f64>() {
                n.is_finite() && n != 0.
            } else {
                matches!(t.to_ascii_lowercase().as_str(), "true" | "on" | "yes")
            }
        }
        None => default,
    })
}

pub fn limits(p: &mut impl Parameters) -> Result<[f64; 3], Error> {
    Ok([
        (setting(p, "LatAccelMaxLow", 45.)? * 0.1).clamp(0.5, 12.),
        (setting(p, "LatAccelMaxHigh", 30.)? * 0.1).clamp(0.5, 10.),
        (setting(p, "LatJerkMax", 50.)? * 0.1).clamp(0.5, 20.),
    ])
}

impl Path {
    #[cfg(test)]
    pub fn reset(&mut self) {
        let cooldown = self.cooldown;
        *self = Self {
            cooldown,
            ..Default::default()
        };
    }

    fn reset_clamp(&mut self) {
        self.visible = [false; 2];
        self.hold_until = 0.;
        self.correcting = false;
        self.last = None;
        self.cycle_clamp = None;
        self.correction = 0.;
        self.alert = false;
    }

    pub fn clear_cycle_clamp(&mut self) {
        self.cycle_clamp = None;
    }

    pub fn update(&mut self, input: &Inputs, p: &mut impl Parameters) -> Result<f64, Error> {
        self.cycle_clamp = None;
        let now = input.clamp_time.unwrap_or(input.now);
        if !now.is_finite() || !input.car.speed.is_finite() || self.last.is_some_and(|v| now < v) {
            self.reset_clamp();
            return Ok(0.);
        }
        let enabled = flag(p, "ClampEnable", true)?;
        let gain = (setting(p, "ClampSteerGain", 10.)? * 0.1).clamp(0., 2.);
        let speed = input.car.speed;
        // controlsd.py:312 also checks `getattr(self.sm['carrotMan'], 'atc_active', False)`,
        // which always evaluates to False against the CarrotMan schema (no `atc_active` field).
        let changing = input.model.maneuver || input.model.lane_change || input.car.blinker;
        let target = if !enabled || gain == 0. {
            self.visible = [false; 2];
            self.correcting = false;
            0.
        } else if changing {
            self.visible = [false; 2];
            self.correcting = false;
            self.hold_until = now + 2.;
            0.
        } else if now < self.hold_until || speed * 3.6 <= 20. {
            self.correcting = false;
            0.
        } else {
            let lane = (setting(p, "ClampMinDistLane", 135.)? * 0.01).clamp(0., 3.);
            let edge = (setting(p, "ClampMinDistEdge", 115.)? * 0.01).clamp(0., 3.);
            self.target(input, lane, edge, gain)
        };
        let elapsed = self.last.replace(now).map(|prev| now - prev);
        self.cycle_clamp = Some(now);
        if let Some(dt) = elapsed.filter(|dt| *dt <= 0.5) {
            let step = 0.01 * dt.min(0.1);
            self.correction += (target - self.correction).clamp(-step, step);
        } else {
            self.correction = 0.;
        }
        if !flag(p, "ClampSteerAlert", true)? {
            self.alert = false;
        } else if self.alert && self.correction.abs() < 0.0005 {
            self.alert = false;
            self.cooldown = now + 5.;
        } else if self.correction.abs() >= 0.001 && now >= self.cooldown {
            self.alert = true;
        }
        Ok(self.correction)
    }

    fn target(&mut self, input: &Inputs, lane: f64, edge: f64, gain: f64) -> f64 {
        let m = &input.model;
        let speed = input.car.speed;
        let distance = speed.clamp(10., 30.);
        let Some(path) = at(&m.path_x, &m.path_y, distance) else {
            self.correcting = false;
            return 0.;
        };
        let mut bounds = [f64::NEG_INFINITY, f64::INFINITY];
        for (i, (prob, x, y)) in [
            (m.left_prob, &m.lane_x, &m.left_y),
            (m.right_prob, &m.right_x, &m.right_y),
        ]
        .into_iter()
        .enumerate()
        {
            let side = if i == 0 { 1. } else { -1. };
            let line = at(x, y, distance);
            if line.is_none() || !(0.0..=1.0).contains(&prob) || prob < 0.3 {
                self.visible[i] = false;
            } else if prob > 0.5 {
                self.visible[i] = true;
            }
            if let Some(v) = line.filter(|_| self.visible[i]) {
                bounds[i] = v + side * lane;
            } else if let Some((xs, ys, std)) = &m.edges[i] {
                if (0.0..0.5).contains(std) {
                    if let Some(v) = at(xs, ys, distance) {
                        bounds[i] = v + side * (edge + 0.4 * std);
                    }
                }
            }
        }
        let [lo, hi] = bounds;
        // No boundary is not evidence of a return inside the 10 cm
        // deadband. Like ClampSteerCorrector, request zero while blind
        // and evaluate the hysteresis again only on a valid observation.
        if !lo.is_finite() && !hi.is_finite() {
            return 0.;
        }
        let delta = if lo > hi {
            (lo + hi) / 2.
        } else {
            path.clamp(lo, hi)
        } - path;
        if delta.abs() > 0.2 {
            self.correcting = true;
        } else if delta.abs() < 0.1 {
            self.correcting = false;
        }
        if !self.correcting {
            return 0.;
        }
        let fade = ((speed * 3.6 - 20.) / 15.).clamp(0., 1.);
        let max = (1.5 / speed.max(1.).powi(2)).min(0.02);
        (2. * delta * fade * gain / distance.powi(2)).clamp(-max, max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn geometry_rejects_degenerate_support_and_interpolates() {
        let x = [0., 10., 20., 14.];
        let y = [0., 1., 2., 3.];
        assert_eq!(at(&x, &y, 15.), Some(1.5));
        assert_eq!(at(&x, &y, 25.), None);
        assert_eq!(at(&[0., 10.], &[0., 1.], 5.), Some(0.5));
        assert_eq!(at(&[1., 1.], &[0., 1.], 5.), None);
        assert_eq!(at(&[1., 2.], &[0., f64::NAN], 1.5), None);
    }
    #[test]
    fn entry_never_changes_sign_or_persists_on_unwind() {
        for sign in [-1., 1.] {
            let mut e = Entry::default();
            assert_eq!(e.update(0., 20., 0.15, false), 0.);
            let v = e.update(0.01 * sign, 20., 0.15, false) * sign;
            assert!(v > 0. && v <= 0.0035);
            assert_eq!(e.update(0.02 * sign, 20., 0.15, true), 0.);
            assert_eq!(e.update(0.01 * sign, 20., 0.15, false), 0.);
            assert_eq!(e.update(0.02 * sign, 20., 0., false), 0.);
        }
    }
    #[test]
    #[cfg(feature = "native")]
    fn boundary_slew_uses_recorded_clamp_intervals_even_with_the_same_model() {
        let tmp = tempfile::tempdir().unwrap();
        let mut params = openpilot_params::Params::open(tmp.path(), "d").unwrap();
        let mut input = Inputs::default();
        input.car.speed = 15.;
        input.model.path_x = vec![0., 30.];
        input.model.path_y = vec![0.; 2];
        input.model.lane_x = input.model.path_x.clone();
        input.model.left_y = vec![-1.; 2];
        input.model.left_prob = 0.6;
        let mut path = Path::default();
        // Evaluations are 10 ms apart, but the limiter actually ran at
        // intervals of 9 and 11 ms. Both steps are below the target.
        for (evaluation, clamp, correction) in [
            (1., 1.002, 0.),
            (1.010, 1.011, 0.00009),
            (1.020, 1.022, 0.00020),
        ] {
            input.now = evaluation;
            input.clamp_time = Some(clamp);
            let actual = path.update(&input, &mut params).unwrap();
            assert!((actual - correction).abs() < 1e-15);
        }
    }

    #[test]
    fn boundary_fallback_and_hysteresis() {
        let mut s = Inputs::default();
        s.car.speed = 15.;
        s.model.path_x = vec![0., 30.];
        s.model.path_y = vec![0.; 2];
        s.model.lane_x = s.model.path_x.clone();
        s.model.left_y = vec![-1.; 2];
        s.model.left_prob = 0.6;
        let mut p = Path::default();
        assert!(p.target(&s, 1.35, 1.15, 1.) > 0.);
        s.model.left_prob = 0.4;
        s.model.left_y.fill(-1.2);
        assert!(p.target(&s, 1.35, 1.15, 1.) > 0.);
        s.model.left_prob = 0.2;
        assert_eq!(p.target(&s, 1.35, 1.15, 1.), 0.);
        s.model.left_prob = 0.6;
        assert!(p.target(&s, 1.35, 1.15, 1.) > 0.);
        s.model.left_y.fill(-1.30);
        assert_eq!(p.target(&s, 1.35, 1.15, 1.), 0.);
        s.model.left_y.fill(-1.20);
        assert_eq!(p.target(&s, 1.35, 1.15, 1.), 0.);
        s.model.left_prob = 0.2;
        s.model.edges[1] = Some((s.model.path_x.clone(), vec![0.9; 2], 0.1));
        assert!(p.target(&s, 1.35, 1.15, 1.) < 0.);
        s.model.edges[1].as_mut().unwrap().2 = 0.5;
        assert_eq!(p.target(&s, 1.35, 1.15, 1.), 0.);
    }
}

#[cfg(test)]
mod limit_tests {
    use openpilot_control_policy::drive::{clip_curvature, clip_curvature_with_limits};
    #[test]
    fn invalid_settings_and_default_profiles_agree() {
        for speed in [0., 10., 25., 35.] {
            for target in [-0.1, 0., 0.1] {
                let expected = clip_curvature(speed, 0.001, target, 0.002).unwrap();
                for limits in [[f64::NAN, f64::INFINITY, f64::NEG_INFINITY], [4.5, 3., 5.]] {
                    assert_eq!(
                        clip_curvature_with_limits(speed, 0.001, target, 0.002, limits).unwrap(),
                        expected
                    );
                }
            }
        }
    }
    #[test]
    fn configured_limits_keep_rate_acceleration_and_absolute_bounds() {
        let limits = [12., 8., 15.];
        for side in [-1., 1.] {
            let step = clip_curvature_with_limits(20., 0., side, 0., limits)
                .unwrap()
                .0;
            assert!((step - side * 0.15 / 400.).abs() < 1e-12);
            let k = clip_curvature_with_limits(40., side, side, 0., limits).unwrap();
            assert_eq!(k, (side * 8. / 1600., true));
            let low = clip_curvature_with_limits(1., side, side, 0., [100.; 3]).unwrap();
            assert_eq!(low, (side * 0.2, true));
        }
    }
}

#[cfg(test)]
mod lead_tests {
    use super::*;
    #[test]
    fn active_lateral_lead_remains_continuous_across_acc_cancellation() {
        let mut p = Path::default();
        let mut s = Inputs::default();
        s.car.can_valid = true;
        s.car.drive = true;
        s.car.speed = 13.;
        assert_eq!(p.lead(&s, 0.001, 0.15), 0.);
        s.car.brake = true;
        assert!(p.lead(&s, 0.002, 0.15) > 0.);
        s.car.steering_pressed = true;
        assert_eq!(p.lead(&s, 0.003, 0.15), 0.);
        p.reset();
        s.car.steering_pressed = false;
        assert_eq!(p.lead(&s, 0.004, 0.15), 0.);
    }

    #[derive(Default)]
    struct MockParams {
        values: std::collections::BTreeMap<&'static str, String>,
        string_reads: std::collections::BTreeMap<&'static str, usize>,
    }

    impl Parameters for MockParams {
        fn integer(&mut self, key: &'static str) -> Result<i32, Error> {
            Ok(self
                .values
                .get(key)
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0))
        }
        fn float(&mut self, key: &'static str) -> Result<f64, Error> {
            Ok(self
                .values
                .get(key)
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0.))
        }
        fn boolean(&mut self, key: &'static str) -> Result<bool, Error> {
            Ok(self
                .values
                .get(key)
                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "True")))
        }
        fn string(&mut self, key: &'static str) -> Result<Option<String>, Error> {
            *self.string_reads.entry(key).or_default() += 1;
            Ok(self.values.get(key).cloned())
        }
        fn put_integer(&mut self, key: &'static str, value: i32) -> Result<(), Error> {
            self.values.insert(key, value.to_string());
            Ok(())
        }
        fn put_boolean(&mut self, key: &'static str, value: bool) -> Result<(), Error> {
            self.values
                .insert(key, if value { "1" } else { "0" }.into());
            Ok(())
        }
    }

    #[test]
    fn clamp_preserves_state_across_short_gap_and_resets_after_half_second() {
        let mut params = MockParams::default();
        let mut s = Inputs::default();
        s.car.speed = 15.;
        s.model.path_x = vec![0., 30.];
        s.model.path_y = vec![0.; 2];
        s.model.lane_x = s.model.path_x.clone();
        s.model.left_y = vec![-1.; 2];
        s.model.left_prob = 0.6;
        let mut path = Path::default();

        s.now = 10.0;
        assert_eq!(path.update(&s, &mut params).unwrap(), 0.);
        assert!(!path.alert);
        assert_eq!(path.cycle_clamp, Some(10.0));
        s.now = 10.05;
        let step1 = path.update(&s, &mut params).unwrap();
        assert!((step1 - 0.0005).abs() < 1e-12);
        assert!(!path.alert);
        s.now = 10.15;
        let step2 = path.update(&s, &mut params).unwrap();
        assert!((step2 - 0.0015).abs() < 1e-12);
        assert!(path.alert);

        // Simulate a 0.30 s inactive gap: cycle_clamp clears, clamp state stays intact.
        path.clear_cycle_clamp();
        assert_eq!(path.cycle_clamp, None);
        s.now = 10.45;
        let resumed = path.update(&s, &mut params).unwrap();
        // dt = min(0.30, 0.10) = 0.10 => slews from 0.0015 to 0.0025 without resetting.
        assert!((resumed - 0.0025).abs() < 1e-12);
        assert!(path.alert);
        assert_eq!(path.cycle_clamp, Some(10.45));

        // A > 0.5 s gap drops the slewed correction to 0 and enters alert cooldown.
        path.clear_cycle_clamp();
        s.now = 11.00;
        assert_eq!(path.update(&s, &mut params).unwrap(), 0.);
        assert!(!path.alert);
    }

    #[test]
    fn flag_and_limits_handle_text_bools_whitespace_and_bounds() {
        let mut params = MockParams::default();
        assert_eq!(limits(&mut params).unwrap(), [4.5, 3.0, 5.0]);
        params.values.insert("LatAccelMaxLow", " 0\n".into());
        params.values.insert("LatAccelMaxHigh", "999".into());
        params.values.insert("LatJerkMax", " 150 ".into());
        assert_eq!(limits(&mut params).unwrap(), [0.5, 10.0, 15.0]);

        let mut s = Inputs::default();
        s.car.speed = 15.;
        s.model.path_x = vec![0., 30.];
        s.model.path_y = vec![0.; 2];
        s.model.lane_x = s.model.path_x.clone();
        s.model.left_y = vec![-1.; 2];
        s.model.left_prob = 0.6;
        params.values.insert("ClampEnable", "false".into());
        let mut path = Path::default();
        s.now = 1.0;
        assert_eq!(path.update(&s, &mut params).unwrap(), 0.);
        s.now = 1.1;
        assert_eq!(path.update(&s, &mut params).unwrap(), 0.);
        params.values.insert("ClampEnable", "true".into());
        s.now = 1.2;
        assert!(path.update(&s, &mut params).unwrap() > 0.);
    }
}
