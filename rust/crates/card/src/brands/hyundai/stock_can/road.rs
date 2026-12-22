//! Publish the individual horizon messages from this read cycle. No extrapolation,
//! route selection or feedback into the planner, even for a path-8 warning.
use super::super::navigation::{curve::CURVE_RADIUS_SCALE, EventType, Profile};
use openpilot_can::{parser::Decoded, Frame};
use openpilot_cereal::car_capnp::car_state;

const MAX_BURST: usize = 64;
const MAX_AGE_NS: u64 = 500_000_000;

#[derive(Clone, Copy)]
pub(super) enum Detail {
    Segment {
        state: u8,
        attrs: u8,
    },
    Branch {
        kind: u8,
        flags: u8,
        attrs: u8,
        turn: f32,
        lanes: u8,
    },
    Curve {
        span: u16,
        radius: f32,
    },
    Warning(Profile),
}

#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub(super) stamp: u64,
    pub(super) address: u16,
    pub(super) path: u8,
    pub(super) offset: u16,
    pub(super) detail: Detail,
}

impl Sample {
    fn decode(stamp: u64, frame: &Frame, decoded: Option<Decoded<'_>>) -> Option<Self> {
        let address = frame.address;
        let data: [u8; 8] = frame.data.as_slice().try_into().ok()?;
        if data == [0xff; 8] || data == [0; 8] {
            return None;
        }
        // Use the physical values from this exact frame. Keep the wire
        // layout for 0x4DC and installations missing an optional DBC field.
        let signal = |name| decoded.and_then(|d| d.signal(name));
        let field = |name, shift: u32, mask: u64| {
            signal(name)
                .map(|v| v as u64)
                .unwrap_or_else(|| (u64::from_le_bytes(data) >> shift) & mask)
        };
        let (path, offset, detail) = match address {
            0x4be => {
                let p = if decoded.is_some() {
                    Profile {
                        value: field("PROLONG_VALUE", 0, 0xffff_ffff) as u32,
                        offset: field("PROLONG_OFFSET", 32, 8191) as u32,
                        counter: field("PROLONG_CYCLIC_COUNTER", 45, 3) as u32,
                        update: field("PROLONG_UPDATE", 47, 1) as u32,
                        path: field("PROLONG_PATH_INDEX", 48, 63) as u8,
                        profile_type: field("PROLONG_PROFILE_TYPE", 54, 31) as u8,
                    }
                } else {
                    Profile::decode_slot1(data)?
                };
                (p.path, p.offset as u16, Detail::Warning(p))
            }
            0x4b9 | 0x4c1 => {
                // The segment DBC exposes the header as bytes, not named fields.
                let header = field("BYTE_1", 0, 255)
                    | (field("BYTE_2", 8, 255) << 8)
                    | (field("BYTE_3", 16, 255) << 16);
                let attrs =
                    field("SEGMENT_FOW", 32, 15) | (field("SEGMENT_LANE_COUNT", 36, 15) << 4);
                (
                    ((header >> 13) & 63) as u8,
                    (header & 8191) as u16,
                    Detail::Segment {
                        state: (header >> 22) as u8,
                        attrs: attrs as u8,
                    },
                )
            }
            0x4bf => (
                field("STUB_PATH_INDEX", 13, 63) as u8,
                field("STUB_OFFSET", 0, 8191) as u16,
                Detail::Branch {
                    kind: field("STUB_BRANCH_TYPE", 24, 255) as u8,
                    flags: field("STUB_SUB_PATH_FLAGS", 21, 7) as u8,
                    attrs: field("STUB_ROAD_ATTR", 32, 255) as u8,
                    // The DBC already applies the signed angle scale.
                    turn: signal("STUB_TURN_ANGLE")
                        .map(|v| v as f32)
                        .unwrap_or_else(|| f32::from(data[5] as i8) * 1.40625),
                    lanes: field("STUB_LANE_FOW", 48, 255) as u8,
                },
            ),
            0x4ba | 0x4dc => {
                let path = field("PROSHORT_PATH_INDEX", 13, 63) as u8;
                if !matches!((address, path), (0x4ba, 8) | (0x4dc, 9))
                    || field("PROSHORT_PROFILE_TYPE", 53, 31) != 1
                {
                    return None;
                }
                let offset = field("PROSHORT_OFFSET", 0, 8191) as u16;
                let span = field("PROSHORT_DISTANCE", 23, 1023) as u16 * 2;
                let code = field("PROSHORT_VALUE_0", 33, 1023) as u16;
                let radius = (f32::from(code) - 511.) * CURVE_RADIUS_SCALE as f32;
                if offset > 2500
                    || !(10..=500).contains(&span)
                    || !(1..1023).contains(&code)
                    || radius.abs() < 25.
                {
                    return None;
                }
                (path, offset, Detail::Curve { span, radius })
            }
            _ => return None,
        };
        if path == 63 || offset == 8191 {
            return None;
        }
        Some(Self {
            stamp,
            address: address as u16,
            path,
            offset,
            detail,
        })
    }

