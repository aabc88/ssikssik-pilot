//! EV4 narrow-road damping. Observe each distinct model frame once and
//! apply the resulting fade at the control rate, including on repeated frames.
use crate::inputs::{Inputs, Model};
use std::collections::VecDeque;
type Samples = [f64; 3];

fn samples(x: &[f64], y: &[f64]) -> Option<Samples> {
    if x.first().is_none_or(|s| *s > 1.) || x.last().is_none_or(|s| *s < 10.) {
        return None;
    }
    let mut out = [0.; 3];
    for (v, d) in out.iter_mut().zip([1., 5., 10.]) {
        *v = crate::ev4_path::at(x, y, d)?;
    }
    Some(out)
}
struct Geometry {
    inner: Samples,
    outer: Samples,
    width: Samples,
    path: Samples,
    inner_std: f64,
    outer_std: f64,
}
fn geometry(m: &Model, side: f64) -> Option<Geometry> {
    if m.lane_probs_len != 4
        || m.road_edges_len != 2
        || m.road_edge_stds_len != 2
        || ![m.left_prob, m.right_prob]
            .iter()
            .all(|p| (0.0..0.35).contains(p))
    {
        return None;
    }
    let i = usize::from(side > 0.);
    let edge = |i: usize| -> Option<(Samples, f64)> {
        let (x, y, s) = m.edges[i].as_ref()?;
        let v = samples(x, y)?.map(|a| side * a);
        (*s > 0. && *s <= 1.5 && v[2] - v[1] - 1.25 * (v[1] - v[0]) > 0.045).then_some((v, *s))
    };
    let (inner, inner_std) = edge(i)?;
    let (outer, outer_std) = edge(1 - i)?;
    if inner[0] <= 1. || outer[0] >= -1. {
        return None;
    }
    let path = samples(&m.path_x, &m.path_y)?.map(|a| side * a);
    let width: Samples = std::array::from_fn(|j| inner[j] - outer[j]);
    let lo = width.into_iter().fold(f64::INFINITY, f64::min);
    let hi = width.into_iter().fold(0., f64::max);
    (lo >= 2.8 && hi <= 6.2 && hi - lo <= 0.55).then_some(Geometry {
        inner,
        outer,
        width,
        path,
        inner_std,
        outer_std,
    })
}

