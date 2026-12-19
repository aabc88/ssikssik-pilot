//! PE opt-in. Display CAN has separate, read-only parsers and cannot make primary CAN valid.
use super::{bus::CanBus, parser_inputs::Inputs, Error};
use openpilot_can::{parser::Parser, Packet};
use openpilot_cereal::car_capnp::car_state::{self, stock_display_icon::Kind};
use std::sync::Arc;

mod road;

pub(super) struct Profile {
    nav_bus: u8,
    body: Parser,
    icons: Parser,
    lane_counter: Option<u8>,
    lane_stamp: u64,
}

fn stamp(parser: &Parser, id: u32, now: u64, age: u64) -> Option<u64> {
    let t = *parser.states.get(&id)?.timestamps.back()?;
    (t > 0 && now.checked_sub(t)? <= age).then_some(t)
}

fn kind(zone: usize, code: u8) -> Option<Kind> {
    match (zone, code) {
        (_, 1 | 2) => Some(Kind::Unknown),
        (1, 3 | 4) => Some(Kind::Cone),
        (1, _) => None,
        (_, 3 | 4) => Some(Kind::Car),
        (_, 5 | 6) => Some(Kind::Truck),
        (_, 7 | 8) => Some(Kind::Person),
        (_, 9 | 10) => Some(Kind::Bicycle),
        (_, 11 | 12) => Some(Kind::Motorcycle),
        (_, 13 | 14) => Some(Kind::Cone),
        _ => None,
    }
}

const ZONES: [(&str, &str, &str); 6] = [
    ("FF_DETECT", "FF_DISTANCE", "FF_LATERAL"),
    ("FF_DETECT_ALT", "FF_DISTANCE_ALT", "FF_LATERAL_ALT"),
    ("LF_DETECT", "LF_DETECT_DISTANCE", "LF_DETECT_LATERAL"),
    ("RF_DETECT", "RF_DETECT_DISTANCE", "RF_DETECT_LATERAL"),
    ("LR_DETECT", "LR_DETECT_DISTANCE", "LR_DETECT_LATERAL"),
    ("RR_DETECT", "RR_DETECT_DISTANCE", "RR_DETECT_LATERAL"),
];

impl Profile {
    pub(super) fn new(inputs: &Inputs, bus: CanBus, now: u64) -> Result<Self, Error> {
        let offset = bus.cam / 4 * 4;
        let mut body = Parser::new(Arc::clone(&inputs.pt.dbc), offset, now);
        let mut icons = Parser::new(Arc::clone(&inputs.pt.dbc), offset + 2, now);
        for (p, ids) in [
            (&mut body, &[0x1b5, 0x412, 0x413, 0x41c][..]),
            (&mut icons, &[0x161, 0x162][..]),
        ] {
            for &id in ids {
                if p.dbc.messages.contains_key(&id) {
                    p.add_address(id, Some(f64::NAN), false, now)?;
                }
            }
            p.set_enforce_size(true);
        }
        Ok(Self {
            body,
            icons,
            nav_bus: bus.ecan,
            lane_counter: None,
            lane_stamp: 0,
        })
    }

    pub(super) fn update(&mut self, packets: &[Packet], now: u64, mut out: car_state::Builder<'_>) {
        road::publish(self.nav_bus, packets, now, out.reborrow());
        // These optional parsers must never invalidate the car state or gate primary CAN.
        self.body.diagnostics.clear();
        self.icons.diagnostics.clear();
        if self.body.update(packets).is_ok() {
            self.body_signals(now, out.reborrow());
        }
        if self.icons.update(packets).is_ok() {
            self.camera_signals(now, out);
        }
    }

