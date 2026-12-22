//! Read-only CAN/vision presentation. Never feed these estimates to control.
use super::Data;
use crate::models::{ClusterUiState, DisplayIcon, DisplayTurn, Surround};
use num_traits::ToPrimitive;

pub(super) struct Stock {
    pub model_time: f64,
    hint: Hint,
    tracks: Vec<[f64; 4]>,
    boundary: (u8, u8, f64),
}
impl Default for Stock {
    fn default() -> Self {
        Self {
            model_time: NEVER,
            hint: Hint::blank(),
            tracks: Vec::new(),
            boundary: (0, 0, NEVER),
        }
    }
}

fn byte(car: Data<'_>, field: &str) -> u8 {
    car.field(field)
        .int()
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(0)
}

fn turn(car: Data<'_>, path_fresh: bool) -> Option<DisplayTurn> {
    let source = byte(car, "vehicleNaviTurnSource");
    let info = car.field("vehicleNaviTurnInfo").int()?;
    let distance_m = car.number("vehicleNaviTurnDistance", 0.);
    let route = byte(car, "vehicleNaviCurveRouteState");
    let active = route == 1 && car.flag("vehicleNaviCurveRouteActive", false);
    if (source == 2 && info == -1 && (active || route == 3))
        || (source == 3 && active && matches!(info, 3 | 4))
    {
        let f = car.field("stockDisplayFork");
        let d = f.number("distanceM", 0.);
        let a = f.number("selectedDeg", 0.);
        let b = f.number("otherDeg", 0.);
        let side = if a < b { 3 } else { 4 };
        let exit =
            b == 0. && info == -1 && active && car.flag("vehicleNaviControlledAccessRoad", false);
        if d > 0.
            && d <= 2000.
            && (a * b < 0. || exit)
            && (5.0..45.).contains(&(a - b).abs())
            && (info == -1 || (info == side && distance_m > 0. && (distance_m - d).abs() < 1.))
        {
            let curve = |name| -> Option<[i16; 10]> {
                let data = f.field(name).items();
                if !path_fresh || data.len() != 10 {
                    return None;
                }
                let mut result = [0; 10];
                for (item, slot) in data.into_iter().zip(&mut result) {
                    *slot = i16::try_from(item.int()?.clamp(-32768, 32767)).ok()?;
                    if !(-4000..=4000).contains(slot) {
                        return None;
                    }
                }
                Some(result)
            };
            let curves = curve("selectedCurve")
                .zip(curve("otherCurve"))
                .map(|(a, b)| [a, b]);
            return Some(DisplayTurn {
                curves,
                info: u8::try_from(side).ok()?,
                distance_m: d,
                degrees: a,
                fork: Some([a, b]),
                path_fresh,
                display_type: 0,
            });
        }
    }
    if distance_m <= 0. {
        return None;
    }
    let display_type = match (source, info) {
        (1, 1..=4 | 6..=10) if !car.flag("vehicleNaviTurnDistanceUnconfirmed", false) => {
            byte(car, "vehicleNaviTurnDisplayType")
        }
        (2, 1 | 2) | (3, 3 | 4) if active => 0,
        _ => return None,
    };
    let angle = car.number("vehicleNaviTurnAngle", 0.);
    let signed = if info == 2 { angle } else { -angle };
    let degrees = if source == 2 && (45.0..=135.0).contains(&signed) {
        angle
    } else {
        0.
    };
    Some(DisplayTurn {
        info: u8::try_from(info).ok()?,
        display_type,
        distance_m,
        degrees,
        path_fresh,
        fork: None,
        curves: None,
    })
}

