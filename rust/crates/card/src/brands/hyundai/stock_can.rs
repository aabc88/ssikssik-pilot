//! PE display-only data. Borrow approved primary decodes without registering
//! optional IDs in the primary parser or changing CAN validity.
use super::bus::CanBus;
use openpilot_can::{dbc::Dbc, parser::Decoded, state::MessageState, Frame};
use openpilot_cereal::car_capnp::car_state::{self, stock_display_icon::Kind};
use std::{collections::BTreeMap, sync::Arc};

mod display;
mod road;

pub(super) struct Profile {
    bus: CanBus,
    dbc: Arc<Dbc>,
    fallback: BTreeMap<u32, MessageState>,
    road: road::Burst,
    pub(super) display: Option<Box<display::Display>>,
    last_config: Option<u64>,
    light: Signals<2>,
    brake: Signals<2>,
    blink: Signals<4>,
    geometry: Signals<9>,
    hud: Signals<6>,
    icons: Signals<18>,
    lane_counter: Option<u8>,
    lane_stamp: u64,
}

// Bind signal names once. Only keep display fields, not whole frames or
// per-signal histories. An older DBC may lack individual fields.
struct Signals<const N: usize> {
    indices: [Option<usize>; N],
    values: [Option<f64>; N],
    stamp: u64,
}

impl<const N: usize> Signals<N> {
    fn new(dbc: &Dbc, address: u32, names: [&str; N]) -> Self {
        let indices = names.map(|name| {
            dbc.messages
                .get(&address)?
                .signals
                .iter()
                .position(|s| s.name == name)
        });
        Self {
            indices,
            values: [None; N],
            stamp: 0,
        }
    }

    fn save(&mut self, ts: u64, values: &[f64]) {
        self.values = self.indices.map(|i| values.get(i?).copied());
        self.stamp = ts;
    }

    fn fresh(&self, now: u64, age: u64) -> Option<u64> {
        (self.stamp > 0 && now.checked_sub(self.stamp)? <= age).then_some(self.stamp)
    }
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

impl Profile {
    pub(super) fn new(dbc: &Arc<Dbc>, bus: CanBus) -> Self {
        Self {
            bus,
            dbc: Arc::clone(dbc),
            fallback: BTreeMap::new(),
            road: road::Burst::default(),
            display: None,
            last_config: None,
            light: Signals::new(dbc, 0x41c, ["LIGHT_LEVEL", "IS_DARK"]),
            brake: Signals::new(
                dbc,
                0x412,
                ["DISPLAY_STOP_LAMP", "DISPLAY_STOP_LAMP_CONFIRM"],
            ),
            blink: Signals::new(
                dbc,
                0x413,
                ["LEFT_LAMP", "LEFT_LAMP_ALT", "RIGHT_LAMP", "RIGHT_LAMP_ALT"],
            ),
            geometry: Signals::new(
                dbc,
                0x1b5,
                [
                    "COUNTER",
                    "LEFT_QUAL",
                    "LEFT_POSITION",
                    "LEFT_HEADING",
                    "LEFT_CURVATURE",
                    "RIGHT_QUAL",
                    "RIGHT_POSITION",
                    "RIGHT_HEADING",
                    "RIGHT_CURVATURE",
                ],
            ),
            hud: Signals::new(
                dbc,
                0x161,
                [
                    "LANELINE_LEFT",
                    "LANELINE_RIGHT",
                    "LANELINE_LEFT_POSITION",
                    "LANELINE_RIGHT_POSITION",
                    "LANELINE_CURVATURE",
                    "LANELINE_CURVATURE_DIRECTION",
                ],
            ),
            icons: Signals::new(
                dbc,
                0x162,
                [
                    "FF_DETECT",
                    "FF_DISTANCE",
                    "FF_LATERAL",
                    "FF_DETECT_ALT",
                    "FF_DISTANCE_ALT",
                    "FF_LATERAL_ALT",
                    "LF_DETECT",
                    "LF_DETECT_DISTANCE",
                    "LF_DETECT_LATERAL",
                    "RF_DETECT",
                    "RF_DETECT_DISTANCE",
                    "RF_DETECT_LATERAL",
                    "LR_DETECT",
                    "LR_DETECT_DISTANCE",
                    "LR_DETECT_LATERAL",
                    "RR_DETECT",
                    "RR_DETECT_DISTANCE",
                    "RR_DETECT_LATERAL",
                ],
            ),
            lane_counter: None,
            lane_stamp: 0,
        }
    }

