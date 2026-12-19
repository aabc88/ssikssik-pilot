use super::super::profile::Segment;
use super::*;
use openpilot_can::parser::Parser;
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy)]
struct Zone {
    start: f64,
    end: f64,
    kind: u8,
    side: u8,
    lane: u8,
    taper: bool,
}

#[derive(Clone, Copy)]
struct ExitPoint {
    id: u64,
    source: u8,
    side: u8,
    position: f64,
    length: f64,
    signature: (u32, Option<u64>, u8, Option<(u8, u8, u8)>),
    origin: f64,
    isolated: bool,
    repeated: bool,
}

#[derive(Default)]
pub(super) struct Junctions {
    zones: Vec<Zone>,
    exits: Vec<ExitPoint>,
    next_exit_id: u64,
    ic_fork_point: Option<u64>,
    route: Option<(u8, u8)>,
    segment: u64,
    reset: u64,
    observed: [u64; 2],
    fork_lane: Ev4ForkLane,
    fork_preview: Ev4ForkPreview,
}

fn signal_index(pt: &Parser, address: u32, name: &str) -> Option<usize> {
    pt.dbc
        .messages
        .get(&address)?
        .signals
        .iter()
        .position(|s| s.name == name)
}

fn current_signal(pt: &Parser, address: u32, name: &str) -> Option<f64> {
    let idx = signal_index(pt, address, name)?;
    pt.states.get(&address)?.values.get(idx).copied()
}

fn all_signal<'a>(pt: &'a Parser, address: u32, name: &str) -> Option<&'a [f64]> {
    let idx = signal_index(pt, address, name)?;
    pt.states
        .get(&address)?
        .all_values
        .get(idx)
        .map(Vec::as_slice)
}

fn hkg_can_fd_checksum(address: u32, data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for byte in data
        .iter()
        .skip(2)
        .copied()
        .chain(address.to_le_bytes().into_iter().take(2))
    {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = crc.wrapping_shl(1) ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 };
        }
    }
    crc ^ match data.len() {
        8 => 0x5f29,
        16 => 0x041d,
        24 => 0x819d,
        32 => 0x9f5b,
        _ => 0,
    }
}

fn canfd_checksum_valid(pt: &Parser, address: u32, size: usize) -> bool {
    let Some(data) = pt.raw.get(&address) else {
        return false;
    };
    if data.len() != size || size < 2 {
        return false;
    }
    u16::from_le_bytes([data[0], data[1]]) == hkg_can_fd_checksum(address, data)
}

impl Junctions {
    fn record_exit_point(
        &mut self,
        z: Zone,
        offset: f64,
        length: f64,
        path: u8,
        angle: Option<f64>,
        branch_attrs: Option<(u8, u8, u8)>,
    ) {
        if z.kind != 1 {
            return;
        }
        let source = if z.taper { 2 } else { 1 };
        let position = z.start;
        let signature = (
            offset as u32,
            angle.map(f64::to_bits),
            path,
            branch_attrs,
        );
        let mut isolated = source == 1
            && z.side == 2
            && path == 8
            && offset >= 250.
            && angle.is_some_and(|a| (11.25..=45.).contains(&a));
        for point in &mut self.exits {
            if (point.position - position).abs() <= 450. {
                if point.source == source
                    && point.signature == signature
                    && (point.origin - position).abs() <= 3.
                {
                    point.repeated = true;
                } else {
                    point.isolated = false;
                    isolated = false;
                }
            }
        }
        if let Some(point) = self
            .exits
            .iter_mut()
            .find(|p| p.source == source && (p.position - position).abs() < 60.)
        {
            point.position = position;
            point.length = length;
            if matches!(z.side, 1 | 2) {
                point.side = z.side;
            }
            return;
        }
        let id = self.next_exit_id;
        self.next_exit_id = self.next_exit_id.wrapping_add(1);
        self.exits.push(ExitPoint {
            id,
            source,
            side: z.side,
            position,
            length,
            signature,
            origin: position,
            isolated,
            repeated: false,
        });
        self.exits
            .sort_by(|a, b| a.position.total_cmp(&b.position));
        self.exits.truncate(16);
    }

    fn add(
        &mut self,
        mut z: Zone,
        offset: f64,
        length: f64,
        path: u8,
        angle: Option<f64>,
        branch_attrs: Option<(u8, u8, u8)>,
    ) {
        self.record_exit_point(z, offset, length, path, angle, branch_attrs);
        let near = |a: &Zone, b: &Zone| a.kind == b.kind && (a.start - b.start).abs() <= 350.;
        if z.taper {
            if let Some(stub) = self
                .zones
                .iter()
                .filter(|p| !p.taper && p.side != 0 && near(p, &z))
                .min_by(|a, b| {
                    (a.start - z.start)
                        .abs()
                        .total_cmp(&(b.start - z.start).abs())
                })
            {
                z.side = stub.side;
            }
            self.zones.retain(|p| p.taper || !near(p, &z));
        } else if let Some(taper) = self
            .zones
            .iter_mut()
            .filter(|p| p.taper && near(p, &z))
            .min_by(|a, b| {
                (a.start - z.start)
                    .abs()
                    .total_cmp(&(b.start - z.start).abs())
            })
        {
            if z.side != 0 {
                taper.side = z.side
            }
            return;
        }
        if let Some(old) = self
            .zones
            .iter_mut()
            .find(|p| p.kind == z.kind && p.taper == z.taper && (p.start - z.start).abs() <= 50.)
        {
            if z.taper {
                z.end = z.end.max(old.end)
            }
            if z.lane == 0 {
                z.lane = old.lane
            }
            if z.side == 0 {
                z.side = old.side
            }
            *old = z;
        } else {
            self.zones.push(z);
            self.zones.sort_by(|a, b| a.start.total_cmp(&b.start));
            self.zones.truncate(16);
        }
    }

