use std::collections::BTreeMap;

pub const CUTIN_ALERT_MEMORY_S: f64 = 3.0;
pub const CUTIN_ALERT_MAX_ABS_VLAT_MPS: f64 = 4.0;
pub const CUTIN_ALERT_MIN_V_EGO_MPS: f64 = 15.0 / 3.6;
pub const CUTIN_ALERT_PULLING_AWAY_MIN_DREL_M: f64 = 10.0;
pub const CUTIN_ALERT_PULLING_AWAY_MIN_VREL_MPS: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct Candidate {
    pub track_id: i32,
    pub d_rel: f64,
    pub y_rel: f64,
    pub v_rel: f64,
    pub v_lat: f64,
}

pub fn promoted(candidates: &[Candidate], lead_two: Option<Candidate>) -> Vec<Candidate> {
    let Some(lead) = lead_two.filter(|lead| lead.track_id > 0) else {
        return Vec::new();
    };
    candidates
        .iter()
        .copied()
        .filter(|candidate| {
            candidate.track_id == lead.track_id
                && (candidate.d_rel - lead.d_rel).abs() <= 0.1
                && (candidate.y_rel - lead.y_rel).abs() <= 0.1
                && (candidate.v_rel - lead.v_rel).abs() <= 0.1
                && candidate.v_lat.abs() <= CUTIN_ALERT_MAX_ABS_VLAT_MPS
                && !(candidate.d_rel >= CUTIN_ALERT_PULLING_AWAY_MIN_DREL_M
                    && candidate.v_rel > CUTIN_ALERT_PULLING_AWAY_MIN_VREL_MPS)
        })
        .collect()
}

#[derive(Default)]
pub struct Tracker {
    previous: Vec<Candidate>,
    recent: BTreeMap<i32, (Candidate, f64)>,
}

impl Tracker {
    pub fn previous(&self) -> &[Candidate] {
        &self.previous
    }

    pub fn update(&mut self, candidates: &[Candidate], enabled: bool, now_s: Option<f64>) -> bool {
        let current = if enabled { candidates } else { &[] };
        if let Some(now) = now_s {
            self.recent
                .retain(|_, (_, timestamp)| now - *timestamp <= CUTIN_ALERT_MEMORY_S);
        }
        let alert = current.iter().any(|candidate| !self.seen(candidate));
        self.previous.clear();
        self.previous.extend_from_slice(current);
        if let Some(now) = now_s {
            for candidate in current {
                if candidate.track_id > 0 {
                    self.recent.insert(candidate.track_id, (*candidate, now));
                }
            }
        }
        alert
    }

    pub fn reset(&mut self) {
        self.previous.clear();
        self.recent.clear();
    }

    fn seen(&self, candidate: &Candidate) -> bool {
        if self
            .previous
            .iter()
            .any(|previous| same_object(candidate, previous))
        {
            return true;
        }
        if candidate.track_id > 0 {
            if let Some((recent, _)) = self.recent.get(&candidate.track_id) {
                return same_track_recently(candidate, recent);
            }
        }
        false
    }
}

fn same_object(current: &Candidate, previous: &Candidate) -> bool {
    let same_track = current.track_id >= 0 && current.track_id == previous.track_id;
    let [distance, lateral, velocity] = if same_track {
        [3.0, 1.0, 5.0]
    } else {
        [1.5, 0.75, 2.5]
    };
    (current.d_rel - previous.d_rel).abs() <= distance
        && (current.y_rel - previous.y_rel).abs() <= lateral
        && (current.v_rel - previous.v_rel).abs() <= velocity
}

