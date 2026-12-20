//! Port of `openpilot/selfdrive/modeld/parallax/context/bank.py` (`PoseBank`).
//! Unit conventions are FRD, radians, and seconds.

pub const TIMES: [f64; 4] = [0.5, 1.0, 1.5, 3.0];
pub const DISTANCES: [f64; 3] = [15.0, 40.0, 80.0];
pub const SLOTS: usize = 8;
pub const MAX_AGE: f64 = 180.0;
pub const MAX_GAP: f64 = 0.65;

/// SE(2) previous rig pose expressed in the current rig. Positive y and yaw point right.
#[must_use]
pub fn relative(old: [f64; 3], now: [f64; 3], age: f64) -> [f32; 4] {
    let dx = old[0] - now[0];
    let dy = old[1] - now[1];
    let angle = old[2] - now[2];
    let (s, c) = now[2].sin_cos();
    [
        (dx * c + dy * s) as f32,
        (dy * c - dx * s) as f32,
        angle.sin().atan2(angle.cos()) as f32,
        age as f32,
    ]
}

fn bisect_right(values: &[f64], target: f64) -> usize {
    values.partition_point(|&v| v <= target)
}

#[derive(Clone, Debug)]
pub struct PoseBank {
    max_age: f64,
    max_gap: f64,
    stride: i32,
    reuse: bool,
    times: Vec<f64>,
    stations: Vec<f64>,
    decisions: Vec<f64>,
    poses: Vec<[f64; 3]>,
    rows: Vec<i32>,
    pub distance: [f32; SLOTS],
    speed: f64,
    yaw_rate: f64,
}

impl PoseBank {
    #[must_use]
    pub fn new(max_age: f64, max_gap: f64) -> Self {
        Self {
            max_age,
            max_gap,
            stride: 1,
            reuse: false,
            times: Vec::new(),
            stations: Vec::new(),
            decisions: Vec::new(),
            poses: Vec::new(),
            rows: Vec::new(),
            distance: [0.0; SLOTS],
            speed: 0.0,
            yaw_rate: 0.0,
        }
    }

    /// At 20 Hz the 5 Hz training slots are 4k frames behind the source.
    /// Distance and time slots can point at the same observation.
    pub(super) fn training(max_age: f64) -> Self {
        Self {
            stride: 4,
            reuse: true,
            ..Self::new(max_age, MAX_GAP)
        }
    }

    pub fn reset(&mut self) {
        self.times.clear();
        self.stations.clear();
        self.decisions.clear();
        self.poses.clear();
        self.rows.clear();
        self.distance = [0.0; SLOTS];
        self.speed = 0.0;
        self.yaw_rate = 0.0;
    }

    pub fn step(
        &mut self,
        index: i32,
        t: f64,
        speed: f64,
        yaw_rate: f64,
        decision_t: Option<f64>,
    ) -> Result<([i32; SLOTS], [bool; SLOTS], [[f32; 4]; SLOTS]), String> {
        if index < 0 || !t.is_finite() || !speed.is_finite() || !yaw_rate.is_finite() || speed < 0.0
        {
            return Err("Invalid source row or motion".to_owned());
        }
        let decision_t = decision_t.unwrap_or(t);
        if decision_t < t || !decision_t.is_finite() {
            return Err("Decision clock must not precede source".to_owned());
        }
        if let (Some(&last_t), Some(&last_dec)) = (self.times.last(), self.decisions.last()) {
            if t <= last_t || decision_t <= last_dec {
                return Err("Source times must increase. Reset before changing routes".to_owned());
            }
            if t - last_t > self.max_gap {
                self.reset();
            }
        }
        let (station, pose) = if let Some(&last_t) = self.times.last() {
            let dt = t - last_t;
            let travel = 0.5 * dt * (speed + self.speed);
            let station = *self.stations.last().expect("parallel vec") + travel;
            let [x, y, angle] = *self.poses.last().expect("parallel vec");
            let turn = 0.5 * dt * (yaw_rate + self.yaw_rate);
            let mid = angle + 0.5 * turn;
            (
                station,
                [x + travel * mid.cos(), y + travel * mid.sin(), angle + turn],
            )
        } else {
            (0.0, [0.0, 0.0, 0.0])
        };
        if !pose.iter().all(|v| v.is_finite()) || !station.is_finite() {
            return Err("Non-finite position".to_owned());
        }
        if let Some(&last_station) = self.stations.last() {
            if station < last_station {
                return Err("Path distance must not decrease".to_owned());
            }
        }
        self.speed = speed;
        self.yaw_rate = yaw_rate;
        if let Some(&first_t) = self.times.first() {
            if first_t < t - self.max_age - 8.0 {
                let n = bisect_right(&self.times, t - self.max_age);
                self.times.drain(..n);
                self.stations.drain(..n);
                self.poses.drain(..n);
                self.rows.drain(..n);
                self.decisions.drain(..n);
            }
        }
        self.times.push(t);
        self.decisions.push(decision_t);
        self.stations.push(station);
        self.poses.push(pose);
        self.rows.push(index);
        self.lookup()
    }

