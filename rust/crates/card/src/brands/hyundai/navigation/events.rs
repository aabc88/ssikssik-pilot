use super::{Ev4Section, EventType, Input, Navigation, Output, Profile};
use crate::brands::hyundai::{wire::Values, Error};

const EV4_NAVI_SECTION_ALERT: u8 = 0x10;
const EV4_SECTION_DISTANCE_SCALE: f64 = 20.0;
const EV4_SECTION_START_SYNC_MARGIN: f64 = 150.0;
const EV4_SECTION_START_CAM_APPROACH_MARGIN: f64 = 500.0;
const EV4_SECTION_START_CAM_CONFIRM_DIST: f64 = 150.0;
const EV4_SECTION_START_CAM_CONFIRM_NS: i128 = 15_000_000_000;
const EV4_SECTION_END_SNAP_MARGIN: f64 = 300.0;
const EV4_SECTION_END_SYNC_MARGIN: f64 = 250.0;
const EV4_SECTION_MIN_LENGTH_FOR_END_SNAP: f64 = 500.0;
const EV4_SECTION_LIMIT_MISMATCH_NS: i128 = 3_000_000_000;
const EV4_SECTION_ROUTE_EXIT_MARGIN_M: f64 = 200.0;
const EV4_DEFERRED_BUMP_APPROACH_M: f64 = 100.0;
const EV4_DEFERRED_BUMP_TURN_MARGIN_M: f64 = 20.0;
const EV4_DEFERRED_BUMP_TIMEOUT_NS: i128 = 240_000_000_000;
const EV4_DEFERRED_BUMP_ROUTE_TIMEOUT_NS: i128 = 90_000_000_000;
const VEHICLE_NAVI_SCHOOL_ZONE_EV4_RELEASE_NS: i128 = 8_000_000_000;
const VEHICLE_NAVI_MERGE_SECTION_WINDOW_M: f64 = 1000.0;
const VEHICLE_NAVI_MERGE_SECTION_WINDOW_NS: i128 = 60_000_000_000;
const VEHICLE_NAVI_START_CAM_MIN_APPROACH_M: f64 = 100.0;
const VEHICLE_NAVI_START_CAM_MIN_APPROACH_NS: i128 = 4_000_000_000;
const VEHICLE_NAVI_HDA_TIMEOUT_NS: i128 = 2_000_000_000;

fn value_i64(values: &Values, key: &str, default: i64) -> i64 {
    values.get(key).map_or(default, |v| v.trunc() as i64)
}

impl Navigation {
    pub fn decode_ev4_navi_section(values: &Values) -> Option<(f64, f64, f64, u8)> {
        if value_i64(values, "PROSHORT_PROFILE_TYPE", 31) != 16
            || value_i64(values, "PROSHORT_VALUE_0", 1023) != 0
        {
            return None;
        }
        let value_1 = value_i64(values, "PROSHORT_VALUE_1", 0);
        let speed_code = value_1 >> 5;
        let offset = value_i64(values, "PROSHORT_OFFSET", 8191);
        let length = value_i64(values, "PROSHORT_DISTANCE", 0) as f64 * EV4_SECTION_DISTANCE_SCALE;
        if (value_1 & 0x1f) != 0 || !(8..=31).contains(&speed_code) {
            return None;
        }
        if !(1..=2500).contains(&offset) || length <= 0.0 {
            return None;
        }
        let path = u8::try_from(value_i64(values, "PROSHORT_PATH_INDEX", 0)).ok()?;
        Some((offset as f64, length, ((speed_code - 1) * 5) as f64, path))
    }

    fn update_ev4_navi_status(&mut self, input: &Input<'_>, now_ns: u64) {
        self.ev4_navi_status = None;
        if !self.ev4 || !input.metric {
            return;
        }
        let age = i128::from(now_ns) - i128::from(input.status_timestamp);
        if input.status_timestamp > 0
            && !input.alt_timeout
            && input.status_size == 24
            && (0..=1_000_000_000).contains(&age)
        {
            if let Some(raw) = input.status_raw {
                self.ev4_navi_status = Some((raw[12], raw[10]));
            }
        }
    }

    fn update_merge_and_cam_state(
        &mut self,
        link_class: u8,
        hda_fresh: bool,
        cam_active: bool,
        cam_speed: f64,
        now_ns: u64,
    ) {
        if hda_fresh {
            if let Some(prev_lc) = self.prev_link_class {
                if prev_lc != link_class {
                    let ramp_to_main = matches!(prev_lc, 2 | 3) && !matches!(link_class, 2 | 3);
                    let non_freeway_to_freeway = matches!(prev_lc, 0 | 4 | 5) && link_class == 1;
                    if ramp_to_main || non_freeway_to_freeway {
                        self.merge_pending = true;
                        self.merge_distance = self.total_distance;
                        self.merge_nanos = now_ns;
                        self.last_cam_pass_dist = None;
                        self.last_cam_pass_speed = 0.0;
                        self.last_cam_pass_nanos = 0;
                        if cam_active {
                            self.cam_warn_start_dist = self.total_distance;
                            self.cam_warn_start_nanos = now_ns;
                        }
                    }
                }
            }
            self.prev_link_class = Some(link_class);
        }

        if self.merge_pending {
            let dist_since_merge = self.total_distance - self.merge_distance;
            let ns_since_merge = if now_ns > 0 && self.merge_nanos > 0 {
                i128::from(now_ns) - i128::from(self.merge_nanos)
            } else {
                0
            };
            if dist_since_merge > VEHICLE_NAVI_MERGE_SECTION_WINDOW_M
                || ns_since_merge > VEHICLE_NAVI_MERGE_SECTION_WINDOW_NS
            {
                self.merge_pending = false;
            }
        }

        let prev_cam_active = self.cam_warn_active;
        let prev_cam_speed = self.cam_warn_speed;
        if cam_active {
            if !prev_cam_active
                || (cam_speed > 0.0
                    && prev_cam_speed > 0.0
                    && (cam_speed - prev_cam_speed).abs() >= 1.0)
            {
                self.cam_warn_start_dist = self.total_distance;
                self.cam_warn_start_nanos = now_ns;
            }
            self.cam_warn_active = true;
            if cam_speed > 0.0 {
                self.cam_warn_speed = cam_speed;
            }
        } else if prev_cam_active {
            self.last_cam_pass_dist = Some(self.total_distance);
            self.last_cam_pass_speed = prev_cam_speed;
            self.last_cam_pass_nanos = now_ns;
            self.cam_warn_active = false;
            self.cam_warn_speed = 0.0;
            if self.merge_pending {
                self.merge_pending = false;
            }
        }
    }

    fn start_cam_passed_recently(&self, section_speed: f64, now_ns: u64) -> bool {
        let Some(last_dist) = self.last_cam_pass_dist else {
            return false;
        };
        let dist_since = self.total_distance - last_dist;
        if !(0.0..=EV4_SECTION_START_CAM_CONFIRM_DIST).contains(&dist_since) {
            return false;
        }
        if now_ns > 0 && self.last_cam_pass_nanos > 0 {
            let dt = i128::from(now_ns) - i128::from(self.last_cam_pass_nanos);
            if !(0..=EV4_SECTION_START_CAM_CONFIRM_NS).contains(&dt) {
                return false;
            }
        }
        self.last_cam_pass_speed <= 0.0
            || section_speed <= 0.0
            || (self.last_cam_pass_speed - section_speed).abs() < 1.0
    }