fn boundary_lane(car: Data<'_>, time: f64, total: u8, s: &ClusterUiState) -> u8 {
    if s.left_signal
        || s.right_signal
        || s.speed_kph < 10.08
        || s.steering_angle_deg.unwrap_or(0.).abs() >= 30.
    {
        return 0;
    }
    let geometry = car.field("stockLaneGeometry");
    let fresh = |stamp| (0.0..=0.25).contains(&(time - stamp / 1e9)) && stamp > 0.;
    if !fresh(car.number("laneLineInfoMonoTime", 0.))
        || !fresh(geometry.number("receivedMonoTime", 0.))
        || !geometry.flag("leftValid", false)
        || !geometry.flag("rightValid", false)
    {
        return 0;
    }
    let left = geometry.number("leftPositionM", 0.);
    let right = geometry.number("rightPositionM", 0.);
    if !(left < 0.
        && right > 0.
        && (2.4..=4.6).contains(&(right - left))
        && (left + right).abs() <= 1.2)
    {
        return 0;
    }
    let l = byte(car, "leftLaneLine");
    let r = byte(car, "rightLaneLine");
    if total > 1 && (matches!(l, 21 | 24) || matches!(l % 10, 3 | 8)) && r == 10 {
        1
    } else if total > 1 && matches!(r % 10, 3 | 8) && l == 10 {
        total
    } else if total == 3
        && l == 10
        && r == 10
        && s.extra_left_lane_visible
        && s.extra_right_lane_visible
    {
        2
    } else {
        0
    }
}

impl Stock {
    pub fn read(&mut self, car: Data<'_>, time: f64, s: &ClusterUiState) -> Surround {
        if !car.flag("canValid", false) || car.flag("canTimeout", false) {
            *self = Self::default();
            return Surround::default();
        }
        let lamps = car.field("rearLamps");
        let path_fresh = (0.0..=0.25).contains(&(time - self.model_time));
        let mut out = Surround {
            turn: turn(car, path_fresh),
            brake_lights: car.flag("brakeLights", false) || car.flag("brakePressed", false),
            rear_lamps: lamps.flag("available", false).then(|| {
                [
                    lamps.flag("leftTurn", false),
                    lamps.flag("rightTurn", false),
                    lamps.flag("brake", false),
                ]
            }),
            ..Surround::default()
        };
        if s.car_fingerprint == "KIA_K8_HEV_PE" {
            let stamp = car.field("stockDisplayIconMonoTime").uint().unwrap_or(0);
            if stamp != 0 && car.number("stockDisplayIconAgeMs", 999.) <= 100. {
                out.icon_stamp = stamp;
                for icon in car.field("stockDisplayIcons").items().into_iter().take(6) {
                    let kind = byte(icon, "kind");
                    let zone = byte(icon, "zone");
                    if (1..=6).contains(&kind) && zone < 6 {
                        out.icons.push(DisplayIcon {
                            kind,
                            zone,
                            distance: icon.number("forwardDm", 0.) / 10.,
                            lateral: icon.number("lateralDm", 0.) / 10.,
                        });
                    }
                }
            }
        }
        self.lanes(car, time, s, &mut out);
        out
    }
    fn lanes(&mut self, car: Data<'_>, time: f64, s: &ClusterUiState, out: &mut Surround) {
        let mut current = byte(car, "stockDisplayCurrentLane");
        let mut count = byte(car, "stockDisplayLaneCount");
        if current == 0 && count == 0 {
            current = byte(car, "vehicleNaviCurrentLane");
            count = byte(car, "vehicleNaviLaneCount");
        }
        let mut total = byte(car, "stockMapLaneCount");
        if total == 0 {
            total = byte(car, "vehicleNaviMappedLaneCount");
        }
        let explicit =
            (1..=count).contains(&current) && count < 15 && (total == 0 || count == total);
        if explicit {
            total = count;
        } else {
            current = 0;
        }
        if !(1..15).contains(&total) {
            self.hint = Hint::blank();
            self.boundary = (0, 0, NEVER);
            return;
        }
        let boundary = if explicit {
            0
        } else {
            boundary_lane(car, time, total, s)
        };
        if self.boundary.0 != boundary
            || self.boundary.1 != total
            || !(0.0..=GAP).contains(&(time - self.hint.last))
        {
            self.boundary = (boundary, total, time);
        } else if time - self.boundary.2 >= 0.35 && !explicit {
            current = boundary;
        }
        let center = s.lanes.iter().any(|line| {
            line.visible
                && (-0.75..=-0.25).contains(&line.offset)
                && line.color == crate::config::YELLOW
                && line.style == "solid"
        });
        let input = Input {
            now: time,
            speed: s.speed_kph,
            width: s.lane_width_m,
            left: s.left_road_edge_distance_m.unwrap_or(f64::NAN),
            right: s.right_road_edge_distance_m.unwrap_or(f64::NAN),
            extra_left: f64::from(s.extra_left_lane_visible),
            extra_right: f64::from(s.extra_right_lane_visible),
            centerline: f64::from(center),
            direction: f64::from(s.right_signal) - f64::from(s.left_signal),
            offset: s.camera_lane_center_offset_m.unwrap_or(f64::NAN),
            changing: f64::from(s.lane_change_phase == "changing"),
            change_direction: match s.lane_change.as_deref() {
                Some("left") => -1.,
                Some("right") => 1.,
                _ => 0.,
            },
            angle: s.steering_angle_deg.unwrap_or(0.),
            total: f64::from(total),
            current: f64::from(current),
            estimated: f64::from(!explicit),
            cross_speed: 2.,
        };
        self.tracks.clear();
        if !explicit
            && !center
            && s.speed_kph > STOP
            && input.changing == 0.
            && input.angle.abs() <= 10.
        {
            self.tracks.extend(
                s.radar_points
                    .iter()
                    .filter(|p| p.valid == Some(1))
                    .take(128)
                    .map(|p| {
                        [
                            p.longitudinal_m,
                            p.lateral_m,
                            p.absolute_speed_kph.unwrap_or(f64::NAN),
                            p.lateral_speed_mps.unwrap_or(0.),
                        ]
                    }),
            );
        }
        let hint = u8::try_from(self.hint.update(&input, &self.tracks)).unwrap_or(0);
        out.total = total;
        out.current = if current > 0 {
            current
        } else if hint <= total {
            hint
        } else {
            0
        };
    }
}

