//! Stabilize the camera's lane number only when it agrees with the map.
use super::{car_state, push, SEC};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Lanes {
    lane: u8,
    count: u8,
    candidate: Option<(u8, u8, u64)>,
    last_valid: u64,
    window: VecDeque<(u64, u8, u8)>,
}

impl Lanes {
    pub(super) fn update(
        &mut self,
        now: u64,
        packed: u8,
        mapped: u8,
        mut out: car_state::Builder<'_>,
    ) {
        let (lane, count) = (packed >> 4, packed & 15);
        let map = if (1..15).contains(&mapped) { mapped } else { 0 };
        out.set_stock_map_lane_count(map);
        if self.count != 0 && self.count != map {
            *self = Self::default();
        }
        while self
            .window
            .front()
            .is_some_and(|p| now.saturating_sub(p.0) > 2 * SEC)
        {
            self.window.pop_front();
        }
        let state = out.reborrow_as_reader();
        let valid = lane > 0 && lane <= count && count == map;
        let sharp = state.get_steering_angle_deg().abs() > 45.;
        let speed = state.get_v_ego();
        let stable = self.lane != 0 && !sharp && map == self.count;
        if valid {
            self.last_valid = now;
        }
        let recent = now.saturating_sub(self.last_valid) <= 2 * SEC;
        if stable && recent && speed < 2.8 {
            self.candidate = None;
        } else if valid {
            push(&mut self.window, (now, lane, count), 256);
            let left = state.get_left_lane_line();
            let right = state.get_right_lane_line();
            let contradicts = (lane > 1 && (matches!(left, 21 | 24) || matches!(left % 10, 3 | 8)))
                || (lane < count && matches!(right % 10, 3 | 8));
            if contradicts || lane == self.lane || (self.lane == 0 && speed < 1.5) {
                self.candidate = None;
            } else {
                let since = match self.candidate {
                    Some((l, c, t)) if (lane, count) == (l, c) => t,
                    _ => {
                        self.candidate = Some((lane, count, now));
                        now
                    }
                };
                let left = state.get_left_blinker();
                let right = state.get_right_blinker();
                let signaling = left != right && (lane < self.lane) == left;
                let (duration, vote) = if self.lane == 0 {
                    (SEC, false)
                } else if self.lane.abs_diff(lane) >= 2 {
                    (3 * SEC, true)
                } else if signaling {
                    (700_000_000, false)
                } else {
                    (1_500_000_000, true)
                };
                if now.saturating_sub(since) >= duration
                    && (!vote
                        || self
                            .window
                            .iter()
                            .filter(|p| (p.1, p.2) == (lane, count))
                            .count()
                            * 5
                            >= 4 * self.window.len())
                {
                    self.lane = lane;
                    self.count = count;
                    self.candidate = None;
                }
            }
        } else if !stable || !recent {
            *self = Self::default();
        }
        out.set_stock_display_current_lane(self.lane);
        out.set_stock_display_lane_count(self.count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_requires_motion_confirmation_and_same_road() {
        let mut lanes = Lanes::default();
        let mut read = |now, packed, count, speed, right, left_edge| {
            let mut message = capnp::message::Builder::new_default();
            let mut out = message.init_root::<car_state::Builder<'_>>();
            out.set_v_ego(speed);
            out.set_right_blinker(right);
            out.set_left_lane_line(left_edge);
            lanes.update(now, packed, count, out.reborrow());
            let r = out.into_reader();
            assert_eq!(r.get_vehicle_navi_lane_count(), 0);
            (
                r.get_stock_display_current_lane(),
                r.get_stock_display_lane_count(),
                r.get_stock_map_lane_count(),
            )
        };
        assert_eq!(read(SEC, 0x23, 3, 0., false, 0), (0, 0, 3));
        assert_eq!(read(2 * SEC, 0x23, 3, 10., false, 21), (0, 0, 3));
        assert_eq!(read(3 * SEC, 0x23, 3, 10., false, 0), (0, 0, 3));
        assert_eq!(read(4 * SEC, 0x23, 3, 10., false, 0), (2, 3, 3));
        assert_eq!(read(5 * SEC, 0x33, 3, 10., true, 0), (2, 3, 3));
        assert_eq!(
            read(5 * SEC + 700_000_000, 0x33, 3, 10., true, 0),
            (3, 3, 3)
        );
        assert_eq!(read(6 * SEC, 0xff, 3, 10., false, 0), (3, 3, 3));
        assert_eq!(read(7 * SEC, 0x24, 4, 10., false, 0), (0, 0, 4));
    }
}
