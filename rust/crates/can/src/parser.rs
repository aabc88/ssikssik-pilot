use crate::{dbc::Dbc, state::MessageState, Diagnostic, Error, Packet};
use num_traits::ToPrimitive;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// A single accepted frame. Signal order matches the DBC and the slice is
/// borrowed only until the parser processes the next frame.
#[derive(Clone, Copy)]
pub struct Decoded<'a> {
    pub message: &'a crate::dbc::Message,
    pub values: &'a [f64],
}

impl Decoded<'_> {
    pub fn signal(&self, name: &str) -> Option<f64> {
        let index = self.message.signals.iter().position(|s| s.name == name)?;
        self.values.get(index).copied()
    }
}

pub struct Parser {
    pub dbc: Arc<Dbc>,
    pub bus: u8,
    pub states: BTreeMap<u32, MessageState>,
    order: Vec<u32>,
    successful_order: Vec<u32>,
    pub raw: BTreeMap<u32, Vec<u8>>,
    pub seen_addresses: BTreeSet<u32>,
    pub controls_ready: bool,
    pub invalid_count: u8,
    pub last_nonempty: u64,
    pub last_update: u64,
    pub diagnostics: Vec<Diagnostic>,
}

impl Parser {
    pub fn new(dbc: Arc<Dbc>, bus: u8, _now: u64) -> Self {
        Self {
            dbc,
            bus,
            states: BTreeMap::new(),
            order: Vec::new(),
            successful_order: Vec::new(),
            raw: BTreeMap::new(),
            seen_addresses: BTreeSet::new(),
            controls_ready: false,
            invalid_count: 5,
            last_nonempty: 0,
            last_update: 0,
            diagnostics: Vec::new(),
        }
    }

    pub fn add(
        &mut self,
        name: &str,
        frequency: Option<f64>,
        ignore_counter: bool,
        now: u64,
    ) -> Result<(), Error> {
        let address = self.dbc.message(name)?.address;
        self.add_address(address, frequency, ignore_counter, now)
    }

    pub fn add_address(
        &mut self,
        address: u32,
        frequency: Option<f64>,
        ignore_counter: bool,
        now: u64,
    ) -> Result<(), Error> {
        let message = self
            .dbc
            .messages
            .get(&address)
            .ok_or_else(|| Error::Message(address.to_string()))?;
        if self.states.contains_key(&address) {
            return Err(Error::Duplicate(address));
        }
        let first_seen = if self.last_update > 0 {
            self.last_update
        } else {
            now
        };
        let mut state = MessageState::new(message, frequency, first_seen);
        state.ignore_counter = ignore_counter;
        self.states.insert(address, state);
        self.order.push(address);
        if self.successful_order.capacity() < self.states.len() {
            self.successful_order
                .reserve(self.states.len() - self.successful_order.len());
        }
        Ok(())
    }

    pub fn set_enforce_size(&mut self, enforce: bool) {
        for state in self.states.values_mut() {
            state.enforce_size = enforce;
        }
    }

    pub fn signal(&self, name: &str, signal: &str) -> Result<f64, Error> {
        let message = self.dbc.message(name)?;
        let index = message
            .signals
            .iter()
            .position(|s| s.name == signal)
            .ok_or_else(|| Error::Signal(signal.into()))?;
        self.states
            .get(&message.address)
            .and_then(|s| s.values.get(index))
            .copied()
            .ok_or_else(|| Error::Message(name.into()))
    }

    pub fn signal_lazy(&mut self, name: &str, signal: &str, now: u64) -> Result<f64, Error> {
        let address = self.dbc.message(name)?.address;
        if !self.states.contains_key(&address) {
            self.add_address(address, None, false, now)?;
        }
        self.signal(name, signal)
    }

    pub fn bus_timeout(&self) -> bool {
        let threshold = self
            .states
            .values()
            .filter(|s| s.timeout_threshold > 0.)
            .fold(5e8f64, |threshold, s| threshold.min(s.timeout_threshold));
        let age = i128::from(self.last_update) - i128::from(self.last_nonempty);
        age.to_f64().is_some_and(|age| age > threshold)
            && !self.states.values().all(|s| s.ignore_alive)
    }

