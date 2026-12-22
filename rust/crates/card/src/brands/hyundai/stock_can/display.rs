//! External display only. Join the two roads without modifying the turn receiver,
//! the main parser's required messages or any lane change inputs.
use super::{
    super::parser_inputs::{Channel, Inputs},
    road::{Detail, Sample},
};
use openpilot_can::Frame;
use openpilot_cereal::car_capnp::car_state::{self, GearShifter};
use std::{
    collections::{BTreeMap, VecDeque},
    time::Instant,
};

mod lanes;

const SEC: u64 = 1_000_000_000;
const AGE: u64 = 120 * SEC;
const MARGIN: f64 = 20.;

fn push<T>(items: &mut VecDeque<T>, item: T, limit: usize) {
    if items.len() == limit {
        items.pop_front();
    }
    items.push_back(item);
}

#[derive(Clone, Copy)]
enum Kind {
    Segment,
    Alternate,
    Selected,
    Other,
}

#[derive(Clone, Copy)]
struct Part {
    stamp: u64,
    node: f64,
    kind: Kind,
    road: u8,
    angle: f64,
}

#[derive(Clone, Copy)]
struct Fork {
    node: f64,
    stamp: u64,
    selected: f64,
    other: f64,
    visible: bool,
}

#[derive(Default)]
struct Horizon {
    route: u64,
    parts: VecDeque<Part>,
    points: VecDeque<Fork>,
    curves: VecDeque<(f64, u8, f64, u64)>,
    intersections: VecDeque<f64>,
    seen: VecDeque<(u16, [u8; 8], u64)>,
    cache: Option<(f64, u64, Option<[[i16; 10]; 2]>)>,
}

impl Horizon {
    fn clear(&mut self) {
        self.parts.clear();
        self.points.clear();
        self.curves.clear();
        self.intersections.clear();
        self.seen.clear();
        self.cache = None;
        self.route = 0;
    }

    fn pair(&mut self, part: Part) {
        push(&mut self.parts, part, 64);
        let mut pieces = [None; 4];
        for old in self.parts.iter().rev() {
            if part.stamp.saturating_sub(old.stamp) > 8 * SEC {
                break;
            }
            if (old.node - part.node).abs() < MARGIN {
                pieces[old.kind as usize].get_or_insert(*old);
            }
        }
        let [Some(main), Some(alt), Some(a), Some(b)] = pieces else {
            return;
        };
        let low = main.node.min(alt.node).min(a.node).min(b.node);
        let high = main.node.max(alt.node).max(a.node).max(b.node);
        let delta = a.angle - b.angle;
        if self.route == 0
            || high - low >= MARGIN
            || a.road != main.road
            || b.road != alt.road
            || matches!(a.road >> 4, 0 | 15)
            || matches!(b.road >> 4, 0 | 15)
            || a.angle.abs().max(b.angle.abs()) > 60.
            || !(5.0..=75.).contains(&delta.abs())
        {
            return;
        }
        let forms = (a.road & 15, b.road & 15);
        let split = forms == (5, 5) && a.angle * b.angle < 0.;
        let exit = forms == (5, 2) && b.angle == 0.;
        let visible = (split || exit) && delta.abs() < 45.;
        if let Some(old) = self
            .points
            .iter_mut()
            .find(|p| (p.node - a.node).abs() < MARGIN)
        {
            // A repeated burst cannot move the fork or re-enable conflicting guidance.
            if !visible || (old.selected - old.other) * delta <= 0. || (old.other == 0.) != exit {
                old.visible = false;
            }
            return;
        }
        push(
            &mut self.points,
            Fork {
                node: a.node,
                stamp: part.stamp,
                selected: a.angle,
                other: b.angle,
                visible,
            },
            16,
        );
    }

