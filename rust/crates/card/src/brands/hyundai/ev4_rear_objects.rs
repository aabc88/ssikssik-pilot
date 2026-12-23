//! EV4 ECAN object list. Require OEM corroboration since reset, live front tracking and consecutive clear scans.
use openpilot_can::Packet;

#[derive(Default)]
pub(super) struct RearObjects {
    pending: u8,
    data: [[u8; 32]; 4],
    start: u64,
    stamp: u64,
    counter: Option<u8>,
    bsd_stamp: u64,
    bsd_counter: Option<u8>,
    bsd: u8,
    corner_stamp: u64,
    corner_counter: Option<u8>,
    corner: u8,
    witness: [u64; 2],
    hits: [u8; 2],
    vehicles: [(i32, i32); 16],
    vehicle_len: usize,
    moved_stamp: u64,
    count: [u8; 2],
}

fn checksum(addr: u32, data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for byte in data[2..]
        .iter()
        .copied()
        .chain(addr.to_le_bytes().into_iter().take(2))
    {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 };
        }
    }
    crc ^ match data.len() {
        16 => 0x041d,
        24 => 0x819d,
        _ => 0x9f5b,
    }
}

fn bits(data: &[u8; 32], bit: usize, width: usize) -> i32 {
    let i = bit / 8;
    let word = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], 0]);
    ((word >> (bit % 8)) & ((1 << width) - 1)) as i32
}

impl RearObjects {
    pub(super) fn update(&mut self, packets: &[Packet]) {
        for p in packets {
            let now = p.mono_time;
            for f in &p.frames {
                let bsd = f.bus == 2 && f.address == 0x1ba;
                let corner = f.bus == 0 && f.address == 0x36a;
                if !corner && !bsd && (f.bus != 0 || !(0x1db..=0x1de).contains(&f.address)) {
                    continue;
                }
                let d = &f.data;
                if d.len()
                    != (if corner {
                        16
                    } else if bsd {
                        24
                    } else {
                        32
                    })
                    || now == 0
                    || checksum(f.address, d) != u16::from_le_bytes([d[0], d[1]])
                {
                    *self = Self::default();
                    continue;
                }
                if corner {
                    // An ECAN corner warning can veto a gap, never establish rear coverage.
                    if d[3] & !0x18 != 2
                        || self.corner_counter.is_some_and(|c| {
                            d[2] != c.wrapping_add(1)
                                || now <= self.corner_stamp
                                || now - self.corner_stamp > 100_000_000
                        })
                    {
                        *self = Self::default();
                        continue;
                    }
                    self.corner_stamp = now;
                    self.corner_counter = Some(d[2]);
                    self.corner = ((d[3] >> 4) & 1) | ((d[3] >> 2) & 2);
                    for s in 0..2 {
                        if self.corner & (1 << s) != 0 {
                            self.count[s] = 0;
                        }
                    }
                    continue;
                }
                if bsd {
                    if d[3] & 63 != 3
                        || d[3] >> 6 > 2
                        || d[4] & 3 > 2
                        || d[8] != 3
                        || d[17] & 3 != 1
                        || d[23] != 15
                        || self.bsd_counter.is_some_and(|c| {
                            d[2] != c.wrapping_add(1)
                                || now <= self.bsd_stamp
                                || now - self.bsd_stamp > 100_000_000
                        })
                    {
                        *self = Self::default();
                        continue;
                    }
                    self.bsd_stamp = now;
                    self.bsd_counter = Some(d[2]);
                    let left_bsd = (d[3] >> 6) > 0 || (d[4] & 0x04) != 0;
                    let right_bsd = (d[4] & 3) > 0 || (d[4] & 0x10) != 0;
                    self.bsd = u8::from(left_bsd) | (u8::from(right_bsd) << 1);
                    for s in 0..2 {
                        if self.bsd & (1 << s) != 0 {
                            self.count[s] = 0;
                        }
                    }
                    continue;
                }
                let i = (f.address - 0x1db) as usize;
                if self.pending != 0 {
                    if self.pending & (1 << i) != 0
                        || self.counter != Some(d[2])
                        || now < self.start
                        || now - self.start > 25_000_000
                    {
                        *self = Self::default();
                        continue;
                    }
                } else {
                    if self.counter.is_some_and(|prev| {
                        prev.wrapping_add(1) != d[2]
                            || !(65_000_000..=135_000_000).contains(&now.saturating_sub(self.stamp))
                    }) {
                        *self = Self::default();
                    }
                    self.counter = Some(d[2]);
                    self.start = now;
                }
                self.data[i].copy_from_slice(d);
                self.pending |= 1 << i;
                if self.pending == 15 {
                    self.complete(now);
                }
            }
        }
    }

