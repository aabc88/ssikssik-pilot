use crate::{wire, Error};
use openpilot_logging::{
    producer::Logger,
    record::{Level, Record},
};
use openpilot_params::Params;
use std::{
    sync::{mpsc, Arc, Mutex, PoisonError},
    thread::{self, JoinHandle},
};
// Shared cache key matching origin/main openpilot/selfdrive/locationd/lagd.py.
const TARGET_DELAY: &str = "LiveDelay";

pub fn read(params: &Params, key: &str) -> Result<Option<Vec<u8>>, Error> {
    match params.get(key) {
        Ok(value) => Ok(value.filter(|bytes| !bytes.is_empty())),
        // C++ read_file returns empty on filesystem errors; Cython maps empty bytes to None.
        Err(openpilot_params::Error::Io(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn retrieve(
    params: &Params,
    current: &wire::Car,
    logger: &mut Logger,
) -> Result<Option<(f64, i32)>, Error> {
    let saved = read(params, TARGET_DELAY)?;
    let previous = read(params, "CarParamsPrevRoute")?;
    let Some(bytes) = saved else {
        return Ok(None);
    };
    match wire::saved(&bytes, previous.as_deref().unwrap_or_default(), current) {
        Ok(seed) => Ok(Some(seed)),
        Err(error) => {
            logger.emit(
                openpilot_logging::log_site!(),
                Record::text(
                    Level::Error,
                    format!("Failed to retrieve initial lag: {error}"),
                ),
            )?;
            match params.remove(TARGET_DELAY) {
                // Cython ignores the native remove return code.
                Ok(()) | Err(openpilot_params::Error::Io(_)) => (),
                Err(error) => return Err(error.into()),
            }
            Ok(None)
        }
    }
}
/// Bounded single-slot coalescing writer so slow storage never grows memory unboundedly
/// and pending writes always converge to the latest snapshot.
pub struct Writer {
    pending: Arc<Mutex<Option<Vec<u8>>>>,
    sender: Option<mpsc::SyncSender<()>>,
    worker: Option<JoinHandle<()>>,
}
impl Writer {
    pub fn new(params: Params) -> Result<Self, Error> {
        Self::with_writer(move |bytes| {
            if let Err(error) = params.put(TARGET_DELAY, bytes) {
                eprintln!("lagd: error writing {TARGET_DELAY}: {error}");
            }
        })
    }
    fn with_writer(mut write: impl FnMut(&[u8]) + Send + 'static) -> Result<Self, Error> {
        let pending: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let worker_pending = Arc::clone(&pending);
        let (sender, receiver) = mpsc::sync_channel::<()>(1);
        let worker = thread::Builder::new()
            .name("lagd-params".into())
            .spawn(move || loop {
                let wakeup = receiver.recv();
                let next = worker_pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                if let Some(bytes) = next {
                    write(&bytes);
                }
                if wakeup.is_err()
                    && worker_pending
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .is_none()
                {
                    break;
                }
            })?;
        Ok(Self {
            pending,
            sender: Some(sender),
            worker: Some(worker),
        })
    }
    pub fn put(&self, bytes: Vec<u8>) -> Result<(), Error> {
        let sender = self
            .sender
            .as_ref()
            .ok_or(Error::Contract("Params writer closed"))?;
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some(bytes);
        match sender.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(())) => Err(Error::Contract("Params writer stopped")),
        }
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.sender.take();
        if self
            .worker
            .take()
            .is_some_and(|worker| worker.join().is_err())
        {
            eprintln!("lagd: Params writer panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{read, retrieve, Writer, TARGET_DELAY};
    use crate::{wire, Error};
    use openpilot_cereal::{
        car_capnp::car_params,
        log_capnp::{event, live_delay_data},
    };
    use openpilot_logging::producer::Factory;
    use openpilot_params::Params;
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Result<Self, Error> {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("lagd-{label}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn car_bytes(fingerprint: &str) -> Vec<u8> {
        let mut message = capnp::message::Builder::new_default();
        message
            .init_root::<car_params::Builder<'_>>()
            .set_car_fingerprint(fingerprint);
        capnp::serialize::write_message_to_words(&message)
    }

    fn delay_bytes(from_controls_target: bool) -> Vec<u8> {
        let mut message = capnp::message::Builder::new_default();
        let mut root = message.init_root::<event::Builder<'_>>();
        root.set_valid(true);
        let mut delay = root.init_live_delay();
        delay.set_lateral_delay(0.25);
        delay.set_lateral_delay_estimate(0.25);
        delay.set_valid_blocks(5);
        delay.set_status(live_delay_data::Status::Estimated);
        delay.set_from_controls_target(from_controls_target);
        capnp::serialize::write_message_to_words(&message)
    }

    #[test]
    fn incompatible_from_controls_target_true_cache_is_deleted_while_false_restores()
    -> Result<(), Error> {
        let dir = TempDir::new("legacy")?;
        let params = Params::open(dir.path(), "d")?;
        let previous = car_bytes("test car");
        let current = wire::car(&previous)?;
        params.put("CarParamsPrevRoute", &previous)?;
        params.put(TARGET_DELAY, &delay_bytes(true))?;

        let mut logger = Factory::new(format!("ipc://{}/l.sock", dir.path().display()))?.logger();
        assert_eq!(retrieve(&params, &current, &mut logger)?, None);
        assert_eq!(params.get("LiveDelay")?, None);
        assert_eq!(
            params.get("CarParamsPrevRoute")?.as_deref(),
            Some(previous.as_slice())
        );

        let writer = Writer::new(params.clone())?;
        writer.put(delay_bytes(false))?;
        drop(writer);
        assert_eq!(retrieve(&params, &current, &mut logger)?, Some((0.25, 5)));
        Ok(())
    }

    #[test]
    fn corrupt_cache_deletes_live_delay_and_read_tolerates_io_errors() -> Result<(), Error> {
        let dir = TempDir::new("corrupt")?;
        let params = Params::open(dir.path(), "d")?;
        let previous = car_bytes("test car");
        let current = wire::car(&previous)?;
        params.put("CarParamsPrevRoute", &previous)?;
        params.put(TARGET_DELAY, b"corrupt-cache")?;

        let mut logger = Factory::new(format!("ipc://{}/l.sock", dir.path().display()))?.logger();
        assert_eq!(retrieve(&params, &current, &mut logger)?, None);
        assert_eq!(params.get("LiveDelay")?, None);
        assert_eq!(
            params.get("CarParamsPrevRoute")?.as_deref(),
            Some(previous.as_slice())
        );

        params.put(TARGET_DELAY, b"")?;
        assert_eq!(read(&params, TARGET_DELAY)?, None);

        let io_dir = TempDir::new("io")?;
        let io_params = Params::open(io_dir.path(), "d")?;
        fs::create_dir(io_params.directory().join(TARGET_DELAY))?;
        assert_eq!(read(&io_params, TARGET_DELAY)?, None);
        Ok(())
    }

    #[test]
    fn writer_coalesces_to_latest_and_flushes_on_drop() -> Result<(), Error> {
        use std::sync::{mpsc, Arc, Mutex};
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&written);
        let mut first = true;
        let writer = Writer::with_writer(move |bytes| {
            sink.lock().unwrap().push(bytes.to_vec());
            if first {
                first = false;
                let _ = started_tx.send(());
                let _ = release_rx.recv();
            }
        })?;
        writer.put(b"first".to_vec())?;
        started_rx.recv().unwrap();
        writer.put(b"second".to_vec())?;
        writer.put(b"third".to_vec())?;
        writer.put(b"fourth".to_vec())?;
        release_tx.send(()).unwrap();
        drop(writer);
        assert_eq!(
            *written.lock().unwrap(),
            vec![b"first".to_vec(), b"fourth".to_vec()]
        );
        Ok(())
    }
}