    fn sample(&mut self, distance: f64, row: Sample, data: [u8; 8]) {
        let Sample {
            stamp,
            address,
            path,
            offset,
            detail,
        } = row;
        if address == 0x4b9 {
            if path != 8 || !matches!(detail, Detail::Segment { state: 1, .. }) {
                self.clear();
                return;
            }
            self.route = stamp;
        }
        if offset > 2500 {
            return;
        }
        // Deduplicate repeated curve bursts before they can evict the alternate road.
        if let Some(old) = self.seen.iter_mut().find(|p| p.0 == address && p.1 == data) {
            if stamp.saturating_sub(old.2) < SEC / 5 {
                return;
            }
            old.2 = stamp;
        } else {
            push(&mut self.seen, (address, data, stamp), 128);
        }
        let node = distance + f64::from(offset);
        let (kind, road, angle) = match detail {
            Detail::Segment { attrs, .. } if address == 0x4b9 => (Kind::Segment, attrs, 0.),
            Detail::Segment { attrs, state: 0 } if address == 0x4c1 && path == 9 => {
                (Kind::Alternate, attrs, 0.)
            }
            Detail::Branch {
                kind,
                flags,
                attrs,
                turn,
                lanes,
            } if path == 8 => {
                let tag = match (kind, flags) {
                    (169, 0) => Kind::Selected,
                    (73, 1) => Kind::Other,
                    _ => return,
                };
                if attrs & 8 == 0 {
                    self.clear();
                    return;
                }
                if (1..=2000).contains(&offset)
                    && !self.intersections.iter().any(|x| (node - x).abs() < 8.)
                {
                    push(&mut self.intersections, node, 64);
                }
                (tag, lanes, f64::from(turn))
            }
            Detail::Curve { radius, .. } if (25.0..=1800.).contains(&radius.abs()) => {
                let radius = (f64::from(radius) * 10.).round_ties_even() / 10.;
                push(&mut self.curves, (node, path, radius, stamp), 192);
                self.cache = None;
                return;
            }
            _ => return,
        };
        self.pair(Part {
            stamp,
            node,
            kind,
            road,
            angle,
        });
    }

    fn profiles(&mut self, node: f64, now: u64) -> Option<[[i16; 10]; 2]> {
        if let Some((prev, until, values)) = self.cache {
            if prev == node && now < until {
                return values;
            }
        }
        let mut until = now + AGE;
        let mut groups: [BTreeMap<i16, Vec<f64>>; 2] = Default::default();
        for &(target, path, radius, stamp) in &self.curves {
            let offset = target - node;
            if (-7.5..=128.).contains(&offset) && now >= stamp && now - stamp < AGE {
                let index = usize::from(path == 9);
                groups[index]
                    .entry(offset.round_ties_even() as i16)
                    .or_default()
                    .push(-100_000. / radius);
                until = until.min(stamp + AGE);
            }
        }
        self.cache = Some((node, until, None));
        let mut out = [[0; 10]; 2];
        for (group, grid) in groups.into_iter().zip(&mut out) {
            if *group.first_key_value()?.0 > 32 || *group.last_key_value()?.0 < 23 {
                return None;
            }
            let knots: Vec<_> = group
                .into_iter()
                .map(|(x, mut values)| {
                    values.sort_by(f64::total_cmp);
                    let m = (values[(values.len() - 1) / 2] + values[values.len() / 2]) * 0.5;
                    (f64::from(x), m)
                })
                .collect();
            let mut i = 0;
            for (j, value) in grid.iter_mut().enumerate() {
                let x = (j * 10) as f64;
                while i + 1 < knots.len() && knots[i + 1].0 <= x {
                    i += 1;
                }
                let (x0, mut y) = knots[i];
                if x > x0 && i + 1 < knots.len() {
                    let (x1, end) = knots[i + 1];
                    y += (end - y) * (x - x0) / (x1 - x0);
                }
                *value = y.round_ties_even() as i16;
            }
        }
        self.cache = Some((node, until, Some(out)));
        Some(out)
    }

