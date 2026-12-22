//! Generic HCQ graphs overwrite recurrent inputs through output aliases.
//! Keep backups in VRAM and never replace an address captured by the graph.
use super::{Device, Error, Model};
use crate::{
    gpu_memory::{Buffer, BufferOptions},
    hcq_gpu::{HcqBus, HcqGpu},
};

pub(crate) struct Checkpoint(Vec<(Buffer, Buffer, bool)>);

impl<B: HcqBus> Model<HcqGpu<B>> {
    pub(crate) fn create_checkpoint(&mut self) -> Result<Checkpoint, Error> {
        let lock = self.device.bus_lock();
        let _guard = lock.as_ref().map(|lock| lock.enter()).transpose()?;
        let mut buffers = Vec::new();
        if !self.device.gpu.has_copy_queue() {
            eprintln!("eGPU SDMA unavailable, invalid outputs will fail immediately");
            return Ok(Checkpoint(buffers));
        }
        for (i, input) in self.manifest.bindings.iter().enumerate() {
            if input.output || !input.name.starts_with("state_") {
                continue;
            }
            if !self.manifest.bindings.iter().any(|b| {
                b.alias == Some(i)
                    && b.name.strip_prefix("next_") == Some(input.name.as_str())
                    && input.shape == b.shape
            }) {
                return Err(Error::Contract("unpaired HCQ state"));
            }
            let live = self.device.owned(self.bindings[i])?.view(0, input.bytes)?;
            let saved = self
                .device
                .gpu
                .heap
                .allocate_vram(input.bytes, BufferOptions::default())?
                .view(0, input.bytes)?;
            buffers.push((live, saved, input.dtype == "float32"));
        }
        Ok(Checkpoint(buffers))
    }

    pub(crate) fn checkpoint(&mut self, state: &Checkpoint, restore: bool) -> Result<(), Error> {
        if state.0.is_empty() {
            return if restore {
                Err(Error::Contract("no HCQ state to restore"))
            } else {
                Ok(())
            };
        }
        self.attempt(|model| {
            let lock = model.device.bus_lock();
            let _guard = lock.as_ref().map(|lock| lock.enter()).transpose()?;
            // read_output already waited for inference. Validate every float
            // backup before overwriting any live tensor on the exceptional path.
            let gpu = &mut model.device.gpu;
            if restore {
                for &(_, saved, float) in &state.0 {
                    if float && !crate::worker::finite(&gpu.download(saved, saved.size() as usize)?)
                    {
                        return Err(Error::Contract("invalid eGPU recovery state"));
                    }
                }
            }
            gpu.copy_buffers(state.0.iter().map(|&(live, saved, _)| {
                if restore {
                    (saved, live)
                } else {
                    (live, saved)
                }
            }))?;
            gpu.synchronize()
        })
    }
}