    pub(super) fn refresh_display(&mut self, now: u64, enabled: impl FnOnce() -> bool) {
        if self
            .last_config
            .is_some_and(|last| now >= last && now - last < 1_000_000_000)
        {
            return;
        }
        self.last_config = Some(now);
        if enabled() {
            self.display.get_or_insert_with(Box::default);
        } else {
            self.display = None;
        }
    }

    pub(super) fn begin_cycle(&mut self) {
        self.road.clear();
    }

    pub(super) fn observe(
        &mut self,
        now: u64,
        ts: u64,
        frame: &Frame,
        decoded: Option<Decoded<'_>>,
    ) {
        let bus = match frame.address {
            0x161 | 0x162 => self.bus.cam,
            0x1b5 | 0x412 | 0x413 | 0x41c => self.bus.cam / 4 * 4,
            0x4c1 if self.display.is_none() => return,
            0x4b9 | 0x4ba | 0x4be | 0x4bf | 0x4dc | 0x4c1 => {
                self.road.observe(
                    self.bus.ecan,
                    now,
                    ts,
                    frame,
                    decoded,
                    self.display.as_deref_mut(),
                );
                return;
            }
            _ => return,
        };
        if frame.bus != bus {
            return;
        }
        let Some(msg) = self.dbc.messages.get(&frame.address) else {
            return;
        };
        if frame.data.len() != msg.size {
            return;
        }
        let values = if let Some(decoded) = decoded {
            // These indices belong to this DBC. Never interpret overlay data
            // against a differently ordered list of signals.
            if !std::ptr::eq(decoded.message, msg) {
                return;
            }
            // Drop startup-only counter and history buffers after handover.
            self.fallback.remove(&frame.address);
            decoded.values
        } else {
            // Optional messages and startup before monitor registration only.
            // Rejected primary frames cannot enter this branch.
            let state = self
                .fallback
                .entry(frame.address)
                .or_insert_with(|| MessageState::new(msg, Some(f64::NAN), now));
            for history in &mut state.all_values {
                history.clear();
            }
            if !matches!(
                state.parse(msg, (ts, &frame.data), &mut Vec::new()),
                Ok(true)
            ) {
                return;
            }
            &state.values
        };
        match frame.address {
            0x41c => self.light.save(ts, values),
            0x412 => self.brake.save(ts, values),
            0x413 => self.blink.save(ts, values),
            0x1b5 => self.geometry.save(ts, values),
            0x161 => self.hud.save(ts, values),
            0x162 => self.icons.save(ts, values),
            _ => unreachable!(),
        }
    }

    pub(super) fn publish(&mut self, now: u64, mut out: car_state::Builder<'_>) {
        self.road.publish(out.reborrow());
        self.body_signals(now, out.reborrow());
        self.camera_signals(now, out);
    }

