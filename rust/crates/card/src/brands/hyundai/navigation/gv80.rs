//! GV80 / `0x4B5`–`0x4B8`–`0x4DE` stock-navigation horizon, FRC 4/5 ghost-bump
//! burst filter, and `0x4A3` 40 m / 500 m `TollExist` cooldown.
//!
//! Ported from `opendbc/car/hyundai/carstate.py` (including PR #102 / `bde6472759`).

use super::{
    profile::Segment, Event, EventType, Gv80Fork, Gv80MainStub, Gv80TbtTurn, Input, Navigation,
};
use crate::brands::hyundai::{wire::Values, Error};
use num_traits::ToPrimitive;

pub const SEGMENT_4B5_ACTIVE_MASK: u8 = 0x08;
pub const SEGMENT_4B5_TIMEOUT_NS: i128 = 600_000_000_000;
pub const POSITION_INVALID_OFFSET: i64 = 8191;
pub const POSITION_INVALID_AVG_SPEED: i64 = 511;
pub const GV80_BUMP_RESET_KEEP_DISTANCE: f64 = 120.0;
pub const GV80_FRC5_BUMP_MAX_SPEED: f64 = 55.0 / 3.6;
pub const GV80_FRC5_BUMP_MAX_SPEED_LIMIT: f64 = 60.0;
pub const GV80_FRC5_BUMP_BURST_HALF_WINDOW: f64 = 150.0;
pub const GV80_FRC5_BUMP_BURST_COUNT: usize = 3;
pub const GV80_BUMP_HISTORY_KEEP: f64 = 600.0;
pub const GV80_TOLL_EXIST_COOLDOWN: f64 = 500.0;
pub const GV80_BUMP_FAR_OFFSET_THRESHOLD: u32 = 700;
pub const GV80_BUMP_FAR_OFFSET_SCALE: f64 = 0.994;
pub const GV80_RESET_TURN_STEER_DEG: f64 = 60.0;
pub const GV80_RESET_STEER_WINDOW_FRAMES: usize = 300;
pub const GV80_BUMP_PAIR_CHAIN_GAP: f64 = 60.0;
pub const GV80_BUMP_PAIR_MAX_KEEP: f64 = 180.0;
pub const GV80_TBT_TURN_TYPE: u8 = 0xa9;
const GV80_TBT_TURN_MIN_ANGLE: f64 = 45.0;
const GV80_TBT_TURN_MAX_ANGLE: f64 = 135.0;
const GV80_TURN_REANCHOR_MAX_OFFSET: f64 = 250.0;
const GV80_TURN_REANCHOR_MIN_GAIN: f64 = 30.0;
const GV80_TURN_REANCHOR_TOLERANCE: f64 = 35.0;
const GV80_RESET_HARD_STEER_DEG: f64 = 90.0;
const GV80_RESET_YAW_DELTA_DEG: f64 = 25.0;
/// Minimum angle between the selected path and the untaken branch.
const GV80_FORK_MIN_DELTA_ANGLE: f64 = 5.0;
const GV80_FORK_PAIR_MAX_GAP_NS: u64 = 1_500_000_000;
const GV80_FORK_PAIR_MAX_OFFSET_DIFF: f64 = 25.0;
/// A newer selected-path frame this close replaces the earlier one for the same node.
const GV80_MAIN_STUB_SAME_NODE_M: f64 = 10.0;
const GV80_TURN_MAX_DISTANCE: f64 = 2000.0;
pub const GV80_LANE_HORIZON_MAX_AGE: f64 = 15000.0;
pub const GV80_SCHOOL_ZONE_PRE_DISTANCE: f64 = 150.0;

#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct Gv80MatchOutput {
    pub mapped_lanes: u8,
    /// `(turn_info, turn_distance, turn_source_override)`
    pub turn: Option<(i8, f64, Option<u8>)>,
}

fn value_i64(values: &Values, key: &str, default: i64) -> i64 {
    values.get(key).map_or(default, |v| v.trunc() as i64)
}

impl Navigation {
    pub fn is_alt_legacy_navi_arch(&self) -> bool {
        !self.wrapped
            && !self.ev4
            && !self.segment_4b9_seen
            && (self.position_4de_seen || self.segment_4b5_seen)
    }

    pub fn gv80_update_road_horizon(&mut self, start_distance: f64, road_class: u8) {
        if road_class == 0 {
            return;
        }
        let mut cover = None;
        for &entry in &self.gv80_road_horizon {
            if entry.0 <= self.total_distance {
                cover = Some(entry);
            }
        }
        let mut horizon: Vec<(f64, u8)> = self
            .gv80_road_horizon
            .iter()
            .copied()
            .filter(|entry| (entry.0 - start_distance).abs() >= 15.0)
            .collect();
        if let Some(cover_entry) = cover {
            if !horizon.contains(&cover_entry) {
                horizon.push(cover_entry);
            }
        }
        horizon.push((start_distance, road_class));
        horizon.sort_by(|a, b| a.0.total_cmp(&b.0));
        let behind_count = horizon
            .iter()
            .filter(|entry| entry.0 <= self.total_distance)
            .count();
        if behind_count > 1 {
            horizon.drain(..behind_count - 1);
        }
        if horizon.len() > 32 {
            horizon.truncate(32);
        }
        self.gv80_road_horizon = horizon;
    }

    pub fn gv80_current_road_class(&self) -> Option<u8> {
        let mut current = None;
        for &(start_distance, road_class) in &self.gv80_road_horizon {
            if start_distance > self.total_distance {
                break;
            }
            current = Some(road_class);
        }
        current
    }

    pub fn gv80_bump_output_allowed(&self) -> bool {
        self.school_active || self.gv80_current_road_class() == Some(6)
    }

    pub fn gv80_bump_burst(&self, target: f64) -> bool {
        let nearby = self
            .gv80_bump_history
            .iter()
            .filter(|&&past| (past - target).abs() <= GV80_FRC5_BUMP_BURST_HALF_WINDOW)
            .count();
        nearby >= GV80_FRC5_BUMP_BURST_COUNT
    }

    pub fn gv80_record_bump_target(&mut self, target: f64) {
        let min_keep = self.total_distance - GV80_BUMP_HISTORY_KEEP;
        self.gv80_bump_history.retain(|&past| past >= min_keep);
        self.gv80_bump_history.push(target);
        if self.gv80_bump_history.len() > 32 {
            let excess = self.gv80_bump_history.len() - 32;
            self.gv80_bump_history.drain(..excess);
        }
    }

    pub fn gv80_bump_event_allowed(
        &self,
        event: &Event,
        v_ego: f64,
        on_controlled_access: bool,
        speed_limit: f64,
    ) -> bool {
        if self.gv80_bump_output_allowed() {
            return true;
        }
        if on_controlled_access || !matches!(self.gv80_current_road_class(), Some(4 | 5)) {
            return false;
        }
        if !(0.0 < speed_limit && speed_limit < GV80_FRC5_BUMP_MAX_SPEED_LIMIT) {
            return false;
        }
        if v_ego > GV80_FRC5_BUMP_MAX_SPEED {
            return false;
        }
        !self.gv80_bump_burst(event.target)
    }

