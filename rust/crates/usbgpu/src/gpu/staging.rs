//! Each USB SRAM half is reusable once SDMA has signalled its last read.
//! Slots persist across upload calls because the model loader feeds one chunk at a time.
use super::{Buffer, Error, Gpu, RuntimeBus};

#[derive(Default)]
pub(super) struct UploadSlots {
    done: [u32; 2],
    next: usize,
}

impl UploadSlots {
    pub(super) fn acquire(&self, double: bool) -> (usize, u32) {
        let slot = if double { self.next } else { 0 };
        (slot, self.done[slot])
    }

    pub(super) fn submitted(&mut self, slot: usize, value: u32) {
        self.done[slot] = value;
        self.next = 1 - slot;
    }

    /// Both halves stay in use until `value` is signalled.
    pub(super) fn occupied(&mut self, value: u32) {
        self.done = [value; 2];
    }

    pub(super) fn latest(&self) -> u32 {
        self.done[0].max(self.done[1])
    }
}

impl<B: RuntimeBus> Gpu<B> {
    // A bridge that ignores the F2 start slot aliases both halves. Check
    // their independence before putting model bytes in flight. The scratch
    // word belongs to the unused prefix of the GPU's signal allocation.
    pub(super) fn check_staging(&mut self, scratch: Buffer) -> Result<(), Error> {
        let Some(second) = self.second_staging else {
            return Ok(());
        };
        if !self.has_copy_queue() {
            self.second_staging = None;
            return Ok(());
        }
        self.heap.write(self.staging, &[0x5a; 512])?;
        self.heap.write(second, &[0xa5; 512])?;
        for (buffer, expected) in [(self.staging, 0x5a5a5a5a), (second, 0xa5a5a5a5)] {
            let value = self.copy_staged(buffer, scratch)?;
            self.wait_signal(self.timeline, value, self.options.wait)?;
            if self.heap.read_scalar(scratch, 4)? != expected {
                self.second_staging = None;
                eprintln!("eGPU SRAM slot check mismatch; using single-buffer uploads");
                return Ok(());
            }
        }
        eprintln!("eGPU weight upload: verified two 256 KiB SRAM buffers");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_only_for_the_half_being_reused() {
        let mut slots = UploadSlots::default();
        assert_eq!(slots.acquire(true), (0, 0));
        slots.submitted(0, 1);
        assert_eq!(slots.acquire(true), (1, 0));
        slots.submitted(1, 2);
        assert_eq!(slots.acquire(true), (0, 1));
        // A cancelled or failed submission does not advance the half.
        assert_eq!(slots.acquire(true), (0, 1));
        slots.submitted(0, 3);
        assert_eq!(slots.acquire(true), (1, 2));
        assert_eq!(slots.latest(), 3);
        assert_eq!(slots.acquire(false), (0, 3));
        slots.submitted(0, 4);
        assert_eq!(slots.acquire(false), (0, 4));
        assert_eq!(slots.acquire(true), (1, 2));
    }
}