    fn start_cam_approached(&self, section_speed: f64, now_ns: u64) -> bool {
        if self.start_cam_passed_recently(section_speed, now_ns) {
            return true;
        }
        if !self.cam_warn_active {
            return false;
        }
        if self.cam_warn_speed > 0.0
            && section_speed > 0.0
            && (self.cam_warn_speed - section_speed).abs() >= 1.0
        {
            return false;
        }
        let warn_dist = self.total_distance - self.cam_warn_start_dist;
        let warn_ns = if now_ns > 0 && self.cam_warn_start_nanos > 0 {
            i128::from(now_ns) - i128::from(self.cam_warn_start_nanos)
        } else {
            0
        };
        warn_dist >= VEHICLE_NAVI_START_CAM_MIN_APPROACH_M
            || warn_ns >= VEHICLE_NAVI_START_CAM_MIN_APPROACH_NS
    }

    fn recent_merge_without_start_cam(&self, section_speed: f64, now_ns: u64) -> bool {
        self.merge_pending && !self.start_cam_approached(section_speed, now_ns)
    }

    fn finish_ev4_navi_section(&mut self) {
        let finished_speed = self.ev4_section.as_ref().map_or(0.0, |sec| sec.speed);
        self.ev4_section = self.ev4_next_section.take();
        self.ev4_section_mismatch_nanos = None;
        if finished_speed > 0.0
            && self.speed_zone_active
            && self.speed_zone_uses_navi_status
            && (self.speed_zone_speed - finished_speed).abs() < 1.0
        {
            self.clear_speed_zone();
        }
    }

    fn latch_ev4_navi_section(&mut self, section: (f64, f64, f64, u8)) {
        let (offset, length, speed, _) = section;
        let start = self.total_distance + offset;
        let same_pending = self.ev4_section.as_ref().is_some_and(|sec| {
            !sec.entered && sec.speed == speed && (sec.start - start).abs() <= 200.0
        });
        let cam_now_matching = self.ev4_map_cam_active
            && (self.ev4_map_cam_speed == 0.0 || (self.ev4_map_cam_speed - speed).abs() < 1.0);
        let candidate = Ev4Section {
            start,
            end: start + length,
            speed,
            entered: false,
            end_snapped: false,
            start_cam_seen: (if same_pending {
                self.ev4_section.as_ref().is_some_and(|s| s.start_cam_seen)
            } else {
                false
            }) || cam_now_matching,
            hda_seen_before_start: same_pending
                && self
                    .ev4_section
                    .as_ref()
                    .is_some_and(|s| s.hda_seen_before_start),
        };
        if self.ev4_section.as_ref().is_some_and(|sec| {
            (sec.entered || self.total_distance >= sec.start) && start > sec.end - 100.0
        }) {
            self.ev4_next_section = Some(candidate);
        } else {
            self.ev4_section = Some(candidate);
            self.ev4_next_section = None;
            self.ev4_section_mismatch_nanos = None;
        }
    }

    fn update_ev4_navi_section(
        &mut self,
        output: &Output,
        speed_limit_cam: bool,
        hda_fresh: bool,
        hda_road_limit: f64,
        hda_map_cam: bool,
        now_ns: u64,
    ) -> bool {
        if !self.ev4 {
            return false;
        }
        let mut hda_cam_active = speed_limit_cam;
        let mut hda_cam_speed = output.speed_limit;
        if hda_fresh && !hda_cam_active && hda_map_cam {
            hda_cam_active = true;
            if hda_cam_speed <= 0.0 {
                hda_cam_speed = hda_road_limit;
            }
        }
        let map_cam_falling = self.ev4_map_cam_active && !hda_cam_active;
        let prev_cam_speed = self.ev4_map_cam_speed;
        self.ev4_map_cam_active = hda_cam_active;
        if hda_cam_active && hda_cam_speed > 0.0 {
            self.ev4_map_cam_speed = hda_cam_speed;
        } else if !hda_cam_active {
            self.ev4_map_cam_speed = 0.0;
        }

        if self.ev4_section.is_none() {
            return false;
        }
        if self.mode == 0 {
            self.ev4_section = None;
            self.ev4_next_section = None;
            self.ev4_section_mismatch_nanos = None;
            return false;
        }
        while self
            .ev4_section
            .as_ref()
            .is_some_and(|sec| self.total_distance >= sec.end)
        {
            self.finish_ev4_navi_section();
        }
        let Some(mut sec) = self.ev4_section.clone() else {
            return false;
        };

        if !sec.entered {
            if hda_fresh
                && sec.start - EV4_SECTION_START_CAM_APPROACH_MARGIN <= self.total_distance
                && self.total_distance < sec.start
            {
                sec.hda_seen_before_start = true;
            }
            if hda_cam_active && (hda_cam_speed == 0.0 || (hda_cam_speed - sec.speed).abs() < 1.0) {
                sec.start_cam_seen = true;
            }
        }

        if map_cam_falling && (prev_cam_speed == 0.0 || (prev_cam_speed - sec.speed).abs() < 1.0) {
            if (sec.entered || self.total_distance >= sec.start)
                && (self.total_distance - sec.end).abs() <= EV4_SECTION_END_SYNC_MARGIN
            {
                self.ev4_section = Some(sec);
                self.finish_ev4_navi_section();
                let Some(next_sec) = self.ev4_section.clone() else {
                    return false;
                };
                sec = next_sec;
            } else if !sec.entered
                && (self.total_distance - sec.start).abs() <= EV4_SECTION_START_SYNC_MARGIN
            {
                let delta = self.total_distance - sec.start;
                sec.start = self.total_distance;
                sec.start_cam_seen = true;
                sec.entered = true;
                if !sec.end_snapped {
                    sec.end += delta;
                }
            }
        }

        if self.total_distance < sec.start {
            self.ev4_section = Some(sec);
            return false;
        }
        if !sec.entered {
            if (sec.hda_seen_before_start && !sec.start_cam_seen)
                || (!sec.start_cam_seen && self.recent_merge_without_start_cam(sec.speed, now_ns))
            {
                let past_sync = self.total_distance >= sec.start + EV4_SECTION_START_SYNC_MARGIN;
                self.ev4_section = Some(sec);
                if past_sync {
                    self.finish_ev4_navi_section();
                }
                return false;
            }
        }
        sec.entered = true;
        let status_limit = self.ev4_navi_status.map_or(0.0, |(lim, _)| f64::from(lim));
        let limit = if status_limit > 0.0 {
            status_limit
        } else {
            hda_road_limit
        };
        if limit > 0.0 && (limit - sec.speed).abs() >= 1.0 {
            self.ev4_section = Some(sec);
            match self.ev4_section_mismatch_nanos {
                None => self.ev4_section_mismatch_nanos = Some(now_ns),
                Some(since)
                    if i128::from(now_ns) - i128::from(since) >= EV4_SECTION_LIMIT_MISMATCH_NS =>
                {
                    self.finish_ev4_navi_section();
                }
                _ => {}
            }
            return false;
        }
        self.ev4_section = Some(sec);
        self.ev4_section_mismatch_nanos = None;
        true
    }

    fn ev4_navi_status_zone_ended(
        ev4_navi_status: Option<(u8, u8)>,
        speed: f64,
        lost_nanos: &mut Option<u64>,
        now: u64,
    ) -> bool {
        let Some((lim, code)) = ev4_navi_status else {
            return true;
        };
        let lim_f = f64::from(lim);
        if lim != 0 && (lim_f - speed).abs() >= 1e-6 {
            return true;
        }
        if (lim_f - speed).abs() < 1e-6 || code != 0 {
            *lost_nanos = None;
            return false;
        }
        match *lost_nanos {
            None => {
                *lost_nanos = Some(now);
                false
            }
            Some(lost) => {
                i128::from(now) - i128::from(lost) >= VEHICLE_NAVI_SCHOOL_ZONE_EV4_RELEASE_NS
            }
        }
    }

