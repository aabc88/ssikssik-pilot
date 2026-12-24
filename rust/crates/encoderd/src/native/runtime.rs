#![allow(unsafe_code)]
use super::{platform, publisher, thumbnail::Thumbnail, video::Video, Mapping};
use crate::{
    config::{Camera, Mode},
    lifecycle::{
        handle_empty_receive, EmptyReceiveAction, Frame, Lifecycle, CAMERA_GENERATION_LOST,
    },
    profile::{self, CameraInfo, Recording},
    sync::Synchronization,
    Error,
};
use openpilot_logging::{log_site, record::Level};
use openpilot_msgq::{VisionClient, VisionStream};
use openpilot_params::Params;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

pub fn run(mode: Mode, recording: Recording, segment_length: i32) -> Result<(), Error> {
    platform::schedule(mode)?;
    let exit = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        rustix::process::Signal::POWER.as_raw(),
    ] {
        signal_hook::flag::register(signal, Arc::clone(&exit))?;
    }
    let streams = loop {
        if exit.load(Ordering::Relaxed) {
            return Ok(());
        }
        let streams = VisionClient::available_streams("camerad")?;
        if !streams.is_empty() {
            break streams;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let cameras = profile::cameras(mode, recording);
    let synchronization = Arc::new(Mutex::new(Synchronization::new(0)));
    let generation_lost = Arc::new(AtomicBool::new(false));
    let mut threads = Vec::new();
    for stream in streams {
        let Some(info) = cameras
            .iter()
            .find(|info| camera_stream(info.camera) == stream)
            .cloned()
        else {
            continue;
        };
        synchronization
            .lock()
            .map_err(|_| Error::Contract("encoder synchronization poisoned"))?
            .max_waiting += 1;
        let synchronization = Arc::clone(&synchronization);
        let exit = Arc::clone(&exit);
        let generation_lost = Arc::clone(&generation_lost);
        threads.push(std::thread::spawn(move || {
            if let Err(error) = camera(
                info,
                synchronization,
                exit,
                generation_lost,
                mode == Mode::CarrotVision,
                segment_length,
            ) {
                fatal(error);
            }
        }));
    }
    for thread in threads {
        thread
            .join()
            .map_err(|_| Error::Contract("encoder thread panicked"))?;
    }
    if generation_lost.load(Ordering::Acquire) {
        return Err(Error::Contract(CAMERA_GENERATION_LOST));
    }
    Ok(())
}

struct MappingCache<T = Mapping> {
    mappings: HashMap<(u64, usize), Arc<T>>,
}

impl<T> Default for MappingCache<T> {
    fn default() -> Self {
        Self {
            mappings: HashMap::new(),
        }
    }
}

impl<T> MappingCache<T> {
    fn clear(&mut self) {
        self.mappings.clear();
    }

    fn get_or_insert_with(
        &mut self,
        server_id: u64,
        index: usize,
        create: impl FnOnce() -> Result<T, Error>,
    ) -> Result<Arc<T>, Error> {
        self.mappings.retain(|(id, _), _| *id == server_id);
        let key = (server_id, index);
        if let Some(mapping) = self.mappings.get(&key) {
            return Ok(Arc::clone(mapping));
        }
        let mapping = Arc::new(create()?);
        self.mappings.insert(key, Arc::clone(&mapping));
        Ok(mapping)
    }
}

fn camera(
    info: CameraInfo,
    synchronization: Arc<Mutex<Synchronization>>,
    exit: Arc<AtomicBool>,
    generation_lost: Arc<AtomicBool>,
    on_demand: bool,
    segment_length: i32,
) -> Result<(), Error> {
    platform::name(info.thread)?;
    let mut encoders = Vec::new();
    let mut client = VisionClient::new("camerad", camera_stream(info.camera), false)?;
    let params = Params::for_runtime()?;
    let mut jpeg = None;
    let mut mappings = MappingCache::<Mapping>::default();
    let mut lifecycle = Lifecycle::new(on_demand, segment_length);
    while !exit.load(Ordering::Acquire) {
        if !client.connect()? {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        mappings.clear();
        if encoders.is_empty() {
            let layout = client
                .layout()
                .ok_or(Error::Contract("connected stream has no first buffer"))?;
            platform::emit(
                log_site!(),
                Level::Warning,
                format!(
                    "encoder {} init {}x{}",
                    info.thread, layout.width, layout.height
                ),
            );
            if layout.width == 0 || layout.height == 0 {
                return Err(Error::Contract("source encoder dimensions assertion"));
            }
            for encoder in &info.encoders {
                encoders.push(Video::new(
                    encoder,
                    (i32::try_from(layout.width)?, i32::try_from(layout.height)?),
                )?);
            }
            if let Some(service) = info.encoders[0].thumbnail {
                jpeg = Some((
                    Thumbnail::new(layout.width / 4, layout.height / 4)?,
                    publisher::transport(service)?,
                ));
            }
        }
        lifecycle.lagging = false;
        while !exit.load(Ordering::Acquire) {
            let Some(frame) = client.receive_retained(Duration::from_millis(100))? else {
                match handle_empty_receive(client.is_connected(), &exit, &generation_lost) {
                    EmptyReceiveAction::Continue => continue,
                    EmptyReceiveAction::Stop => break,
                    EmptyReceiveAction::GenerationLost => {
                        platform::emit(
                            log_site!(),
                            Level::Warning,
                            format!("encoder {} lost camera generation; restarting", info.thread),
                        );
                        break;
                    }
                }
            };
            let extra = *frame.metadata();
            let descriptor = frame.descriptor()?;
            if descriptor.buffer_frame_id != u64::from(extra.frame_id) {
                if !lifecycle.lagging {
                    platform::emit(
                        log_site!(),
                        Level::Error,
                        format!(
                            "encoder {} lag  buffer id: {} extra id: {}",
                            info.thread, descriptor.buffer_frame_id, extra.frame_id as i32
                        ),
                    );
                }
                lifecycle.lagging = true;
                continue;
            }
            lifecycle.lagging = false;
            let (synced, start_frame_id) = {
                let mut state = synchronization
                    .lock()
                    .map_err(|_| Error::Contract("encoder synchronization poisoned"))?;
                let outcome = state.frame(info.camera, extra.frame_id);
                if let Some(text) = outcome.log {
                    platform::emit(log_site!(), Level::Debug, text);
                }
                (outcome.encode, state.start_frame_id)
            };
            if !synced {
                continue;
            }
            if exit.load(Ordering::Acquire) {
                break;
            }
            let decision = lifecycle.matching_frame(Frame {
                buffer_frame_id: descriptor.buffer_frame_id,
                frame_id: extra.frame_id,
                synced: true,
                exit: false,
                session_active: !on_demand || params.get_bool("SsikssikVisionActive")?,
                start_frame_id,
            });
            for encoder in &encoders {
                encoder.idle(decision.idle.unwrap_or(false));
            }
            if !decision.encode {
                continue;
            }
            if decision.rotate {
                for (encoder, settings) in encoders.iter_mut().zip(&info.encoders) {
                    encoder.rotate(settings)?;
                }
                lifecycle.rotated();
            }
            let mapping = mappings.get_or_insert_with(
                descriptor.server_id,
                descriptor.index,
                || {
                    let fd = descriptor.fd.try_clone_to_owned()?;
                    // SAFETY: validated VisionIPC imported storage retains its declared
                    // allocation; a duplicated FD pins it beyond asynchronous dequeue.
                    unsafe { Mapping::new(fd, descriptor.mmap_len) }
                },
            )?;
            for encoder in &mut encoders {
                if encoder.encode(Arc::clone(&mapping), descriptor.data_len, &extra)? == -1 {
                    platform::emit(
                        log_site!(),
                        Level::Error,
                        format!(
                            "Failed to encode frame. frame_id: {}",
                            extra.frame_id as i32
                        ),
                    );
                }
            }
            lifecycle.encoded();
            if decision.thumbnail {
                if let Some((codec, publisher)) = &mut jpeg {
                    publisher::thumbnail(publisher, &extra, &codec.generate(&mapping, &extra)?)?;
                }
            }
        }
    }
    Ok(())
}

fn camera_stream(camera: Camera) -> VisionStream {
    match camera {
        Camera::Road => VisionStream::Road,
        Camera::Driver => VisionStream::Driver,
        Camera::WideRoad => VisionStream::WideRoad,
    }
}
pub fn fatal(error: Error) -> ! {
    platform::emit(log_site!(), Level::Error, error.to_string());
    eprintln!("{error}");
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::{Mapping, MappingCache};
    use crate::Error;
    use std::{
        fs::OpenOptions,
        io::Write,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
    };

    struct TrackedMapping {
        server_id: u64,
        index: usize,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for TrackedMapping {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn mapping_cache_evicts_and_drops_prior_server_id_on_reconnect() -> Result<(), Error> {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut created = 0usize;
        let mut cache = MappingCache::<TrackedMapping>::default();

        let m0 = cache.get_or_insert_with(10, 0, || {
            created += 1;
            Ok(TrackedMapping {
                server_id: 10,
                index: 0,
                drops: Arc::clone(&drops),
            })
        })?;
        let m0_again = cache.get_or_insert_with(10, 0, || {
            created += 1;
            Ok(TrackedMapping {
                server_id: 10,
                index: 0,
                drops: Arc::clone(&drops),
            })
        })?;
        assert!(Arc::ptr_eq(&m0, &m0_again));
        assert_eq!(created, 1);

        let m1 = cache.get_or_insert_with(10, 1, || {
            created += 1;
            Ok(TrackedMapping {
                server_id: 10,
                index: 1,
                drops: Arc::clone(&drops),
            })
        })?;
        assert_eq!(m0.server_id, 10);
        assert_eq!(m1.index, 1);
        assert_eq!(cache.mappings.len(), 2);
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        let weak_m0 = Arc::downgrade(&m0);
        let weak_m1 = Arc::downgrade(&m1);
        drop(m0_again);
        drop(m0);

        let m2 = cache.get_or_insert_with(20, 0, || {
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert!(weak_m0.upgrade().is_none());
            assert_eq!(Arc::strong_count(&m1), 1);
            created += 1;
            Ok(TrackedMapping {
                server_id: 20,
                index: 0,
                drops: Arc::clone(&drops),
            })
        })?;
        assert_eq!(m2.server_id, 20);
        assert_eq!(m2.index, 0);
        assert_eq!(created, 3);
        assert_eq!(cache.mappings.len(), 1);
        assert!(cache.mappings.contains_key(&(20, 0)));

        drop(m1);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert!(weak_m1.upgrade().is_none());

        drop(m2);
        cache.clear();
        assert_eq!(drops.load(Ordering::SeqCst), 3);
        Ok(())
    }

    #[test]
    fn mapping_cache_drops_real_mmap_and_fd_on_server_id_change() -> Result<(), Error> {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let make_mapping = |marker: u8| -> Result<Mapping, Error> {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "openpilot-encoderd-reconnect-{}-{id}.tmp",
                std::process::id()
            ));
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)?;
            let _ = std::fs::remove_file(&path);
            file.set_len(4096)?;
            file.write_all(&[marker])?;
            // SAFETY: unlinked 4096-byte file owned exclusively by Mapping.
            unsafe { Mapping::new(file.into(), 4096) }
        };

        let mut cache = MappingCache::<Mapping>::default();
        let first = cache.get_or_insert_with(1, 0, || make_mapping(0x11))?;
        assert_eq!(first.byte(0)?, 0x11);
        let weak_first = Arc::downgrade(&first);
        drop(first);
        assert!(weak_first.upgrade().is_some());

        let second = cache.get_or_insert_with(2, 0, || make_mapping(0x22))?;
        assert_eq!(second.byte(0)?, 0x22);
        assert!(weak_first.upgrade().is_none());
        assert_eq!(cache.mappings.len(), 1);
        Ok(())
    }
}
