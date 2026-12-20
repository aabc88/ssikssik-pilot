//! Original Params paths, std::stof-compatible reads and off-thread durable writes.
use crate::Error;
use openpilot_params::Params;
use std::{
    sync::{mpsc, Arc, Mutex, PoisonError},
    thread::{self, JoinHandle},
};

pub fn open() -> Result<Params, Error> {
    Ok(Params::for_runtime()?)
}

pub fn read(params: &Params, key: &str) -> Result<Option<Vec<u8>>, Error> {
    match params.get(key) {
        Ok(value) => Ok(value.filter(|bytes| !bytes.is_empty())),
        // C++ read_file returns empty on filesystem errors; Cython maps empty bytes to None.
        Err(openpilot_params::Error::Io(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn parse_float(bytes: &[u8]) -> Result<f64, Error> {
    if bytes.is_empty() {
        return Ok(0.0);
    }
    let mut terminated = bytes.to_vec();
    terminated.push(0);
    let start = terminated.as_ptr().cast();
    let mut end = std::ptr::null_mut();
    // SAFETY: the NUL-terminated buffer and writable end pointer outlive strtof; errno is thread-local.
    let (value, error) = unsafe {
        *libc::__errno_location() = 0;
        let value = libc::strtof(start, &mut end);
        (value, *libc::__errno_location())
    };
    if start == end || error == libc::ERANGE {
        return Err(Error::Contract("invalid float parameter"));
    }
    Ok(f64::from(value))
}

pub fn yaw_trim(params: &Params) -> Result<f64, Error> {
    let Some(bytes) = read(params, "CameraYawTrimDeg")? else {
        return Ok(0.0);
    };
    Ok(match parse_float(&bytes) {
        Ok(value) if value.is_finite() => value * 0.01,
        Ok(_) | Err(_) => 0.0,
    })
}

/// Bounded single-slot coalescing writer so slow storage never grows memory unboundedly
/// and pending writes always converge to the latest snapshot.
pub struct PendingWrites {
    pending: Arc<Mutex<Option<Vec<u8>>>>,
    sender: Option<mpsc::SyncSender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl PendingWrites {
    pub fn new(params: Params) -> Result<Self, Error> {
        Self::with_writer(move |bytes| {
            if let Err(error) = params.put("CalibrationParams", bytes) {
                eprintln!("calibrationd: error writing CalibrationParams: {error}");
            }
        })
    }

    fn with_writer(mut write: impl FnMut(&[u8]) + Send + 'static) -> Result<Self, Error> {
        let pending: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let worker_pending = Arc::clone(&pending);
        let (sender, receiver) = mpsc::sync_channel::<()>(1);
        let worker = thread::Builder::new()
            .name("calibration-params".to_owned())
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
            .ok_or(Error::Contract("Params writer stopped"))?;
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some(bytes);
        match sender.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(())) => Err(Error::Contract("Params writer stopped")),
        }
    }
}

impl Drop for PendingWrites {
    fn drop(&mut self) {
        // Closing the wakeup channel lets the worker flush the final coalesced snapshot and exit.
        self.sender.take();
        if self
            .worker
            .take()
            .is_some_and(|worker| worker.join().is_err())
        {
            eprintln!("calibrationd: Params writer panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{read, yaw_trim};
    use crate::Error;
    use openpilot_params::Params;
    use std::fs;

    #[test]
    fn read_tolerates_empty_and_io_errors() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let params = Params::open(dir.path(), "d")?;
        assert_eq!(read(&params, "CalibrationParams")?, None);

        params.put("CalibrationParams", b"")?;
        assert_eq!(read(&params, "CalibrationParams")?, None);

        params.put("CalibrationParams", b"payload")?;
        assert_eq!(
            read(&params, "CalibrationParams")?.as_deref(),
            Some(b"payload".as_slice())
        );

        let io_dir = tempfile::tempdir()?;
        let io_params = Params::open(io_dir.path(), "d")?;
        fs::create_dir(io_params.directory().join("CalibrationParams"))?;
        assert_eq!(read(&io_params, "CalibrationParams")?, None);

        assert!(matches!(
            read(&params, "NotARealParamsKey"),
            Err(Error::Params(openpilot_params::Error::UnknownKey(_)))
        ));
        Ok(())
    }

    #[test]
    fn yaw_trim_falls_back_to_zero_on_invalid_or_unreadable_values() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let params = Params::open(dir.path(), "d")?;
        assert_eq!(yaw_trim(&params)?, 0.0);

        params.put("CameraYawTrimDeg", b"25")?;
        assert!((yaw_trim(&params)? - 0.25).abs() < 1e-12);
        params.put("CameraYawTrimDeg", b"-15")?;
        assert!((yaw_trim(&params)? - (-0.15)).abs() < 1e-12);

        for invalid in [
            b"".as_slice(),
            b"abc",
            b"not-a-number",
            b"1e9999",
            b"nan",
            b"inf",
            b"-inf",
        ] {
            params.put("CameraYawTrimDeg", invalid)?;
            assert_eq!(yaw_trim(&params)?, 0.0);
        }

        let io_dir = tempfile::tempdir()?;
        let io_params = Params::open(io_dir.path(), "d")?;
        fs::create_dir(io_params.directory().join("CameraYawTrimDeg"))?;
        assert_eq!(yaw_trim(&io_params)?, 0.0);
        Ok(())
    }

    #[test]
    fn pending_writes_coalesces_to_latest_and_flushes_on_drop() -> Result<(), Error> {
        use std::sync::{mpsc, Arc, Mutex};
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&written);
        let mut first = true;
        let writer = super::PendingWrites::with_writer(move |bytes| {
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