    fn section_route_exits_early(&self, turn_state: Option<(i8, f64, bool)>) -> bool {
        let Some(sec) = &self.ev4_section else {
            return false;
        };
        let Some((turn_info, turn_distance, unconfirmed)) = turn_state else {
            return false;
        };
        if !matches!(turn_info, 1 | 2 | 3 | 4 | 7 | 8 | 11) || (turn_info == 11 && unconfirmed) {
            return false;
        }
        let turn_point = self.total_distance + turn_distance.max(0.0);
        turn_point <= sec.end - EV4_SECTION_ROUTE_EXIT_MARGIN_M
    }

    fn defer_ev4_speed_bump(&mut self, path: u8, offset: f64, timestamp: u64) {
        let target = self.total_distance + offset;
        self.ev4_deferred_bumps
            .retain(|&(p, t, _)| p != path || (t - target).abs() >= 20.0);
        self.ev4_deferred_bumps.push((path, target, timestamp));
        self.ev4_deferred_bumps.sort_by(|a, b| a.1.total_cmp(&b.1));
        self.ev4_deferred_bumps.truncate(32);
    }

    fn update_ev4_deferred_bumps(
        &mut self,
        turn_state: Option<(i8, f64, bool)>,
        now_ns: u64,
        hda_fresh: bool,
        controlled_access: bool,
    ) {
        let path = self.route_path;
        let route_age = i128::from(now_ns) - i128::from(self.segment_timestamp);
        let active_route = self.mode != 0
            && self.route_state == 1
            && path.is_some_and(|p| !matches!(p, 0 | 63))
            && self.segment_timestamp > 0
            && (0..=EV4_DEFERRED_BUMP_ROUTE_TIMEOUT_NS).contains(&route_age);
        if !active_route {
            self.ev4_deferred_bumps.clear();
        }
        let surface = hda_fresh && !controlled_access && matches!(self.road_class, 3..=6);
        let mut approach_limit = EV4_DEFERRED_BUMP_APPROACH_M;
        if let Some((turn_info, turn_distance, unconfirmed)) = turn_state {
            if matches!(turn_info, 1 | 2 | 3 | 4 | 7 | 8 | 11) && !(turn_info == 11 && unconfirmed)
            {
                approach_limit =
                    approach_limit.min(turn_distance - EV4_DEFERRED_BUMP_TURN_MARGIN_M);
            }
        }
        self.events.retain(|event| {
            event.deferred_path.is_none_or(|dp| {
                active_route
                    && surface
                    && path == Some(dp)
                    && event.target - self.total_distance <= approach_limit
            })
        });
        let pending = std::mem::take(&mut self.ev4_deferred_bumps);
        let mut waiting = Vec::with_capacity(pending.len());
        for (source_path, target, timestamp) in pending {
            let remaining = target - self.total_distance;
            let age = i128::from(now_ns) - i128::from(timestamp);
            if path != Some(source_path)
                || remaining <= 0.0
                || !(0..=EV4_DEFERRED_BUMP_TIMEOUT_NS).contains(&age)
            {
                continue;
            }
            if surface && remaining <= approach_limit {
                if self
                    .events
                    .iter()
                    .any(|e| e.kind == EventType::Bump && (e.target - target).abs() < 20.0)
                {
                    continue;
                }
                if self.events.len() < 32 {
                    self.add_event_with_deferred(
                        EventType::Bump,
                        0.0,
                        6,
                        remaining,
                        Some(source_path),
                    );
                    continue;
                }
            }
            waiting.push((source_path, target, timestamp));
        }
        self.ev4_deferred_bumps = waiting;
    }