    fn body_signals(&mut self, now: u64, mut out: car_state::Builder<'_>) {
        if self.light.fresh(now, 500_000_000).is_some() {
            let [level, dark] = self.light.values;
            if let Some(level) = level.filter(|v| (256.0..1023.).contains(v)) {
                out.set_stock_ambient_level(level as u16);
                out.set_stock_ambient_dark(dark == Some(1.));
            }
        }
        let blink = self.blink.fresh(now, 500_000_000).is_some();
        let [stop, confirm] = self.brake.values;
        let brake = self
            .brake
            .fresh(now, 500_000_000)
            .and(stop)
            .filter(|v| Some(*v) == confirm);
        if blink || brake.is_some() {
            let [left, left_alt, right, right_alt] = self.blink.values;
            let mut lamps = out.reborrow().init_rear_lamps();
            lamps.set_available(true);
            lamps.set_left_turn(blink && (left == Some(1.) || left_alt == Some(1.)));
            lamps.set_right_turn(blink && (right == Some(1.) || right_alt == Some(1.)));
            lamps.set_brake(brake == Some(1.));
        }
        if let Some(ts) = self.geometry.fresh(now, 150_000_000) {
            let [count, lq, lp, lh, lc, rq, rp, rh, rc] =
                self.geometry.values.map(|v| v.unwrap_or(f64::NAN));
            let counter = count as u8;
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
                for (left, quality, pos, heading, curve) in
                    [(true, lq as u8, lp, lh, lc), (false, rq as u8, rp, rh, rc)]
                {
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
        if let Some(ts) = self.hud.fresh(now, 150_000_000) {
            if let [Some(left), Some(right), Some(lp), Some(rp), Some(curve), Some(direction)] =
                self.hud.values.map(|v| v.map(|x| x as u8))
            {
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
        if let Some(ts) = self.icons.fresh(now, 100_000_000) {
            out.set_stock_display_icon_mono_time(ts);
            out.set_stock_display_icon_age_ms(((now - ts) / 1_000_000) as u16);
            let mut rows = [None; 6];
            let mut count = 0;
            for (zone, fields) in self.icons.values.chunks_exact(3).enumerate() {
                if let [Some(code), Some(dx), Some(dy)] = *fields {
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

    use openpilot_can::{parser::Parser, Packet};

    fn dbc() -> Arc<Dbc> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
        Arc::new(Dbc::load(&path).unwrap())
    }

    #[test]
    fn turning_monitor_off_discards_horizon_and_polling_is_throttled() {
        let mut profile = Profile::new(&dbc(), CanBus::with_offset(0, false, 1));
        profile.refresh_display(10, || false);
        assert!(profile.display.is_none());
        profile.refresh_display(100, || panic!("unexpected settings read"));
        profile.refresh_display(1_000_000_010, || true);
        assert!(profile.display.is_some());
        profile.refresh_display(2_000_000_010, || false);
        assert!(profile.display.is_none());
    }

    #[test]
    fn optional_lamps_handover_without_changing_primary_registration() {
        let dbc = dbc();
        let bus = CanBus::with_offset(4, true, 0);
        let mut profile = Profile::new(&dbc, bus);
        let mut parser = Parser::new(dbc, bus.acan, 0);
        let packet = |ts, lamps| Packet {
            mono_time: ts,
            frames: vec![Frame {
                address: 0x413,
                bus: 4,
                data: vec![0, 0, lamps, 0, 0, 0, 0, 0],
            }],
        };
        let mut wrong = packet(1, 0x40);
        wrong.frames[0].bus = bus.ecan;
        profile.observe(1, 1, &wrong.frames[0], None);
        assert!(profile.fallback.is_empty());

        parser
            .update_observed(&[packet(2, 0x10)], |ts, f, d| profile.observe(2, ts, f, d))
            .unwrap();
        assert!(!parser.states.contains_key(&0x413));
        assert!(profile.fallback.contains_key(&0x413));
        assert_eq!(profile.blink.values[0], Some(1.));

        parser.add_address(0x413, None, false, 3).unwrap();
        parser
            .update_observed(&[packet(4, 0x40)], |ts, f, d| profile.observe(4, ts, f, d))
            .unwrap();
        assert!(profile.fallback.is_empty());
        assert_eq!(profile.blink.values[0], Some(0.));
        assert_eq!(profile.blink.values[2], Some(1.));
        assert_eq!(profile.blink.fresh(500_000_004, 500_000_000), Some(4));
        assert_eq!(profile.blink.fresh(500_000_005, 500_000_000), None);
    }

    #[test]
    fn primary_navigation_keeps_order_scale_and_cycle_boundary() {
        let dbc = dbc();
        let mut profile = Profile::new(&dbc, CanBus::with_offset(0, false, 0));
        let mut pt = Parser::new(dbc, 0, 0);
        pt.add_address(0x4bf, Some(f64::NAN), false, 0).unwrap();
        let packet = |ts, turn| Packet {
            mono_time: ts,
            frames: vec![Frame {
                address: 0x4bf,
                bus: 0,
                data: vec![100, 0, 1, 169, 0, turn, 0, 0],
            }],
        };
        profile.begin_cycle();
        pt.update_observed(&[packet(10, 192), packet(11, 64)], |ts, f, d| {
            assert!(d.is_some());
            profile.observe(12, ts, f, d);
        })
        .unwrap();
        let mut m = capnp::message::Builder::new_default();
        let mut out = m.init_root::<car_state::Builder<'_>>();
        profile.publish(12, out.reborrow());
        let samples = out.into_reader().get_stock_navi_samples().unwrap();
        assert_eq!(samples.len(), 2);
        assert_eq!(samples.get(0).get_received_mono_time(), 10);
        assert_eq!(samples.get(0).get_turn_angle_deg(), -90.);
        assert_eq!(samples.get(1).get_received_mono_time(), 11);
        assert_eq!(samples.get(1).get_turn_angle_deg(), 90.);

        profile.begin_cycle();
        let mut next = capnp::message::Builder::new_default();
        let mut out = next.init_root::<car_state::Builder<'_>>();
        profile.publish(13, out.reborrow());
        assert!(!out.into_reader().has_stock_navi_samples());
    }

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