fn same_track_recently(current: &Candidate, recent: &Candidate) -> bool {
    // y is not limited: a cutting-in car moves laterally while bouncing between leadOne and leadTwo
    (current.d_rel - recent.d_rel).abs() <= 3.0 && (current.v_rel - recent.v_rel).abs() <= 5.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(track_id: i32, d_rel: f64, y_rel: f64, v_rel: f64, v_lat: f64) -> Candidate {
        Candidate {
            track_id,
            d_rel,
            y_rel,
            v_rel,
            v_lat,
        }
    }

    #[test]
    fn promoted_rejects_scc_track_zero_and_negative_ids() {
        for track_id in [0, -1] {
            let scc = candidate(track_id, 30.0, 0.5, -2.0, 0.0);
            assert!(promoted(&[scc], Some(scc)).is_empty());
        }
        let valid = candidate(1, 30.0, 0.5, -2.0, 0.0);
        assert_eq!(promoted(&[valid], Some(valid)), vec![valid]);
    }

    #[test]
    fn promoted_rejects_crossing_traffic_above_lateral_speed_limit() {
        let fast_neg = candidate(1985, 35.5, -0.39, -1.58, -8.7);
        assert!(promoted(&[fast_neg], Some(fast_neg)).is_empty());
        let fast_pos = candidate(1986, 35.5, 0.39, -1.58, 4.01);
        assert!(promoted(&[fast_pos], Some(fast_pos)).is_empty());
        let boundary = candidate(1987, 35.5, 0.39, -1.58, -4.0);
        assert_eq!(promoted(&[boundary], Some(boundary)), vec![boundary]);
    }

    #[test]
    fn promoted_rejects_nonclose_pulling_away_and_alerts_if_slows() {
        let mut tracker = Tracker::default();
        for c in [
            candidate(1611, 16.9, -2.52, 7.4, 0.7),
            candidate(4311, 46.2, 2.15, 3.8, -0.9),
            candidate(4374, 11.0, 2.7, 5.2, -0.3),
        ] {
            let out = promoted(&[c], Some(c));
            assert!(out.is_empty());
            assert!(!tracker.update(&out, true, Some(1.0)));
        }
        for c in [
            candidate(50, 9.9, -0.5, 5.0, 0.0),
            candidate(51, 10.0, -0.5, 3.0, 0.0),
            candidate(52, 13.6, -1.0, -0.6, 0.0),
        ] {
            assert_eq!(promoted(&[c], Some(c)), vec![c]);
        }
        let slowed = candidate(1611, 16.9, -2.52, 2.8, 0.4);
        assert!(tracker.update(&promoted(&[slowed], Some(slowed)), true, Some(1.2)));
    }

    #[test]
    fn tracker_remembers_same_track_within_three_second_window() {
        let mut tracker = Tracker::default();
        assert!(tracker.update(&[candidate(3752, 45.7, -1.05, 0.0, 0.0)], true, Some(0.0)));
        assert!(!tracker.update(&[], true, Some(0.05)));
        // Lateral y_rel changes significantly while bouncing between leadOne/leadTwo,
        // but same track within 3.0s is still deduplicated.
        assert!(!tracker.update(&[candidate(3752, 46.1, 0.69, 0.0, 0.0)], true, Some(0.5)));
        assert!(!tracker.update(&[], true, Some(0.6)));
        // After > 3.0s since last observation at t=0.5 (3.7 - 0.5 = 3.2 > 3.0), alerts again.
        assert!(tracker.update(&[candidate(3752, 46.6, 1.44, 0.0, 0.0)], true, Some(3.7)));
    }

    #[test]
    fn tracker_memory_rejects_far_same_id_and_different_id_after_gap() {
        let mut tracker = Tracker::default();
        assert!(tracker.update(&[candidate(42, 9.0, -2.5, -1.0, 0.0)], true, Some(0.0)));
        assert!(!tracker.update(&[], true, Some(0.1)));
        assert!(tracker.update(&[candidate(42, 24.0, 1.8, -6.0, 0.0)], true, Some(1.8)));

        let mut tracker = Tracker::default();
        assert!(tracker.update(&[candidate(100, 11.5, -0.9, -0.5, 0.0)], true, Some(1.0)));
        assert!(!tracker.update(&[], true, Some(1.1)));
        assert!(tracker.update(&[candidate(101, 12.3, -1.5, -0.3, 0.0)], true, Some(2.6)));
    }

    #[test]
    fn tracker_memory_survives_disable_until_reset() {
        let mut tracker = Tracker::default();
        let lead = candidate(10, 20.0, 1.5, 0.0, 0.0);
        assert!(tracker.update(&[lead], true, Some(0.0)));
        assert!(!tracker.update(&[lead], false, Some(0.1)));
        assert!(!tracker.update(&[lead], true, Some(0.2)));
        tracker.reset();
        assert!(tracker.update(&[lead], true, Some(0.3)));
    }
}