    fn corner_fresh(&self, now: u64) -> bool {
        self.corner_stamp != 0 && now >= self.corner_stamp && now - self.corner_stamp <= 100_000_000
    }
    fn complete(&mut self, now: u64) {
        if self.bsd_stamp == 0 || now < self.bsd_stamp || now - self.bsd_stamp > 100_000_000 {
            *self = Self::default();
            return;
        }
        let (mut occupied, mut rear, mut used) = (0u8, 0u8, 0);
        let mut cur_vehicles = [(0i32, 0i32); 16];
        let mut cur_len = 0usize;
        for d in &self.data {
            for bit in [31, 92, 145, 199] {
                let kind = bits(d, bit - 7, 7);
                let x = (bits(d, bit, 12) ^ 2048) - 2048;
                let y = (bits(d, bit + 12, 11) ^ 1024) - 1024;
                if (kind, x, y) == (0, 2047, 0) {
                    continue;
                }
                if !(33..=58).contains(&kind) || matches!(x, -2048 | 2047) || y.abs() >= 1023 {
                    *self = Self::default();
                    return;
                }
                used += 1;
                // Decimetres, positive forward/left. Block adjacent lane within -50..+12 m, ±5.5 m;
                // keep near centerline (x >= -4 m, |y| < 0.5 m) blocking both sides, skip same-lane trailing cars.
                let side = if y > 0 { 1 } else { 2 };
                if (-500..=120).contains(&x) {
                    if y.abs() < 5 {
                        if x >= -40 {
                            occupied |= 3;
                        }
                    } else if y.abs() <= 55 {
                        occupied |= side;
                    }
                }
                if kind == 42 {
                    cur_vehicles[cur_len] = (x, y);
                    cur_len += 1;
                    if (-300..=-40).contains(&x) && (20..=55).contains(&y.abs()) {
                        rear |= side;
                    }
                }
            }
        }
        if used == 16 {
            // Saturated 16-slot scan can hide a 17th vehicle: block clearance without wiping alignment.
            self.count = [0; 2];
            self.pending = 0;
            self.stamp = now;
            return;
        }
        cur_vehicles[..cur_len].sort_unstable();
        let prev = &self.vehicles[..self.vehicle_len];
        let cur = &cur_vehicles[..cur_len];
        let moved = !cur.is_empty()
            && !prev.is_empty()
            && cur != prev
            && cur.iter().filter(|v| !prev.contains(v)).any(|&(x, y)| {
                prev.iter()
                    .filter(|v| !cur.contains(v))
                    .any(|&(px, py)| (x - px).abs() <= 25 && (y - py).abs() <= 10)
            });
        if moved {
            self.moved_stamp = now;
        }
        let live = !cur.is_empty()
            && self.moved_stamp != 0
            && now.saturating_sub(self.moved_stamp) <= 1_000_000_000;
        for s in 0..2 {
            let bit = 1 << s;
            self.hits[s] = if rear & self.bsd & bit != 0 {
                (self.hits[s] + 1).min(5)
            } else {
                0
            };
            if self.hits[s] == 5 {
                self.witness[s] = now;
            }
            self.count[s] =
                if live && self.corner_fresh(now) && (occupied | self.bsd | self.corner) & bit == 0
                {
                    (self.count[s] + 1).min(21)
                } else {
                    0
                };
        }
        self.vehicles = cur_vehicles;
        self.vehicle_len = cur_len;
        self.pending = 0;
        self.stamp = now;
    }
    fn inputs_fresh(&self, now: u64) -> bool {
        self.pending == 0
            && self.corner_fresh(now)
            && self.stamp != 0
            && now >= self.stamp
            && now - self.stamp <= 150_000_000
            && self.bsd_stamp != 0
            && now >= self.bsd_stamp
            && now - self.bsd_stamp <= 100_000_000
    }