    fn render(
        &mut self,
        now: u64,
        distance: f64,
        turn: Option<(u8, f64, f64)>,
        mut out: car_state::Builder<'_>,
    ) {
        if self.route != 0 && !(self.route <= now && now - self.route <= 600 * SEC) {
            self.clear();
        }
        let state = out.reborrow_as_reader();
        let info = state.get_vehicle_navi_turn_info();
        if matches!(info, 1 | 2) && state.get_vehicle_navi_turn_distance() > 0. {
            if let Some((side, target, angle)) = turn {
                if side == info as u8
                    && (target - distance - f64::from(state.get_vehicle_navi_turn_distance())).abs()
                        < 1.
                    && !self
                        .intersections
                        .iter()
                        .any(|&x| distance - 5. <= x && x < target - 15.)
                {
                    out.set_vehicle_navi_turn_angle(angle as f32);
                }
            }
            return;
        }
        let active = state.get_vehicle_navi_curve_route_state() == 1
            && state.get_vehicle_navi_curve_route_active();
        if self.route == 0
            || info != -1
            || state.get_v_ego() < 15. / 3.6
            || !(active || state.get_vehicle_navi_curve_route_state() == 3)
        {
            return;
        }
        let Some(best) = self
            .points
            .iter()
            .copied()
            .filter(|p| p.node >= distance - 30. && now.saturating_sub(p.stamp) <= 600 * SEC)
            .min_by(|a, b| a.node.total_cmp(&b.node))
        else {
            return;
        };
        let remaining = best.node - distance;
        if !best.visible
            || !(SEC..=AGE).contains(&now.saturating_sub(best.stamp))
            || remaining <= 0.
            || remaining > 2000.
            || self
                .points
                .iter()
                .any(|p| p.node != best.node && (p.node - best.node).abs() < 60.)
            || (best.other == 0. && !(active && state.get_vehicle_navi_controlled_access_road()))
        {
            return;
        }
        let mut fork = out.init_stock_display_fork();
        fork.set_distance_m(remaining as f32);
        fork.set_selected_deg(best.selected as f32);
        fork.set_other_deg(best.other as f32);
        if remaining <= 110. {
            if let Some([a, b]) = self.profiles(best.node, now) {
                let mut list = fork.reborrow().init_selected_curve(10);
                for (i, x) in a.into_iter().enumerate() {
                    list.set(i as u32, x);
                }
                let mut list = fork.init_other_curve(10);
                for (i, x) in b.into_iter().enumerate() {
                    list.set(i as u32, x);
                }
            }
        }
    }
}

#[derive(Default)]
pub(in crate::brands::hyundai) struct Display {
    lanes: lanes::Lanes,
    road: Horizon,
    pending: Vec<(Sample, [u8; 8])>,
    invalid: bool,
    last_time: u64,
    last_receive: Option<Instant>,
    distance: f64,
}

impl Display {
    pub(super) fn invalidate(&mut self) {
        self.invalid = true;
    }

    pub(super) fn observe(&mut self, frame: &Frame, sample: Option<Sample>) {
        let Ok(data) = <[u8; 8]>::try_from(frame.data.as_slice()) else {
            return self.invalidate();
        };
        let Some(sample) = sample else {
            if frame.address == 0x4b9 && data != [0xff; 8] {
                self.invalidate();
            }
            return;
        };
        let last = self
            .pending
            .last()
            .map_or(self.last_time, |pair| pair.0.stamp);
        if self.pending.len() >= 64 || sample.stamp < last {
            return self.invalidate();
        }
        self.pending.push((sample, data));
    }

    fn clear(&mut self) {
        self.road.clear();
        self.lanes = Default::default();
    }

