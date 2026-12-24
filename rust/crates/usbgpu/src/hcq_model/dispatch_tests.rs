//! Runs each packaged dispatcher against bus memory without its weights.
use super::{
    manifest::{Buffer, Manifest, Patch, Space},
    storage::{self, Bound},
    *,
};
use crate::hcq_vm::{Function, Program};
use std::collections::BTreeMap;

const RING_BYTES: u64 = 1 << 20;
const IB: [u8; 16] = [
    0x00, 0x3f, 0x02, 0xc0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
];

#[derive(Default)]
struct Bus {
    bytes: BTreeMap<u64, u8>,
    /// Every write in order, whether it was a dword poke or a stream.
    writes: Vec<(u64, Vec<u8>)>,
    stream: Option<(u16, u64, u64)>,
    calls: usize,
}
impl Bus {
    fn store(&mut self, address: u64, data: &[u8]) {
        self.bytes.extend((address..).zip(data.iter().copied()));
    }
    fn load(&self, address: u64, size: u64) -> Vec<u8> {
        (address..address + size)
            .map(|a| *self.bytes.get(&a).unwrap_or(&0))
            .collect()
    }
}
impl Host for Bus {
    fn poll(&mut self) -> Result<(), Error> {
        Ok(())
    }
    fn call(&mut self, kind: Function, a: &[u64], m: &mut Memory) -> Result<u64, Error> {
        self.calls += 1;
        assert!(self.calls < 5000, "dispatcher never finished waiting");
        match kind {
            Function::Control => {
                assert_eq!((a[1], a[2], a[6]), (0x40, 0xf0, 12));
                let packet = m.read(a[5], 12)?.to_vec();
                let address = u64::from_le_bytes(packet[..8].try_into().unwrap());
                if a[4] == 0 {
                    self.store(address, &packet[8..]);
                    self.writes.push((address, packet[8..].to_vec()));
                } else {
                    let words = u32::from_le_bytes(packet[8..].try_into().unwrap());
                    self.stream = Some((a[4] as u16, address, u64::from(words) * 4));
                }
                Ok(a[6])
            }
            Function::Bulk => {
                let (mode, address, size) = self.stream.take().expect("stream header");
                assert_eq!(size, a[3]);
                if mode == 1 {
                    assert_eq!(a[1], 0x02);
                    let data = m.read(a[2], size as usize)?.to_vec();
                    self.store(address, &data);
                    self.writes.push((address, data));
                } else {
                    assert_eq!((mode, a[1]), (2, 0x81));
                    m.write(a[2], &self.load(address, size))?;
                }
                if a[4] != 0 {
                    m.write(a[4], &(size as u32).to_le_bytes())?;
                }
                Ok(0)
            }
        }
    }
}

struct Harness {
    manifest: Manifest,
    buffers: Vec<Bound>,
    bindings: Vec<Allocation>,
    memory: Memory,
    execution: Execution,
    bus: Bus,
}
impl Harness {
    fn new(descriptor: &[u8]) -> Self {
        let manifest = Manifest::parse(descriptor).unwrap();
        let mut memory = Memory::default();
        let mut key = 0;
        let mut allocate = |bytes: u64| {
            key += 1;
            Allocation {
                key,
                // Both halves are nonzero, so neither matches an empty cache slot.
                device: (key << 32) | 0x4000_0000,
                host: (key + 0x1000) << 32,
                bytes: bytes.max(1),
            }
        };
        let mut buffers = Vec::new();
        for spec in &manifest.buffers {
            buffers.push(match spec {
                Buffer::Placeholder {
                    tag, bytes, device, ..
                } if device == "CPU" || ["usb_host", "put_value_compute_0"].contains(&&**tag) => {
                    let mut data = vec![0; *bytes as usize];
                    match tag.as_str() {
                        "libusb_control_transfer" | "usb_host" => data[0] = 1,
                        "libusb_bulk_transfer" => data[0] = 2,
                        "ib_compute_0" => data.copy_from_slice(&IB),
                        _ => {}
                    }
                    Bound::Host {
                        address: memory.allocate(data).unwrap(),
                        bytes: *bytes,
                    }
                }
                Buffer::Placeholder { bytes, .. } | Buffer::Allocation { bytes, .. } => {
                    Bound::Device(allocate(*bytes))
                }
            });
        }
        let mut bindings: Vec<Allocation> = Vec::new();
        for binding in &manifest.bindings {
            bindings.push(match binding.alias {
                Some(alias) => bindings[alias],
                None => allocate(binding.bytes),
            });
        }
        // Host pointers some dispatchers load from a linked argument table.
        for patch in &manifest.patches {
            let Patch::Word { view, bytes, value } = patch else {
                continue;
            };
            if let bound @ Bound::Host { .. } = storage::buffer(&buffers, *view).unwrap() {
                let value = storage::expression(value, &buffers, &bindings).unwrap();
                memory
                    .write(
                        bound.address(view.offset, Space::Host).unwrap(),
                        &value.to_le_bytes()[..usize::from(*bytes)],
                    )
                    .unwrap();
            }
        }
        let arguments: Vec<u64> = match &manifest.argument_values {
            Some(values) => values
                .iter()
                .map(|v| storage::expression(v, &buffers, &bindings).unwrap())
                .collect(),
            None => manifest
                .arguments
                .iter()
                .map(|v| {
                    let buffer = storage::buffer(&buffers, *v).unwrap();
                    buffer.address(v.offset, Space::Host).unwrap()
                })
                .collect(),
        };
        let program = Program::parse(&serde_json::to_vec(&manifest.dispatcher).unwrap()).unwrap();
        let execution = program.bind(&mut memory, &arguments).unwrap();
        Self {
            manifest,
            buffers,
            bindings,
            memory,
            execution,
            bus: Bus::default(),
        }
    }
    fn tagged(&self, wanted: &str) -> Bound {
        let index = self
            .manifest
            .buffers
            .iter()
            .position(|b| matches!(b, Buffer::Placeholder { tag, .. } if tag == wanted));
        self.buffers[index.unwrap_or_else(|| panic!("{wanted} placeholder"))]
    }
    fn host(&self, tag: &str) -> u64 {
        self.tagged(tag).address(0, Space::Host).unwrap()
    }
    fn run(&mut self, position: u64) -> Vec<(u64, Vec<u8>)> {
        let put = self.host("put_value_compute_0");
        self.memory.write(put, &position.to_le_bytes()).unwrap();
        self.bus.writes.clear();
        self.bus.calls = 0;
        self.execution.run(&mut self.memory, &mut self.bus).unwrap();
        std::mem::take(&mut self.bus.writes)
    }
}