    pub fn can_valid(&mut self) -> bool {
        let mut valid = true;
        let mut counters_valid = true;
        for address in &self.order {
            let state = self
                .states
                .get_mut(address)
                .expect("registered CAN state exists");
            if state.counter_fail >= 5 {
                counters_valid = false;
                state.log(
                    self.last_update,
                    format!(
                        "counter invalid, state.counter_fail={} MAX_BAD_COUNTER=5",
                        state.counter_fail
                    ),
                    &mut self.diagnostics,
                );
            }
            if !state.valid(self.last_update) {
                valid = false;
                state.log(
                    self.last_update,
                    "not valid (timeout or missing)".into(),
                    &mut self.diagnostics,
                );
            }
        }
        self.invalid_count = if valid {
            0
        } else {
            (self.invalid_count + 1).min(5)
        };
        self.invalid_count < 5 && counters_valid
    }

    /// Timed-out messages as `NAME 0xADDR` (carrot `invalid_can_messages`,
    /// for the canError alert text2). Counter faults are not named.
    pub fn invalid_messages(&self) -> Vec<String> {
        self.order
            .iter()
            .filter_map(|address| self.states.get(address))
            .filter(|state| !state.valid(self.last_update))
            .map(|state| format!("{} 0x{:X}", state.name, state.address))
            .collect()
    }

    pub fn successful_addresses(&self) -> &[u32] {
        &self.successful_order
    }

    pub fn update(&mut self, packets: &[Packet]) -> Result<BTreeSet<u32>, Error> {
        self.update_observed(packets, |_, _, _| {})
    }