    pub(in crate::brands::hyundai) fn publish(
        &mut self,
        inputs: &Inputs,
        distance: f64,
        (explicit, turn): (bool, Option<(u8, f64, f64)>),
        received: bool,
        mut out: car_state::Builder<'_>,
    ) {
        let now = inputs.pt.last_update;
        if !received {
            self.road.parts.clear();
            self.road.seen.clear();
            self.pending.clear();
            if now < self.last_time
                || now - self.last_time >= SEC / 10
                || !self
                    .last_receive
                    .is_some_and(|t| t.elapsed().as_millis() < 100)
            {
                self.clear();
            }
            return;
        }
        let state = out.reborrow_as_reader();
        if !state.get_can_valid()
            || state.get_can_timeout()
            || now == 0
            || !distance.is_finite()
            || !state.get_v_ego().is_finite()
            || !state.get_steering_angle_deg().is_finite()
        {
            self.clear();
            self.pending.clear();
            return;
        }
        if now < self.last_time || now - self.last_time > SEC || distance + 1. < self.distance {
            self.clear();
            self.distance = distance;
        }
        self.last_time = now;
        self.last_receive = Some(Instant::now());
        // Read the already registered parser values, without a second DBC decode.
        let camera = inputs.message_fresh(Channel::Cam, "ADRV_0x1ea", 32, now, 150_000_000);
        let position = inputs.message_fresh(Channel::Pt, "NEW_MSG_4B4", 8, now, SEC);
        let hda = inputs.message_fresh(Channel::Pt, "HDA_INFO_4A3", 8, now, 2 * SEC);
        let packed = if camera {
            inputs.cam.signal("ADRV_0x1ea", "SET_ME_FF").unwrap_or(0.) as u8
        } else {
            0
        };
        let mapped = if position {
            inputs
                .pt
                .signal("NEW_MSG_4B4", "MAP_LANE_COUNT")
                .unwrap_or(0.) as u8
        } else {
            0
        };
        self.lanes.update(now, packed, mapped, out.reborrow());
        let state = out.reborrow_as_reader();
        if self.invalid
            || state.get_gear_shifter().ok() != Some(GearShifter::Drive)
            || state.get_vehicle_navi_turn_source() != 2
            || explicit
            || !hda
            || !position
            || inputs.pt.signal("HDA_INFO_4A3", "LinkClass").unwrap_or(7.) == 7.
            || inputs
                .pt
                .signal("NEW_MSG_4B4", "POS_OFFSET")
                .unwrap_or(8191.)
                == 8191.
            || inputs
                .pt
                .signal("NEW_MSG_4B4", "POS_RANGE_AVG_SPEED")
                .unwrap_or(511.)
                >= 510.
        {
            self.road.clear();
            self.pending.clear();
            self.invalid = false;
            return;
        }
        self.distance = self.distance.max(distance);
        for (row, data) in self.pending.drain(..) {
            self.road.sample(self.distance, row, data);
        }
        self.road.render(now, self.distance, turn, out);
    }
}

#[cfg(test)]
mod tests {
    use super::super::road::Burst;
    use super::*;

    fn fork_frames(opposite: bool) -> Vec<Frame> {
        let frame = |address, bits: u64| Frame {
            address,
            bus: 0,
            data: bits.to_le_bytes().to_vec(),
        };
        let main = 80 | (8 << 13);
        let (a, b) = if opposite { (249, 2) } else { (7, 254) };
        let stub = main | (1 << 35);
        let curve = |path: u64, code: u64| (path << 13) | (20 << 23) | (code << 33) | (1 << 53);
        vec![
            frame(0x4b9, main | (1 << 22) | (0x25 << 32)),
            frame(0x4c1, 80 | (9 << 13) | (0x15 << 32)),
            frame(0x4bf, stub | (169 << 24) | (a << 40) | (0x25 << 48)),
            frame(
                0x4bf,
                stub | (1 << 21) | (73 << 24) | (b << 40) | (0x15 << 48),
            ),
            frame(0x4ba, curve(8, 411) | 82),
            frame(0x4ba, curve(8, 411) | 115),
            frame(0x4dc, curve(9, 611) | 82),
            frame(0x4dc, curve(9, 611) | 115),
        ]
    }

