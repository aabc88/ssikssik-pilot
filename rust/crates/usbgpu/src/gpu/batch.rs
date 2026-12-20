//! Prebuild immutable gfx1200 dispatches and kernargs in VRAM. Only the
//! timeline fence and indirect-buffer packet change between frames.
use super::*;
pub(crate) struct Launch<'a> {
    pub program: &'a Program,
    pub buffers: Vec<Buffer>,
    pub global: [u32; 3],
    pub local: [u32; 3],
}
pub(crate) struct Batch {
    indirect: Vec<u32>,
    scratch: u64,
}
impl<B: RuntimeBus> Gpu<B> {
    pub(crate) fn batch(&mut self, calls: &[Launch<'_>]) -> Result<Batch, Error> {
        if self.aql
            || self.properties.target != [12, 0, 0]
            || calls.is_empty()
            || calls.len() > 1024
        {
            return Err(Error::Contract("unsupported AMD batch"));
        }
        let size: usize = calls
            .iter()
            .map(|c| {
                c.program
                    .descriptor
                    .argument_allocation_size
                    .next_multiple_of(16)
            })
            .sum();
        if size == 0 || size > 4 << 20 {
            return Err(Error::Contract("AMD batch argument limit"));
        }
        let arguments = self.allocate(size as u64, BufferOptions::default())?;
        let mut bytes = vec![0; size];
        let mut offset = 0;
        let mut queue = ComputePackets::new(
            &self.heap.asic.hw.catalog,
            &self.registers,
            12,
            self.properties.xccs,
        );
        for call in calls {
            let descriptor = &call.program.descriptor;
            let address = arguments.address() + offset as u64;
            let count = descriptor.kernargs_segment_size as usize;
            if call.buffers.len() * 8 > count {
                return Err(Error::Contract("AMD batch kernarg overflow"));
            }
            for (dst, buf) in bytes[offset..offset + count]
                .chunks_exact_mut(8)
                .zip(&call.buffers)
            {
                dst.copy_from_slice(&buf.address().to_le_bytes());
            }
            if descriptor.dispatch_pointer {
                let packet = descriptor.dispatch_packet(
                    &self.heap.asic.hw.catalog,
                    call.program.buffer.address(),
                    address,
                    call.global,
                    call.local,
                    false,
                )?;
                bytes[offset + count..offset + count + packet.len()].copy_from_slice(&packet);
            }
            queue.dispatch(Dispatch {
                descriptor,
                program_base: call.program.buffer.address(),
                arguments: address,
                global: call.global,
                local: call.local,
                scratch_address: self.scratch.address(),
                scratch_bytes: self.scratch.size(),
                tmpring: self.scratch_plan.tmpring,
                waves_per_shader: self.options.waves_per_shader,
            })?;
            offset += descriptor.argument_allocation_size.next_multiple_of(16);
        }
        if queue.words.len() >= 1 << 20 {
            return Err(Error::Contract("AMD indirect buffer limit"));
        }
        let words = queue.words;
        let commands: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let code = self.allocate(commands.len() as u64, BufferOptions::default())?;
        self.upload(arguments, &bytes)?;
        self.upload(code, &commands)?;
        let mut indirect = ComputePackets::new(
            &self.heap.asic.hw.catalog,
            &self.registers,
            12,
            self.properties.xccs,
        );
        indirect.words = words;
        Ok(Batch {
            indirect: indirect.indirect(code.address())?,
            scratch: self.scratch.address(),
        })
    }
    pub(crate) fn submit_batch(&mut self, batch: &Batch) -> Result<(), Error> {
        if batch.scratch != self.scratch.address() {
            return Err(Error::Contract("AMD batch scratch changed"));
        }
        let value = self.next_signal()?;
        let mut queue = ComputePackets::new(
            &self.heap.asic.hw.catalog,
            &self.registers,
            12,
            self.properties.xccs,
        );
        queue.wait(self.timeline.address(), value - 1, u32::MAX, 5)?;
        queue.memory_barrier(self.properties.nbio_version)?;
        queue.words.extend_from_slice(&batch.indirect);
        queue.signal(self.timeline.address(), value)?;
        self.submit_compute_words(&queue.words)
    }
}