    fn body_signals(&mut self, now: u64, mut out: car_state::Builder<'_>) {
        let p = &self.body;
        let sig = |msg, name| p.signal(msg, name).ok();
        if stamp(p, 0x41c, now, 500_000_000).is_some() {
            if let Some(level) =
                sig("LIGHT_SENSOR", "LIGHT_LEVEL").filter(|v| (256.0..1023.).contains(v))
            {
                out.set_stock_ambient_level(level as u16);
                out.set_stock_ambient_dark(sig("LIGHT_SENSOR", "IS_DARK") == Some(1.));
            }
        }
        let blink = stamp(p, 0x413, now, 500_000_000).is_some();
        let brake = stamp(p, 0x412, now, 500_000_000)
            .and_then(|_| sig("BRAKE_LIGHT_412", "DISPLAY_STOP_LAMP"))
            .filter(|v| Some(*v) == sig("BRAKE_LIGHT_412", "DISPLAY_STOP_LAMP_CONFIRM"));
        if blink || brake.is_some() {
            let mut lamps = out.reborrow().init_rear_lamps();
            let on = |n| blink && sig("BLINKERS", n) == Some(1.);
            lamps.set_available(true);
            lamps.set_left_turn(on("LEFT_LAMP") || on("LEFT_LAMP_ALT"));
            lamps.set_right_turn(on("RIGHT_LAMP") || on("RIGHT_LAMP_ALT"));
            lamps.set_brake(brake == Some(1.));
        }
        if let Some(ts) = stamp(p, 0x1b5, now, 150_000_000) {
            let lane = |n| sig("CCNC_0x1B5", n).unwrap_or(f64::NAN);
            let counter = lane("COUNTER") as u8;
            if ts > self.lane_stamp && self.lane_counter != Some(counter) {
                self.lane_counter = Some(counter);
                self.lane_stamp = ts;
            }
            if self.lane_stamp > 0
                && now
                    .checked_sub(self.lane_stamp)
                    .is_some_and(|a| a <= 150_000_000)
            {
                let mut g = out.reborrow().init_stock_lane_geometry();
                g.set_received_mono_time(self.lane_stamp);
                for left in [true, false] {
                    let (quality, pos, heading, curve) = if left {
                        (
                            lane("LEFT_QUAL") as u8,
                            lane("LEFT_POSITION"),
                            lane("LEFT_HEADING"),
                            lane("LEFT_CURVATURE"),
                        )
                    } else {
                        (
                            lane("RIGHT_QUAL") as u8,
                            lane("RIGHT_POSITION"),
                            lane("RIGHT_HEADING"),
                            lane("RIGHT_CURVATURE"),
                        )
                    };
                    let valid = matches!(quality, 2 | 3)
                        && pos.abs() < 511. * 0.0039625
                        && if left { pos < 0. } else { pos > 0. };
                    let shape =
                        valid && heading.abs() < 511. * 0.000976563 && curve.abs() < 32767. * 1e-6;
                    if left {
                        g.set_left_quality(quality);
                        if valid {
                            g.set_left_valid(true);
                            g.set_left_position_m(pos as f32);
                        }
                        if shape {
                            g.set_left_shape_valid(true);
                            g.set_left_heading_rad(heading as f32);
                            g.set_left_curvature_inv_m(curve as f32);
                        }
                    } else {
                        g.set_right_quality(quality);
                        if valid {
                            g.set_right_valid(true);
                            g.set_right_position_m(pos as f32);
                        }
                        if shape {
                            g.set_right_shape_valid(true);
                            g.set_right_heading_rad(heading as f32);
                            g.set_right_curvature_inv_m(curve as f32);
                        }
                    }
                }
            }
        }
    }

    fn camera_signals(&self, now: u64, mut out: car_state::Builder<'_>) {
        if let Some(ts) = stamp(&self.icons, 0x161, now, 150_000_000) {
            let raw = |name| self.icons.signal("ADRV_0x161", name).ok().map(|v| v as u8);
            if let [Some(left), Some(right), Some(lp), Some(rp), Some(curve), Some(direction)] = [
                raw("LANELINE_LEFT"),
                raw("LANELINE_RIGHT"),
                raw("LANELINE_LEFT_POSITION"),
                raw("LANELINE_RIGHT_POSITION"),
                raw("LANELINE_CURVATURE"),
                raw("LANELINE_CURVATURE_DIRECTION"),
            ] {
                let mut lanes = out.reborrow().init_stock_hud_lanes();
                lanes.set_received_mono_time(ts);
                lanes.set_left_code(left);
                lanes.set_right_code(right);
                lanes.set_left_position_raw(lp);
                lanes.set_right_position_raw(rp);
                lanes.set_curvature_code(curve);
                lanes.set_curvature_direction(direction != 0);
            }
        }
        if let Some(ts) = stamp(&self.icons, 0x162, now, 100_000_000) {
            out.set_stock_display_icon_mono_time(ts);
            out.set_stock_display_icon_age_ms(((now - ts) / 1_000_000) as u16);
            let signal = |n| self.icons.signal("CCNC_0x162", n).ok();
            let mut rows = [None; 6];
            let mut count = 0;
            for (zone, (tag, x, y)) in ZONES.iter().enumerate() {
                if let (Some(code), Some(dx), Some(dy)) = (signal(tag), signal(x), signal(y)) {
                    if let Some(k) = kind(zone, code as u8) {
                        rows[count] = Some((zone, code, k, dx, dy));
                        count += 1;
                    }
                }
            }
            if count > 0 {
                let mut list = out.init_stock_display_icons(count as u32);
                for (idx, (zone, code, k, dx, dy)) in rows.into_iter().flatten().enumerate() {
                    let mut icon = list.reborrow().get(idx as u32);
                    icon.set_zone(zone as u8);
                    icon.set_code(code as u8);
                    icon.set_kind(k);
                    icon.set_forward_dm((dx * 10.).round() as u16);
                    icon.set_lateral_dm((dy * 10.).round() as u16);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_association_is_zone_specific() {
        assert_eq!(kind(0, 3), Some(Kind::Car));
        assert_eq!(kind(1, 3), Some(Kind::Cone));
        assert_eq!(kind(1, 7), None);
        assert_eq!(kind(2, 5), Some(Kind::Truck));
        assert_eq!(kind(3, 8), Some(Kind::Person));
        assert_eq!(kind(4, 12), Some(Kind::Motorcycle));
        assert_eq!(kind(5, 0), None);
    }
}