    fn isolated_right_fork(
        &mut self,
        link: u8,
        hda_fresh: bool,
        odom: f64,
        out: car_state::Reader<'_>,
    ) -> bool {
        let tracked = self.ic_fork_point.take();
        if !(hda_fresh
            && link == 2
            && self.route.is_some_and(|(_, p)| p == 8)
            && self.exits.len() == 1
            && out.get_vehicle_navi_junction_type() == 1
            && out.get_vehicle_navi_junction_side() == 2
            && out.get_vehicle_navi_turn_source() == 1
            && out.get_vehicle_navi_turn_info() == 4
            && out.get_vehicle_navi_turn_display_type() == 0x42
            && !out.get_vehicle_navi_turn_distance_unconfirmed()
            && out.get_vehicle_navi_turn_next_distance() == 0.)
        {
            return false;
        }
        let point = self.exits[0];
        let distance = point.position - odom;
        let junction_dist = f64::from(out.get_vehicle_navi_junction_distance());
        let turn_dist = f64::from(out.get_vehicle_navi_turn_distance());
        if point.isolated
            && point.repeated
            && point.side == 2
            && distance > 0.
            && distance <= 250.
            && (distance >= 120. || tracked == Some(point.id))
            && (junction_dist - distance).abs() <= 2.
            && turn_dist > 0.
            && (turn_dist - distance).abs() <= 15.
        {
            self.ic_fork_point = Some(point.id);
            true
        } else {
            false
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn update(
        &mut self,
        inputs: &Inputs,
        nav: &Input<'_>,
        link: u8,
        fork: u8,
        hda_fresh: bool,
        odom: f64,
        route_reset: u64,
        tbt_pending: bool,
        tbt_anchor: Option<(i8, u8, u32, bool)>,
        tbt_odom: f64,
        mut out: car_state::Builder<'_>,
    ) -> Result<(), Error> {
        if let Some(v) = nav.segment.filter(|_| nav.segment_timestamp > self.segment) {
            let seg = Segment::decode(v)?;
            if !(1..=8).all(|i| v.get(format!("BYTE_{i}").as_str()) == Some(&255.)) {
                self.segment = nav.segment_timestamp;
                let next = (seg.route <= 1 && !matches!(seg.path, 0 | 63))
                    .then_some((seg.route, seg.path));
                if next != self.route || next.is_none() {
                    self.zones.clear();
                    self.exits.clear();
                    self.ic_fork_point = None;
                }
                self.route = next;
                if next.is_none() {
                    self.reset = self.segment
                }
            }
        }
        if self.route.is_some() && nav.last_update.saturating_sub(self.segment) > 600_000_000_000 {
            self.route = None;
            self.zones.clear();
            self.exits.clear();
            self.ic_fork_point = None;
        }
        let effective_reset = self.reset.max(route_reset);

        // PROSHORT 0x094 lane zone tapers
        let proshort_stamp = inputs.captured_stamp("navi_proshort");
        if proshort_stamp > self.observed[0]
            && proshort_stamp > effective_reset
            && inputs.pt.raw.get(&0x94).map(Vec::len) == Some(32)
        {
            self.observed[0] = proshort_stamp;
            let v = inputs.values(Channel::Pt, "CANFD_NAVI_PROSHORT_094")?;
            let kind = get(&v, "PROSHORT_VALUE_0")? as u16;
            if get(&v, "PROSHORT_PROFILE_TYPE")? == 16. && matches!(kind, 1 | 2) {
                let l = get(&v, "PROSHORT_DISTANCE")?;
                let length = if (0. ..1023.).contains(&l) { l } else { 0. };
                let v1 = get(&v, "PROSHORT_VALUE_1")? as i32;
                let lane = if (0..1023).contains(&v1) && (v1 >> 1) <= 255 {
                    (v1 >> 1) as u8
                } else {
                    0
                };
                let path = get(&v, "PROSHORT_PATH_INDEX")? as u8;
                let offset = get(&v, "PROSHORT_OFFSET")?;
                if (0. ..=2500.).contains(&offset) && self.route.is_none_or(|(_, p)| p == path) {
                    self.add(
                        Zone {
                            start: odom + offset,
                            end: odom + offset + length,
                            kind: kind as u8,
                            side: 0,
                            lane,
                            taper: true,
                        },
                        offset,
                        length,
                        path,
                        None,
                        None,
                    );
                }
            }
        }

        // STUB 0x09A branch points: consume every accepted receipt in a burst so a
        // trailing MPP/padding frame cannot hide a diverge/merge stub.
        if inputs.captures.contains_key("navi_stub") {
            let pt = &inputs.pt;
            let mut latest = self.observed[1];
            if let (Some(state), Some(msg), Some(off_idx)) = (
                pt.states.get(&0x9a),
                pt.dbc.messages.get(&0x9a),
                signal_index(pt, 0x9a, "STUB_OFFSET"),
            ) {
                let count = state.all_values.get(off_idx).map_or(0, Vec::len);
                if msg.size == 24
                    && count > 0
                    && count <= state.timestamps.len()
                    && state.all_values.iter().all(|v| v.len() == count)
                {
                    if let (
                        Some(path_idx),
                        Some(btype_idx),
                        Some(ang_idx),
                        Some(spf_idx),
                        Some(attr_idx),
                        Some(fow_idx),
                    ) = (
                        signal_index(pt, 0x9a, "STUB_PATH_INDEX"),
                        signal_index(pt, 0x9a, "STUB_BRANCH_TYPE"),
                        signal_index(pt, 0x9a, "STUB_TURN_ANGLE"),
                        signal_index(pt, 0x9a, "STUB_SUB_PATH_FLAGS"),
                        signal_index(pt, 0x9a, "STUB_ROAD_ATTR"),
                        signal_index(pt, 0x9a, "STUB_LANE_FOW"),
                    ) {
                        let start = state.timestamps.len() - count;
                        let floor = self.observed[1].max(effective_reset);
                        for i in 0..count {
                            let stamp = state.timestamps[start + i];
                            if stamp == 0
                                || !pt
                                    .last_update
                                    .checked_sub(stamp)
                                    .is_some_and(|age| age <= 2_000_000_000)
                                || stamp <= floor
                            {
                                continue;
                            }
                            latest = latest.max(stamp);
                            let kind = match state.all_values[btype_idx][i] as u8 {
                                0x49 => 1,
                                1 => 2,
                                _ => continue,
                            };
                            let path = state.all_values[path_idx][i] as u8;
                            let offset = state.all_values[off_idx][i];
                            if matches!(path, 0 | 63)
                                || !(0. ..=2500.).contains(&offset)
                                || self.route.is_some_and(|(_, p)| p != path)
                            {
                                continue;
                            }
                            let angle = state.all_values[ang_idx][i];
                            let side = if angle > 0. {
                                2
                            } else if angle < 0. {
                                1
                            } else {
                                0
                            };
                            let attrs = (
                                state.all_values[spf_idx][i] as u8,
                                state.all_values[attr_idx][i] as u8,
                                state.all_values[fow_idx][i] as u8,
                            );
                            self.add(
                                Zone {
                                    start: odom + offset,
                                    end: odom + offset + 30.,
                                    kind,
                                    side,
                                    lane: 0,
                                    taper: false,
                                },
                                offset,
                                0.,
                                path,
                                Some(angle),
                                Some(attrs),
                            );
                        }
                    }
                }
            }
            self.observed[1] = latest;
        }

        self.exits.retain(|p| p.position + p.length >= odom - 60.);
        self.zones.retain(|p| p.end >= odom);
        let mut exits = out
            .reborrow()
            .init_vehicle_navi_exit_points(self.exits.len() as u32);
        for (i, p) in self.exits.iter().enumerate() {
            let mut e = exits.reborrow().get(i as u32);
            e.set_source(p.source);
            e.set_side(p.side);
            e.set_distance((p.position - odom) as f32);
            e.set_length(p.length as f32);
        }
        out.set_vehicle_navi_frw_info(0);
        out.set_vehicle_navi_junction_type(0);
        out.set_vehicle_navi_junction_side(0);
        out.set_vehicle_navi_junction_distance(0.);
        out.set_vehicle_navi_junction_lane(0);
        if hda_fresh && (1..=3).contains(&link) {
            out.set_vehicle_navi_frw_info(fork);
            if let Some(z) = self
                .zones
                .iter()
                .filter(|p| self.route.is_some() && p.start <= odom + 600.)
                .min_by(|a, b| {
                    (a.start - odom)
                        .max(0.)
                        .total_cmp(&(b.start - odom).max(0.))
                        .then_with(|| b.taper.cmp(&a.taper))
                })
            {
                out.set_vehicle_navi_junction_type(z.kind);
                out.set_vehicle_navi_junction_side(z.side);
                out.set_vehicle_navi_junction_distance((z.start - odom).max(0.) as f32);
                out.set_vehicle_navi_junction_lane(z.lane);
            } else if (1..=4).contains(&fork) {
                out.set_vehicle_navi_junction_type(1);
                out.set_vehicle_navi_junction_distance(500.);
            }
        }
        let isolated =
            self.isolated_right_fork(link, hda_fresh && !tbt_pending, odom, out.reborrow_as_reader());
        out.set_vehicle_navi_isolated_right_fork(isolated);
        self.fork_lane.update(
            &inputs.pt,
            odom,
            out.reborrow(),
            hda_fresh && link == 1 && !tbt_pending,
            effective_reset,
        );
        self.fork_preview.update(
            &inputs.pt,
            odom,
            out.reborrow(),
            hda_fresh && (1..=3).contains(&link),
            effective_reset,
            tbt_pending,
            &self.exits,
            tbt_anchor,
            tbt_odom,
            link == 1,
        );
        Ok(())
    }
}

// ---------- Ev4ForkLane (port of opendbc/car/hyundai/ev4_fork_lane.py) ----------

const FORK_LANE_FRESH_NS: u64 = 450_000_000;
const FORK_LANE_STABLE_NS: u64 = 250_000_000;
const FORK_LANE_MAX_AGE_NS: u64 = 150_000_000_000;
const FORK_LANE_PATH: u8 = 8;
const FORK_LANE_WINDOW_M: f64 = 150.;
const FORK_LANE_TAPER_WINDOW_M: f64 = 50.;
const FORK_LANE_SHORT_TAPER_M: f64 = 100.;

#[derive(Clone, Copy)]
struct ForkLeg {
    stamp: u64,
    offset: i32,
    target: f64,
    angle: f64,
    lanes: u8,
    form: u8,
    routed: bool,
}

#[derive(Clone, Copy)]
struct ForkPair {
    primary: ForkLeg,
    other: ForkLeg,
    selected: bool,
}

#[derive(Clone, Copy)]
struct ForkTaper {
    stamp: u64,
    start: f64,
    end: f64,
    lane: u8,
    mainline: u8,
}

#[derive(Default)]
struct Ev4ForkLane {
    last_time: u64,
    distance: f64,
    segments: VecDeque<(u64, i32, u8, u8)>,
    legs: VecDeque<ForkLeg>,
    forks: VecDeque<ForkPair>,
    tapers: VecDeque<ForkTaper>,
    receipts: BTreeMap<u32, (u64, [u8; 8])>,
    lanes: Option<(u8, u8, u8)>,
    lane_since: u64,
    confirmed: Option<(u64, i8, u8)>,
    prep_confirmed: Option<(u64, i8, u8)>,
    opening_since: u64,
}

fn push_bounded<T>(deque: &mut VecDeque<T>, value: T, max_len: usize) {
    if deque.len() == max_len {
        deque.pop_front();
    }
    deque.push_back(value);
}

impl Ev4ForkLane {
    fn clear(&mut self) {
        self.segments.clear();
        self.legs.clear();
        self.forks.clear();
        self.tapers.clear();
        self.receipts.clear();
        self.lanes = None;
        self.confirmed = None;
        self.prep_confirmed = None;
    }

    fn receive(&mut self, address: u32, stamp: u64, pt: &Parser, base: u8) {
        match address {
            0x099 => {
                let (Some(offset), Some(calc), Some(path), Some(lanes), Some(form)) = (
                    current_signal(pt, 0x099, "SEGMENT_OFFSET"),
                    current_signal(pt, 0x099, "SEGMENT_CALCULATED_ROUTE"),
                    current_signal(pt, 0x099, "SEGMENT_PATH_INDEX"),
                    current_signal(pt, 0x099, "SEGMENT_LANE_COUNT"),
                    current_signal(pt, 0x099, "SEGMENT_FOW"),
                ) else {
                    self.clear();
                    return;
                };
                let offset = offset as i32;
                if calc != 1. || path != f64::from(FORK_LANE_PATH) || offset == 8191 {
                    self.clear();
                } else if offset > 0 {
                    push_bounded(&mut self.segments, (stamp, offset, lanes as u8, form as u8), 8);
                }
            }
            0x094 => {
                let (
                    Some(raw),
                    Some(length),
                    Some(offset),
                    Some(path),
                    Some(ptype),
                    Some(v0),
                ) = (
                    current_signal(pt, 0x094, "PROSHORT_VALUE_1"),
                    current_signal(pt, 0x094, "PROSHORT_DISTANCE"),
                    current_signal(pt, 0x094, "PROSHORT_OFFSET"),
                    current_signal(pt, 0x094, "PROSHORT_PATH_INDEX"),
                    current_signal(pt, 0x094, "PROSHORT_PROFILE_TYPE"),
                    current_signal(pt, 0x094, "PROSHORT_VALUE_0"),
                ) else {
                    return;
                };
                let raw = raw as i32;
                let length = length as i32;
                let offset = offset as i32;
                if path == f64::from(FORK_LANE_PATH)
                    && ptype == 16.
                    && v0 == 1.
                    && (1..=2500).contains(&offset)
                    && (1..1023).contains(&length)
                    && (2..=12).contains(&raw)
                    && raw % 2 == 0
                {
                    let start = self.distance + f64::from(offset);
                    push_bounded(
                        &mut self.tapers,
                        ForkTaper {
                            stamp,
                            start,
                            end: start + f64::from(2 * length),
                            lane: (raw / 2) as u8,
                            mainline: base,
                        },
                        16,
                    );
                }
            }
            0x09a => {
                let (
                    Some(offset),
                    Some(path),
                    Some(angle),
                    Some(lanes),
                    Some(form),
                    Some(routed),
                    Some(btype),
                    Some(spf),
                ) = (
                    current_signal(pt, 0x09a, "STUB_OFFSET"),
                    current_signal(pt, 0x09a, "STUB_PATH_INDEX"),
                    current_signal(pt, 0x09a, "STUB_TURN_ANGLE"),
                    current_signal(pt, 0x09a, "STUB_LANE_COUNT_RAW"),
                    current_signal(pt, 0x09a, "STUB_FOW"),
                    current_signal(pt, 0x09a, "STUB_ROUTE_FLAG"),
                    current_signal(pt, 0x09a, "STUB_BRANCH_TYPE"),
                    current_signal(pt, 0x09a, "STUB_SUB_PATH_FLAGS"),
                ) else {
                    return;
                };
                let offset = offset as i32;
                if path != f64::from(FORK_LANE_PATH) || !(1..=2500).contains(&offset) {
                    return;
                }
                let leg = ForkLeg {
                    stamp,
                    offset,
                    target: self.distance + f64::from(offset),
                    angle,
                    lanes: lanes as u8,
                    form: form as u8,
                    routed: routed != 0.,
                };
                let btype = btype as u8;
                if btype == 0xa9 && spf == 0. {
                    push_bounded(&mut self.legs, leg, 8);
                } else if btype == 0x49 {
                    let primary: Vec<ForkLeg> = self
                        .legs
                        .iter()
                        .copied()
                        .filter(|p| {
                            stamp > p.stamp
                                && stamp - p.stamp <= 850_000_000
                                && (p.offset - offset).abs() < 30
                                && (p.target - leg.target).abs() < 30.
                        })
                        .collect();
                    if primary.len() != 1 {
                        return;
                    }
                    let p = primary[0];
                    let matches: Vec<(u8, u8)> = self
                        .segments
                        .iter()
                        .filter(|&&(ts, off, _, _)| {
                            ts.abs_diff(p.stamp) <= 150_000_000 && off == p.offset
                        })
                        .map(|&(_, _, n, form)| (n, form))
                        .collect();
                    let selected =
                        p.routed && leg.routed && matches.len() == 1 && matches[0] == (p.lanes, p.form);
                    push_bounded(
                        &mut self.forks,
                        ForkPair {
                            primary: p,
                            other: leg,
                            selected,
                        },
                        16,
                    );
                }
            }
            _ => {}
        }
    }

    fn update(
        &mut self,
        pt: &Parser,
        distance: f64,
        mut out: car_state::Builder<'_>,
        live: bool,
        reset_time: u64,
    ) {
        out.set_vehicle_navi_fork_lane(0);
        out.set_vehicle_navi_fork_prep_lane(0);
        out.set_vehicle_navi_fork_lane_hold(false);
        let previous_opening = self.opening_since;
        self.opening_since = 0;
        out.set_vehicle_navi_fork_lane_opening_mono_time(0);
        let now = pt.last_update;
        let previous = self.last_time;
        self.last_time = now;

        let (
            tbt,
            base,
            turn_source,
            unconfirmed,
            lane,
            count,
            route_state,
            turn,
            remaining,
            v_ego,
        ) = {
            let r = out.reborrow_as_reader();
            (
                r.get_vehicle_navi_stock_tbt_mono_time(),
                r.get_vehicle_navi_mapped_lane_count(),
                r.get_vehicle_navi_turn_source(),
                r.get_vehicle_navi_turn_distance_unconfirmed(),
                r.get_vehicle_navi_current_lane(),
                r.get_vehicle_navi_lane_count(),
                r.get_vehicle_navi_curve_route_state(),
                r.get_vehicle_navi_turn_info(),
                f64::from(r.get_vehicle_navi_turn_distance()),
                f64::from(r.get_v_ego()),
            )
        };

        if !live
            || tbt == 0
            || !now
                .checked_sub(tbt)
                .is_some_and(|age| age <= FORK_LANE_FRESH_NS)
            || turn_source != 1
            || unconfirmed
            || !distance.is_finite()
            || !(1..=5).contains(&base)
            || current_signal(pt, 0x363, "POS_PATH_INDEX_RAW") != Some(f64::from(FORK_LANE_PATH))
            || !canfd_checksum_valid(pt, 0x363, 16)
            || !canfd_checksum_valid(pt, 0x364, 16)
        {
            self.clear();
            return;
        }
        if all_signal(pt, 0x2a3, "TBT_DISPLAY_TYPE").is_some_and(|s| s.len() > 1)
            || all_signal(pt, 0x363, "POS_PATH_INDEX_RAW")
                .is_some_and(|s| s.iter().any(|&p| p != f64::from(FORK_LANE_PATH)))
            || all_signal(pt, 0x364, "LinkClass").is_some_and(|s| s.iter().any(|&l| l != 1.))
        {
            self.clear();
            return;
        }
        if !now
            .checked_sub(previous)
            .is_some_and(|dt| dt <= FORK_LANE_FRESH_NS)
            || distance < self.distance - 0.5
            || reset_time > previous
        {
            self.clear();
            self.distance = distance;
        }
        self.distance = self.distance.max(distance);

        let mut packets: Vec<(u64, u32)> = Vec::new();
        for (address, key, size) in [
            (0x099u32, "SEGMENT_OFFSET", 24usize),
            (0x094u32, "PROSHORT_OFFSET", 32usize),
            (0x09au32, "STUB_OFFSET", 24usize),
        ] {
            let Some(samples) = all_signal(pt, address, key) else {
                continue;
            };
            if samples.is_empty() {
                continue;
            }
            if samples.len() != 1 || !canfd_checksum_valid(pt, address, size) {
                self.clear();
                return;
            }
            let stamp = pt
                .states
                .get(&address)
                .and_then(|s| s.timestamps.back().copied())
                .unwrap_or(0);
            if !(stamp > previous.max(reset_time) && stamp <= now) {
                continue;
            }
            let Some(raw_slice) = pt.raw.get(&address).and_then(|d| d.get(8..16)) else {
                self.clear();
                return;
            };
            let raw: [u8; 8] = raw_slice.try_into().unwrap();
            if raw == [0xff; 8] || (address != 0x099 && raw == [0u8; 8]) {
                continue;
            }
            if address == 0x099 && current_signal(pt, 0x099, "SEGMENT_CALCULATED_ROUTE") != Some(1.)
            {
                self.clear();
                return;
            }
            let prev = self.receipts.insert(address, (stamp, raw));
            if prev.is_none_or(|(ps, pr)| pr != raw || stamp.saturating_sub(ps) >= FORK_LANE_STABLE_NS)
            {
                packets.push((stamp, address));
            }
        }
        packets.sort();
        for (stamp, address) in packets {
            self.receive(address, stamp, pt, base);
        }

        let previous_fork = self.confirmed.take();
        let previous_prep = self.prep_confirmed.take();
        if self.lanes != Some((lane, count, base)) {
            self.lanes = Some((lane, count, base));
            self.lane_since = now;
        }
        if !(!self.forks.is_empty()
            && route_state == 1
            && lane >= 1
            && lane <= count
            && count <= 6
            && base >= 2
            && (count == base || count == base + 1))
        {
            return;
        }
        if !matches!(turn, 3 | 4) || !(30. ..=2500.).contains(&remaining) {
            return;
        }
        let ahead: Vec<ForkPair> = self
            .forks
            .iter()
            .copied()
            .filter(|f| {
                now.checked_sub(f.other.stamp)
                    .is_some_and(|age| age <= FORK_LANE_MAX_AGE_NS)
                    && f.other.target > self.distance - 40.
            })
            .collect();
        let matches: Vec<ForkPair> = ahead
            .iter()
            .copied()
            .filter(|f| (f.other.target - self.distance - remaining).abs() <= FORK_LANE_WINDOW_M)
            .collect();
        if matches.len() != 1 || !matches[0].selected {
            return;
        }
        let (p, other) = (matches[0].primary, matches[0].other);
        let key = (other.stamp, turn, base);
        let stable = now
            .checked_sub(self.lane_since)
            .is_some_and(|dt| dt >= FORK_LANE_STABLE_NS);
        // A distant forecast must not confirm an exit opening during camera debounce.
        let near = remaining <= 700. && (stable || previous_fork == Some(key));
        let earlier = ahead.iter().any(|f| f.other.target < other.target - 50.);
        let prep = count == base
            && !earlier
            && (stable || previous_prep == Some(key))
            && (other.target - self.distance - remaining).abs() <= 100.;
        if !near && !prep {
            return;
        }
        let delta = p.angle - other.angle;
        if !((1..=5).contains(&p.lanes)
            && (1..=5).contains(&other.lanes)
            && p.angle.abs() <= 60.
            && other.angle.abs() <= 60.
            && (5. ..=80.).contains(&delta.abs()))
        {
            return;
        }
        if turn == 3 {
            if delta < 0.
                && p.angle <= 0.
                && p.lanes < base
                && (p.lanes + other.lanes == base || p.lanes + other.lanes == base + 1)
            {
                if prep {
                    out.set_vehicle_navi_fork_prep_lane(lane.min(p.lanes));
                    self.prep_confirmed = Some(key);
                }
                if near {
                    out.set_vehicle_navi_fork_lane(lane.min(p.lanes));
                    out.set_vehicle_navi_fork_lane_hold(lane <= p.lanes);
                    self.confirmed = Some(key);
                }
            }
            return;
        }
        if delta <= 0. || p.angle <= 0. {
            return;
        }
        let tapers: Vec<ForkTaper> = self
            .tapers
            .iter()
            .copied()
            .filter(|t| {
                now.checked_sub(t.stamp)
                    .is_some_and(|age| age <= FORK_LANE_MAX_AGE_NS)
                    && (t.end - other.target).abs() <= FORK_LANE_TAPER_WINDOW_M
            })
            .collect();
        if tapers.len() != 1 {
            return;
        }
        let taper = tapers[0];
        if taper.lane != base + 1 && !(taper.lane == base && base == taper.mainline + 1) {
            return;
        }
        if prep
            && taper.lane == base + 1
            && taper.mainline == base
            && (taper.end - other.target).abs() <= 15.
        {
            out.set_vehicle_navi_fork_prep_lane(base);
            self.prep_confirmed = Some(key);
        }
        if !near {
            return;
        }
        out.set_vehicle_navi_fork_lane(base + 1);
        let opening = stable && count == base + 1 && !earlier && self.distance >= taper.start;
        out.set_vehicle_navi_fork_lane_hold(lane > base || (lane == base && !opening));
        if previous_fork == Some(key)
            && lane == base
            && count == base + 1
            && !earlier
            && taper.lane == base + 1
            && taper.mainline == base
            && taper.end - taper.start <= FORK_LANE_SHORT_TAPER_M
            && (taper.end - other.target).abs() <= 10.
            && (other.target - self.distance - remaining).abs() <= 30.
            && v_ego.is_finite()
            && v_ego > 0.
            && self.distance >= taper.start - (10.0_f64).min(v_ego * (FORK_LANE_STABLE_NS as f64) / 1e9)
            && self.distance < taper.end
        {
            self.opening_since = if previous_opening != 0 {
                previous_opening
            } else {
                now
            };
            out.set_vehicle_navi_fork_lane_opening_mono_time(self.opening_since);
        }
        self.confirmed = Some(key);
    }
}

// ---------- Ev4ForkPreview (port of opendbc/car/hyundai/ev4_fork_preview.py) ----------

const PREVIEW_PAIR_NS: u64 = 1_100_000_000;
const PREVIEW_STUB_FIRST_NS: u64 = 60_000_000_000;
const PREVIEW_PAIR_M: f64 = 15.0;
const PREVIEW_ALTERNATE_LEAD_NS: u64 = 2_000_000_000;
const PREVIEW_CONFIRM_NS: u64 = 1_000_000_000;
const PREVIEW_MAX_TBT_GAP_NS: u64 = 550_000_000;
const PREVIEW_MAX_PROJECTED_STEP_NS: u64 = 1_250_000_000;
const PREVIEW_MAINLINE: u8 = 3;
const PREVIEW_MAINLINE_TOLERANCE_M: f64 = 20.0;
const PREVIEW_REPEAT_NS: u64 = 3_000_000_000;
const PREVIEW_REPEAT_M: f64 = 20.0;
const PREVIEW_MAX_AGE_NS: u64 = 180_000_000_000;
const PREVIEW_MAX_OFFSET_M: i32 = 2000;

#[derive(Clone, Copy)]
struct PreviewSegment {
    timestamp: u64,
    target: f64,
    attributes: (i32, i32, i32),
}

#[derive(Clone, Copy)]
struct PreviewStub {
    id: u64,
    timestamp: u64,
    target: f64,
    attributes: (i32, i32, i32),
    angle: f64,
    alternate_side: u8,
}

impl PreviewStub {
    fn side(self) -> u8 {
        if self.angle > -180. && self.angle < 0. {
            1
        } else if self.angle > 0. && self.angle < 180. {
            2
        } else {
            0
        }
    }
}

#[derive(Clone, Copy)]
struct PreviewFork {
    target: f64,
    side: u8,
    stub: PreviewStub,
}

#[derive(Clone, Copy)]
struct Countdown {
    stub_id: u64,
    carplay: bool,
    icon: u8,
    step_time: u64,
    start: u64,
    last: u64,
    initial_m: u32,
    last_m: u32,
}

enum PreviewPacket {
    Segment {
        slot1_padding: bool,
        path1: i32,
        route1: i32,
        offset2: i32,
        path2: i32,
        route2: i32,
        road2: i32,
        form2: i32,
        lanes2: i32,
    },
    Stub {
        offset: i32,
        path: i32,
        kind: u8,
        spf: u8,
        road: i32,
        form: i32,
        lanes: i32,
        angle: f64,
    },
}

#[derive(Default)]
struct Ev4ForkPreview {
    segments: VecDeque<PreviewSegment>,
    stubs: VecDeque<PreviewStub>,
    forks: Vec<PreviewFork>,
    alternates: VecDeque<PreviewStub>,
    countdown: Option<Countdown>,
    last_time: u64,
    last_distance: f64,
    primary: Option<i32>,
    recent: Option<PreviewFork>,
    reset_at: u64,
    next_stub_id: u64,
}

impl Ev4ForkPreview {
    fn clear(&mut self, route_reset: bool) {
        if !route_reset {
            self.recent = None;
        } else if let Some(first) = self.forks.first().copied().filter(|f| f.side != 0) {
            self.recent = Some(first);
            self.reset_at = self.last_time;
        }
        self.segments.clear();
        self.stubs.clear();
        self.alternates.clear();
        self.countdown = None;
        self.forks.clear();
        self.primary = None;
    }

    fn pair(&mut self, target: f64, distance: f64) {
        let seg_indices: Vec<usize> = self
            .segments
            .iter()
            .enumerate()
            .filter(|(_, s)| (s.target - target).abs() <= PREVIEW_PAIR_M)
            .map(|(i, _)| i)
            .collect();
        let stub_indices: Vec<usize> = self
            .stubs
            .iter()
            .enumerate()
            .filter(|(_, s)| s.target > distance && (s.target - target).abs() <= PREVIEW_PAIR_M)
            .map(|(i, _)| i)
            .collect();
        if seg_indices.len() != 1 || stub_indices.len() != 1 {
            return;
        }
        let seg_idx = seg_indices[0];
        let stub_idx = stub_indices[0];
        let segment = self.segments[seg_idx];
        let stub = self.stubs[stub_idx];
        if stub.side() == 0 || segment.attributes != stub.attributes {
            return;
        }
        if self
            .segments
            .iter()
            .enumerate()
            .any(|(i, s)| i != seg_idx && (s.target - stub.target).abs() <= PREVIEW_PAIR_M)
        {
            return;
        }
        if self.stubs.iter().enumerate().any(|(i, s)| {
            i != stub_idx && s.target > distance && (s.target - segment.target).abs() <= PREVIEW_PAIR_M
        }) {
            return;
        }
        self.segments.remove(seg_idx);
        self.stubs.remove(stub_idx);
        if self
            .forks
            .iter()
            .any(|f| (f.stub.target - stub.target).abs() <= PREVIEW_PAIR_M)
        {
            return;
        }
        let fork = if let Some(prev) = self.recent.filter(|p| {
            p.target > distance
                && (p.target - stub.target).abs() <= PREVIEW_REPEAT_M
                && p.stub.angle == stub.angle
                && p.stub.attributes == stub.attributes
        }) {
            self.recent = None;
            PreviewFork { stub, ..prev }
        } else {
            PreviewFork {
                target: stub.target,
                side: stub.side(),
                stub,
            }
        };
        self.forks.push(fork);
        self.forks.sort_by(|a, b| a.target.total_cmp(&b.target));
        self.forks.truncate(16);
    }

    #[allow(clippy::too_many_arguments)]
    fn on_segment(
        &mut self,
        slot1_padding: bool,
        path1: i32,
        route1: i32,
        offset2: i32,
        path2: i32,
        route2: i32,
        road2: i32,
        form2: i32,
        lanes2: i32,
        timestamp: u64,
        distance: f64,
    ) {
        if !slot1_padding {
            if !matches!(route1, 0 | 1) || path1 != 8 {
                self.clear(true);
                return;
            }
            if self.primary.is_some_and(|p| p != route1) {
                self.clear(true);
            }
            self.primary = Some(route1);
        }
        if path2 != 9
            || route2 != 0
            || !(1..=PREVIEW_MAX_OFFSET_M).contains(&offset2)
            || !matches!(road2, 1 | 2)
            || !matches!(form2, 2 | 3 | 5 | 7)
            || !(1..=9).contains(&lanes2)
        {
            return;
        }
        let target = distance + f64::from(offset2);
        let attributes = (road2, form2, lanes2);
        if !self
            .segments
            .iter()
            .any(|s| (s.target - target).abs() <= PREVIEW_PAIR_M && s.attributes == attributes)
        {
            push_bounded(
                &mut self.segments,
                PreviewSegment {
                    timestamp,
                    target,
                    attributes,
                },
                16,
            );
            self.pair(target, distance);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_stub(
        &mut self,
        offset: i32,
        path: i32,
        kind: u8,
        spf: u8,
        road: i32,
        form: i32,
        lanes: i32,
        angle: f64,
        timestamp: u64,
        distance: f64,
    ) {
        if path != 8 || !matches!(kind, 0x49 | 0xa9) || !(1..=PREVIEW_MAX_OFFSET_M).contains(&offset)
        {
            return;
        }
        let target = distance + f64::from(offset);
        let attributes = (road, form, lanes);
        let id = self.next_stub_id;
        self.next_stub_id = self.next_stub_id.wrapping_add(1);
        let mut stub = PreviewStub {
            id,
            timestamp,
            target,
            attributes,
            angle,
            alternate_side: 0,
        };
        while self
            .alternates
            .front()
            .is_some_and(|a| timestamp > a.timestamp && timestamp - a.timestamp > PREVIEW_ALTERNATE_LEAD_NS)
        {
            self.alternates.pop_front();
        }
        if kind == 0xa9 {
            if spf == 0 {
                push_bounded(&mut self.alternates, stub, 32);
            }
            return;
        }
        for fork in &mut self.forks {
            if (fork.stub.target - target).abs() <= PREVIEW_PAIR_M {
                if fork.side != stub.side() {
                    fork.side = 0;
                }
                return;
            }
        }
        if !self.stubs.iter().any(|s| {
            (s.target - target).abs() <= PREVIEW_PAIR_M
                && s.angle == stub.angle
                && s.attributes == attributes
        }) {
            let mut angles: Vec<f64> = Vec::new();
            for alt in self
                .alternates
                .iter()
                .filter(|s| s.timestamp < timestamp && (s.target - target).abs() <= PREVIEW_PAIR_M)
            {
                if !angles.contains(&alt.angle) {
                    angles.push(alt.angle);
                }
            }
            if angles.len() == 1 {
                let alt_angle = angles[0];
                if alt_angle * stub.angle < 0. && alt_angle.abs().max(stub.angle.abs()) < 45. {
                    stub.alternate_side = if alt_angle < 0. { 1 } else { 2 };
                }
            }
            push_bounded(&mut self.stubs, stub, 32);
            self.pair(target, distance);
        }
    }

    fn guidance_side(
        &self,
        out: car_state::Reader<'_>,
        pending: bool,
        mainline: bool,
        anchor: Option<(i8, u8, u32, bool)>,
    ) -> u8 {
        if out.get_vehicle_navi_turn_source() != 1
            || pending
            || out.get_vehicle_navi_turn_distance_unconfirmed()
        {
            return 0;
        }
        let icon = out.get_vehicle_navi_turn_display_type();
        let info = out.get_vehicle_navi_turn_info();
        if mainline
            && icon == 0x41
            && info == 9
            && anchor.is_some_and(|a| a.3 && a.2 > 0 && a.2 < 1000)
        {
            return PREVIEW_MAINLINE;
        }
        let fork = self.forks[0];
        if icon == 0x95 || !matches!(info, 3 | 4) {
            return 0;
        }
        let side = (info - 2) as u8;
        if side == fork.side || side == fork.stub.alternate_side {
            side
        } else {
            0
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn confirm_countdown(
        &mut self,
        fork: PreviewFork,
        now: u64,
        receipt: u64,
        anchor: Option<(i8, u8, u32, bool)>,
        tbt_odom: f64,
        distance: f64,
        mut ahead: f64,
        exit_points: &[ExitPoint],
    ) -> bool {
        let Some((_, icon, meters, carplay)) = anchor else {
            self.countdown = None;
            return false;
        };
        if receipt < fork.stub.timestamp
            || !now
                .checked_sub(receipt)
                .is_some_and(|age| age <= PREVIEW_MAX_TBT_GAP_NS)
        {
            self.countdown = None;
            return false;
        }
        let prev = self.countdown.filter(|p| {
            p.stub_id == fork.stub.id
                && p.carplay == carplay
                && p.icon == icon
                && receipt
                    .checked_sub(p.last)
                    .is_some_and(|gap| gap <= PREVIEW_MAX_TBT_GAP_NS)
                && meters <= p.last_m
        });
        let held = prev.is_some_and(|p| meters == p.last_m);
        if carplay && meters < 1000 {
            if held
                && prev.is_some_and(|p| {
                    now.saturating_sub(p.step_time) > PREVIEW_MAX_PROJECTED_STEP_NS
                })
            {
                self.countdown = None;
                return false;
            }
            ahead = if held {
                f64::from(meters) - (distance - tbt_odom).max(0.)
            } else {
                f64::from(meters)
            };
        }
        if carplay
            && icon == 0x41
            && (distance + ahead - fork.target).abs() > PREVIEW_MAINLINE_TOLERANCE_M
        {
            self.countdown = None;
            return false;
        }
        if !self.distance_matches(fork, distance, ahead, exit_points) {
            self.countdown = None;
            return false;
        }
        let Some(prev) = prev else {
            self.countdown = Some(Countdown {
                stub_id: fork.stub.id,
                carplay,
                icon,
                step_time: receipt,
                start: receipt,
                last: receipt,
                initial_m: meters,
                last_m: meters,
            });
            return false;
        };
        if receipt != prev.last {
            self.countdown = Some(Countdown {
                last: receipt,
                last_m: meters,
                step_time: if held { prev.step_time } else { receipt },
                ..prev
            });
        }
        receipt.saturating_sub(prev.start) >= PREVIEW_CONFIRM_NS && meters < prev.initial_m
    }

    fn distance_matches(
        &self,
        fork: PreviewFork,
        distance: f64,
        ahead: f64,
        exit_points: &[ExitPoint],
    ) -> bool {
        let remaining = fork.target - distance;
        let tolerance = (0.1 * remaining).clamp(20.0, 100.0);
        if !(ahead > 0. && (ahead - remaining).abs() <= tolerance) {
            return false;
        }
        let target = distance + ahead;
        if self.forks[1..]
            .iter()
            .any(|f| (f.target - target).abs() <= tolerance)
        {
            return false;
        }
        !exit_points.iter().any(|p| {
            p.source == 1
                && p.position > distance
                && (p.position - fork.stub.target).abs() > PREVIEW_PAIR_M
                && (p.position - target).abs() <= tolerance
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        pt: &Parser,
        distance: f64,
        mut out: car_state::Builder<'_>,
        live: bool,
        reset_time: u64,
        pending: bool,
        exit_points: &[ExitPoint],
        tbt_anchor: Option<(i8, u8, u32, bool)>,
        tbt_odom: f64,
        mainline: bool,
    ) {
        let now = pt.last_update;
        let previous = self.last_time;
        self.last_time = now;
        if !live || !distance.is_finite() || now < previous || distance < self.last_distance - 0.5 {
            self.clear(false);
            self.last_distance = if distance.is_finite() { distance } else { 0.0 };
            return;
        }
        let distance = distance.max(self.last_distance);
        self.last_distance = distance;
        if now - previous > 2_000_000_000 {
            self.clear(false);
        } else if reset_time > previous {
            self.clear(true);
        }
        if now.saturating_sub(self.reset_at) > PREVIEW_REPEAT_NS {
            self.recent = None;
        }

        let mut packets: Vec<(u64, u32, PreviewPacket)> = Vec::new();
        // Segment 0x099 burst
        if let (Some(state), Some(msg)) = (pt.states.get(&0x099), pt.dbc.messages.get(&0x099)) {
            if let Some(key_idx) = signal_index(pt, 0x099, "SEGMENT_OFFSET_2") {
                let count = state.all_values.get(key_idx).map_or(0, Vec::len);
                if count > 0 {
                    if msg.size != 24
                        || pt.raw.get(&0x099).map(Vec::len) != Some(24)
                        || count > state.timestamps.len()
                        || state.all_values.iter().any(|v| v.len() != count)
                    {
                        self.clear(false);
                        return;
                    }
                    let byte_indices: Option<[usize; 8]> = [
                        "BYTE_1", "BYTE_2", "BYTE_3", "BYTE_4", "BYTE_5", "BYTE_6", "BYTE_7",
                        "BYTE_8",
                    ]
                    .into_iter()
                    .map(|n| signal_index(pt, 0x099, n))
                    .collect::<Option<Vec<_>>>()
                    .and_then(|v| v.try_into().ok());
                    if let (
                        Some(bytes_idx),
                        Some(path1_idx),
                        Some(route1_idx),
                        Some(path2_idx),
                        Some(route2_idx),
                        Some(road2_idx),
                        Some(form2_idx),
                        Some(lanes2_idx),
                    ) = (
                        byte_indices,
                        signal_index(pt, 0x099, "SEGMENT_PATH_INDEX"),
                        signal_index(pt, 0x099, "SEGMENT_CALCULATED_ROUTE"),
                        signal_index(pt, 0x099, "SEGMENT_PATH_INDEX_2"),
                        signal_index(pt, 0x099, "SEGMENT_CALCULATED_ROUTE_2"),
                        signal_index(pt, 0x099, "SEGMENT_FUNCTIONAL_ROAD_CLASS_2"),
                        signal_index(pt, 0x099, "SEGMENT_FOW_2"),
                        signal_index(pt, 0x099, "SEGMENT_LANE_COUNT_2"),
                    ) {
                        let start = state.timestamps.len() - count;
                        let floor = previous.max(reset_time);
                        for i in 0..count {
                            let ts = state.timestamps[start + i];
                            if ts > 0
                                && now.checked_sub(ts).is_some_and(|a| a <= 2_000_000_000)
                                && ts > floor
                            {
                                let slot1_padding = bytes_idx
                                    .iter()
                                    .all(|&idx| state.all_values[idx][i] == 255.);
                                packets.push((
                                    ts,
                                    0x099,
                                    PreviewPacket::Segment {
                                        slot1_padding,
                                        path1: state.all_values[path1_idx][i] as i32,
                                        route1: state.all_values[route1_idx][i] as i32,
                                        offset2: state.all_values[key_idx][i] as i32,
                                        path2: state.all_values[path2_idx][i] as i32,
                                        route2: state.all_values[route2_idx][i] as i32,
                                        road2: state.all_values[road2_idx][i] as i32,
                                        form2: state.all_values[form2_idx][i] as i32,
                                        lanes2: state.all_values[lanes2_idx][i] as i32,
                                    },
                                ));
                            }
                        }
                    }
                }
            }
        }
        // Stub 0x09A burst
        if let (Some(state), Some(msg)) = (pt.states.get(&0x09a), pt.dbc.messages.get(&0x09a)) {
            if let Some(key_idx) = signal_index(pt, 0x09a, "STUB_OFFSET") {
                let count = state.all_values.get(key_idx).map_or(0, Vec::len);
                if count > 0 {
                    if msg.size != 24
                        || pt.raw.get(&0x09a).map(Vec::len) != Some(24)
                        || count > state.timestamps.len()
                        || state.all_values.iter().any(|v| v.len() != count)
                    {
                        self.clear(false);
                        return;
                    }
                    if let (
                        Some(path_idx),
                        Some(kind_idx),
                        Some(spf_idx),
                        Some(road_idx),
                        Some(form_idx),
                        Some(lanes_idx),
                        Some(ang_idx),
                    ) = (
                        signal_index(pt, 0x09a, "STUB_PATH_INDEX"),
                        signal_index(pt, 0x09a, "STUB_BRANCH_TYPE"),
                        signal_index(pt, 0x09a, "STUB_SUB_PATH_FLAGS"),
                        signal_index(pt, 0x09a, "STUB_ROAD_CLASS_RAW"),
                        signal_index(pt, 0x09a, "STUB_FOW"),
                        signal_index(pt, 0x09a, "STUB_LANE_COUNT_RAW"),
                        signal_index(pt, 0x09a, "STUB_TURN_ANGLE"),
                    ) {
                        let start = state.timestamps.len() - count;
                        let floor = previous.max(reset_time);
                        for i in 0..count {
                            let ts = state.timestamps[start + i];
                            if ts > 0
                                && now.checked_sub(ts).is_some_and(|a| a <= 2_000_000_000)
                                && ts > floor
                            {
                                packets.push((
                                    ts,
                                    0x09a,
                                    PreviewPacket::Stub {
                                        offset: state.all_values[key_idx][i] as i32,
                                        path: state.all_values[path_idx][i] as i32,
                                        kind: state.all_values[kind_idx][i] as u8,
                                        spf: state.all_values[spf_idx][i] as u8,
                                        road: state.all_values[road_idx][i] as i32,
                                        form: state.all_values[form_idx][i] as i32,
                                        lanes: state.all_values[lanes_idx][i] as i32,
                                        angle: state.all_values[ang_idx][i],
                                    },
                                ));
                            }
                        }
                    }
                }
            }
        }
        packets.sort_by_key(|&(ts, addr, _)| (ts, addr));
        for (ts, _, packet) in packets {
            while self
                .segments
                .front()
                .is_some_and(|s| ts > s.timestamp && ts - s.timestamp > PREVIEW_PAIR_NS)
            {
                self.segments.pop_front();
            }
            while self
                .stubs
                .front()
                .is_some_and(|s| ts > s.timestamp && ts - s.timestamp > PREVIEW_STUB_FIRST_NS)
            {
                self.stubs.pop_front();
            }
            match packet {
                PreviewPacket::Segment {
                    slot1_padding,
                    path1,
                    route1,
                    offset2,
                    path2,
                    route2,
                    road2,
                    form2,
                    lanes2,
                } => self.on_segment(
                    slot1_padding,
                    path1,
                    route1,
                    offset2,
                    path2,
                    route2,
                    road2,
                    form2,
                    lanes2,
                    ts,
                    distance,
                ),
                PreviewPacket::Stub {
                    offset,
                    path,
                    kind,
                    spf,
                    road,
                    form,
                    lanes,
                    angle,
                } => self.on_stub(offset, path, kind, spf, road, form, lanes, angle, ts, distance),
            }
        }

        self.forks.retain(|f| {
            f.target > distance
                && now
                    .checked_sub(f.stub.timestamp)
                    .is_some_and(|age| age <= PREVIEW_MAX_AGE_NS)
        });
        if self.forks.is_empty() || self.forks[0].side == 0 {
            self.countdown = None;
            return;
        }
        let fork = self.forks[0];
        let reader = out.reborrow_as_reader();
        let selected = self.guidance_side(reader, pending, mainline, tbt_anchor);
        let turn_distance = f64::from(reader.get_vehicle_navi_turn_distance());
        let matches = if selected != 0 && selected != fork.side {
            let receipt = pt
                .states
                .get(&0x2a3)
                .and_then(|s| s.timestamps.back().copied())
                .unwrap_or(0);
            self.confirm_countdown(
                fork,
                now,
                receipt,
                tbt_anchor,
                tbt_odom,
                distance,
                turn_distance,
                exit_points,
            )
        } else {
            self.countdown = None;
            selected != 0 && self.distance_matches(fork, distance, turn_distance, exit_points)
        };
        let mut preview = out.reborrow().init_vehicle_navi_fork_preview();
        preview.set_distance((fork.target - distance) as f32);
        preview.set_side(if matches { selected } else { fork.side });
        preview.set_guidance_matches(matches);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brands::hyundai::{bus::CanBus, config::CarConfig, flags as f};
    use capnp::message::Builder;
    use openpilot_can::{Frame, Packet};
    use std::path::Path;

    fn ev4_inputs() -> Inputs {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
        let cfg = CarConfig {
            candidate: "KIA_EV4".into(),
            flags: f::CANFD,
            ext_flags: 0,
            bsm: true,
            longitudinal: true,
            pcm: false,
            wheel_speed_factor: 1.,
            wheelbase: 2.756,
            steer_ratio: 16.,
            bus: CanBus {
                ecan: 0,
                acan: 1,
                cam: 2,
            },
            kick: false,
            kick_no_lever: false,
            kick_alt_stalk: false,
            kick_no_stock: false,
            classic_cgw: false,
        };
        Inputs::new(&path, &cfg, 0).unwrap()
    }

    fn signed_packet(address: u32, payload: u64, size: usize, bad_crc: bool) -> Frame {
        let mut data = vec![0u8; size];
        data[8..16].copy_from_slice(&payload.to_le_bytes());
        for byte in &mut data[16..] {
            *byte = 0xff;
        }
        if address == 0x2a3 {
            data[22] = 0;
            data[23] = 0;
        }
        let crc = hkg_can_fd_checksum(address, &data) ^ u16::from(bad_crc);
        data[0..2].copy_from_slice(&crc.to_le_bytes());
        Frame {
            address,
            bus: 0,
            data,
        }
    }

    fn fork_segment(off: u64, count: u64) -> Frame {
        signed_packet(
            0x099,
            off | (8 << 13) | (1 << 22) | (1 << 24) | (3 << 32) | (count << 36),
            24,
            false,
        )
    }

    fn fork_leg(off: u64, kind: u64, angle_raw: i8, count: u64) -> Frame {
        signed_packet(
            0x09a,
            off | (8 << 13)
                | (kind << 24)
                | (1 << 32)
                | (1 << 35)
                | (u64::from(angle_raw as u8) << 40)
                | (3 << 48)
                | (count << 52),
            24,
            false,
        )
    }

    fn fork_taper(start: u64, raw: u64, length: u64) -> Frame {
        signed_packet(
            0x094,
            start | (8 << 13) | (length << 23) | (1 << 33) | (raw << 43) | (16 << 53),
            32,
            false,
        )
    }

    struct Approach {
        inputs: Inputs,
        fork_lane: Ev4ForkLane,
        now: u64,
        turn: i8,
        target: f64,
        reset_time: u64,
        prep: u8,
    }
    impl Approach {
        fn new(turn: i8, target: f64) -> Self {
            Self {
                inputs: ev4_inputs(),
                fork_lane: Ev4ForkLane::default(),
                now: 1_000_000_000,
                turn,
                target,
                reset_time: 0,
                prep: 0,
            }
        }

        fn right(target: u64, taper: Option<Frame>) -> Self {
            let mut a = Self::new(4, target as f64);
            let mut frames = vec![fork_segment(target, 1), fork_leg(target, 0xa9, 15, 1)];
            frames.extend(taper);
            a.step(frames, 100, 0., 2, 2, 2);
            assert_eq!(
                a.step(vec![fork_leg(target, 0x49, 0, 2)], 400, 0., 2, 2, 2),
                (0, false, 0)
            );
            a
        }

        fn step(
            &mut self,
            frames: Vec<Frame>,
            ms: u64,
            traveled: f64,
            lane: u8,
            count: u8,
            base: u8,
        ) -> (u8, bool, u64) {
            self.now += ms * 1_000_000;
            let mut all = frames;
            all.push(signed_packet(
                0x363,
                (8u64 << 13) | (u64::from(base) << 50),
                16,
                false,
            ));
            all.push(signed_packet(0x364, 1, 16, false));
            self.inputs
                .update(&[Packet {
                    mono_time: self.now,
                    frames: all,
                }])
                .unwrap();
            let mut msg = Builder::new_default();
            let mut ret = msg.init_root::<car_state::Builder>();
            ret.set_v_ego(25.);
            ret.set_vehicle_navi_mainline(true);
            ret.set_vehicle_navi_turn_source(1);
            ret.set_vehicle_navi_stock_tbt_mono_time(self.now);
            ret.set_vehicle_navi_curve_route_state(1);
            ret.set_vehicle_navi_turn_info(self.turn);
            ret.set_vehicle_navi_turn_distance((self.target - traveled) as f32);
            ret.set_vehicle_navi_current_lane(lane);
            ret.set_vehicle_navi_lane_count(count);
            ret.set_vehicle_navi_mapped_lane_count(base);
            self.fork_lane.update(
                &self.inputs.pt,
                traveled,
                ret.reborrow(),
                true,
                self.reset_time,
            );
            let r = ret.into_reader();
            self.prep = r.get_vehicle_navi_fork_prep_lane();
            (
                r.get_vehicle_navi_fork_lane(),
                r.get_vehicle_navi_fork_lane_hold(),
                r.get_vehicle_navi_fork_lane_opening_mono_time(),
            )
        }
    }

    #[test]
    fn right_preparation_requires_matching_profile_and_stable_mainline() {
        let mut a = Approach::right(1800, None);
        assert_eq!(a.prep, 0);
        assert_eq!(
            a.step(vec![fork_taper(1600, 6, 100)], 10, 0., 2, 2, 2),
            (0, false, 0)
        );
        assert_eq!(a.prep, 2);
        for ms in [10, 249, 1] {
            assert_eq!(a.step(vec![], ms, 0., 1, 2, 2), (0, false, 0));
            assert_eq!(a.prep, 2);
        }
        for (count, ms) in [(3, 10), (3, 250), (2, 10), (2, 249)] {
            assert_eq!(a.step(vec![], ms, 0., 1, count, 2), (0, false, 0));
            assert_eq!(a.prep, 0);
        }
        a.step(vec![], 1, 0., 1, 2, 2);
        assert_eq!(a.prep, 2);
        for ms in [10, 250] {
            a.step(vec![], ms, 0., 1, 3, 3);
            assert_eq!(a.prep, 0);
        }
    }

    #[test]
    fn left_preparation_stops_in_either_through_lane_during_debounce() {
        let mut a = Approach::new(3, 1900.);
        a.step(
            vec![fork_segment(1900, 2), fork_leg(1900, 0xa9, -7, 2)],
            100,
            0.,
            4,
            4,
            4,
        );
        assert_eq!(
            a.step(vec![fork_leg(1900, 0x49, 2, 2)], 400, 0., 4, 4, 4),
            (0, false, 0)
        );
        assert_eq!(a.prep, 2);
        for lane in [3, 2, 1] {
            for ms in [10, 249, 1] {
                assert_eq!(a.step(vec![], ms, 0., lane, 4, 4), (0, false, 0));
                assert_eq!(a.prep, lane.min(2));
            }
        }
        assert_eq!(a.step(vec![], 10, 1200., 1, 4, 4), (1, true, 0));
    }

    #[test]
    fn distant_preparation_cannot_confirm_an_opening_at_700m() {
        let mut a = Approach::right(701, Some(fork_taper(501, 6, 100)));
        assert_eq!(a.prep, 2);
        for ms in [10, 249] {
            assert_eq!(a.step(vec![], ms, 1., 2, 3, 2), (0, false, 0));
            assert_eq!(a.prep, 0);
        }
        assert_eq!(a.step(vec![], 1, 1., 2, 3, 2), (3, true, 0));
        assert_eq!(a.prep, 0);
    }

    #[test]
    fn preparation_alignment_is_stricter_than_near_fork_hold() {
        for (start, turn_error, expected) in [
            (1615, 100., 2),
            (1585, -100., 2),
            (1616, 0., 0),
            (1600, -101., 0),
        ] {
            let mut a = Approach::right(1800, Some(fork_taper(start, 6, 100)));
            a.target += turn_error;
            assert_eq!(a.step(vec![], 10, 0., 2, 2, 2), (0, false, 0));
            assert_eq!(a.prep, expected);
            assert_eq!(a.step(vec![], 10, 1200., 2, 2, 2), (3, true, 0));
            assert_eq!(a.prep, expected);
        }
    }

    #[test]
    fn preparation_rejects_a_taper_received_on_another_mainline() {
        let mut a = Approach::new(4, 1800.);
        a.step(vec![fork_taper(1600, 8, 100)], 100, 0., 2, 2, 2);
        a.step(
            vec![fork_segment(1800, 1), fork_leg(1800, 0xa9, 15, 1)],
            10,
            0.,
            2,
            3,
            3,
        );
        assert_eq!(
            a.step(vec![fork_leg(1800, 0x49, 0, 2)], 400, 0., 2, 3, 3),
            (0, false, 0)
        );
        assert_eq!(a.prep, 0);
        assert_eq!(a.step(vec![], 10, 1100., 2, 3, 3), (4, false, 0));
        assert_eq!(a.prep, 0);
    }

    #[test]
    fn distant_preparation_expires_on_route_reset() {
        let mut a = Approach::right(2500, Some(fork_taper(2300, 6, 100)));
        assert_eq!(a.prep, 2);
        a.target = 2501.;
        a.step(vec![], 10, 0., 2, 2, 2);
        assert_eq!(a.prep, 0);
        a.target = 2500.;
        a.step(vec![], 10, 0., 2, 2, 2);
        assert_eq!(a.prep, 2);
        a.reset_time = a.now + 1;
        a.step(vec![], 10, 0., 2, 2, 2);
        assert_eq!(a.prep, 0);
        assert_eq!(a.step(vec![], 300, 1800., 2, 2, 2), (0, false, 0));
        assert_eq!(a.prep, 0);
    }

    #[test]
    fn preparation_waits_until_earlier_exit_is_behind() {
        let mut a = Approach::new(4, 1800.);
        a.step(vec![fork_leg(600, 0xa9, 0, 2)], 100, 0., 2, 2, 2);
        a.step(vec![fork_leg(600, 0x49, 11, 1)], 350, 0., 2, 2, 2);
        a.step(
            vec![
                fork_segment(1800, 1),
                fork_leg(1800, 0xa9, 15, 1),
                fork_taper(1600, 6, 100),
            ],
            10,
            0.,
            2,
            2,
            2,
        );
        assert_eq!(
            a.step(vec![fork_leg(1800, 0x49, 0, 2)], 400, 0., 2, 2, 2),
            (0, false, 0)
        );
        assert_eq!(a.prep, 0);
        a.step(vec![], 10, 639., 2, 2, 2);
        assert_eq!(a.prep, 0);
        a.step(vec![], 10, 641., 2, 2, 2);
        assert_eq!(a.prep, 2);
    }

    #[test]
    fn ev4_fork_lane_waits_for_taper_and_stable_camera_and_tracks_short_opening() {
        let mut a = Approach::new(4, 700.);

        // Short taper 648..700 (length=26 -> 2*26=52m <= 100m)
        a.step(
            vec![
                fork_segment(700, 1),
                fork_leg(700, 0xa9, 15, 1),
                fork_taper(648, 6, 26),
            ],
            100,
            0.,
            2,
            2,
            2,
        );
        assert_eq!(
            a.step(vec![fork_leg(700, 0x49, 0, 2)], 400, 0., 2, 2, 2),
            (3, true, 0)
        );
        // Before 648 - 25*0.25 = 641.75: no opening yet
        assert_eq!(a.step(vec![], 100, 641., 2, 3, 2), (3, true, 0));
        // Inside short-taper observation window: opening_mono_time latches while hold stays true
        let (fl, hold, start) = a.step(vec![], 80, 643., 2, 3, 2);
        assert_eq!((fl, hold), (3, true));
        assert_eq!(start, a.now);
        // Once past taper start with stable 250ms extra lane: hold drops, opening persists
        assert_eq!(a.step(vec![], 160, 648., 2, 3, 2), (3, true, start));
        assert_eq!(a.step(vec![], 20, 649., 2, 3, 2), (3, false, start));
        // Once in lane 3: hold resumes, opening clears
        assert_eq!(a.step(vec![], 100, 650., 3, 3, 2), (3, true, 0));
    }

    #[test]
    fn ev4_fork_preview_pairs_slot2_segment_with_0x49_stub_and_matches_tbt() {
        let mut inputs = ev4_inputs();
        let mut preview = Ev4ForkPreview::default();

        // Slot 1 all-FF padding; slot 2 has path=9, route=0, offset=500, road=1, fow=3, lanes=2
        let mut seg = vec![0u8; 24];
        for b in &mut seg[8..16] {
            *b = 0xff;
        }
        let slot2: u64 = 500 | (9 << 13) | (1 << 24) | (3 << 32) | (2 << 36);
        seg[16..24].copy_from_slice(&slot2.to_le_bytes());

        // Matching 0x49 stub at offset 500, path 8, road=1, fow=3, lanes=2, angle=+11.25 deg (raw=8 -> right)
        let mut stub = vec![0u8; 24];
        let stub_p: u64 = 500 | (8 << 13) | (0x49 << 24) | (1 << 32) | (8 << 40) | (3 << 48) | (2 << 52);
        stub[8..16].copy_from_slice(&stub_p.to_le_bytes());

        inputs
            .update(&[Packet {
                mono_time: 1_000_000_000,
                frames: vec![
                    Frame {
                        address: 0x099,
                        bus: 0,
                        data: seg,
                    },
                    Frame {
                        address: 0x09a,
                        bus: 0,
                        data: stub,
                    },
                ],
            }])
            .unwrap();
        let mut msg = Builder::new_default();
        let mut ret = msg.init_root::<car_state::Builder>();
        ret.set_vehicle_navi_turn_source(1);
        ret.set_vehicle_navi_turn_info(4);
        ret.set_vehicle_navi_turn_display_type(0x42);
        ret.set_vehicle_navi_turn_distance(490.);
        preview.update(
            &inputs.pt,
            10.,
            ret.reborrow(),
            true,
            0,
            false,
            &[],
            Some((4, 0x42, 490, false)),
            10.,
            true,
        );
        let r = ret.into_reader();
        let p = r.get_vehicle_navi_fork_preview().unwrap();
        assert!((p.get_distance() - 500.).abs() < 1e-3);
        assert_eq!(p.get_side(), 2);
        assert!(p.get_guidance_matches());
    }

    #[test]
    fn isolated_right_fork_requires_repeated_ic_stub_and_matching_0x42_tbt() {
        let mut j = Junctions::default();
        j.route = Some((1, 8));
        let z = Zone {
            start: 300.,
            end: 330.,
            kind: 1,
            side: 2,
            lane: 0,
            taper: false,
        };
        // First receipt -> not repeated yet
        j.add(z, 300., 0., 8, Some(22.5), Some((0, 9, 0x23)));
        // Identical second receipt within 3m -> repeated = true
        j.add(z, 300., 0., 8, Some(22.5), Some((0, 9, 0x23)));

        let mut msg = Builder::new_default();
        let mut ret = msg.init_root::<car_state::Builder>();
        ret.set_vehicle_navi_junction_type(1);
        ret.set_vehicle_navi_junction_side(2);
        ret.set_vehicle_navi_junction_distance(200.);
        ret.set_vehicle_navi_turn_source(1);
        ret.set_vehicle_navi_turn_info(4);
        ret.set_vehicle_navi_turn_display_type(0x42);
        ret.set_vehicle_navi_turn_distance(205.);
        ret.set_vehicle_navi_turn_next_distance(0.);
        // At odom=100 -> distance=200 in [120, 250] -> acquires!
        assert!(j.isolated_right_fork(2, true, 100., ret.reborrow_as_reader()));
        // Tracks into final 120m once acquired (odom=220 -> distance=80)
        ret.set_vehicle_navi_junction_distance(80.);
        ret.set_vehicle_navi_turn_distance(82.);
        assert!(j.isolated_right_fork(2, true, 220., ret.reborrow_as_reader()));
        // LinkClass 1 (mainline, not IC) does not trigger isolated IC right fork
        assert!(!j.isolated_right_fork(1, true, 220., ret.reborrow_as_reader()));
    }
}