    pub fn update_events(
        &mut self,
        input: &Input<'_>,
        output: &mut Output,
        camera: bool,
    ) -> Result<bool, Error> {
        output.bump_distance = 0.;
        output.school_zone = false;
        output.active = false;
        output.section_active = false;
        output.speed = 0.;
        if !self.ev4 && !self.wrapped {
            self.gv80_record_motion(input);
        }
        let now_ns = input.last_update;
        let hda_age = i128::from(now_ns) - i128::from(input.hda_timestamp);
        let hda_fresh = input.hda.is_some()
            && input.hda_timestamp > 0
            && (0..=VEHICLE_NAVI_HDA_TIMEOUT_NS).contains(&hda_age);
        let link_class = if hda_fresh {
            input
                .hda
                .and_then(|v| v.get("LinkClass"))
                .map_or(0, |v| v.trunc() as u8)
        } else {
            0
        };
        let hda_map_cam = hda_fresh
            && input
                .hda
                .and_then(|v| v.get("MapSource"))
                .is_some_and(|v| v.trunc() as i32 == 2);
        let raw_hda_spd = if hda_fresh {
            input
                .hda
                .and_then(|v| v.get("SPEED_LIMIT"))
                .map_or(0, |v| v.trunc() as i32)
        } else {
            0
        };
        let hda_spd_kph = if (1..255).contains(&raw_hda_spd) {
            f64::from(raw_hda_spd) * if input.metric { 1.0 } else { 1.609344 }
        } else {
            0.0
        };
        let cam_warn_speed = if output.speed_limit > 0.0 {
            output.speed_limit
        } else {
            hda_spd_kph
        };
        self.update_merge_and_cam_state(
            link_class,
            hda_fresh,
            camera || hda_map_cam,
            cam_warn_speed,
            now_ns,
        );
        if self.wrapped {
            self.pv5_section(input)?;
        }
        self.update_ev4_navi_status(input, now_ns);
        let hda = self.ev4 && input.hda_timestamp > 0;
        self.available = self.available
            || input.profile_timestamp > 0
            || input.profile_4b8_timestamp > 0
            || hda
            || self.speed_zone_active;
        output.available = self.available;
        self.camera_target = None;
        let camera_speed = if camera { output.speed_limit } else { 0. };
        if camera_speed != self.camera_speed {
            self.camera_status_target = if camera_speed > 0. {
                Some(self.total_distance + camera_speed * self.distance_time)
            } else {
                None
            };
            self.camera_speed = camera_speed;
        }
        let position_seen = input.position_timestamp > 0;
        let position_age = i128::from(input.last_update) - i128::from(input.position_timestamp);
        let recent = position_seen && (0..=1_000_000_000).contains(&position_age);
        let range = if recent {
            input
                .position
                .and_then(|data| data.get("POS_RANGE_AVG_SPEED"))
                .copied()
                .unwrap_or(0.)
                .trunc()
        } else {
            0.
        };
        let section = range > 0. && range <= 255.;
        self.curve.total_distance = self.total_distance;
        self.update_route(input)?;
        let (position_4de_recent_valid, range_section_active_4de) =
            self.gv80_update_4de_4b5_4b4(input, link_class, hda_fresh)?;
        let alt_navi_arch = self.is_alt_legacy_navi_arch();
        let section = if alt_navi_arch { false } else { section };
        let curve_reset = self
            .route_reset_timestamp
            .max(self.curve.route_reset_timestamp);
        if let Some(proshort) = input.proshort {
            self.curve.consume_proshort(
                proshort,
                input.proshort_timestamp,
                curve_reset,
                self.total_distance,
                false,
            );
            if self.ev4 && input.proshort_timestamp > self.ev4_section_proshort_timestamp {
                self.ev4_section_proshort_timestamp = input.proshort_timestamp;
                if input.proshort_timestamp > self.route_reset_timestamp
                    && super::curve::decode_junction_zone(proshort).is_none()
                {
                    if let Some(section) = Self::decode_ev4_navi_section(proshort) {
                        let synthetic = Profile {
                            value: 0,
                            offset: 0,
                            counter: 0,
                            update: 0,
                            path: section.3,
                            profile_type: 16,
                        };
                        if self.profile_allowed(EventType::Camera, synthetic) {
                            self.latch_ev4_navi_section(section);
                        }
                    }
                }
            }
        }
        if !self.wrapped && !self.ev4 && input.proshort_4b7_size == 8 {
            if let Some(proshort) = input.proshort_4b7 {
                self.curve.consume_proshort(
                    proshort,
                    input.proshort_4b7_timestamp,
                    curve_reset,
                    self.total_distance,
                    true,
                );
            }
        }
        if let Some(ramp) = input.ramp {
            self.curve.consume_ramp(
                ramp,
                input.ramp_timestamp,
                curve_reset,
                self.total_distance,
                false,
            );
        }
        if !self.wrapped && !self.ev4 && input.ramp_4b0_size == 8 {
            if let Some(ramp) = input.ramp_4b0 {
                self.curve.consume_ramp(
                    ramp,
                    input.ramp_4b0_timestamp,
                    curve_reset,
                    self.total_distance,
                    true,
                );
            }
        }
        // Ramp/curve outputs need the current turn, so state_navigation evaluates them after
        // the TBT and fork outputs. EV4 also consumes its full 0x09A stub burst there.
        output.curve.route_active = self.curve.route_active;
        output.curve.route_state = self.curve.route_state;
        if !self.ev4 {
            if !input.stub_batch.is_empty() {
                let floor = self.curve.stub_timestamp.max(curve_reset);
                let mut latest = self.curve.stub_timestamp;
                for &(stamp, stub) in input.stub_batch {
                    if stamp <= floor {
                        continue;
                    }
                    latest = latest.max(stamp);
                    if let Some(decoded) = stub {
                        if self
                            .curve
                            .path_index
                            .is_none_or(|p| p == decoded.path_index)
                        {
                            self.curve.add_junction(self.total_distance, decoded);
                        }
                    }
                }
                self.curve.stub_timestamp = latest;
            } else if let Some(stub) = input.stub {
                self.curve.consume_stub(
                    stub,
                    input.stub_timestamp,
                    curve_reset,
                    self.total_distance,
                );
            }
        }
        self.sync_segment_road_class();
        let controlled_access = self.controlled_access(input);
        if controlled_access {
            self.clear_school();
        }
        if self.mode == 0 && !self.school_control {
            return Ok(false);
        }
        let mut profiles = [
            (input.profile_timestamp, false),
            (
                if !self.wrapped && !self.ev4 {
                    input.profile_4b8_timestamp
                } else {
                    0
                },
                true,
            ),
        ];
        if profiles[1].0 < profiles[0].0 {
            profiles.swap(0, 1);
        }
        for (timestamp, from_4b8) in profiles {
            if from_4b8 {
                // carrot a76e989f: GV80 head units send the same PROLONG profile on 0x4B8.
                if let Some(data) = input.profile_4b8 {
                    if !self.wrapped && !self.ev4 && timestamp > self.profile_4b8_timestamp {
                        self.profile_4b8_timestamp = timestamp;
                        self.handle_profile(
                            data,
                            timestamp,
                            output,
                            camera,
                            controlled_access,
                            hda_fresh,
                            now_ns,
                            true,
                        )?;
                    }
                }
            } else if let Some(data) = input.profile {
                if timestamp > self.profile_timestamp {
                    self.profile_timestamp = timestamp;
                    self.handle_profile(
                        data,
                        timestamp,
                        output,
                        camera,
                        controlled_access,
                        hda_fresh,
                        now_ns,
                        false,
                    )?;
                    if self.wrapped || self.ev4 {
                        if let Some(slot1) = input.profile_slot1_raw.and_then(Profile::decode_slot1)
                        {
                            self.handle_decoded_profile(
                                slot1,
                                timestamp,
                                output,
                                camera,
                                controlled_access,
                                hda_fresh,
                                now_ns,
                                false,
                            );
                        }
                    }
                }
            }
        }
        let ev4_in_section = self.update_ev4_navi_section(
            output,
            camera,
            hda_fresh,
            hda_spd_kph,
            hda_map_cam,
            now_ns,
        );
        let mut range_active_now = false;
        let mut range_section_limit = 0.0;
        if alt_navi_arch && position_4de_recent_valid {
            if !range_section_active_4de
                || self.mode == 0
                || (output.speed_limit > 0. && output.speed_limit <= 30.)
            {
                self.clear_speed_zone();
            } else if output.speed_limit > 30. && output.speed_limit < 255. {
                range_active_now = true;
                range_section_limit = output.speed_limit;
                self.speed_zone_active = true;
                self.speed_zone_speed = output.speed_limit;
                self.speed_zone_uses_position = true;
            }
        } else if alt_navi_arch {
            self.clear_speed_zone();
        } else if position_seen {
            if self.wrapped || self.ev4 {
                let status_limit = self.ev4_navi_status.map_or(0.0, |(lim, _)| {
                    if (31..255).contains(&lim) {
                        f64::from(lim)
                    } else {
                        0.0
                    }
                });
                let section_limit = if output.speed_limit > 30. && output.speed_limit < 255. {
                    output.speed_limit
                } else {
                    status_limit
                };
                if section && self.mode != 0 && section_limit > 30. {
                    range_active_now = true;
                    range_section_limit = section_limit;
                    self.speed_zone_active = true;
                    self.speed_zone_speed = section_limit;
                    self.speed_zone_uses_position = true;
                    self.speed_zone_uses_navi_status = false;
                    self.speed_zone_lost_nanos = None;
                } else if self.speed_zone_uses_position {
                    self.clear_speed_zone();
                    if self
                        .ev4_section
                        .as_ref()
                        .is_some_and(|sec| sec.entered || self.total_distance >= sec.start - 200.0)
                    {
                        self.finish_ev4_navi_section();
                    }
                }
            } else if !section
                || self.mode == 0
                || (output.speed_limit > 0. && output.speed_limit <= 30.)
            {
                self.clear_speed_zone();
            } else if output.speed_limit > 30. && output.speed_limit < 255. {
                range_active_now = true;
                range_section_limit = output.speed_limit;
                self.speed_zone_active = true;
                self.speed_zone_speed = output.speed_limit;
                self.speed_zone_uses_position = true;
            }
        }
        if range_active_now && !self.prev_range_section_active {
            if self.recent_merge_without_start_cam(range_section_limit, now_ns) {
                self.section_merge_ignored = true;
            } else {
                self.section_merge_ignored = false;
                self.merge_pending = false;
            }
        } else if !range_active_now && self.prev_range_section_active {
            self.section_merge_ignored = false;
        }
        self.prev_range_section_active = range_active_now;

        let minimum = self.total_distance - 30.;
        self.events.retain(|event| {
            event.target >= minimum
                && (!controlled_access
                    || (event.kind != EventType::Bump
                        && !(event.kind == EventType::Camera && event.speed == 30.)))
        });
        if self.ev4 {
            self.update_ev4_deferred_bumps(input.turn_state, now_ns, hda_fresh, controlled_access);
        }
        let mut status_event = self.camera_event.clone().map(|cached| {
            self.events
                .iter()
                .find(|event| event.id == cached.id)
                .cloned()
                .unwrap_or(cached)
        });
        if self.wrapped {
            if status_event
                .as_ref()
                .is_some_and(|cached| !self.events.iter().any(|event| event.id == cached.id))
            {
                status_event = None;
            }
            if status_event.is_none() && camera {
                status_event = self
                    .events
                    .iter()
                    .find(|event| {
                        event.kind == EventType::Camera
                            && event.speed == camera_speed
                            && event.target > self.total_distance
                            && event.target
                                <= self.camera_status_target.unwrap_or(self.total_distance) + 40.
                    })
                    .cloned();
            }
            self.camera_event = status_event;
        } else if camera {
            if let Some(cached) = &status_event {
                if cached.speed != camera_speed {
                    self.events.retain(|event| event.id != cached.id);
                    status_event = None;
                }
            }
            if status_event.is_none() {
                status_event = self
                    .events
                    .iter()
                    .find(|event| {
                        event.kind == EventType::Camera
                            && event.speed == camera_speed
                            && event.target >= self.total_distance - 30.
                            && event.target
                                <= self.camera_status_target.unwrap_or(self.total_distance) + 40.
                    })
                    .cloned();
            }
            self.camera_event = status_event;
        } else if let Some(cached) = status_event {
            self.events.retain(|event| event.id != cached.id);
            self.camera_event = None;
        }
        let bump = self.events.iter().find(|event| {
            event.target > self.total_distance
                && event.kind == EventType::Bump
                && !event.cancelled
                && (!alt_navi_arch
                    || self.gv80_bump_event_allowed(
                        event,
                        input.v_ego,
                        controlled_access,
                        output.speed_limit,
                    ))
        });
        if let Some(event) = bump {
            output.bump_distance = event.target - self.total_distance;
        }
        let has_bump = bump.is_some();
        let position_authoritative =
            (position_seen && !(self.wrapped || self.ev4)) || position_4de_recent_valid;
        if self.speed_zone_active && self.speed_zone_uses_navi_status {
            let mut lost = self.speed_zone_lost_nanos;
            let ended = Self::ev4_navi_status_zone_ended(
                self.ev4_navi_status,
                self.speed_zone_speed,
                &mut lost,
                now_ns,
            );
            self.speed_zone_lost_nanos = lost;
            if ended {
                self.clear_speed_zone();
            }
        } else if self.speed_zone_active
            && !self.wrapped
            && !self.speed_zone_uses_position
            && (self.ev4 || (!position_authoritative && !camera))
        {
            self.clear_speed_zone();
        }
        if self.school_active {
            let camera_status_ended =
                self.school_uses_status && (!camera || output.speed_limit != 30.);
            let distance_expired = self.total_distance - self.school_start_distance >= 1000.;
            let mut lost = self.school_lost_nanos;
            let navi_status_ended = self.school_uses_navi_status
                && Self::ev4_navi_status_zone_ended(self.ev4_navi_status, 30., &mut lost, now_ns);
            self.school_lost_nanos = lost;
            if camera_status_ended || navi_status_ended || distance_expired {
                self.clear_school();
            }
        }
        let school_zone_pre_active = alt_navi_arch
            && self.school_control
            && !controlled_access
            && self.events.iter().any(|event| {
                event.target > self.total_distance
                    && event.kind == EventType::SchoolZone
                    && (event.target - self.total_distance)
                        <= super::gv80::GV80_SCHOOL_ZONE_PRE_DISTANCE
            });
        if self.school_control
            && (self.school_active || school_zone_pre_active)
            && !controlled_access
        {
            output.school_zone = true;
            output.speed_limit = 30.;
            if self.mode != 0 {
                output.active = true;
                output.speed = 30.;
            }
            return Ok(false);
        }
        let ev4_section_active =
            ev4_in_section && !self.speed_zone_uses_position && self.ev4_section.is_some();
        let any_section_active = self.speed_zone_active || ev4_section_active;
        self.section_route_exit = self.section_route_exits_early(input.turn_state);
        let section_ignored = self.section_merge_ignored || self.section_route_exit;
        let section_suppressed = self.mode != 0 && any_section_active && section_ignored;
        if self.mode != 0 && any_section_active && !section_ignored {
            output.active = true;
            output.section_active = true;
            output.speed = if ev4_section_active {
                self.ev4_section.as_ref().map_or(0., |s| s.speed)
            } else {
                self.speed_zone_speed
            };
        }
        let target = if section_suppressed {
            if camera {
                self.events
                    .iter()
                    .find(|event| {
                        event.kind == EventType::Camera
                            && event.target > self.total_distance
                            && event.speed == camera_speed
                    })
                    .cloned()
            } else {
                None
            }
        } else if self.wrapped || alt_navi_arch {
            if camera {
                self.camera_event.clone()
            } else {
                None
            }
        } else if camera {
            self.camera_event.clone()
        } else {
            // Keep EV4 freeway box previews for later warning matching without
            // letting an unconfirmed box hide a subsequent fixed camera.
            let road_only = self.ev4
                && !any_section_active
                && hda_fresh
                && link_class == 1
                && (80..=150).contains(&raw_hda_spd)
                && input.hda.and_then(|h| h.get("MapSource")) == Some(&1.)
                && matches!(self.ev4_navi_status, Some((80..=150, 0)))
                && input.status_raw.is_some_and(|raw| raw[3] == 0);
            self.events
                .iter()
                .find(|event| {
                    event.kind == EventType::Camera
                        && event.target > self.total_distance
                        && !(road_only && event.subtype == 2 && event.speed >= 80.)
                })
                .cloned()
        };
        let mut has_camera = false;
        if let Some(event) = target {
            self.camera_target = Some(event.target);
            output.speed_limit = event.speed;
            output.active = true;
            if output.speed <= 0. {
                output.speed = event.speed;
            }
            has_camera = true;
        }
        if has_bump {
            output.active = true;
        }
        Ok(has_camera)
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_profile(
        &mut self,
        data: &super::Values,
        timestamp: u64,
        output: &Output,
        camera: bool,
        controlled_access: bool,
        hda_fresh: bool,
        now_ns: u64,
        from_4b8: bool,
    ) -> Result<(), Error> {
        let profile = Profile::decode(data)?;
        self.handle_decoded_profile(
            profile,
            timestamp,
            output,
            camera,
            controlled_access,
            hda_fresh,
            now_ns,
            from_4b8,
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_decoded_profile(
        &mut self,
        profile: Profile,
        timestamp: u64,
        output: &Output,
        camera: bool,
        controlled_access: bool,
        hda_fresh: bool,
        now_ns: u64,
        from_4b8: bool,
    ) {
        if from_4b8
            && self.gv80_navi
            && profile.profile_type == 16
            && profile.value == 8
            && (1..=2500).contains(&profile.offset)
            && (profile.path == 0 || profile.path == self.route_path.unwrap_or(8))
            && timestamp > self.route_reset_timestamp
        {
            self.gv80_tollgate_target = Some(self.total_distance + f64::from(profile.offset));
        }
        if profile.profile_type == 16
            && !self.wrapped
            && timestamp > self.route_reset_timestamp
            && self.profile_on_active_path(profile)
        {
            self.camera_policy.add_preview(
                profile.value,
                f64::from(profile.offset),
                self.total_distance,
            );
        }
        if let Some((kind, speed, subtype)) = profile.classify() {
            if timestamp > self.route_reset_timestamp {
                match kind {
                    EventType::SpeedZone => {
                        if !self.wrapped {
                            if !self.is_alt_legacy_navi_arch()
                                && self.profile_allowed(EventType::Camera, profile)
                                && speed > 30.
                            {
                                let mut status_confirmed = self.ev4
                                    && self.ev4_navi_status.is_some_and(|(lim, code)| {
                                        f64::from(lim) == speed && code == EV4_NAVI_SECTION_ALERT
                                    });
                                if status_confirmed && hda_fresh {
                                    let ev4_entered =
                                        self.ev4_section.as_ref().is_some_and(|sec| {
                                            sec.entered && (sec.speed - speed).abs() < 1.0
                                        });
                                    let start_cam_passed = !self.cam_warn_active
                                        && self.start_cam_passed_recently(speed, now_ns);
                                    if !(ev4_entered || start_cam_passed)
                                        || self.recent_merge_without_start_cam(speed, now_ns)
                                    {
                                        status_confirmed = false;
                                    }
                                }
                                if status_confirmed
                                    || !(self.speed_zone_uses_navi_status
                                        && self.speed_zone_speed == speed)
                                {
                                    self.speed_zone_uses_navi_status = status_confirmed;
                                    self.speed_zone_lost_nanos = None;
                                }
                                self.speed_zone_active = true;
                                self.speed_zone_speed = speed;
                            }
                            if self.school_control {
                                let map_confirmed = camera && output.speed_limit == 30.;
                                let status_confirmed =
                                    self.ev4_navi_status.is_some_and(|(lim, _)| lim == 30);
                                if speed == 30.
                                    && (map_confirmed || status_confirmed)
                                    && !controlled_access
                                {
                                    self.school_active = true;
                                    self.school_start_distance = self.total_distance;
                                    self.school_uses_status = map_confirmed;
                                    self.school_uses_navi_status = !map_confirmed;
                                    self.school_lost_nanos = None;
                                } else {
                                    self.clear_school();
                                }
                            }
                        }
                    }
                    EventType::SchoolZone => {
                        if self.is_alt_legacy_navi_arch()
                            && self.school_control
                            && !controlled_access
                            && self.profile_allowed(kind, profile)
                        {
                            self.add_event(kind, speed, subtype, profile.offset);
                        }
                    }
                    EventType::Bump
                        if self.ev4
                            && controlled_access
                            && hda_fresh
                            && self.mode != 0
                            && self.route_state == 1
                            && !matches!(profile.path, 0 | 63)
                            && self.route_path == Some(profile.path) =>
                    {
                        self.defer_ev4_speed_bump(
                            profile.path,
                            f64::from(profile.offset),
                            timestamp,
                        );
                    }
                    EventType::Camera | EventType::Bump => {
                        if self.profile_allowed(kind, profile)
                            && (!controlled_access
                                || (kind != EventType::Bump
                                    && !(kind == EventType::Camera && speed == 30.)))
                        {
                            self.add_event(kind, speed, subtype, profile.offset);
                            if self.ev4 && kind == EventType::Camera && subtype == 0 {
                                if let Some(sec) = &mut self.ev4_section {
                                    if speed == sec.speed {
                                        let target =
                                            self.total_distance + f64::from(profile.offset);
                                        if target > sec.start + EV4_SECTION_MIN_LENGTH_FOR_END_SNAP
                                            && (target - sec.end).abs()
                                                <= EV4_SECTION_END_SNAP_MARGIN
                                        {
                                            sec.end = target;
                                            sec.end_snapped = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brands::hyundai::wire::{values, Values};

    fn position_input<'a>(position: &'a Values, ts: u64) -> Input<'a> {
        Input {
            position: Some(position),
            position_timestamp: ts,
            last_update: ts,
            metric: true,
            ..Input::default()
        }
    }

    #[test]
    fn ev4_position_boot_sentinel_510_does_not_trigger_speed_zone() {
        for (raw_avg, expected) in [
            (0., false),
            (80., true),
            (255., true),
            (256., false),
            (510., false),
            (511., false),
        ] {
            let mut navigation = Navigation::with(false, true, 3., 1, false);
            let pos = values(&[("POS_RANGE_AVG_SPEED", raw_avg)]);
            let mut output = Output {
                speed_limit: 80.,
                ..Output::default()
            };
            navigation
                .update_events(&position_input(&pos, 1_000_000_000), &mut output, false)
                .expect("update");
            assert_eq!(
                output.section_active, expected,
                "POS_RANGE_AVG_SPEED={raw_avg}"
            );
            assert_eq!(
                navigation.speed_zone_active, expected,
                "POS_RANGE_AVG_SPEED={raw_avg}"
            );
        }
    }

    fn encode_prolong_slot(value: u32, offset: u32, path: u8, profile_type: u8) -> [u8; 8] {
        let raw = u64::from(value)
            | (u64::from(offset & 0x1fff) << 32)
            | (u64::from(path & 0x3f) << 48)
            | (u64::from(profile_type & 0x1f) << 54);
        raw.to_le_bytes()
    }

    #[test]
    fn ev4_freeway_box_waits_for_warning_and_keeps_exact_target() {
        for (value, code, expected) in [(0x112, 0, false), (0x110, 0, true), (0x112, 16, true)] {
            let mut nav = Navigation::with(false, true, 4., 1, false);
            let hda = values(&[("SPEED_LIMIT", 80.), ("LinkClass", 1.), ("MapSource", 1.)]);
            let profile = values(&[
                ("PROLONG_VALUE", f64::from(value)),
                ("PROLONG_OFFSET", 1986.),
                ("PROLONG_PATH_INDEX", 8.),
                ("PROLONG_PROFILE_TYPE", 16.),
            ]);
            let mut status = [0; 24];
            status[10] = code;
            status[12] = 100; // cluster lags the 100 -> 80 transition
            let mut input = Input {
                hda: Some(&hda),
                hda_timestamp: 1_000_000_000,
                status_timestamp: 1_000_000_000,
                status_raw: Some(status),
                status_size: 24,
                profile: Some(&profile),
                profile_timestamp: 1_000_000_000,
                last_update: 1_000_000_000,
                metric: true,
                ..Input::default()
            };
            let mut out = Output {
                speed_limit: 80.,
                ..Output::default()
            };
            assert_eq!(
                nav.update_events(&input, &mut out, false).unwrap(),
                expected
            );
            assert_eq!(nav.camera_target, expected.then_some(1986.));
            let warning = values(&[("SPEED_LIMIT", 80.), ("LinkClass", 1.), ("MapSource", 2.)]);
            input.hda = Some(&warning);
            nav.total_distance = 1800.;
            assert!(nav.update_events(&input, &mut out, true).unwrap());
            assert_eq!(nav.camera_target, Some(1986.));
        }
    }

    #[test]
    fn ev4_profile_slot1_and_active_path_filter_match_source_modes() {
        // Slot 0 carries an unrelated profile; slot 1 carries a speed bump (value=6) on path 8.
        let slot0 = values(&[
            ("PROLONG_VALUE", 0.),
            ("PROLONG_OFFSET", 8191.),
            ("PROLONG_PATH_INDEX", 8.),
            ("PROLONG_PROFILE_TYPE", 31.),
        ]);
        let bump_path8 = encode_prolong_slot(6, 150, 8, 16);
        let bump_path9 = encode_prolong_slot(6, 120, 9, 16);
        let bump_path63 = encode_prolong_slot(6, 100, 63, 16);

        // Mode 1: accepts MPP mainline path=8 bump in slot 1, rejects off-path branch path=9 and path=63.
        for (slot1, expected_dist) in [(bump_path8, 150.), (bump_path9, 0.), (bump_path63, 0.)] {
            let mut nav = Navigation::with(false, true, 3., 1, false);
            let mut output = Output::default();
            let input = Input {
                profile: Some(&slot0),
                profile_timestamp: 1_000_000_000,
                profile_slot1_raw: Some(slot1),
                last_update: 1_000_000_000,
                metric: true,
                ..Input::default()
            };
            nav.update_events(&input, &mut output, false).unwrap();
            assert_eq!(output.bump_distance, expected_dist);
        }

        // Mode 2: blocks bumps without calculated_route=1, accepts when route_state=1 matches path=8.
        let mut nav = Navigation::with(false, true, 3., 2, false);
        let mut output = Output::default();
        let input_no_route = Input {
            profile: Some(&slot0),
            profile_timestamp: 1_000_000_000,
            profile_slot1_raw: Some(bump_path8),
            last_update: 1_000_000_000,
            metric: true,
            ..Input::default()
        };
        nav.update_events(&input_no_route, &mut output, false)
            .unwrap();
        assert_eq!(output.bump_distance, 0.);

        nav.route_state = 1;
        nav.route_path = Some(8);
        nav.segment_timestamp = 2_000_000_000;
        let input_route = Input {
            profile: Some(&slot0),
            profile_timestamp: 2_000_000_000,
            profile_slot1_raw: Some(bump_path8),
            last_update: 2_000_000_000,
            metric: true,
            ..Input::default()
        };
        nav.update_events(&input_route, &mut output, false).unwrap();
        assert_eq!(output.bump_distance, 150.);
    }

    fn encode_segment_values(offset: u16, path: u8, route: u8, road: u8) -> Values {
        let raw = u64::from(offset & 0x1fff)
            | (u64::from(path & 0x3f) << 13)
            | (u64::from(route & 3) << 22)
            | (u64::from(road & 7) << 24);
        let bytes = raw.to_le_bytes();
        (1..=8)
            .map(|i| (format!("BYTE_{i}").into(), f64::from(bytes[i - 1])))
            .collect()
    }

    #[test]
    fn segment_road_horizon_preserves_surface_bumps_and_school_zones_before_future_highway() {
        for ev4 in [false, true] {
            let mut nav = Navigation::with(false, ev4, 3., 1, true);
            let hda_surface = values(&[("LinkClass", 5.0), ("SPEED_LIMIT", 50.0)]);
            // Current road is ordinary surface road (FRC=4) at offset=0.
            let seg_surface = encode_segment_values(0, 8, 1, 4);
            let mut out = Output {
                speed_limit: 50.,
                ..Output::default()
            };
            let input1 = Input {
                hda: Some(&hda_surface),
                hda_timestamp: 1_000_000_000,
                segment: Some(&seg_surface),
                segment_timestamp: 1_000_000_000,
                last_update: 1_000_000_000,
                metric: true,
                ..Input::default()
            };
            nav.update_events(&input1, &mut out, false).unwrap();
            assert!(!nav.controlled_access(&input1), "ev4={ev4}");

            // Queue a speed bump 200 m ahead and an active school zone.
            nav.add_event(EventType::Bump, 0., 6, 200);
            nav.school_active = true;
            nav.school_start_distance = 0.;

            // Now an upcoming highway segment (FRC=1) arrives at offset=1200 m ahead.
            let seg_future_hwy = encode_segment_values(1200, 8, 1, 1);
            let input2 = Input {
                hda: Some(&hda_surface),
                hda_timestamp: 1_100_000_000,
                segment: Some(&seg_future_hwy),
                segment_timestamp: 1_100_000_000,
                last_update: 1_100_000_000,
                metric: true,
                ..Input::default()
            };
            nav.update_events(&input2, &mut out, false).unwrap();
            assert!(!nav.controlled_access(&input2), "ev4={ev4}");
            assert!(
                out.school_zone,
                "future highway must not clear school zone (ev4={ev4})"
            );
            assert!(
                nav.events.iter().any(|e| e.kind == EventType::Bump),
                "future highway must not purge surface bump (ev4={ev4})"
            );

            // Once traveled distance reaches 1200 m, current road class switches to FRC=1.
            nav.total_distance = 1200.0;
            let input3 = Input {
                hda: Some(&hda_surface),
                hda_timestamp: 2_000_000_000,
                last_update: 2_000_000_000,
                metric: true,
                ..Input::default()
            };
            nav.update_events(&input3, &mut out, false).unwrap();
            assert!(nav.controlled_access(&input3), "ev4={ev4}");
            assert!(!out.school_zone, "ev4={ev4}");
            assert!(
                !nav.events.iter().any(|e| e.kind == EventType::Bump),
                "ev4={ev4}"
            );
        }
    }

    #[test]
    fn non_ev4_stub_batch_keeps_diverge_when_followed_by_padding_in_same_tick() {
        let mut nav = Navigation::with(false, false, 3., 1, false);
        nav.curve.route_state = 1;
        nav.curve.route_active = true;
        nav.curve.path_index = Some(8);
        nav.curve.segment_timestamp = 1_000_000_000;
        let hda = values(&[("LinkClass", 1.0), ("Frwinfo", 1.0)]);
        let batch = [
            (
                1_010_000_000u64,
                Some(super::super::curve::DecodedJunction {
                    offset: 320.0,
                    path_index: 8,
                    kind: 1,
                    length: 0.0,
                    lane: 0,
                    side: 2,
                    source: super::super::curve::JunctionSource::Stub,
                }),
            ),
            (1_020_000_000u64, None), // trailing MPP / all-FF padding frame
        ];
        let input = Input {
            hda: Some(&hda),
            hda_timestamp: 1_020_000_000,
            stub_batch: &batch,
            last_update: 1_020_000_000,
            metric: true,
            ..Input::default()
        };
        let mut out = Output::default();
        nav.update_events(&input, &mut out, false).unwrap();
        let curve = nav.curve.update_outputs(
            nav.total_distance,
            input.hda,
            input.hda_timestamp,
            input.last_update,
            [false; 2],
        );
        assert_eq!(curve.junction_type, 1);
        assert_eq!(curve.junction_side, 2);
        assert!((curve.junction_distance - 320.0).abs() < 1e-6);
        assert_eq!(nav.curve.stub_timestamp, 1_020_000_000);
    }

    #[test]
    fn gv80_4b8_value_9_pre_activates_school_zone_within_150m() {
        let mut nav = Navigation::with(false, false, 3., 1, true);
        nav.position_4de_seen = true;
        let school_4b8 = values(&[
            ("PROLONG_VALUE", 9.),
            ("PROLONG_OFFSET", 200.),
            ("PROLONG_PATH_INDEX", 8.),
            ("PROLONG_PROFILE_TYPE", 16.),
        ]);
        let input1 = Input {
            profile_4b8: Some(&school_4b8),
            profile_4b8_timestamp: 1_000_000_000,
            last_update: 1_000_000_000,
            metric: true,
            ..Input::default()
        };
        let mut out = Output::default();
        nav.update_events(&input1, &mut out, false).unwrap();
        assert!(!out.school_zone); // 200 m > 150 m pre-activation threshold

        nav.total_distance = 55.0; // remaining 145 m <= 150 m
        let input2 = Input {
            last_update: 1_100_000_000,
            metric: true,
            ..Input::default()
        };
        nav.update_events(&input2, &mut out, false).unwrap();
        assert!(out.school_zone);
        assert_eq!(out.speed_limit, 30.);
        assert_eq!(out.speed, 30.);
    }

    #[test]
    fn ev4_deferred_bump_restores_on_surface_road_and_respects_pending_turn_margin() {
        let mut nav = Navigation::with(false, true, 3., 1, false);
        nav.route_state = 1;
        nav.route_path = Some(8);
        nav.segment_timestamp = 1_000_000_000;
        let hda_ramp = values(&[("LinkClass", 2.0), ("SPEED_LIMIT", 60.0)]);
        let bump_profile = values(&[
            ("PROLONG_VALUE", 6.),
            ("PROLONG_OFFSET", 300.),
            ("PROLONG_PATH_INDEX", 8.),
            ("PROLONG_PROFILE_TYPE", 16.),
        ]);
        let input_ramp = Input {
            hda: Some(&hda_ramp),
            hda_timestamp: 1_000_000_000,
            profile: Some(&bump_profile),
            profile_timestamp: 1_000_000_000,
            last_update: 1_000_000_000,
            metric: true,
            ..Input::default()
        };
        let mut out = Output::default();
        nav.update_events(&input_ramp, &mut out, false).unwrap();
        assert_eq!(out.bump_distance, 0.);
        assert_eq!(nav.ev4_deferred_bumps.len(), 1);

        // Transition onto surface road (LinkClass=5, FRC=4), 80 m before bump,
        // but an explicit right turn (turn_info=2) lies 70 m ahead -> approach_limit = 70 - 20 = 50 m.
        nav.total_distance = 220.0;
        nav.road_class = 4;
        let hda_surface = values(&[("LinkClass", 5.0), ("SPEED_LIMIT", 50.0)]);
        let input_before_turn = Input {
            hda: Some(&hda_surface),
            hda_timestamp: 2_000_000_000,
            turn_state: Some((2, 70.0, false)),
            last_update: 2_000_000_000,
            metric: true,
            ..Input::default()
        };
        nav.update_events(&input_before_turn, &mut out, false)
            .unwrap();
        assert_eq!(out.bump_distance, 0.);

        // After committing past the turn (no pending exit turn), remaining 80 m <= 100 m -> restored!
        let input_after_turn = Input {
            hda: Some(&hda_surface),
            hda_timestamp: 2_100_000_000,
            turn_state: None,
            last_update: 2_100_000_000,
            metric: true,
            ..Input::default()
        };
        nav.update_events(&input_after_turn, &mut out, false)
            .unwrap();
        assert!((out.bump_distance - 80.0).abs() < 1e-6);
    }

    #[test]
    fn ev4_0x094_section_snaps_end_to_0x093_camera_and_suppresses_on_early_route_exit() {
        let mut nav = Navigation::with(false, true, 3., 1, false);
        nav.route_state = 1;
        nav.route_path = Some(8);
        nav.segment_timestamp = 1_000_000_000;
        // 0x094 section: speed_code 17 -> (17-1)*5 = 80 kph, value_1 = 17 << 5 = 544,
        // offset = 200 m, length = 100 * 20 = 2000 m (end = 2200 m).
        let proshort = values(&[
            ("PROSHORT_PROFILE_TYPE", 16.),
            ("PROSHORT_VALUE_0", 0.),
            ("PROSHORT_VALUE_1", f64::from(17u32 << 5)),
            ("PROSHORT_OFFSET", 200.),
            ("PROSHORT_DISTANCE", 100.),
            ("PROSHORT_PATH_INDEX", 8.),
        ]);
        // 0x093 end camera (subtype=0, speed=80 kph -> speed_code 17 << 4 = 272) at offset 2100 m (within 300 m of 2200 m).
        let end_cam = values(&[
            ("PROLONG_VALUE", f64::from(17u32 << 4)),
            ("PROLONG_OFFSET", 2100.),
            ("PROLONG_PATH_INDEX", 8.),
            ("PROLONG_PROFILE_TYPE", 16.),
        ]);
        let hda = values(&[
            ("LinkClass", 1.0),
            ("SPEED_LIMIT", 80.0),
            ("MapSource", 2.0),
        ]);
        let input1 = Input {
            hda: Some(&hda),
            hda_timestamp: 1_000_000_000,
            proshort: Some(&proshort),
            proshort_timestamp: 1_000_000_000,
            profile: Some(&end_cam),
            profile_timestamp: 1_000_000_000,
            last_update: 1_000_000_000,
            metric: true,
            ..Input::default()
        };
        let mut out = Output {
            speed_limit: 80.,
            ..Output::default()
        };
        nav.update_events(&input1, &mut out, true).unwrap();
        let sec = nav.ev4_section.as_ref().expect("ev4 section latched");
        assert!(sec.end_snapped);
        assert!((sec.end - 2100.0).abs() < 1e-6);
        assert!(sec.start_cam_seen);

        // Advance past start (250 m): section activates at 80 kph.
        nav.total_distance = 250.0;
        let hda_in = values(&[
            ("LinkClass", 1.0),
            ("SPEED_LIMIT", 80.0),
            ("MapSource", 0.0),
        ]);
        let input2 = Input {
            hda: Some(&hda_in),
            hda_timestamp: 2_000_000_000,
            last_update: 2_000_000_000,
            metric: true,
            ..Input::default()
        };
        nav.update_events(&input2, &mut out, false).unwrap();
        assert!(out.section_active);
        assert_eq!(out.speed, 80.);

        // Explicit exit turn 500 m ahead (turn_point = 750 <= 2100 - 200) suppresses section cap.
        let input_exit = Input {
            hda: Some(&hda_in),
            hda_timestamp: 2_100_000_000,
            turn_state: Some((4, 500.0, false)),
            last_update: 2_100_000_000,
            metric: true,
            ..Input::default()
        };
        nav.update_events(&input_exit, &mut out, false).unwrap();
        assert!(!out.section_active);
    }

    #[test]
    fn ev4_380_confirms_section_and_school_while_gv80_pe_ignores_380_section_pulse() {
        let mut status_sec = [0u8; 24];
        status_sec[10] = EV4_NAVI_SECTION_ALERT;
        status_sec[12] = 80;
        let kind7_80 = values(&[
            ("PROLONG_VALUE", f64::from((17u32 << 4) | 7)),
            ("PROLONG_OFFSET", 0.),
            ("PROLONG_PATH_INDEX", 8.),
            ("PROLONG_PROFILE_TYPE", 16.),
        ]);

        // EV4 without live HDA: 0x380 (80, 0x10) confirms kind-7 section and survives < 8 s dropout.
        let mut ev4 = Navigation::with(false, true, 3., 1, true);
        let mut out = Output {
            speed_limit: 80.,
            ..Output::default()
        };
        let input_confirm = Input {
            profile: Some(&kind7_80),
            profile_timestamp: 1_000_000_000,
            status_timestamp: 1_000_000_000,
            status_size: 24,
            status_raw: Some(status_sec),
            last_update: 1_000_000_000,
            metric: true,
            ..Input::default()
        };
        ev4.update_events(&input_confirm, &mut out, false).unwrap();
        assert!(ev4.speed_zone_uses_navi_status);
        assert!(out.section_active);

        // Transient 0x380 (0, 0) dropout for 5 s keeps section active; 8 s releases it.
        let zero_status = [0u8; 24];
        for (ts, expected) in [
            (2_000_000_000u64, true),
            (7_000_000_000u64, true),
            (10_000_000_000u64, false),
        ] {
            let input_drop = Input {
                status_timestamp: ts,
                status_size: 24,
                status_raw: Some(zero_status),
                last_update: ts,
                metric: true,
                ..Input::default()
            };
            ev4.update_events(&input_drop, &mut out, false).unwrap();
            assert_eq!(out.section_active, expected, "ts={ts}");
        }

        // EV4 0x380 (30, 0) confirms kind-7 30 km/h school zone without MapSource=2 camera warning.
        let mut status_school = [0u8; 24];
        status_school[12] = 30;
        let kind7_30 = values(&[
            ("PROLONG_VALUE", f64::from((7u32 << 4) | 7)),
            ("PROLONG_OFFSET", 0.),
            ("PROLONG_PATH_INDEX", 8.),
            ("PROLONG_PROFILE_TYPE", 16.),
        ]);
        let input_school = Input {
            profile: Some(&kind7_30),
            profile_timestamp: 11_000_000_000,
            status_timestamp: 11_000_000_000,
            status_size: 24,
            status_raw: Some(status_school),
            last_update: 11_000_000_000,
            metric: true,
            ..Input::default()
        };
        ev4.update_events(&input_school, &mut out, false).unwrap();
        assert!(out.school_zone);
        assert!(ev4.school_uses_navi_status);

        // Non-EV4 (e.g. GENESIS_GV80_PE): A-CAN 0x380 section alert pulse must NEVER set speed_zone_uses_navi_status.
        let mut pe = Navigation::with(false, false, 3., 1, false);
        let mut pe_out = Output {
            speed_limit: 80.,
            ..Output::default()
        };
        pe.update_events(&input_confirm, &mut pe_out, false)
            .unwrap();
        assert!(!pe.speed_zone_uses_navi_status);
        assert!(pe.ev4_navi_status.is_none());
    }
}