    pub(super) fn gv80_record_motion(&mut self, input: &Input<'_>) {
        if self.gv80_steer_history.len() == GV80_RESET_STEER_WINDOW_FRAMES {
            self.gv80_steer_history.pop_front();
        }
        self.gv80_steer_history
            .push_back(input.steering_angle_deg.abs());
        if !self.gv80_navi {
            return;
        }
        // Signed yaw estimate over the same 3-second window at 100 Hz.
        let yaw_step = if input.v_ego > 0.3 {
            let wheel_rad = (input.steering_angle_deg / self.gv80_steer_ratio).to_radians();
            (input.v_ego * wheel_rad.tan() / self.gv80_wheelbase * 0.01).to_degrees()
        } else {
            0.
        };
        if self.gv80_yaw_deltas.len() == GV80_RESET_STEER_WINDOW_FRAMES {
            self.gv80_yaw_deltas.pop_front();
        }
        self.gv80_yaw_deltas.push_back(yaw_step);
    }

    fn gv80_max_abs_steer(&self) -> f64 {
        self.gv80_steer_history
            .iter()
            .copied()
            .fold(0.0_f64, f64::max)
    }

    fn gv80_prune_turns_on_reset(&mut self, road_class: u8) {
        let steer = self.gv80_max_abs_steer();
        let turned = steer >= GV80_RESET_HARD_STEER_DEG
            || (steer >= GV80_RESET_TURN_STEER_DEG
                && (self.gv80_yaw_deltas.is_empty()
                    || self.gv80_yaw_deltas.iter().sum::<f64>().abs() >= GV80_RESET_YAW_DELTA_DEG));
        let major_road_entry = (1..=4).contains(&road_class);
        // A straight resync keeps the exit; only a finished turn or a passed on-ramp drops it.
        if turned {
            self.gv80_forks.clear();
        } else if major_road_entry {
            self.gv80_forks.retain(|ev| !ev.city_onramp);
        }
        if turned || major_road_entry {
            self.gv80_tbt_turns.clear();
            self.gv80_tollgate_target = None;
        }
    }

    pub fn gv80_prune_bumps_on_reset(&mut self, road_class_4b4: u8) {
        let max_abs_steer = self.gv80_max_abs_steer();
        let major_road_entry = (1..=4).contains(&road_class_4b4);
        if max_abs_steer < GV80_RESET_TURN_STEER_DEG && !major_road_entry {
            return;
        }
        let mut keep_ids = Vec::new();
        let mut last_kept_target: Option<f64> = None;
        for event in &self.events {
            if event.kind != EventType::Bump {
                continue;
            }
            let dist = event.target - self.total_distance;
            if dist <= GV80_BUMP_RESET_KEEP_DISTANCE {
                keep_ids.push(event.id);
                last_kept_target = Some(event.target);
            } else if last_kept_target.is_some_and(|prev| {
                event.target - prev <= GV80_BUMP_PAIR_CHAIN_GAP && dist <= GV80_BUMP_PAIR_MAX_KEEP
            }) {
                keep_ids.push(event.id);
                last_kept_target = Some(event.target);
            }
        }
        self.events
            .retain(|event| event.kind != EventType::Bump || keep_ids.contains(&event.id));
    }

    /// Recover earlier `0x4B5` diverge (`0x49`) / merge (`0x01`) branch frames in the
    /// same uninterrupted route (`carstate.py:1800-1813`).
    pub fn gv80_branch_frames(
        &self,
        batch: &[(u64, [u8; 8])],
        previous_ts: u64,
        latest_ts: u64,
        path: u8,
        guidance: bool,
    ) -> Vec<(u64, [u8; 8])> {
        let after = previous_ts.max(self.route_reset_timestamp);
        let mut frames = Vec::new();
        for &(ts, raw) in batch {
            let header = u32::from_le_bytes([raw[0], raw[1], raw[2], 0]);
            if !(ts > after && ts <= latest_ts)
                || ((header >> 13) & 0x3f) as u8 != path
                || ((raw[4] & SEGMENT_4B5_ACTIVE_MASK) != 0) != guidance
                || (raw[4] & 0x07) == 7
            {
                frames.clear();
            } else if matches!(
                u32::from(raw[3]),
                super::curve::STUB_EXIT_BRANCH_TYPE | super::curve::STUB_MERGE_BRANCH_TYPE
            ) {
                frames.push((ts, raw));
            }
        }
        frames
    }

    pub fn gv80_add_tbt_turn(&mut self, turn_type: i8, offset_m: f64, turn_angle: f64) {
        let target = self.total_distance + offset_m;
        for ev in &mut self.gv80_tbt_turns {
            let delta = (ev.target - target).abs();
            if delta < 15.0 {
                if ev.turn_type != turn_type {
                    ev.invalid = true;
                } else {
                    ev.angle = turn_angle;
                    if offset_m <= GV80_TURN_REANCHOR_MAX_OFFSET && ev.min_offset > offset_m {
                        ev.target = target;
                        ev.min_offset = offset_m;
                    }
                }
                return;
            }
            // Correct odometer drift when the same distant turn is repeated nearby.
            if ev.turn_type == turn_type
                && !ev.invalid
                && offset_m <= GV80_TURN_REANCHOR_MAX_OFFSET
                && delta <= GV80_TURN_REANCHOR_TOLERANCE
                && ev.min_offset - offset_m >= GV80_TURN_REANCHOR_MIN_GAIN
            {
                ev.target = target;
                ev.angle = turn_angle;
                ev.min_offset = offset_m;
                return;
            }
        }
        let mut invalid = false;
        for ev in &mut self.gv80_tbt_turns {
            if (ev.target - target).abs() < 60.0
                && (ev.angle + turn_angle).abs() > GV80_TBT_TURN_MAX_ANGLE
            {
                ev.invalid = true;
                invalid = true;
            }
        }
        self.gv80_tbt_turns.push(Gv80TbtTurn {
            target,
            turn_type,
            angle: turn_angle,
            min_offset: offset_m,
            invalid,
        });
        self.gv80_tbt_turns
            .sort_by(|a, b| a.target.total_cmp(&b.target));
        self.gv80_tbt_turns.truncate(super::curve::MAX_JUNCTIONS);
    }

    fn gv80_match_main_stub(&self, ts: u64, path: u8, offset: f64) -> Option<Gv80MainStub> {
        let target = self.total_distance + offset;
        let matches: Vec<_> = self
            .gv80_main_stubs
            .iter()
            .copied()
            .filter(|m| {
                m.path == path
                    && m.ts > self.route_reset_timestamp
                    && ts
                        .checked_sub(m.ts)
                        .is_some_and(|age| age <= GV80_FORK_PAIR_MAX_GAP_NS)
                    && ((m.offset - offset).abs() <= GV80_FORK_PAIR_MAX_OFFSET_DIFF
                        || (m.target - target).abs() <= GV80_FORK_PAIR_MAX_OFFSET_DIFF)
            })
            .collect();
        // After a reroute the same node can come back a few metres off.
        matches
            .iter()
            .copied()
            .filter(|m| {
                !matches.iter().any(|n| {
                    n.ts > m.ts && (n.target - m.target).abs() <= GV80_MAIN_STUB_SAME_NODE_M
                })
            })
            .min_by(|a, b| {
                (a.offset - offset)
                    .abs()
                    .total_cmp(&(b.offset - offset).abs())
                    .then(b.ts.cmp(&a.ts))
            })
    }

