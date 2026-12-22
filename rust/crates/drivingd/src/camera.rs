#![forbid(unsafe_code)]
use crate::Error;
use openpilot_modeld::camera::{CameraSource, Captured, FrameMeta};
use openpilot_msgq::{VisionClient, VisionMetadata};
use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

/// A received camera frame, read in place from its VisionIPC mapping as
/// carrot's modeld does (`VisionBuf.data`); a CPU copy is made only for a
/// consumer that needs bytes.
pub struct Image {
    pub layout: VisionMetadata,
    pixels: openpilot_msgq::PixelMapping,
    bytes: OnceCell<Vec<u8>>,
    spare: Rc<RefCell<Spare>>,
}

impl Image {
    pub(crate) fn mapping(&self) -> &openpilot_msgq::PixelMapping {
        &self.pixels
    }

    /// Pixels in place; mapped for the lifetime of this image.
    pub fn address(&self) -> usize {
        self.pixels.data_address()
    }

    pub fn len(&self) -> usize {
        self.pixels.data_len()
    }

    pub fn is_empty(&self) -> bool {
        self.pixels.data_len() == 0
    }

    /// A CPU copy, made on first use.
    pub fn bytes(&self) -> &[u8] {
        self.bytes.get_or_init(|| {
            let mut bytes = {
                let mut spare = self.spare.borrow_mut();
                if spare.len != self.pixels.data_len() {
                    spare.len = self.pixels.data_len();
                    spare.bytes = None;
                }
                spare
                    .bytes
                    .take()
                    .unwrap_or_else(|| vec![0; self.pixels.data_len()])
            };
            // The immutable imported layout determines both the allocation
            // and copy size, even when a caller retains an old generation.
            self.pixels
                .copy_into(&mut bytes)
                .expect("validated VisionIPC mapping and exact spare length");
            bytes
        })
    }
}

#[derive(Default)]
struct Spare {
    len: usize,
    bytes: Option<Vec<u8>>,
}

impl Drop for Image {
    fn drop(&mut self) {
        // A source may already have gone away or changed layouts while this snapshot was retained.
        // Keep at most one spare and never panic while releasing an image.
        if let Ok(mut spare) = self.spare.try_borrow_mut() {
            if let Some(bytes) = self.bytes.take() {
                if bytes.len() == spare.len && spare.bytes.is_none() {
                    spare.bytes = Some(bytes);
                }
            }
        }
    }
}

pub struct Source {
    pub client: VisionClient,
    pub stop: Arc<AtomicBool>,
    spare: Rc<RefCell<Spare>>,
}

impl Source {
    pub fn new(client: VisionClient, stop: Arc<AtomicBool>) -> Self {
        Self {
            client,
            stop,
            spare: Rc::default(),
        }
    }
}

impl CameraSource for Source {
    type Buffer = Image;
    type Error = Error;

    fn receive(&mut self) -> Result<Option<Captured<Image>>, Error> {
        if self.stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if !self.client.is_connected() {
            return Err(Error::Contract("camera generation lost; restart modeld"));
        }
        let Some(frame) = self.client.receive(Duration::from_millis(100))? else {
            if !self.stop.load(Ordering::Relaxed) && !self.client.is_connected() {
                return Err(Error::Contract("camera generation lost; restart modeld"));
            }
            return Ok(None);
        };
        let layout = *frame.metadata();
        let pixels = frame.retain_mapping();
        Ok(Some(Captured {
            metadata: FrameMeta {
                frame_id: layout.frame_id,
                timestamp_sof: layout.timestamp_sof,
                timestamp_eof: layout.timestamp_eof,
            },
            buffer: Image {
                layout,
                pixels,
                bytes: OnceCell::new(),
                spare: Rc::clone(&self.spare),
            },
        }))
    }
}
