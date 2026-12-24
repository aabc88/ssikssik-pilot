//! `RadarCutInLoadShed` (default off): what radard leaves out of the cut-in work
//! while its own publish rate is falling behind.
use crate::{
    math::maximum,
    path::Path,
    point::{Identity, Point},
    trajectory_cutin::constants::{
        CUTIN_MAX_DREL_M, MAX_DREL_M, MIN_MOVING_VLEAD_MPS, MOTION_SCOPE_HALF_WIDTH_M,
    },
    Lead,
};
use std::collections::VecDeque;

/// The 45 m rule only applies below 50 km/h.
const FAR_MAX_V_EGO: f64 = 50. / 3.6;
const INTERVALS: usize = 20;
const ON_HZ: f64 = 18.;
/// Tolerates one late frame per window (20 / 1.05 s = 19.05 Hz).
const OFF_HZ: f64 = 18.9;
const OFF_HOLD_S: f64 = 3.;

/// Whether the cut-in detector still needs `point` while shedding. The primary
/// lead is always kept, also when a corner track stands for it.
pub fn keep(
    point: &Point,
    primary: Option<&Lead>,
    v_ego: f64,
    matches: &crate::association::Matches,
) -> bool {
    let track = primary.map_or(-1, |lead| lead.radar_track_id);
    if track >= 0
        && (is_track(point, track)
            || matches
                .get(&Identity(point.source.clone(), point.track_id))
                .is_some_and(|front| is_track(front, track)))
    {
        return true;
    }
    point.v_lead > MIN_MOVING_VLEAD_MPS
        && (v_ego >= FAR_MAX_V_EGO || point.d_rel <= CUTIN_MAX_DREL_M)
}

fn is_track(point: &Point, track: i32) -> bool {
    point.track_id.0 == i128::from(track)
}

/// The detector's own scope gate; every point inside it gets an estimate there.
pub fn in_scope(point: &Point, path: &Path) -> bool {
    (point.measured || (point.source == "frontRadar" && point.d_rel > 0.8))
        && (-5. ..=MAX_DREL_M).contains(&point.d_rel)
        && path.project(point.d_rel, point.y_rel).d_path.abs() <= MOTION_SCOPE_HALF_WIDTH_M
}

/// On while the publish rate over the last 20 intervals is below 18 Hz, off
/// after 3 s at 18.9 Hz or more.
#[derive(Default)]
pub struct LoadShed {
    enabled: bool,
    pub active: bool,
    times: VecDeque<f64>,
    ok_since: Option<f64>,
    pub hz: f64,
}

impl LoadShed {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    /// Record one publication. Returns true when shedding starts or stops.
    pub fn update(&mut self, now: f64) -> bool {
        if !self.enabled {
            return false;
        }
        if self.times.len() > INTERVALS {
            self.times.pop_front();
        }
        self.times.push_back(now);
        let elapsed = now - self.times[0];
        if self.times.len() <= INTERVALS || !(elapsed > 0.) {
            return false;
        }
        let previous = self.active;
        self.hz = INTERVALS as f64 / elapsed;
        if !self.active {
            if self.hz < ON_HZ {
                self.active = true;
                self.ok_since = None;
            }
        } else if self.hz < OFF_HZ {
            self.ok_since = None;
        } else {
            let since = *self.ok_since.get_or_insert(now);
            if maximum(0., now - since) >= OFF_HOLD_S {
                self.active = false;
            }
        }
        previous != self.active
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::point::TrackId;

    fn feed(shed: &mut LoadShed, hz: f64, seconds: f64, mut t: f64) -> f64 {
        for _ in 0..(hz * seconds) as usize {
            t += 1. / hz;
            shed.update(t);
        }
        t
    }

    #[test]
    fn stays_off_at_the_normal_rate_and_when_disabled() {
        let mut shed = LoadShed::new(true);
        feed(&mut shed, 20., 5., 0.);
        assert!(!shed.active);
        let mut off = LoadShed::new(false);
        feed(&mut off, 10., 5., 0.);
        assert!(!off.active);
    }

    #[test]
    fn starts_below_18_hz_and_ends_after_three_good_seconds() {
        let mut shed = LoadShed::new(true);
        let mut t = feed(&mut shed, 16.5, 2., 0.);
        assert!(shed.active);
        t = feed(&mut shed, 20., 2.5, t);
        assert!(shed.active);
        t = feed(&mut shed, 18.5, 1., t);
        t = feed(&mut shed, 20., 2.5, t);
        assert!(shed.active);
        feed(&mut shed, 20., 2., t);
        assert!(!shed.active);
    }

    #[test]
    fn one_late_frame_does_not_restart_the_hold() {
        let mut shed = LoadShed::new(true);
        let mut t = feed(&mut shed, 16.5, 2., 0.);
        t = feed(&mut shed, 20., 2., t) + 0.1;
        shed.update(t);
        feed(&mut shed, 20., 2.5, t);
        assert!(!shed.active);
    }

    fn point(id: i128, d_rel: f64, v_lead: f64, source: &str) -> Point {
        Point {
            track_id: TrackId(id),
            d_rel,
            v_lead,
            source: source.into(),
            ..Point::default()
        }
    }
    fn kept(points: &[Point], lead: Option<i32>, v_ego: f64) -> Vec<i128> {
        let mut matches = crate::association::Matches::default();
        matches.insert(
            Identity("corner235".into(), TrackId(1003)),
            point(7, 8., 0.2, "frontRadar"),
        );
        let lead = lead.map(|radar_track_id| Lead {
            radar_track_id,
            ..Lead::default()
        });
        points
            .iter()
            .filter(|p| keep(p, lead.as_ref(), v_ego, &matches))
            .map(|p| p.track_id.0)
            .collect()
    }

    #[test]
    fn drops_only_unusable_points_and_keeps_the_lead() {
        let front = |id, d, v| point(id, d, v, "frontRadar");
        let points = [
            front(1, 20., 0.2),
            front(2, 30., 3.),
            front(3, 60., 3.),
            front(4, 10., -0.5),
            front(5, 70., 0.),
            front(6, 15., 0.8),
        ];
        assert_eq!(kept(&points, Some(5), 30. / 3.6), [2, 5, 6]);
        assert_eq!(kept(&points, None, 30. / 3.6), [2, 6]);
        let corner = [
            point(1003, 8., 0.2, "corner235"),
            point(1012, 20., 3., "corner235"),
        ];
        assert_eq!(kept(&corner, Some(7), 8. / 3.6), [1003, 1012]);
        let far = [front(1, 20., 0.2), front(3, 60., 25.)];
        assert_eq!(kept(&far, None, 50. / 3.6), [3]);
        assert!(kept(&far, None, 49. / 3.6).is_empty());
    }
}