fn descriptors() -> Vec<(String, Vec<u8>)> {
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ci/runtime/usbgpu-models");
    let mut found: Vec<_> = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| {
            (
                entry.file_name().into_string().unwrap(),
                std::fs::read(entry.path().join("model.hcq.json")).unwrap(),
            )
        })
        .collect();
    found.sort();
    assert!(found.len() >= 4);
    found
}

/// The queue pointer may only move once its packet is in the ring. Springbock
/// and Light Speed 2 stream that packet inside a conditional loop; skipping it
/// leaves the GPU running stale ring contents until the wait times out.
#[test]
fn packaged_dispatchers_publish_a_complete_ring_packet() {
    for (name, descriptor) in descriptors() {
        let mut harness = Harness::new(&descriptor);
        let ring = harness.host("ring_compute_0");
        let pointer = harness.host("write_ptr_compute_0");
        let doorbell = harness.host("doorbell_compute_0");
        let timeline = harness.host("timeline");
        // Unwrapped, split across the ring end, and past the first lap.
        for (index, position) in [1000, (RING_BYTES / 4) - 2, 3 * (RING_BYTES / 4) + 17]
            .into_iter()
            .enumerate()
        {
            let writes = harness.run(position);
            let first = |address: u64| {
                writes
                    .iter()
                    .position(|(start, _)| *start == address)
                    .unwrap_or_else(|| panic!("{name}: nothing written to {address:#x}"))
            };
            let published = first(pointer);
            assert!(published < first(doorbell), "{name}");
            let mut packet = BTreeMap::new();
            for (order, (start, data)) in writes.iter().enumerate() {
                if (ring..ring + RING_BYTES).contains(start) {
                    assert!(order < published, "{name}: ring written after publication");
                    packet.extend((*start..).zip(data.iter().copied()));
                }
            }
            let mut ib = IB;
            let commands = harness.tagged("cmdbuf_compute_0");
            let commands = commands.address(0, Space::Device).unwrap();
            ib[4..12].copy_from_slice(&commands.to_le_bytes());
            let expected: BTreeMap<_, _> = ib
                .iter()
                .enumerate()
                .map(|(i, b)| (ring + (position * 4 + i as u64) % RING_BYTES, *b))
                .collect();
            assert_eq!(packet, expected, "{name} at {position}");
            for address in [pointer, doorbell] {
                let next = harness.bus.load(address, 8);
                assert_eq!(next, (position + 4).to_le_bytes(), "{name}");
            }
            // Each run must read the previous submission back before bumping it.
            let submitted = harness.bus.load(timeline + 8, 8);
            assert_eq!(submitted, (index as u64 + 1).to_le_bytes(), "{name}");
            harness.bus.store(timeline, &submitted);
        }
    }
}

/// Tensor addresses in the kernel arguments. The offsets come from running the
/// original Springbock dispatcher, not from the adapted descriptor.
#[test]
fn springbock_patches_every_original_kernel_argument() {
    const EXPECTED: [(&str, &[u64]); 11] = [
        ("action_t", &[0x188, 0x288]),
        ("desire", &[0x90, 0x390]),
        ("new_img", &[0x10, 0x310]),
        ("state_desire_q", &[0x88, 0x388]),
        ("state_feat_q", &[0x6090, 0xae88]),
        ("state_img_q", &[0x8, 0x308]),
        ("traffic_convention", &[0x108, 0x208]),
        ("outputs", &[0xae00]),
        ("next_state_img_q", &[0x300]),
        ("next_state_desire_q", &[0x380]),
        ("next_state_feat_q", &[0xae80]),
    ];
    let (_, descriptor) = descriptors()
        .into_iter()
        .find(|(name, _)| name.starts_with("165e00a3"))
        .unwrap();
    let mut harness = Harness::new(&descriptor);
    let kernargs = harness.host("kernargs_compute_0");
    harness.run(0);
    let mut patched = 0;
    for (index, binding) in harness.manifest.bindings.iter().enumerate() {
        let (name, offsets) = EXPECTED[index];
        assert_eq!(binding.name, name);
        for offset in offsets {
            assert_eq!(
                harness.bus.load(kernargs + offset, 8),
                harness.bindings[index].device.to_le_bytes(),
                "{name} at {offset:#x}"
            );
            patched += 8;
        }
    }
    let written = harness.bus.bytes.range(kernargs..kernargs + 44696).count();
    assert_eq!(written, patched, "kernel argument patched outside the list");
}