#[derive(Default)]
pub struct Narrow {
    stamp: f64,
    side: f64,
    narrow_since: f64,
    last_narrow: f64,
    inner_distance: f64,
    outer_distance: f64,
    start: f64,
    mean_start: f64,
    edge_start: f64,
    margin: f64,
    growth: VecDeque<(f64, f64)>,
    weight: f64,
    smoothing: f64,
}
impl Narrow {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn observe(&mut self, s: &Inputs, eligible: bool, growing: bool) -> f64 {
        let m = &s.model;
        let c = &s.car;
        let v = c.speed;
        let stamp = m.eof;
        let side = m.desired_curvature.signum();
        if !eligible
            || !s.narrow_clear
            || !c.can_valid
            || !c.drive
            || c.steering_pressed
            || c.brake
            || c.blinker
            || m.maneuver
            || m.lane_change
            || !(4.0..40. / 3.6).contains(&v)
            || !(0.004..=0.035).contains(&m.desired_curvature.abs())
            || stamp <= 0.
            || !(0.0..0.18).contains(&(s.now - stamp))
        {
            self.clear();
        } else if stamp == self.stamp && side == self.side {
            if self.edge_start > 0. && v >= 30. / 3.6 {
                self.clear();
            }
        } else if let Some(g) = geometry(m, side) {
            if side != self.side || !(0.02..=0.12).contains(&(stamp - self.stamp)) {
                self.clear();
            }
            self.side = side;
            self.stamp = stamp;
            self.measure(g, m, v);
        } else {
            self.clear();
        }
        self.smoothing = if !growing {
            0.
        } else if self.weight > 0. {
            self.weight
        } else {
            (self.smoothing.sqrt() - 0.05).max(0.).powi(2)
        };
        0.12 * self.smoothing
    }
    fn reset_growth(&mut self) {
        self.start = 0.;
        self.mean_start = 0.;
        self.weight = 0.;
        self.smoothing = 0.;
        self.growth.clear();
    }
    fn measure(&mut self, g: Geometry, m: &Model, v: f64) {
        let now = self.stamp;
        let narrow = g.width.iter().all(|w| *w <= 4.2);
        let unmarked = m.left_prob.max(m.right_prob) < 0.20;
        let slow = v < 30. / 3.6;
        let a = g.inner_std;
        let b = g.outer_std;
        if !unmarked || !slow || a > 0.65 || (!narrow && b <= 0.55) {
            self.last_narrow = 0.;
        }
        if narrow && unmarked && slow && a <= 0.50 && b <= 0.75 {
            if self.narrow_since == 0. {
                self.narrow_since = now;
            }
            if now - self.narrow_since >= 0.4 {
                self.last_narrow = now;
                self.inner_distance = g.inner[0];
                self.outer_distance = -g.outer[0];
            }
        } else {
            self.narrow_since = 0.;
        }
        let speed_weight = 1f64.min((40. - v * 3.6) / 5.).min((v - 4.) / 1.5);
        let gap: Samples = std::array::from_fn(|j| g.inner[j] - g.path[j]);
        if !narrow || a.max(b) > 0.55 {
            self.reset_growth();
            let closing = gap[1] - gap[2] - 1.25 * (gap[0] - gap[1]);
            if !narrow
                && self.last_narrow > 0.
                && now - self.last_narrow <= 2.5
                && (g.inner[0] - self.inner_distance).abs() <= 0.4
                && -g.outer[0] >= self.outer_distance + 0.75
                && slow
                && a <= 0.50
                && b > 0.55
                && b <= 1.05
                && gap.iter().all(|d| (1.15..=1.8).contains(d))
                && gap[2] <= 1.65
                && gap[2] < gap[1]
                && closing > 0.04
            {
                if self.edge_start == 0. || (gap[2] - self.margin).abs() > 0.30 {
                    self.edge_start = now;
                }
                self.margin = gap[2];
                self.weight = 0.35
                    * speed_weight
                        .min((now - self.edge_start - 0.20) / 0.20)
                        .min((30. - v * 3.6) / 3.)
                        .min((2.5 - now + self.last_narrow) / 0.20)
                        .max(0.);
            } else {
                self.edge_start = 0.;
            }
            return;
        }
        self.edge_start = 0.;
        let bias: Samples = std::array::from_fn(|j| g.width[j] * 0.5 - gap[j]);
        let growth = bias[2] - bias[0];
        if bias[1] <= 0.20
            || bias[2] <= 0.32
            || growth <= 0.
            || !gap[1..].iter().all(|d| (1.05..=1.65).contains(d))
        {
            self.reset_growth();
            return;
        }
        if growth <= 0.08 {
            self.start = 0.;
        } else if self.start == 0. {
            self.start = now;
        }
        let continuous = if self.start > 0. {
            (now - self.start - 0.2) / 0.2
        } else {
            0.
        };
        if growth < 0.05 || (continuous > 0. && self.mean_start == 0.) {
            self.growth.clear();
        } else {
            if self.growth.len() == 6 {
                self.growth.pop_front();
            }
            self.growth.push_back((now, growth.min(0.12)));
        }
        let threshold = if self.mean_start > 0. { 0.075 } else { 0.08 };
        if self.growth.len() == 6
            && (0.2..=0.32).contains(&(now - self.growth[0].0))
            && self.growth.iter().map(|g| g.1).sum::<f64>() > threshold * 6.
        {
            if self.mean_start == 0. {
                self.mean_start = now;
            }
        } else {
            self.mean_start = 0.;
        }
        let average = if self.mean_start > 0. {
            (now - self.mean_start) / 0.2
        } else {
            0.
        };
        self.weight = speed_weight.min(continuous.max(0.).max(average.min(0.5)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bend(side: f64) -> Inputs {
        let mut s = Inputs::default();
        s.narrow_clear = true;
        s.car.can_valid = true;
        s.car.drive = true;
        s.car.speed = 9.;
        s.model.desired_curvature = side * 0.02;
        let x = vec![1., 5., 10.];
        s.model.lane_probs_len = 4;
        s.model.road_edges_len = 2;
        s.model.road_edge_stds_len = 2;
        s.model.path_x = x.clone();
        s.model.path_y = vec![0., 0.3 * side, 0.6 * side];
        s.model.edges = [-1.8, 1.8].map(|y| Some((x.clone(), vec![y, y, y + side * 0.2], 0.3)));
        s
    }
    #[test]
    fn requires_supported_continuous_unmarked_bend() {
        for side in [-1., 1.] {
            let mut s = bend(side);
            let mut n = Narrow::default();
            for i in 0..12 {
                s.now = 2. + 0.05 * f64::from(i);
                s.model.eof = s.now;
                let tau = n.observe(&s, true, true);
                if i < 4 {
                    assert_eq!(tau, 0.);
                }
                if i > 9 {
                    assert_eq!(tau, 0.12);
                }
            }
            assert_eq!(n.observe(&s, false, true), 0.);
            s.model.path_x[2] = 9.9;
            assert!(geometry(&s.model, side).is_none());
            s.model.path_x[2] = 10.;
            s.model.left_prob = 0.35;
            assert!(geometry(&s.model, side).is_none());
        }
    }

    #[test]
    fn missing_or_short_lane_probs_and_edges_are_rejected() {
        for side in [-1., 1.] {
            let mut s = bend(side);
            assert!(geometry(&s.model, side).is_some());
            for bad_len in [0, 1, 2, 3, 5] {
                s.model.lane_probs_len = bad_len;
                assert!(geometry(&s.model, side).is_none(), "probs len {bad_len}");
            }
            s.model.lane_probs_len = 4;
            s.model.road_edges_len = 1;
            assert!(geometry(&s.model, side).is_none());
            s.model.road_edges_len = 3;
            assert!(geometry(&s.model, side).is_none());
            s.model.road_edges_len = 2;
            s.model.road_edge_stds_len = 1;
            assert!(geometry(&s.model, side).is_none());
        }
    }
}