    fn gv80_add_fork(&mut self, fork_type: i8, offset: f64, city_onramp: bool) {
        let target = self.total_distance + offset;
        if let Some(ev) = self
            .gv80_forks
            .iter_mut()
            .find(|ev| (ev.target - target).abs() <= GV80_TURN_REANCHOR_TOLERANCE)
        {
            ev.fork_type = fork_type;
            ev.city_onramp = city_onramp;
            if offset <= ev.min_offset || offset <= GV80_TURN_REANCHOR_MAX_OFFSET {
                ev.target = target;
                ev.min_offset = ev.min_offset.min(offset);
            }
            return;
        }
        self.gv80_forks.push(Gv80Fork {
            target,
            fork_type,
            min_offset: offset,
            city_onramp,
        });
        self.gv80_forks
            .sort_by(|a, b| a.target.total_cmp(&b.target));
        self.gv80_forks.truncate(super::curve::MAX_JUNCTIONS);
    }

    fn gv80_remove_fork_near(&mut self, offset: f64) {
        let target = self.total_distance + offset;
        self.gv80_forks
            .retain(|ev| (ev.target - target).abs() > GV80_TURN_REANCHOR_TOLERANCE);
    }

    /// Consume `0x4B5` frames. Sub-path 0 (`0xA9`) is the selected path: it queues intersection
    /// turns and is kept for pairing. Sub-path 1 (`0x49`) is the branch not taken: when the
    /// selected path at the same node is a ramp, the pair confirms a fork and its side.
    pub fn gv80_consume_tbt_turn_frames(
        &mut self,
        batch: &[(u64, [u8; 8])],
        previous_ts: u64,
        latest_ts: u64,
        path: u8,
        link_class: u8,
        hda_fresh: bool,
    ) {
        if self.route_path.is_some_and(|p| p != path) {
            self.gv80_tbt_turns.clear();
            self.gv80_forks.clear();
            self.gv80_main_stubs.clear();
            self.gv80_tollgate_target = None;
        }
        let turn_range = GV80_TBT_TURN_MIN_ANGLE..=GV80_TBT_TURN_MAX_ANGLE;
        let on_city_road = hda_fresh && !matches!(link_class, 1 | 2);
        let after = previous_ts.max(self.route_reset_timestamp);
        for &(ts, raw) in batch {
            if !(ts > after && ts <= latest_ts) {
                continue;
            }
            let header = u32::from_le_bytes([raw[0], raw[1], raw[2], 0]);
            if ((header >> 13) & 0x3f) as u8 == path
                && (raw[4] & 0x07) != 7
                && (raw[4] & SEGMENT_4B5_ACTIVE_MASK) == 0
            {
                // Guidance went off inside the batch: earlier frames belong to the old route.
                self.gv80_main_stubs.clear();
            }
            let offset = f64::from(header & 0x1fff);
            if ((header >> 13) & 0x3f) as u8 != path
                || (raw[4] & 0x07) == 7
                || (raw[4] & SEGMENT_4B5_ACTIVE_MASK) == 0
                || offset == 0.0
                || offset > super::curve::JUNCTION_MAX_DISTANCE
            {
                continue;
            }
            let angle = f64::from(raw[5] as i8) * 1.40625;
            match ((header >> 21) & 0x07, raw[3]) {
                (0, GV80_TBT_TURN_TYPE) => {
                    self.gv80_main_stubs.push_back(Gv80MainStub {
                        ts,
                        path,
                        offset,
                        target: self.total_distance + offset,
                        angle,
                        // Form of way: 5/10/11 are ramps and connectors, 2 is the mainline.
                        ramp: matches!(raw[6] & 0x0f, 5 | 10 | 11),
                        city: on_city_road,
                    });
                    self.gv80_main_stubs.retain(|m| {
                        ts.checked_sub(m.ts)
                            .is_some_and(|age| age <= GV80_FORK_PAIR_MAX_GAP_NS)
                    });
                    if self.gv80_main_stubs.len() > 16 {
                        self.gv80_main_stubs.pop_front();
                    }
                    if turn_range.contains(&angle.abs()) {
                        self.gv80_add_tbt_turn(if angle < 0.0 { 1 } else { 2 }, offset, angle);
                    }
                }
                (1, kind) if u32::from(kind) == super::curve::STUB_EXIT_BRANCH_TYPE => {
                    let Some(main) = self.gv80_match_main_stub(ts, path, offset) else {
                        continue;
                    };
                    if !main.ramp {
                        // The route stays on the mainline here, so this exit is passed.
                        self.gv80_remove_fork_near(offset);
                        continue;
                    }
                    let delta = main.angle - angle;
                    if delta.abs() >= GV80_FORK_MIN_DELTA_ANGLE {
                        // An on-ramp seen from the city stays one when its pair arrives on the freeway.
                        let city = on_city_road || main.city;
                        // An intersection turn into an on-ramp stays a turn.
                        if city && turn_range.contains(&main.angle.abs()) {
                            self.gv80_remove_fork_near(offset);
                            continue;
                        }
                        self.gv80_add_fork(if delta > 0.0 { 4 } else { 3 }, offset, city);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn gv80_update_lane_horizon(&mut self, target_dist: f64, lanes: u8) {
        if !(1..=6).contains(&lanes) {
            return;
        }
        if let Some(entry) = self
            .gv80_lane_horizon
            .iter_mut()
            .find(|(dist, _)| (*dist - target_dist).abs() <= 15.0)
        {
            *entry = (target_dist, lanes);
        } else {
            self.gv80_lane_horizon.push((target_dist, lanes));
            self.gv80_lane_horizon.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        let cutoff = self.total_distance + 5.0;
        let last_passed = self
            .gv80_lane_horizon
            .iter()
            .copied()
            .rfind(|&(dist, _)| dist <= cutoff);
        let mut next = Vec::with_capacity(17);
        if let Some(item) = last_passed {
            next.push(item);
        }
        next.extend(
            self.gv80_lane_horizon
                .iter()
                .copied()
                .filter(|&(dist, _)| dist > cutoff)
                .take(16),
        );
        self.gv80_lane_horizon = next;
    }

    pub fn gv80_current_road_lanes(&self) -> u8 {
        let cutoff = self.total_distance + 5.0;
        let Some((latest_dist, latest_lanes)) = self
            .gv80_lane_horizon
            .iter()
            .copied()
            .rfind(|&(dist, _)| dist <= cutoff)
        else {
            return 0;
        };
        if self.total_distance - latest_dist > GV80_LANE_HORIZON_MAX_AGE {
            return 0;
        }
        latest_lanes
    }

    /// Update GV80 `0x4A3` `TollExist` fixed 40 m target + 500 m cooldown (`carstate.py:1884-1921`).
    /// Returns the remaining distance (0..=1000 m) to emit as `vehicleNaviTurnInfo = 6` if valid.
    pub fn gv80_update_tollgate(&mut self, hda: Option<&Values>, hda_fresh: bool) -> Option<f64> {
        if !self.gv80_navi {
            return None;
        }
        if hda_fresh && hda.is_some_and(|v| value_i64(v, "TollExist", 0) > 0) {
            if self
                .gv80_toll_cooldown_until
                .is_none_or(|until| self.total_distance >= until)
            {
                let near_tg = self.total_distance + 40.0;
                self.gv80_tollgate_target = Some(
                    self.gv80_tollgate_target
                        .map_or(near_tg, |target| target.min(near_tg)),
                );
            }
        }
        if self
            .gv80_tollgate_target
            .is_some_and(|target| target < self.total_distance - 15.0)
        {
            self.gv80_tollgate_target = None;
            self.gv80_toll_cooldown_until = Some(self.total_distance + GV80_TOLL_EXIST_COOLDOWN);
        }
        self.gv80_tollgate_target
            .map(|target| target - self.total_distance)
            .filter(|&dist| (0.0..=1000.0).contains(&dist))
    }

    /// Nearest fork confirmed by a `0x4B5` pair. Expires passed forks, and on-ramps once the
    /// car is on the freeway.
    fn gv80_confirmed_fork(&mut self, link_class: u8, hda_fresh: bool) -> Option<(f64, i8)> {
        let on_freeway = hda_fresh && matches!(link_class, 1 | 2);
        let distance = self.total_distance;
        self.gv80_forks
            .retain(|ev| ev.target >= distance && !(on_freeway && ev.city_onramp));
        if self.route_state != 1 || !self.curve.route_active || !hda_fresh || link_class > 2 {
            return None;
        }
        self.gv80_forks
            .iter()
            .filter(|ev| {
                ev.target - distance <= GV80_TURN_MAX_DISTANCE && (on_freeway || ev.city_onramp)
            })
            .map(|ev| (ev.target, ev.fork_type))
            .min_by(|a, b| a.0.total_cmp(&b.0))
    }

    /// Port of `carstate.py:_update_gv80_navi_match_output` (lanes, tollgate, `0x4B5` `0xA9` TBT).
    pub fn gv80_navi_match_output(
        &mut self,
        hda: Option<&Values>,
        hda_fresh: bool,
        link_class: u8,
        explicit_turn_present: bool,
    ) -> Gv80MatchOutput {
        if !self.gv80_navi {
            return Gv80MatchOutput::default();
        }
        self.gv80_tbt_turns
            .retain(|ev| ev.target >= self.total_distance);
        let tg_dist = self.gv80_update_tollgate(hda, hda_fresh);
        let mapped_lanes = self.gv80_current_road_lanes();
        if explicit_turn_present {
            return Gv80MatchOutput {
                mapped_lanes,
                turn: None,
            };
        }
        let fork = self.gv80_confirmed_fork(link_class, hda_fresh);
        let best_turn = if self.route_state == 1 && hda_fresh {
            self.gv80_tbt_turns
                .iter()
                .filter(|ev| {
                    link_class != 1
                        && !ev.invalid
                        && ev.target - self.total_distance <= GV80_TURN_MAX_DISTANCE
                })
                .map(|ev| (ev.target, ev.turn_type))
                .chain(fork)
                .min_by(|a, b| a.0.total_cmp(&b.0))
        } else {
            None
        };
        let turn = if let Some(tg) = tg_dist
            .filter(|&d| best_turn.is_none_or(|(target, _)| d < target - self.total_distance))
        {
            Some((6, tg.max(0.0), None))
        } else {
            best_turn.map(|(target, kind)| (kind, (target - self.total_distance).max(0.0), Some(1)))
        };
        Gv80MatchOutput { mapped_lanes, turn }
    }

    /// Consume `0x4DE` position, `0x4B5` segment, and `0x4B4` road-class horizon for
    /// non-EV4/PV5 CAN-FD head units (`carstate.py:3368-3506`).
    /// Returns `(position_4de_recent_valid, range_section_active_4de)`.
    pub(super) fn gv80_update_4de_4b5_4b4(
        &mut self,
        input: &Input<'_>,
        link_class: u8,
        hda_fresh: bool,
    ) -> Result<(bool, bool), Error> {
        if self.wrapped || self.ev4 {
            return Ok((false, false));
        }

        let mut position_4de_recent_valid = false;
        let mut range_section_active_4de = false;
        if input.position_4de_size == 8 {
            if let Some(pos_4de) = input.position_4de {
                let ts_4de = input.position_4de_timestamp;
                if ts_4de > 0 {
                    let off_4de = value_i64(pos_4de, "POS_OFFSET", POSITION_INVALID_OFFSET);
                    let path_4de = value_i64(pos_4de, "POS_PATH_INDEX", 0);
                    let avg_4de =
                        value_i64(pos_4de, "POS_RANGE_AVG_SPEED", POSITION_INVALID_AVG_SPEED);
                    let frame_valid = off_4de != POSITION_INVALID_OFFSET
                        && !matches!(path_4de, 0 | 63)
                        && avg_4de != POSITION_INVALID_AVG_SPEED;
                    let frame_sentinel = off_4de == POSITION_INVALID_OFFSET
                        && path_4de == 0
                        && avg_4de == POSITION_INVALID_AVG_SPEED;
                    if (frame_valid || frame_sentinel) && !self.segment_4b9_seen {
                        self.position_4de_seen = true;
                    }
                    let age_4de = i128::from(input.last_update) - i128::from(ts_4de);
                    if frame_valid && (0..=1_000_000_000).contains(&age_4de) {
                        position_4de_recent_valid = true;
                        range_section_active_4de =
                            0 < avg_4de && avg_4de < POSITION_INVALID_AVG_SPEED;
                    }
                }
            }
        }

        if !self.segment_4b9_seen && (input.segment_4b5_size == 8 || self.segment_4b5_seen) {
            let ts_4b5 = if input.segment_4b5_size == 8 {
                input.segment_4b5_timestamp
            } else {
                0
            };
            if let Some(seg_values) = input
                .segment_4b5
                .filter(|_| ts_4b5 > self.segment_4b5_timestamp)
            {
                let previous_4b5_timestamp = self.segment_4b5_timestamp;
                self.segment_4b5_timestamp = ts_4b5;
                let seg = Segment::decode(seg_values)?;
                let byte5 = seg_values
                    .get("BYTE_5")
                    .copied()
                    .unwrap_or(0.)
                    .to_u8()
                    .unwrap_or(0);
                let road_class_4b5 = byte5 & 0x07;
                if !matches!(seg.path, 0 | 63)
                    && i64::from(seg.offset) != POSITION_INVALID_OFFSET
                    && road_class_4b5 != 7
                {
                    self.segment_4b5_seen = true;
                }
                if self.segment_4b5_seen
                    && !matches!(seg.path, 0 | 63)
                    && i64::from(seg.offset) != POSITION_INVALID_OFFSET
                    && road_class_4b5 != 7
                {
                    self.gv80_update_road_horizon(
                        self.total_distance + f64::from(seg.offset),
                        road_class_4b5,
                    );
                    let guidance_active = (byte5 & SEGMENT_4B5_ACTIVE_MASK) != 0;
                    self.curve.apply_segment(
                        &Segment {
                            offset: seg.offset,
                            route: u8::from(guidance_active),
                            path: seg.path,
                            road: road_class_4b5,
                        },
                        ts_4b5,
                    );
                    if self.gv80_navi && guidance_active {
                        self.gv80_consume_tbt_turn_frames(
                            input.segment_4b5_batch,
                            previous_4b5_timestamp,
                            ts_4b5,
                            seg.path,
                            link_class,
                            hda_fresh,
                        );
                    }
                    // 0x4B5 carries STUB diverge (0x49) / merge (0x01) branch type in byte 3 and turn angle in byte 5.
                    let branch_frames = if self.gv80_navi {
                        self.gv80_branch_frames(
                            input.segment_4b5_batch,
                            previous_4b5_timestamp,
                            ts_4b5,
                            seg.path,
                            guidance_active,
                        )
                    } else if ts_4b5 > self.route_reset_timestamp {
                        input
                            .segment_4b5_raw
                            .map(|raw| (ts_4b5, raw))
                            .into_iter()
                            .collect()
                    } else {
                        Vec::new()
                    };
                    for (branch_ts, dat_4b5) in branch_frames {
                        let raw_4b5 = u64::from_le_bytes(dat_4b5);
                        let offset = (raw_4b5 & 0x1fff) as f64;
                        let path_index = ((raw_4b5 >> 13) & 0x3f) as u8;
                        let kind = match u32::from(dat_4b5[3]) {
                            super::curve::STUB_EXIT_BRANCH_TYPE => 1,
                            super::curve::STUB_MERGE_BRANCH_TYPE => 2,
                            _ => continue,
                        };
                        if !(0.0..=super::curve::JUNCTION_MAX_DISTANCE).contains(&offset)
                            || matches!(path_index, 0 | 63)
                        {
                            continue;
                        }
                        let mut turn_angle = f64::from(dat_4b5[5] as i8) * 1.40625;
                        if self.gv80_navi && kind == 1 {
                            // The exit side is relative to the selected path, not to the car.
                            if let Some(main) =
                                self.gv80_match_main_stub(branch_ts, path_index, offset)
                            {
                                turn_angle = if main.ramp {
                                    main.angle - turn_angle
                                } else {
                                    turn_angle - main.angle
                                };
                            }
                        }
                        let side = if turn_angle > 0.0 {
                            2
                        } else if turn_angle < 0.0 {
                            1
                        } else {
                            0
                        };
                        if self.curve.path_index.is_none_or(|p| p == path_index) {
                            self.curve.add_junction(
                                self.total_distance,
                                super::curve::DecodedJunction {
                                    offset,
                                    path_index,
                                    kind,
                                    length: 0.0,
                                    lane: 0,
                                    side,
                                    source: super::curve::JunctionSource::Stub,
                                },
                            );
                        }
                    }
                    if guidance_active {
                        self.segment_timestamp = ts_4b5;
                        let prev = (self.route_state, self.route_path);
                        self.route_state = 1;
                        self.route_path = Some(seg.path);
                        self.segment_4b5_active = true;
                        if self.mode >= 2 && prev.0 == 1 && prev.1 != self.route_path {
                            self.clear_route_filtered();
                        }
                    } else {
                        if self.segment_4b5_active {
                            self.route_reset_timestamp = ts_4b5;
                            self.route_state = 2;
                            self.route_path = None;
                            self.clear_events();
                            self.curve.clear();
                            self.clear_speed_zone();
                            self.clear_school();
                        }
                        self.segment_4b5_active = false;
                    }
                }
            } else if self.segment_4b5_active
                && i128::from(input.last_update) - i128::from(self.segment_timestamp)
                    > SEGMENT_4B5_TIMEOUT_NS
            {
                self.route_reset_timestamp = input.last_update;
                self.route_state = 2;
                self.route_path = None;
                self.segment_4b5_active = false;
                self.clear_events();
                self.curve.clear();
                self.clear_speed_zone();
                self.clear_school();
            }
        }

        if self.is_alt_legacy_navi_arch() {
            if let Some(pos_raw) = input.position_4b4_raw {
                if input.position_timestamp > self.gv80_horizon_timestamp {
                    self.gv80_horizon_timestamp = input.position_timestamp;
                    let raw = u64::from_le_bytes(pos_raw);
                    let path_index = ((raw >> 13) & 0x3f) as u8;
                    let road_class = pos_raw[3] & 0x07;
                    let lanes_4b4 = (pos_raw[4] >> 4) & 0x0f;
                    if path_index == 0 {
                        self.gv80_road_horizon = if road_class > 0 {
                            vec![(self.total_distance, road_class)]
                        } else {
                            Vec::new()
                        };
                        if self.gv80_navi {
                            self.gv80_prune_turns_on_reset(road_class);
                            self.gv80_lane_horizon = if (1..=6).contains(&lanes_4b4) {
                                vec![(self.total_distance, lanes_4b4)]
                            } else {
                                Vec::new()
                            };
                        }
                        self.gv80_prune_bumps_on_reset(road_class);
                        self.route_reset_timestamp = input.position_timestamp;
                        self.curve.clear();
                    } else if path_index == 8 {
                        let offset_4b4 = (raw & 0x1fff) as i64;
                        self.gv80_update_road_horizon(
                            self.total_distance + offset_4b4 as f64,
                            road_class,
                        );
                        if self.gv80_navi && offset_4b4 < POSITION_INVALID_OFFSET {
                            self.gv80_update_lane_horizon(
                                self.total_distance + offset_4b4 as f64,
                                lanes_4b4,
                            );
                        }
                        if !matches!(self.curve.route_state, 0 | 1) {
                            self.curve.apply_segment(
                                &Segment {
                                    offset: (raw & 0x1fff) as u16,
                                    route: 0,
                                    path: 8,
                                    road: road_class,
                                },
                                input.position_timestamp,
                            );
                        }
                    }
                }
            }
        }

        Ok((position_4de_recent_valid, range_section_active_4de))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brands::hyundai::{
        navigation::{Input, Navigation, Output},
        wire::values,
    };

    fn make_alt_nav(road_class: u8) -> Navigation {
        let mut nav = Navigation::with(false, false, 3., 1, false);
        nav.gv80_navi = true;
        nav.position_4de_seen = true;
        nav.gv80_road_horizon = vec![(0.0, road_class)];
        nav
    }

    fn bump_distance(nav: &mut Navigation, v_ego: f64, speed_limit: f64) -> f64 {
        let mut output = Output {
            speed_limit,
            ..Output::default()
        };
        let input = Input {
            last_update: 1_000_000_000,
            v_ego,
            ..Input::default()
        };
        nav.update_events(&input, &mut output, false).unwrap();
        output.bump_distance
    }

    #[test]
    fn gv80_frc45_bump_allows_low_speed_non_arterial_and_blocks_sl0_fast_sl60_frc3() {
        let mut nav = make_alt_nav(5);
        nav.add_event(EventType::Bump, 0.0, 6, 450);

        // FRC 5 with known limit 30 kph and v_ego 30 kph -> allowed.
        assert!((bump_distance(&mut nav, 30.0 / 3.6, 30.0) - 450.0).abs() < 1e-6);
        // Unknown speed limit (0) on FRC 5 -> blocked.
        assert_eq!(bump_distance(&mut nav, 30.0 / 3.6, 0.0), 0.0);
        // High speed (70 > 55 kph) on FRC 5 -> blocked.
        assert_eq!(bump_distance(&mut nav, 70.0 / 3.6, 30.0), 0.0);
        // Arterial speed limit (>= 60 kph) on FRC 5 -> blocked.
        assert_eq!(bump_distance(&mut nav, 30.0 / 3.6, 60.0), 0.0);

        // FRC 4 at 30 kph with 50 kph limit -> allowed.
        nav.gv80_road_horizon = vec![(0.0, 4)];
        assert!((bump_distance(&mut nav, 30.0 / 3.6, 50.0) - 450.0).abs() < 1e-6);

        // FRC 3 -> always blocked even at low speed and 30 kph limit.
        nav.gv80_road_horizon = vec![(0.0, 3)];
        assert_eq!(bump_distance(&mut nav, 30.0 / 3.6, 30.0), 0.0);
    }

    #[test]
    fn gv80_frc5_bump_burst_is_blocked_but_pair_is_kept_and_frc6_allows_burst() {
        let mut pair = make_alt_nav(5);
        for off in [60, 110] {
            pair.add_event(EventType::Bump, 0.0, 6, off);
        }
        assert!((bump_distance(&mut pair, 20.0 / 3.6, 50.0) - 60.0).abs() < 1e-6);

        let mut burst = make_alt_nav(5);
        for off in [60, 115, 170, 230, 290] {
            burst.add_event(EventType::Bump, 0.0, 6, off);
        }
        assert_eq!(bump_distance(&mut burst, 20.0 / 3.6, 50.0), 0.0);

        // Same dense burst on FRC 6 (residential / local street) is allowed.
        burst.gv80_road_horizon = vec![(0.0, 6)];
        assert!((bump_distance(&mut burst, 20.0 / 3.6, 50.0) - 60.0).abs() < 1e-6);
    }

    #[test]
    fn gv80_toll_exist_arms_40m_and_500m_cooldown_does_not_rearm_or_block_4b8() {
        let mut nav = make_alt_nav(1);
        let hda = values(&[("TollExist", 1.0)]);
        assert_eq!(nav.gv80_update_tollgate(Some(&hda), true), Some(40.0));

        // Passing > 15 m beyond target clears it and starts a 500 m cooldown (to 556.0 m).
        for dist in [56.0, 200.0, 400.0, 555.0] {
            nav.total_distance = dist;
            assert_eq!(
                nav.gv80_update_tollgate(Some(&hda), true),
                None,
                "dist={dist}"
            );
        }

        // After cooldown expires, TollExist arms 40 m again.
        nav.total_distance = 557.0;
        assert_eq!(nav.gv80_update_tollgate(Some(&hda), true), Some(40.0));

        // Cooldown must NOT block a real 0x4B8 kind=8 tollgate preview target.
        let mut nav2 = make_alt_nav(1);
        nav2.gv80_toll_cooldown_until = Some(1000.0);
        nav2.gv80_tollgate_target = Some(300.0);
        assert_eq!(nav2.gv80_update_tollgate(None, true), Some(300.0));
    }

    fn encode_4b5(
        offset: u16,
        path: u8,
        btype: u8,
        road_class: u8,
        guidance: bool,
        angle_deg: f64,
    ) -> [u8; 8] {
        let header = u32::from(offset & 0x1fff) | (u32::from(path & 0x3f) << 13);
        let hbytes = header.to_le_bytes();
        let byte5 = (road_class & 0x07) | if guidance { SEGMENT_4B5_ACTIVE_MASK } else { 0 };
        let raw_angle = ((angle_deg / 1.40625).round() as i8) as u8;
        [
            hbytes[0], hbytes[1], hbytes[2], btype, byte5, raw_angle, 0, 0,
        ]
    }

    fn bytes_values(raw: [u8; 8]) -> Values {
        (1..=8)
            .map(|i| (format!("BYTE_{i}").into(), f64::from(raw[i - 1])))
            .collect()
    }

    #[test]
    fn gv80_4b5_branch_batch_registers_diverge_junction_and_clears_on_route_interruption() {
        let mut nav = make_alt_nav(1);
        let hda = values(&[("LinkClass", 1.0), ("Frwinfo", 0.0)]);
        // Batch: diverge 0x49 at 300 m right (+45 deg) followed by regular 0xA9 segment at 400 m.
        let f1 = encode_4b5(300, 8, 0x49, 1, true, 45.0);
        let f2 = encode_4b5(400, 8, 0x00, 1, true, 0.0);
        let seg_vals = bytes_values(f2);
        let batch = [(1_000_000_000u64, f1), (1_010_000_000u64, f2)];
        let input = Input {
            hda: Some(&hda),
            hda_timestamp: 1_010_000_000,
            segment_4b5: Some(&seg_vals),
            segment_4b5_timestamp: 1_010_000_000,
            segment_4b5_size: 8,
            segment_4b5_raw: Some(f2),
            segment_4b5_batch: &batch,
            last_update: 1_010_000_000,
            ..Input::default()
        };
        let mut output = Output::default();
        nav.update_events(&input, &mut output, false).unwrap();
        let [junction] = &nav.curve.junctions[..] else {
            panic!("one junction");
        };
        assert_eq!((junction.kind, junction.side), (1, 2));
        assert!((junction.start - 300.0).abs() < 1e-6);

        // An interruption (path mismatch) mid-batch clears earlier branches.
        let mut nav2 = make_alt_nav(1);
        let f_bad = encode_4b5(350, 9, 0x00, 1, true, 0.0);
        let batch_interrupted = [
            (2_000_000_000u64, f1),
            (2_005_000_000u64, f_bad),
            (2_010_000_000u64, f2),
        ];
        let input2 = Input {
            hda: Some(&hda),
            hda_timestamp: 2_010_000_000,
            segment_4b5: Some(&seg_vals),
            segment_4b5_timestamp: 2_010_000_000,
            segment_4b5_size: 8,
            segment_4b5_raw: Some(f2),
            segment_4b5_batch: &batch_interrupted,
            last_update: 2_010_000_000,
            ..Input::default()
        };
        let mut out2 = Output::default();
        nav2.update_events(&input2, &mut out2, false).unwrap();
        assert!(nav2.curve.junctions.is_empty());
    }

    #[test]
    fn gv80_4b5_a9_tbt_turn_and_4b4_lane_horizon_follow_double_lock_and_expiry() {
        let mut nav = make_alt_nav(5);
        // Ignore gentle bends and U-turns even with active guidance.
        let f_small = encode_4b5(100, 8, GV80_TBT_TURN_TYPE, 5, true, 32.0);
        let f_uturn = encode_4b5(160, 8, GV80_TBT_TURN_TYPE, 5, true, 160.0);
        let f_left = encode_4b5(250, 8, GV80_TBT_TURN_TYPE, 5, true, -90.0);
        let seg_vals = bytes_values(f_left);
        let batch = [
            (1_000_000_000, f_small),
            (1_005_000_000, f_uturn),
            (1_010_000_000, f_left),
        ];
        // 0x4B4 path=8 offset=0 lanes=4 (upper nibble of byte 4 = 0x40), road_class=5
        let mut pos_4b4 = [0u8; 8];
        let h_pos = (8u32 << 13).to_le_bytes();
        pos_4b4[0..3].copy_from_slice(&h_pos[0..3]);
        pos_4b4[3] = 5;
        pos_4b4[4] = 4 << 4;
        let hda_city = values(&[("LinkClass", 5.0)]);
        let input = Input {
            hda: Some(&hda_city),
            hda_timestamp: 1_010_000_000,
            segment_4b5: Some(&seg_vals),
            segment_4b5_timestamp: 1_010_000_000,
            segment_4b5_size: 8,
            segment_4b5_raw: Some(f_left),
            segment_4b5_batch: &batch,
            position_4b4_raw: Some(pos_4b4),
            position_timestamp: 1_010_000_000,
            last_update: 1_010_000_000,
            ..Input::default()
        };
        let mut out = Output::default();
        nav.update_events(&input, &mut out, false).unwrap();

        // City road (link_class=5 > 1) + route_state=1 emits left turn (1) at 250 m with source=1 and 4 mapped lanes.
        let m = nav.gv80_navi_match_output(Some(&hda_city), true, 5, false);
        assert_eq!(m.mapped_lanes, 4);
        assert_eq!(m.turn, Some((1, 250.0, Some(1))));

        assert_eq!(
            nav.gv80_navi_match_output(None, true, 0, false).turn,
            m.turn
        );
        assert_eq!(nav.gv80_navi_match_output(None, false, 0, false).turn, None);

        // Highway mainline (link_class=1) suppresses intersection turn while preserving mapped lanes.
        let m_hwy = nav.gv80_navi_match_output(Some(&hda_city), true, 1, false);
        assert_eq!(m_hwy.mapped_lanes, 4);
        assert_eq!(m_hwy.turn, None);

        // Explicit 0x2A3 TBT prevents overwriting turn while still exposing mapped lanes.
        let m_exp = nav.gv80_navi_match_output(Some(&hda_city), true, 5, true);
        assert_eq!(m_exp.mapped_lanes, 4);
        assert_eq!(m_exp.turn, None);

        // Lane horizon expires after 15 km.
        nav.total_distance = GV80_LANE_HORIZON_MAX_AGE + 1.0;
        assert_eq!(nav.gv80_current_road_lanes(), 0);
    }

    /// Selected path (sub-path 0) and the untaken branch (sub-path 1) 4 m before it.
    fn pair(offset: u16, main: f64, fow: u8, branch: f64) -> [[u8; 8]; 2] {
        let mut selected = encode_4b5(offset, 8, GV80_TBT_TURN_TYPE, 1, true, main);
        selected[6] = 0x10 | fow;
        let mut untaken = encode_4b5(offset - 4, 8, 0x49, 1, true, branch);
        untaken[2] |= 1 << 5;
        untaken[6] = 0x22;
        [selected, untaken]
    }

    fn feed(nav: &mut Navigation, ts: u64, frames: [[u8; 8]; 2], link_class: u8) {
        let hda = values(&[("LinkClass", f64::from(link_class))]);
        let seg = bytes_values(frames[1]);
        let batch = [(ts - 1, frames[0]), (ts, frames[1])];
        let input = Input {
            hda: Some(&hda),
            hda_timestamp: ts,
            segment_4b5: Some(&seg),
            segment_4b5_timestamp: ts,
            segment_4b5_size: 8,
            segment_4b5_raw: Some(frames[1]),
            segment_4b5_batch: &batch,
            last_update: ts,
            ..Input::default()
        };
        nav.update_events(&input, &mut Output::default(), false)
            .unwrap();
    }

    fn turn(nav: &mut Navigation, link_class: u8) -> Option<(i8, f64, Option<u8>)> {
        nav.gv80_navi_match_output(None, true, link_class, false)
            .turn
    }

    #[test]
    fn gv80_pair_confirms_selected_ramp_side_and_ignores_passed_exits() {
        // Recorded shapes: mainline bend beside a right exit, right exit, left exit.
        for (main, fow, branch, expected, side) in [
            (-12.7, 2, 5.6, None, 2),
            (5.6, 5, -9.8, Some((4, 1993., Some(1))), 2),
            (-14.1, 5, 4.2, Some((3, 1993., Some(1))), 1),
            (4.2, 5, 1.4, None, 2),
        ] {
            let mut nav = make_alt_nav(1);
            feed(&mut nav, 1_000_000_000, pair(1997, main, fow, branch), 1);
            assert_eq!(turn(&mut nav, 1), expected, "main={main} fow={fow}");
            assert_eq!(nav.curve.junctions[0].side, side, "main={main} fow={fow}");
        }

        let mut nav = make_alt_nav(1);
        feed(&mut nav, 1_000_000_000, pair(800, -14.1, 5, 4.2), 1);
        let left = Some((3, 796., Some(1)));
        assert_eq!(turn(&mut nav, 2), left);
        assert_eq!(nav.gv80_navi_match_output(None, false, 1, false).turn, None);
        assert_eq!(nav.gv80_navi_match_output(None, true, 1, true).turn, None);
        assert_eq!(turn(&mut nav, 3), None);
        nav.curve.route_active = false;
        assert_eq!(turn(&mut nav, 1), None);
        nav.curve.route_active = true;
        nav.route_state = 0;
        assert_eq!(turn(&mut nav, 1), None);
        nav.route_state = 1;
        assert_eq!(turn(&mut nav, 1), left);

        // Rerouting to the mainline at the same node drops the queued exit.
        feed(&mut nav, 1_100_000_000, pair(800, 0., 2, 19.7), 1);
        assert_eq!(turn(&mut nav, 1), None);
    }

    #[test]
    fn gv80_reset_reroute_and_road_change_do_not_pair_with_old_frames() {
        let ts = 5_000_000_000u64;
        let active = || {
            let mut nav = make_alt_nav(1);
            nav.route_state = 1;
            nav.curve.route_active = true;
            nav
        };
        let consume = |nav: &mut Navigation, batch: &[(u64, [u8; 8])], link: u8| {
            let latest = batch.last().unwrap().0;
            nav.gv80_consume_tbt_turn_frames(batch, 0, latest, 8, link, true);
        };
        let [selected, untaken] = pair(300, 15.5, 5, -4.2);

        // A horizon reset or a guidance break between the two frames.
        let mut nav = active();
        consume(&mut nav, &[(ts, selected)], 1);
        nav.route_reset_timestamp = ts + 1;
        consume(&mut nav, &[(ts + 2, untaken)], 1);
        assert!(nav.gv80_forks.is_empty());
        let mut off = selected;
        off[4] &= !SEGMENT_4B5_ACTIVE_MASK;
        let mut nav = active();
        consume(
            &mut nav,
            &[(ts, selected), (ts + 1, off), (ts + 2, untaken)],
            1,
        );
        assert!(nav.gv80_forks.is_empty());

        // The rerouted pair arrives one metre off and stays on the mainline.
        let [mainline, exit] = pair(301, 0., 2, 19.7);
        let mut nav = active();
        consume(&mut nav, &[(ts, selected), (ts + 1, untaken)], 1);
        assert_eq!(nav.gv80_forks.len(), 1);
        consume(&mut nav, &[(ts + 2, mainline), (ts + 3, exit)], 1);
        assert!(nav.gv80_forks.is_empty());

        // An on-ramp whose pair completes after freeway entry is already passed.
        let mut nav = active();
        consume(&mut nav, &[(ts, selected)], 0);
        consume(&mut nav, &[(ts + 1, untaken)], 1);
        assert_eq!(turn(&mut nav, 1), None);

        // A queued on-ramp gives way to an intersection turn at the same node.
        let [corner, straight] = pair(300, 90., 5, 0.);
        let mut nav = active();
        consume(&mut nav, &[(ts, selected), (ts + 1, untaken)], 0);
        consume(&mut nav, &[(ts + 2, corner), (ts + 3, straight)], 0);
        assert_eq!(turn(&mut nav, 0), Some((2, 300., Some(1))));
    }

    #[test]
    fn gv80_junction_side_uses_the_selected_path_of_its_own_frame() {
        // A right exit, then the rerouted selected path at the same node in the same batch.
        let first = pair(300, 4.2, 5, -4.2);
        let second = pair(301, 0., 2, 0.);
        let ts = 5_000_000_000u64;
        let batch = [(ts, first[0]), (ts + 1, first[1]), (ts + 2, second[0])];
        let hda = values(&[("LinkClass", 1.)]);
        let seg = bytes_values(second[0]);
        let mut nav = make_alt_nav(1);
        let input = Input {
            hda: Some(&hda),
            hda_timestamp: ts + 2,
            segment_4b5: Some(&seg),
            segment_4b5_timestamp: ts + 2,
            segment_4b5_size: 8,
            segment_4b5_raw: Some(second[0]),
            segment_4b5_batch: &batch,
            last_update: ts + 2,
            ..Input::default()
        };
        nav.update_events(&input, &mut Output::default(), false)
            .unwrap();
        assert_eq!(nav.curve.junctions[0].side, 2);
    }

    #[test]
    fn gv80_branch_needs_a_recent_selected_path_frame_at_the_same_node() {
        let [selected, untaken] = pair(600, 15.5, 5, -4.2);
        for (gap, offset, confirmed) in [
            (GV80_FORK_PAIR_MAX_GAP_NS, 600, true),
            (GV80_FORK_PAIR_MAX_GAP_NS + 1, 600, false),
            (1, 640, false),
        ] {
            let mut nav = make_alt_nav(1);
            let mut selected = selected;
            selected[..2].copy_from_slice(&(offset | 8u16 << 13).to_le_bytes());
            let ts = 5_000_000_000;
            nav.gv80_consume_tbt_turn_frames(
                &[(ts - gap, selected), (ts, untaken)],
                0,
                ts,
                8,
                1,
                true,
            );
            assert_eq!(nav.gv80_forks.len(), usize::from(confirmed), "gap={gap}");
        }
    }

    #[test]
    fn gv80_fork_reanchors_survives_straight_reset_and_onramp_ends_on_freeway() {
        let mut nav = make_alt_nav(1);
        feed(&mut nav, 1_000_000_000, pair(1997, 15.5, 5, -4.2), 1);
        nav.total_distance = 790.;
        feed(&mut nav, 1_100_000_000, pair(1205, 15.5, 5, -4.2), 1);
        assert_eq!(turn(&mut nav, 1), Some((4, 1201., Some(1))));
        nav.gv80_steer_history.extend([1.5, 3.]);
        nav.gv80_prune_turns_on_reset(2);
        assert_eq!(turn(&mut nav, 1), Some((4, 1201., Some(1))));
        nav.gv80_steer_history.push_back(95.);
        nav.gv80_prune_turns_on_reset(2);
        assert_eq!(turn(&mut nav, 1), None);

        let mut city = make_alt_nav(5);
        feed(&mut city, 1_000_000_000, pair(1997, 15.5, 5, -4.2), 0);
        assert_eq!(turn(&mut city, 0), Some((4, 1993., Some(1))));
        assert_eq!(turn(&mut city, 2), None);
        assert_eq!(turn(&mut city, 0), None);
    }

    #[test]
    fn gv80_city_intersection_turn_into_onramp_stays_a_turn() {
        for (angle, expected) in [(90., 2), (-90., 1)] {
            let mut nav = make_alt_nav(5);
            feed(&mut nav, 1_000_000_000, pair(300, angle, 5, 0.), 0);
            assert_eq!(turn(&mut nav, 0), Some((expected, 300., Some(1))));
        }
    }

    #[test]
    fn gv80_reanchors_long_range_turn_without_merging_conflicting_turns() {
        let mut nav = make_alt_nav(5);
        nav.route_state = 1;
        nav.gv80_add_tbt_turn(1, 1998., -90.);
        nav.total_distance = 1910.;
        nav.gv80_add_tbt_turn(1, 63., -92.);
        assert_eq!(nav.gv80_tbt_turns.len(), 1);
        assert_eq!(
            nav.gv80_navi_match_output(None, true, 0, false).turn,
            Some((1, 63., Some(1)))
        );
        nav.gv80_add_tbt_turn(2, 68., 90.);
        assert_eq!(nav.gv80_navi_match_output(None, true, 0, false).turn, None);
        nav.gv80_add_tbt_turn(1, 300., -90.);
        nav.gv80_add_tbt_turn(1, 340., -85.);
        assert_eq!(nav.gv80_navi_match_output(None, true, 0, false).turn, None);
    }

    #[test]
    fn gv80_reset_preserves_stopped_steering_but_clears_after_turn_or_major_road() {
        for (angle, speed, class, clear) in [
            (70., 0., 6, false),
            (70., 10., 6, true),
            (90., 0., 6, true),
            (5., 5., 6, false),
            (5., 5., 2, true),
        ] {
            let mut nav = make_alt_nav(6);
            nav.gv80_add_tbt_turn(1, 120., -90.);
            nav.gv80_tollgate_target = Some(300.);
            let motion = Input {
                steering_angle_deg: angle,
                v_ego: speed,
                ..Input::default()
            };
            for _ in 0..GV80_RESET_STEER_WINDOW_FRAMES {
                nav.gv80_record_motion(&motion);
            }
            let reset = Input {
                position_4b4_raw: Some([0, 0, 0, class, 0, 0, 0, 0]),
                position_timestamp: 1_000_000_000,
                last_update: 1_000_000_000,
                ..motion
            };
            nav.update_events(&reset, &mut Output::default(), false)
                .unwrap();
            assert_eq!(
                nav.gv80_tbt_turns.is_empty(),
                clear,
                "angle={angle} speed={speed}"
            );
            assert_eq!(nav.gv80_tollgate_target.is_none(), clear);
        }
    }
}