    /// Observation only, distinct from the directional permission mask.
    pub(super) fn left_diagnostic(&self, now: u64) -> u8 {
        if !self.inputs_fresh(now) {
            1
        } else if self.corner & 1 != 0 {
            2
        } else if self.bsd & 1 != 0 {
            3
        } else if self.count[0] != 21 {
            4
        } else if self.mask(now) & 1 == 0 {
            5
        } else {
            6
        }
    }
    pub(super) fn mask(&self, now: u64) -> u8 {
        if !self.inputs_fresh(now) || (self.witness[0] == 0 && self.witness[1] == 0) {
            return 0;
        }
        let mut mask = 0;
        for s in 0..2 {
            if self.count[s] == 21 {
                mask |= 1 << s;
            }
        }
        mask
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_can::Frame;

    #[test]
    fn captured_list_checksum_and_signed_positions() {
        // Recorded ECAN list, approaching from left rear.
        let data = [
            0x2e, 0x13, 0x80, 0xaa, 0x97, 0x0f, 0x01, 0x00, 0x39, 0x10, 0x40, 0x95, 0x0c, 0xff,
            0xe7, 0x3f, 0x02, 0x8c, 0x3e, 0x22, 0xfe, 0xfd, 0x17, 0x00, 0x2a, 0x9d, 0x10, 0x00,
            0xff, 0x09, 0, 0,
        ];
        assert_eq!(checksum(0x1db, &data), 0x132e);
        assert_eq!((bits(&data, 31, 12) ^ 2048) - 2048, -209);
        assert_eq!((bits(&data, 43, 11) ^ 1024) - 1024, 33);
    }

    #[test]
    fn partial_duplicate_and_bad_crc_revoke_a_clear_window() {
        let t = 20_000_000_000;
        for corrupt in [false, true] {
            let mut state = RearObjects {
                stamp: t - 100_000_000,
                bsd_stamp: t,
                corner_stamp: t,
                witness: [t - 10_000_000_000, 0],
                count: [21, 21],
                ..Default::default()
            };
            assert_eq!(state.mask(t), 3);
            assert_eq!(state.mask(t + 151_000_000), 0);
            let mut data = vec![0; 32];
            let crc = checksum(0x1db, &data) ^ u16::from(corrupt);
            data[..2].copy_from_slice(&crc.to_le_bytes());
            let packet = Packet {
                mono_time: t,
                frames: vec![Frame {
                    address: 0x1db,
                    bus: 0,
                    data,
                }],
            };
            state.update(std::slice::from_ref(&packet));
            assert_eq!(state.mask(t), 0);
            state.update(&[packet]);
            assert_eq!(state.witness, [0; 2]);
        }
    }

    #[test]
    fn corner_flag_interrupts_only_its_side_and_bad_counter_revokes_both() {
        let t = 20_000_000_000;
        for (flags, expected) in [(2, 3), (18, 2), (10, 1), (26, 0), (0, 0)] {
            let mut state = RearObjects {
                stamp: t,
                bsd_stamp: t,
                corner_stamp: t,
                corner_counter: Some(255),
                witness: [t; 2],
                count: [21; 2],
                ..Default::default()
            };
            let mut data = vec![0; 16];
            data[3] = flags;
            let crc = checksum(0x36a, &data);
            data[..2].copy_from_slice(&crc.to_le_bytes());
            let mut packet = Packet {
                mono_time: t + 50_000_000,
                frames: vec![Frame {
                    address: 0x36a,
                    bus: 0,
                    data,
                }],
            };
            state.update(std::slice::from_ref(&packet));
            assert_eq!(state.mask(packet.mono_time), expected);
            packet.mono_time += 10_000_000;
            state.update(&[packet]);
            assert_eq!(state.mask(t + 60_000_000), 0);
        }
    }

    #[test]
    fn stage2_bsd_and_full_scan_keep_alignment_without_clearing() {
        let t = 120_000_000_000;
        let mut state = RearObjects {
            stamp: t - 50_000_000,
            bsd_stamp: t - 50_000_000,
            corner_stamp: t,
            bsd_counter: Some(10),
            witness: [0, t - 90_000_000_000],
            count: [21, 21],
            ..Default::default()
        };
        assert_eq!(state.mask(t), 3);
        let mut bsd = vec![0u8; 24];
        bsd[2] = 11;
        bsd[3] = 3;
        bsd[4] = 2; // INDICATOR_RIGHT_TWO = 2 (Stage 2 warning)
        bsd[8] = 3;
        bsd[17] = 1;
        bsd[23] = 15;
        let crc = checksum(0x1ba, &bsd);
        bsd[..2].copy_from_slice(&crc.to_le_bytes());
        state.update(&[Packet {
            mono_time: t,
            frames: vec![Frame {
                address: 0x1ba,
                bus: 2,
                data: bsd,
            }],
        }]);
        assert_eq!(state.mask(t), 1);
        assert_ne!(state.witness[1], 0);
        // Full 16-slot scan clears both sides while keeping alignment.
        let mut frames = Vec::with_capacity(4);
        let mut idx = 0u128;
        for addr in 0x1db..=0x1de {
            let mut z: u128 = 1 << 16;
            let mut z_hi: u128 = 0;
            for bit in [31u32, 92, 145, 199] {
                let mut set_bits = |shift: u32, width: u32, val: u128| {
                    let mask = (1u128 << width) - 1;
                    let v = val & mask;
                    if shift < 128 {
                        z |= v << shift;
                        if shift + width > 128 {
                            z_hi |= v >> (128 - shift);
                        }
                    } else {
                        z_hi |= v << (shift - 128);
                    }
                };
                set_bits(bit - 7, 7, 42);
                set_bits(bit, 12, 300 + idx * 10);
                set_bits(bit + 12, 11, 0);
                idx += 1;
            }
            let mut data = [0u8; 32];
            data[..16].copy_from_slice(&z.to_le_bytes());
            data[16..32].copy_from_slice(&z_hi.to_le_bytes());
            let crc = checksum(addr, &data);
            data[..2].copy_from_slice(&crc.to_le_bytes());
            frames.push(Frame {
                address: addr,
                bus: 0,
                data: data.to_vec(),
            });
        }
        let t2 = t + 50_000_000;
        state.update(&[Packet {
            mono_time: t2,
            frames,
        }]);
        assert_eq!(state.count, [0, 0]);
        assert_eq!(state.stamp, t2);
        assert_eq!(state.mask(t2), 0);
        assert_ne!(state.witness[1], 0);
    }

    #[test]
    fn diagnostics_report_an_unaligned_gap_without_authorizing_a_pass() {
        let t = 5_000_000_000;
        let mut state = RearObjects {
            stamp: t,
            bsd_stamp: t,
            corner_stamp: t,
            count: [21, 21],
            ..Default::default()
        };
        assert_eq!(state.left_diagnostic(t), 5);
        assert_eq!(state.mask(t), 0);
        assert_eq!(state.left_diagnostic(t + 100_000_001), 1);
        state.corner = 1;
        assert_eq!(state.left_diagnostic(t), 2);
        state.corner = 0;
        state.bsd = 1;
        assert_eq!(state.left_diagnostic(t), 3);
        assert_eq!(state.mask(t), 0);
    }

    #[test]
    fn occupancy_window_and_full_list_liveness_reject_frozen_pairs() {
        let make_scan = |objs: &[(i32, i32)], ctr: u8, t: u64| {
            let mut frames = Vec::with_capacity(4);
            let mut idx = 0;
            for addr in 0x1db..=0x1de {
                let mut z: u128 = u128::from(ctr) << 16;
                let mut z_hi: u128 = 0;
                for bit in [31u32, 92, 145, 199] {
                    let mut set_bits = |shift: u32, width: u32, val: u128| {
                        let mask = (1u128 << width) - 1;
                        let v = val & mask;
                        if shift < 128 {
                            z |= v << shift;
                            if shift + width > 128 {
                                z_hi |= v >> (128 - shift);
                            }
                        } else {
                            z_hi |= v << (shift - 128);
                        }
                    };
                    if idx < objs.len() {
                        let (x, y) = objs[idx];
                        set_bits(bit - 7, 7, 42);
                        set_bits(bit, 12, (x & 4095) as u128);
                        set_bits(bit + 12, 11, (y & 2047) as u128);
                    } else {
                        set_bits(bit, 12, 2047);
                    }
                    idx += 1;
                }
                let mut data = [0u8; 32];
                data[..16].copy_from_slice(&z.to_le_bytes());
                data[16..32].copy_from_slice(&z_hi.to_le_bytes());
                let crc = checksum(addr, &data);
                data[..2].copy_from_slice(&crc.to_le_bytes());
                frames.push(Frame {
                    address: addr,
                    bus: 0,
                    data: data.to_vec(),
                });
            }
            Packet {
                mono_time: t,
                frames,
            }
        };
        // Same-lane trailing car (-35 m, +0.2 m) + distant moving car (+95 m) keep both sides clear.
        let mut t = 10_000_000_000u64;
        let mut state = RearObjects {
            witness: [t - 5_000_000_000, 0],
            bsd_stamp: t,
            corner_stamp: t,
            corner: 0,
            ..Default::default()
        };
        for i in 0..22i32 {
            t += 100_000_000;
            state.bsd_stamp = t;
            state.corner_stamp = t;
            let p = make_scan(&[(950 + i % 10, 0), (-350, 2)], i as u8, t);
            state.update(&[p]);
        }
        assert_eq!(state.mask(t), 3);
        // -90 m stays clear, -45 m blocks right only, -3 m centerline blocks both.
        t += 100_000_000;
        state.bsd_stamp = t;
        state.corner_stamp = t;
        state.update(&[make_scan(&[(955, 0), (-900, -34)], 22, t)]);
        assert_eq!(state.mask(t), 3);
        t += 100_000_000;
        state.bsd_stamp = t;
        state.corner_stamp = t;
        state.update(&[make_scan(&[(956, 0), (-450, -34)], 23, t)]);
        assert_eq!(state.mask(t), 1);
        t += 100_000_000;
        state.bsd_stamp = t;
        state.corner_stamp = t;
        state.update(&[make_scan(&[(957, 0), (-30, 2)], 24, t)]);
        assert_eq!(state.mask(t), 0);
        // Two frozen vehicles 1.0 m apart do not prove liveness.
        let mut frozen = RearObjects {
            witness: [1_000_000_000, 0],
            corner: 0,
            ..Default::default()
        };
        let mut tf = 10_000_000_000u64;
        for i in 0..24u8 {
            tf += 100_000_000;
            frozen.bsd_stamp = tf;
            frozen.corner_stamp = tf;
            frozen.update(&[make_scan(&[(300, 0), (310, 0)], i, tf)]);
        }
        assert_eq!(frozen.mask(tf), 0);
    }
}