    fn submit(d: &mut Display, frames: &[Frame], t: u64) -> usize {
        let mut burst = Burst::default();
        for f in frames {
            burst.observe(0, t, t, f, None, Some(d));
        }
        for (sample, data) in d.pending.drain(..) {
            d.road.sample(0., sample, data);
        }
        let mut m = capnp::message::Builder::new_default();
        let mut out = m.init_root::<car_state::Builder<'_>>();
        burst.publish(out.reborrow());
        let samples = out.into_reader().get_stock_navi_samples().unwrap();
        assert!(samples.iter().all(|s| s.get_address() != 0x4c1));
        samples.len() as usize
    }

    #[test]
    fn fork_uses_all_four_parts_preserves_both_curves_and_never_commands_a_turn() {
        let mut d = Display::default();
        let frames = fork_frames(false);
        assert_eq!(submit(&mut d, &frames, SEC), 7);
        for i in 1..=200 {
            submit(&mut d, &frames[4..5], SEC + 1_000 * i);
        }
        assert_eq!(d.road.curves.len(), 4);
        let mut m = capnp::message::Builder::new_default();
        let mut out = m.init_root::<car_state::Builder<'_>>();
        out.set_v_ego(22.);
        out.set_vehicle_navi_turn_source(2);
        out.set_vehicle_navi_turn_info(-1);
        out.set_vehicle_navi_curve_route_active(true);
        out.set_vehicle_navi_curve_route_state(1);
        d.road.render(SEC, 0., None, out.reborrow());
        assert!(!out.reborrow_as_reader().has_stock_display_fork());
        d.road.render(2 * SEC, 20., None, out.reborrow());
        let r = out.into_reader();
        assert_eq!(
            (
                r.get_vehicle_navi_turn_source(),
                r.get_vehicle_navi_turn_info(),
                r.get_vehicle_navi_turn_distance()
            ),
            (2, -1, 0.)
        );
        let fork = r.get_stock_display_fork().unwrap();
        assert_eq!(fork.get_distance_m(), 60.);
        assert_eq!(
            fork.get_selected_curve()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            [263; 10]
        );
        assert_eq!(
            fork.get_other_curve().unwrap().iter().collect::<Vec<_>>(),
            [-263; 10]
        );
        submit(&mut d, &fork_frames(true), 3 * SEC);
        assert!(!d.road.points.front().unwrap().visible);
    }

    #[test]
    fn angle_only_decorates_the_same_confirmed_turn() {
        let mut h = Horizon::default();
        let mut m = capnp::message::Builder::new_default();
        let mut out = m.init_root::<car_state::Builder<'_>>();
        out.set_vehicle_navi_turn_info(1);
        out.set_vehicle_navi_turn_distance(120.);
        h.render(SEC, 0., Some((2, 120., 90.)), out.reborrow());
        assert_eq!(out.reborrow_as_reader().get_vehicle_navi_turn_angle(), 0.);
        h.intersections.push_back(60.);
        h.render(SEC, 0., Some((1, 120., -90.)), out.reborrow());
        assert_eq!(out.reborrow_as_reader().get_vehicle_navi_turn_angle(), 0.);
        h.intersections.clear();
        h.render(SEC, 0., Some((1, 120., -90.)), out.reborrow());
        assert_eq!(out.reborrow_as_reader().get_vehicle_navi_turn_angle(), -90.);
    }

    #[test]
    fn wrong_bus_padding_bad_length_and_overflow() {
        let mut d = Display::default();
        let mut f = fork_frames(false).remove(0);
        f.bus = 2;
        assert_eq!(submit(&mut d, &[f.clone()], SEC), 0);
        f.bus = 0;
        f.data = vec![255; 8];
        assert_eq!(submit(&mut d, &[f.clone()], SEC), 0);
        assert!(!d.invalid);
        f.data.pop();
        submit(&mut d, &[f], SEC);
        assert!(d.invalid);
        d.invalid = false;
        assert_eq!(
            submit(&mut d, &vec![fork_frames(false)[1].clone(); 65], SEC),
            0
        );
        assert!(d.invalid);
    }
}
