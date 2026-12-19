//! Publish the individual horizon messages from this read cycle. No extrapolation,
//! route selection or feedback into the planner, even for a path-8 warning.
use super::super::navigation::{curve::CURVE_RADIUS_SCALE, EventType, Profile};
use openpilot_can::Packet;
use openpilot_cereal::car_capnp::car_state;

const MAX_BURST: usize = 64;
const MAX_AGE_NS: u64 = 500_000_000;

enum Detail {
    Segment {
        state: u8,
        attrs: u8,
    },
    Branch {
        kind: u8,
        flags: u8,
        attrs: u8,
        turn: i8,
        lanes: u8,
    },
    Curve {
        span: u16,
        radius: f32,
    },
    Warning(Profile),
}

struct Sample {
    stamp: u64,
    address: u16,
    path: u8,
    offset: u16,
    detail: Detail,
}

impl Sample {
    fn decode(stamp: u64, address: u32, bytes: &[u8]) -> Option<Self> {
        let data: [u8; 8] = bytes.try_into().ok()?;
        if data == [0xff; 8] || data == [0; 8] {
            return None;
        }
        let bits = u64::from_le_bytes(data);
        // SEGMENT, STUB and PROSHORT share the first 19 bits. PROLONG
        // carries the path and offset in its second word instead.
        let (path, offset, detail) = if address == 0x4be {
            let p = Profile::decode_slot1(data)?;
            (p.path, p.offset as u16, Detail::Warning(p))
        } else {
            let offset = (bits & 0x1fff) as u16;
            let path = ((bits >> 13) & 63) as u8;
            let detail = match (address, path) {
                (0x4b9, _) => Detail::Segment {
                    state: ((bits >> 22) & 3) as u8,
                    attrs: data[4],
                },
                (0x4bf, _) => Detail::Branch {
                    kind: data[3],
                    flags: data[2] >> 5,
                    attrs: data[4],
                    turn: data[5] as i8,
                    lanes: data[6],
                },
                // Both IDs use the same PROSHORT layout on the PE. Other
                // kinds of short profiles (e.g. lane taper) are not bends.
                (0x4ba, 8) | (0x4dc, 9) if (bits >> 53) & 31 == 1 => {
                    let span = ((bits >> 23) & 1023) as u16 * 2;
                    let code = ((bits >> 33) & 1023) as u16;
                    let radius = (f32::from(code) - 511.) * CURVE_RADIUS_SCALE as f32;
                    if offset > 2500
                        || !(10..=500).contains(&span)
                        || !(1..1023).contains(&code)
                        || radius.abs() < 25.
                    {
                        return None;
                    }
                    Detail::Curve { span, radius }
                }
                _ => return None,
            };
            (path, offset, detail)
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
                out.set_turn_angle_deg(f32::from(turn) * 1.40625);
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

pub(super) fn publish(bus: u8, packets: &[Packet], now: u64, out: car_state::Builder<'_>) {
    let mut samples = Vec::new();
    'packets: for packet in packets {
        let ts = packet.mono_time;
        if ts == 0 || ts > now || now - ts > MAX_AGE_NS {
            continue;
        }
        for frame in &packet.frames {
            if frame.bus != bus || !matches!(frame.address, 0x4b9 | 0x4ba | 0x4be | 0x4bf | 0x4dc) {
                continue;
            }
            if let Some(s) = Sample::decode(ts, frame.address, &frame.data) {
                samples.push(s);
                if samples.len() == MAX_BURST {
                    break 'packets;
                }
            }
        }
    }
    if !samples.is_empty() {
        let mut list = out.init_stock_navi_samples(samples.len() as u32);
        for (i, s) in samples.iter().enumerate() {
            s.write(list.reborrow().get(i as u32));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_can::Frame;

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