    pub fn lookup(&mut self) -> Result<([i32; SLOTS], [bool; SLOTS], [[f32; 4]; SLOTS]), String> {
        let Some(&last_row) = self.rows.last() else {
            return Err("Observe a frame before querying".to_owned());
        };
        let t = *self.times.last().expect("non-empty");
        let station = *self.stations.last().expect("non-empty");
        let pose = *self.poses.last().expect("non-empty");
        let decision = *self.decisions.last().expect("non-empty");

        let mut indices = [last_row; SLOTS];
        let mut delta = [[0.0_f32; 4]; SLOTS];
        let mut valid = [false; SLOTS];
        valid[0] = true;
        self.distance = [0.0; SLOTS];

        let mut add = |slot: usize, values: &[f64], threshold: f64, tolerance: f64| {
            // Keep exact steps despite floating-point rounding of (tick + 3) / 20.
            let mut pos = bisect_right(values, threshold + 1e-6) as isize - 1;
            while pos >= 0 {
                let row = self.rows[pos as usize];
                if (self.reuse || !indices[..slot].contains(&row))
                    && (last_row - row) % self.stride == 0
                {
                    break;
                }
                pos -= 1;
            }
            if pos < 0 {
                return;
            }
            let p = pos as usize;
            if threshold - values[p] > tolerance || t - self.times[p] > self.max_age {
                return;
            }
            let row = self.rows[p];
            indices[slot] = row;
            self.distance[slot] = (station - self.stations[p]) as f32;
            delta[slot] = relative(self.poses[p], pose, t - self.times[p]);
            valid[slot] = true;
        };

        for (i, &age) in TIMES.iter().enumerate() {
            add(1 + i, &self.decisions, decision - age, 0.62);
        }
        for (i, &length) in DISTANCES.iter().enumerate() {
            add(1 + TIMES.len() + i, &self.stations, station - length, 8.0);
        }
        Ok((indices, valid, delta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_hz_slots_reuse_frames_for_time_and_distance() {
        let mut bank = PoseBank::training(300.);
        for i in 0..2400 {
            let speed = if i < 1200 { 25. } else { 3. };
            let (index, valid, delta) = bank
                .step(i, i as f64 / 20., speed, 0., Some((i + 3) as f64 / 20.))
                .unwrap();
            if i >= 200 {
                assert!(valid.iter().all(|&v| v), "frame {i}");
                assert!(index.iter().all(|&row| (i - row) % 4 == 0));
                assert_eq!(
                    [delta[1][3], delta[2][3], delta[3][3], delta[4][3]],
                    [0.6, 1., 1.6, 3.]
                );
                if i < 1200 {
                    assert_eq!(index[1], index[5]);
                }
            }
        }
    }
}