const STOP: f64 = 0.18;
const GAP: f64 = 0.4;
const HOLD: f64 = 2.0;
const CONFIRM: f64 = 0.65;

// Preserve the ssikK8 lane hint state machine and numerical units.
// Negative total = no CAN sample. NaN = missing measurement.

#[derive(Clone, Copy)]
struct Input {
    now: f64,
    speed: f64,
    width: f64,
    left: f64,
    right: f64,
    extra_left: f64,
    extra_right: f64,
    centerline: f64,
    direction: f64,
    offset: f64,
    changing: f64,
    change_direction: f64,
    angle: f64,
    total: f64,
    current: f64,
    estimated: f64,
    cross_speed: f64,
}

const NEVER: f64 = f64::NEG_INFINITY;

#[derive(Clone, Copy)]
struct Hint {
    shown: i32,
    total: i32,
    pending: i32,
    approach: i32,
    crossed: i32,
    extra: i32,
    checking: i32,
    last: f64,
    seen: f64,
    since: f64,
    near: f64,
    crossed_at: f64,
    checking_since: f64,
    supported: f64,
    changing_at: f64,
    wide: f64,
}
impl Hint {
    fn blank() -> Self {
        Self {
            shown: 0,
            total: 0,
            pending: 0,
            approach: 0,
            crossed: 0,
            extra: 0,
            checking: 0,
            last: NEVER,
            seen: NEVER,
            since: NEVER,
            near: NEVER,
            crossed_at: NEVER,
            checking_since: NEVER,
            supported: NEVER,
            changing_at: NEVER,
            wide: NEVER,
        }
    }
    #[allow(
        clippy::too_many_lines,
        clippy::many_single_char_names,
        clippy::float_cmp
    )]
    fn update(&mut self, a: &Input, radar: &[[f64; 4]]) -> i32 {
        let Input {
            now: t,
            speed,
            width: w,
            left: l,
            right: r,
            extra_left: extra_l,
            extra_right: extra_r,
            centerline: center,
            direction: dir,
            offset,
            changing,
            change_direction: change_dir,
            angle,
            total,
            current: cur,
            estimated: est,
            ..
        } = *a;
        let (n, c, d) = (
            total.to_i32().unwrap_or(-1),
            cur.to_i32().unwrap_or(0),
            dir.to_i32().unwrap_or(0),
        );
        if n == -1 {
            self.pending = 0;
            self.checking = 0;
            self.approach = 0;
            self.crossed = 0;
            return 0;
        }
        if !(1..15).contains(&n) {
            *self = Self::blank();
            return 0;
        }
        let valid = (1..=n).contains(&c);
        if valid && est == 0. {
            *self = Self::blank();
            self.shown = c;
            self.seen = t;
            self.last = t;
            self.total = n;
            return 0;
        }
        if self.total != n || !(0.0..=GAP).contains(&(t - self.last)) {
            *self = Self::blank()
        }
        self.last = t;
        self.total = n;
        let ok_width = (2.4..=4.6).contains(&w);
        if d == 0 || speed < 5. || !offset.is_finite() || !ok_width {
            self.approach = 0;
            self.crossed = 0;
        } else {
            if self.crossed != d || t - self.crossed_at > 1. {
                self.crossed = 0
            }
            if self.approach != d || t - self.near > 0.6 {
                self.approach = 0
            }
            let shift = dir * offset;
            if changing != 0. && change_dir == dir && shift <= -0.25 * w {
                self.approach = d;
                self.near = t
            } else if self.approach != 0 && shift >= 0.12 * w {
                self.crossed = d;
                self.crossed_at = t;
                self.approach = 0
            }
        }
        // A newly crossed lane needs both a confirmed crossing and a matching candidate.
        let hint = if valid {
            self.shown = c;
            self.pending = 0;
            self.seen = t;
            0
        } else if self.shown != 0 && (0.0..=STOP).contains(&speed) {
            self.pending = 0;
            self.seen = t;
            self.shown
        } else {
            let width = if ok_width { w } else { 3.5 };
            let (mut lo, mut hi) = (
                1 + extra_l.to_i32().unwrap_or(0),
                n - extra_r.to_i32().unwrap_or(0),
            );
            if lo > hi {
                lo = 1;
                hi = n
            }
            let left = (0.0..=20.0).contains(&l);
            let right = (0.0..=20.0).contains(&r);
            let slots = match (left, right) {
                (true, true) if l + r >= 0.5 * width => f64::from(n - 1) * l / (l + r),
                (true, false) => l / width,
                (false, true) => f64::from(n - 1) - r / width,
                _ => f64::NAN,
            };
            let cand = if n == 1 || center != 0. {
                1
            } else if lo == hi {
                lo
            } else if !slots.is_finite() {
                0
            } else if (lo..=hi).contains(&self.shown)
                && (slots - f64::from(self.shown - 1)).abs() < 0.7
            {
                self.shown
            } else {
                (1 + (slots + 0.5).max(0.).to_i32().unwrap_or(0)).clamp(lo, hi)
            };
            if cand == 0 {
                self.pending = 0;
                if t - self.seen > HOLD {
                    self.shown = 0
                }
            } else {
                self.seen = t;
                if cand != self.pending {
                    self.pending = cand;
                    self.since = t
                }
                let fast = self.crossed != 0 && cand == self.shown + self.crossed;
                if self.shown == 0
                    || t - self.since >= CONFIRM
                    || (fast && t - self.since.max(self.crossed_at) >= 0.15)
                {
                    if self.shown != cand {
                        self.crossed = 0
                    }
                    self.shown = cand
                }
            }
            self.shown
        };
        // Hold an extra turn pocket only when separate rows of moving traffic support it.
        let lane = self.shown;
        if self.extra != lane + 1 {
            self.extra = 0
        }
        if speed <= STOP {
            self.checking = 0;
        } else if !(2..=4).contains(&lane)
            || !ok_width
            || (self.extra == 0 && extra_l == 0.)
            || center != 0.
        {
            self.extra = 0;
            self.checking = 0;
        } else {
            if changing != 0. {
                self.changing_at = t
            }
            if !(l >= (f64::from(lane) - 1.25) * w && l <= 20.)
                || angle.abs() > 10.
                || t - self.changing_at < 0.35
            {
                self.checking = 0;
                if self.crossed != 0 || t - self.supported > HOLD + 0.35 {
                    self.extra = 0
                }
            } else {
                let (mut rows, mut far, mut near, mut end) = (0_i32, false, f64::INFINITY, 0_f64);
                for &[x, y, v, vy] in radar {
                    if !(0.0..=30.).contains(&x)
                        || !v.is_finite()
                        || v < 0.
                        || vy.abs() >= a.cross_speed
                    {
                        continue;
                    }
                    let side = -y / w;
                    if !(0.55..=f64::from(lane) + 0.45).contains(&side) {
                        continue;
                    }
                    let row = (side + 0.5).to_i32().unwrap_or(0);
                    if (side - f64::from(row)).abs() > 0.45 {
                        continue;
                    }
                    if row == lane {
                        far = true
                    }
                    if v >= 3. {
                        rows |= 1 << (row - 1);
                        near = near.min(side);
                        end = end.max(side)
                    }
                }
                if self.extra > 0 && far {
                    self.supported = t
                }
                if l >= (f64::from(lane) - 0.5) * w {
                    self.wide = t
                }
                let queued = speed < 15. && t - self.wide <= CONFIRM;
                if t - self.supported > if queued { 2. * HOLD } else { HOLD } {
                    self.extra = 0
                }
                if extra_l != 0.
                    && rows == (1 << lane) - 1
                    && end - near >= f64::from(lane) - 1.25
                    && (lane < n || l >= (f64::from(lane) - 0.4) * w)
                {
                    if self.checking != lane {
                        self.checking = lane;
                        self.checking_since = t
                    } else if t - self.checking_since >= CONFIRM {
                        self.extra = lane + 1;
                        self.supported = t
                    }
                } else {
                    self.checking = 0
                }
            }
        }
        if self.extra != 0 {
            self.extra
        } else {
            hint
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::car_capnp::car_state;

    #[test]
    fn explicit_route_stays_display_only_and_invalid_can_clears_it() {
        let mut message = capnp::message::Builder::new_default();
        let mut cs = message.init_root::<car_state::Builder<'_>>();
        cs.set_can_valid(true);
        cs.set_stock_map_lane_count(3);
        cs.set_stock_display_lane_count(3);
        cs.set_stock_display_current_lane(2);
        cs.set_vehicle_navi_turn_source(1);
        cs.set_vehicle_navi_turn_info(2);
        cs.set_vehicle_navi_turn_distance(1250.);
        let mut stock = Stock::default();
        let state = ClusterUiState::default();
        let display = stock.read(Data(cs.reborrow_as_reader().into()), 1., &state);
        assert_eq!((display.total, display.current), (3, 2));
        assert_eq!(display.turn.map(|t| t.info), Some(2));
        cs.set_vehicle_navi_turn_distance_unconfirmed(true);
        assert!(stock
            .read(Data(cs.reborrow_as_reader().into()), 1.1, &state)
            .turn
            .is_none());
        cs.set_can_timeout(true);
        assert!(stock
            .read(Data(cs.reborrow_as_reader().into()), 1.2, &state)
            .is_empty());
    }

    #[test]
    fn a_junction_alone_never_becomes_a_route() {
        let mut message = capnp::message::Builder::new_default();
        let mut cs = message.init_root::<car_state::Builder<'_>>();
        cs.set_can_valid(true);
        cs.set_vehicle_navi_junction_type(1);
        cs.set_vehicle_navi_junction_side(2);
        cs.set_vehicle_navi_junction_distance(80.);
        cs.set_vehicle_navi_turn_source(2);
        cs.set_vehicle_navi_turn_info(-1);
        cs.set_vehicle_navi_curve_route_active(true);
        cs.set_vehicle_navi_curve_route_state(1);
        assert!(turn(Data(cs.reborrow_as_reader().into()), true).is_none());
        let mut fork = cs.reborrow().init_stock_display_fork();
        fork.set_distance_m(80.);
        fork.set_selected_deg(17.);
        fork.set_other_deg(-9.);
        let item = turn(Data(cs.reborrow_as_reader().into()), false).unwrap();
        assert_eq!(item.info, 4);
        assert!(item.curves.is_none());
        assert!(!item.path_fresh);
    }
}