    /// Observe frames on this bus in receive order, including repeated IDs.
    /// None means unregistered. Rejected frames are never offered for re-parsing.
    pub fn update_observed(
        &mut self,
        packets: &[Packet],
        mut observe: impl FnMut(u64, &crate::Frame, Option<Decoded<'_>>),
    ) -> Result<BTreeSet<u32>, Error> {
        self.successful_order.clear();
        for state in self.states.values_mut() {
            for values in &mut state.all_values {
                values.clear();
            }
        }
        let mut updated = BTreeSet::new();
        for packet in packets {
            let mut bus_empty = true;
            for frame in &packet.frames {
                if frame.bus != self.bus {
                    continue;
                }
                if self.controls_ready {
                    self.seen_addresses.insert(frame.address);
                }
                bus_empty = false;
                if frame.data.len() > 64 {
                    continue;
                }
                let Some(state) = self.states.get_mut(&frame.address) else {
                    observe(packet.mono_time, frame, None);
                    continue;
                };
                let message = self
                    .dbc
                    .messages
                    .get(&frame.address)
                    .ok_or_else(|| Error::Message(frame.address.to_string()))?;
                if state.parse(
                    message,
                    (packet.mono_time, &frame.data),
                    &mut self.diagnostics,
                )? {
                    observe(
                        packet.mono_time,
                        frame,
                        Some(Decoded {
                            message,
                            values: &state.values,
                        }),
                    );
                    if updated.insert(frame.address) {
                        self.successful_order.push(frame.address);
                    }
                    self.raw.insert(frame.address, frame.data.clone());
                }
            }
            if !bus_empty {
                self.last_nonempty = packet.mono_time;
            }
            self.last_update = packet.mono_time;
        }
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Frame;

    const CORNER_DBC: &str = "\
BO_ 565 CORNER_RADAR_235_OBJECTS_235: 32 RADAR
 SG_ OBJ_QUAL_LEVEL : 24|7@1+ (1,0) [0|100] \"%\" XXX
";

    const COUNTER_DBC: &str = "\
BO_ 416 SCC_CONTROL: 8 ADRV
 SG_ COUNTER : 0|8@1+ (1,0) [0|255] \"\" XXX
 SG_ ACC_ObjDist : 8|8@1+ (1,0) [0|255] \"m\" XXX
";

    #[test]
    fn observer_distinguishes_missing_and_rejected_frames_in_order() -> Result<(), Error> {
        let dbc = Arc::new(Dbc::parse("corner_test", CORNER_DBC)?);
        let mut parser = Parser::new(dbc, 1, 0);
        parser.add_address(0x235, None, false, 0)?;
        parser.set_enforce_size(true);
        let frame = |bus, address, size, value| {
            let mut data = vec![0; size];
            data[3] = value;
            Frame { bus, address, data }
        };
        let packets = [Packet {
            mono_time: 42,
            frames: vec![
                frame(0, 0x235, 32, 2),
                frame(1, 0x235, 32, 17),
                frame(1, 0x236, 8, 1),
                frame(1, 0x235, 8, 40),
                frame(1, 0x236, 65, 1),
                frame(1, 0x235, 32, 86),
            ],
        }];
        let mut seen = Vec::new();
        parser.update_observed(&packets, |ts, f, decoded| {
            seen.push((ts, f.address, decoded.map(|d| d.values[0])));
        })?;
        assert_eq!(
            seen,
            [
                (42, 0x235, Some(17.)),
                (42, 0x236, None),
                (42, 0x235, Some(86.))
            ]
        );
        assert_eq!(parser.successful_addresses(), &[0x235]);
        assert_eq!(parser.states[&0x235].all_values[0], [17., 86.]);
        assert!(!parser.states.contains_key(&0x236));
        Ok(())
    }

    #[test]
    fn parser_enforce_size_filters_wrong_length_frames() -> Result<(), Error> {
        let dbc = Arc::new(Dbc::parse("corner_test", CORNER_DBC)?);
        let mut parser = Parser::new(dbc, 1, 1_000_000_000);
        parser.add_address(0x235, Some(33.), false, 1_000_000_000)?;
        parser.set_enforce_size(true);

        let mut short = vec![0u8; 8];
        short[3] = 42;
        let updated = parser.update(&[Packet {
            mono_time: 1_030_000_000,
            frames: vec![Frame {
                address: 0x235,
                data: short,
                bus: 1,
            }],
        }])?;
        assert!(updated.is_empty());
        assert!(parser.successful_addresses().is_empty());
        assert!(!parser.raw.contains_key(&0x235));

        let mut full = vec![0u8; 32];
        full[3] = 88;
        let updated = parser.update(&[Packet {
            mono_time: 1_060_000_000,
            frames: vec![Frame {
                address: 0x235,
                data: full,
                bus: 1,
            }],
        }])?;
        assert!(updated.contains(&0x235));
        assert_eq!(parser.successful_addresses(), &[0x235]);
        assert_eq!(
            parser.signal("CORNER_RADAR_235_OBJECTS_235", "OBJ_QUAL_LEVEL")?,
            88.
        );
        Ok(())
    }

    #[test]
    fn parser_ignore_counter_controls_counter_jump_acceptance() -> Result<(), Error> {
        // Use a Hyundai CAN-FD DBC name so COUNTER is classified as Kind::Counter.
        let dbc = Arc::new(Dbc::parse("hyundai_canfd_generated_test", COUNTER_DBC)?);
        let mut strict = Parser::new(Arc::clone(&dbc), 0, 1_000_000_000);
        strict.add_address(416, Some(50.), false, 1_000_000_000)?;

        let mut ignored = Parser::new(dbc, 0, 1_000_000_000);
        ignored.add_address(416, Some(50.), true, 1_000_000_000)?;

        let jumps = [0u8, 10, 20, 30, 40, 50];
        for (idx, &counter) in jumps.iter().enumerate() {
            let packet = Packet {
                mono_time: 1_000_000_000 + (idx as u64 + 1) * 20_000_000,
                frames: vec![Frame {
                    address: 416,
                    data: vec![counter, 30, 0, 0, 0, 0, 0, 0],
                    bus: 0,
                }],
            };
            let strict_updated = strict.update(std::slice::from_ref(&packet))?;
            let ignored_updated = ignored.update(&[packet])?;
            assert!(ignored_updated.contains(&416));
            if idx >= 4 {
                assert!(strict_updated.is_empty());
            }
        }
        assert!(!strict.can_valid());
        assert_eq!(strict.states[&416].counter_fail, 5);
        assert!(ignored.can_valid());
        assert_eq!(ignored.states[&416].counter_fail, 0);
        assert_eq!(ignored.signal("SCC_CONTROL", "ACC_ObjDist")?, 30.);
        Ok(())
    }

    #[test]
    fn add_address_uses_last_update_clock_domain_after_packets() -> Result<(), Error> {
        let dbc = Arc::new(Dbc::parse("counter_test", COUNTER_DBC)?);
        let boottime_now = 900_000_000_000u64;
        let monotonic_pkt = 10_000_000_000u64;
        let mut parser = Parser::new(dbc, 0, boottime_now);
        parser.update(&[Packet {
            mono_time: monotonic_pkt,
            frames: Vec::new(),
        }])?;
        assert_eq!(parser.last_update, monotonic_pkt);
        // Caller passes a different clock domain (e.g. BOOTTIME) when adding dynamically;
        // MessageState.first_seen must stay in the parser's packet clock domain (last_update).
        parser.add_address(416, Some(50.), false, boottime_now + 5_000_000_000)?;
        assert_eq!(parser.states[&416].first_seen, monotonic_pkt);
        Ok(())
    }
}