    fn write(&self, mut out: car_state::stock_navi_sample::Builder<'_>) {
        out.set_received_mono_time(self.stamp);
        out.set_address(self.address);
        out.set_path_index(self.path);
        out.set_offset_m(self.offset);
        match self.detail {
            Detail::Segment { state, attrs } => {
                out.set_route_state(state);
                out.set_road_form(attrs & 15);
                out.set_lane_count_raw(attrs >> 4);
            }
            Detail::Branch {
                kind,
                flags,
                attrs,
                turn,
                lanes,
            } => {
                out.set_branch_type(kind);
                out.set_sub_path_flags(flags);
                out.set_road_attr(attrs);
                out.set_turn_angle_deg(turn);
                out.set_road_form(lanes & 15);
                out.set_lane_count_raw(lanes >> 4);
            }
            Detail::Curve { span, radius } => {
                out.set_profile_type(1);
                out.set_span_m(span);
                out.set_signed_radius_m(radius);
            }
            Detail::Warning(p) => {
                out.set_profile_type(p.profile_type);
                out.set_profile_value(p.value);
                out.set_speed_bump(matches!(p.classify(), Some((EventType::Bump, _, _))));
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Burst(Vec<Sample>);

impl Burst {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn observe(
        &mut self,
        bus: u8,
        now: u64,
        ts: u64,
        frame: &Frame,
        decoded: Option<Decoded<'_>>,
        display: Option<&mut super::display::Display>,
    ) {
        if frame.bus != bus {
            return;
        }
        if self.0.len() >= MAX_BURST || ts == 0 || ts > now || now - ts > MAX_AGE_NS {
            if let Some(display) = display {
                display.invalidate();
            }
            return;
        }
        let sample = Sample::decode(ts, frame, decoded);
        if let Some(display) = display {
            if frame.address != 0x4be {
                display.observe(frame, sample);
            }
        }
        // 0x4C1 is an alternate SEGMENT for display only. Never publish it
        // among the original eleven messages or register it on the primary bus.
        if frame.address != 0x4c1 {
            if let Some(sample) = sample {
                self.0.push(sample);
            }
        }
    }

    pub(super) fn publish(&self, out: car_state::Builder<'_>) {
        if !self.0.is_empty() {
            let mut list = out.init_stock_navi_samples(self.0.len() as u32);
            for (i, sample) in self.0.iter().enumerate() {
                sample.write(list.reborrow().get(i as u32));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_can::Packet;

    fn publish(bus: u8, packets: &[Packet], now: u64, out: car_state::Builder<'_>) {
        let mut samples = Burst::default();
        for packet in packets {
            for f in &packet.frames {
                samples.observe(bus, now, packet.mono_time, f, None, None);
            }
        }
        samples.publish(out);
    }

    fn frame(address: u32, bits: u64) -> Frame {
        Frame {
            address,
            data: bits.to_le_bytes().to_vec(),
            bus: 0,
        }
    }

    #[test]
    fn multiple_samples_do_not_override_primary_navigation() {
        let curve = 100 | (20 << 23) | (461 << 33) | (1u64 << 53);
        let segment = 500 | (8 << 13) | (1 << 22) | (0x35u64 << 32);
        let turn = 300 | (8 << 13) | (169 << 24) | (192u64 << 40);
        let bump = 6 | (120 << 32) | (8 << 48) | (16u64 << 54);
        let packet = Packet {
            mono_time: 200,
            frames: vec![
                frame(0x4b9, segment),
                frame(0x4b9, u64::MAX),
                frame(0x4ba, curve | (8 << 13)),
                frame(0x4dc, curve | (9 << 13)),
                frame(0x4bf, turn),
                frame(0x4be, bump),
                frame(0x4be, bump + 3),
            ],
        };
        let mut m = capnp::message::Builder::new_default();
        let mut out = m.init_root::<car_state::Builder<'_>>();
        out.set_vehicle_navi_turn_source(1);
        out.set_vehicle_navi_turn_info(2);
        publish(0, &[packet], 300, out.reborrow());
        let state = out.into_reader();
        let samples = state.get_stock_navi_samples().unwrap();
        assert_eq!(samples.len(), 6);
        assert_eq!(samples.get(0).get_route_state(), 1);
        assert_eq!(samples.get(0).get_lane_count_raw(), 3);
        assert_eq!(samples.get(1).get_signed_radius_m(), -190.);
        assert_eq!(samples.get(2).get_path_index(), 9);
        assert_eq!(samples.get(2).get_span_m(), 40);
        assert_eq!(samples.get(3).get_turn_angle_deg(), -90.);
        assert!(samples.get(4).get_speed_bump());
        assert_eq!(samples.get(4).get_offset_m(), 120);
        assert!(!samples.get(5).get_speed_bump());
        assert_eq!(state.get_vehicle_navi_turn_source(), 1);
        assert_eq!(state.get_vehicle_navi_turn_info(), 2);
    }

    #[test]
    fn wrong_bus_age_size_and_path_are_rejected() {
        let mut wrong = frame(0x4b9, 1);
        wrong.bus = 2;
        let mut short = frame(0x4bf, 1);
        short.data.pop();
        let curve = 100 | (8 << 13) | (20 << 23) | (461 << 33) | (1u64 << 53);
        let batch = [
            Packet {
                mono_time: 1,
                frames: vec![frame(0x4b9, 1)],
            },
            Packet {
                mono_time: MAX_AGE_NS + 10,
                frames: vec![
                    wrong,
                    short,
                    frame(0x4dc, curve),
                    frame(0x4ba, curve | (2 << 53)),
                ],
            },
            Packet {
                mono_time: MAX_AGE_NS + 11,
                frames: vec![frame(0x4bf, 1)],
            },
        ];
        let mut m = capnp::message::Builder::new_default();
        let mut out = m.init_root::<car_state::Builder<'_>>();
        publish(0, &batch, MAX_AGE_NS + 10, out.reborrow());
        assert!(!out.into_reader().has_stock_navi_samples());
    }
}
