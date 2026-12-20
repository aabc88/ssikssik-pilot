use crate::{
    bridge::ffi,
    cache::{self, Store},
    estimator::Estimator,
    loop_state::LoopState,
    wire, Error,
};
use openpilot_logging::{
    log_site,
    producer::{Factory, Logger},
    record::{Level, Record},
};
use openpilot_messaging::{
    runtime::{PubMaster, SubMaster},
    state::{Options, Poll},
};
use openpilot_params::Params;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, PoisonError,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub fn monotonic() -> u64 {
    let value = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    value.tv_sec as u64 * 1_000_000_000 + value.tv_nsec as u64
}
fn flag(name: &str) -> Result<bool, Error> {
    let value = match std::env::var(name) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => "0".into(),
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(Error::Contract("non-UTF8 environment flag"))
        }
    };
    Ok(value
        .trim()
        .parse::<i64>()
        .map_err(|_| Error::Contract("environment flag must be integer"))?
        != 0)
}
const WRITE_ERROR_LOG_INTERVAL: Duration = Duration::from_secs(60);

fn should_log_write_error(last_logged: Option<Instant>, now: Instant) -> bool {
    last_logged.is_none_or(|last| now.duration_since(last) >= WRITE_ERROR_LOG_INTERVAL)
}

/// Bounded single-slot coalescing writer so slow storage never grows memory unboundedly
/// and pending writes always converge to the latest snapshot.
struct PendingWrites {
    pending: Arc<Mutex<Option<Vec<u8>>>>,
    sender: Option<mpsc::SyncSender<()>>,
    worker: Option<JoinHandle<()>>,
}
impl PendingWrites {
    fn new(params: Params, key: &'static str) -> Result<Self, Error> {
        let mut last_error_log: Option<Instant> = None;
        Self::with_writer(format!("paramsd-{key}"), move |bytes| {
            if let Err(error) = params.put(key, bytes) {
                let now = Instant::now();
                if should_log_write_error(last_error_log, now) {
                    eprintln!("paramsd: error writing {key}: {error}");
                    last_error_log = Some(now);
                }
            }
        })
    }
    fn with_writer(
        name: String,
        mut write: impl FnMut(&[u8]) + Send + 'static,
    ) -> Result<Self, Error> {
        let pending: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let worker_pending = Arc::clone(&pending);
        let (sender, receiver) = mpsc::sync_channel::<()>(1);
        let worker = thread::Builder::new().name(name).spawn(move || loop {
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
    fn put(&self, bytes: Vec<u8>) -> Result<(), Error> {
        let sender = self
            .sender
            .as_ref()
            .ok_or(Error::Contract("closed Params writer"))?;
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some(bytes);
        match sender.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(())) => {
                Err(Error::Contract("Params worker stopped"))
            }
        }
    }
}
impl Drop for PendingWrites {
    fn drop(&mut self) {
        self.sender.take();
        if self
            .worker
            .take()
            .is_some_and(|worker| worker.join().is_err())
        {
            eprintln!("paramsd: Params writer panicked");
        }
    }
}
fn emit(logger: &mut Logger, logs: &mut Vec<(String, String)>) -> Result<(), Error> {
    for (level, text) in std::mem::take(logs) {
        let level = match level.as_str() {
            "info" => Level::Info,
            "warning" => Level::Warning,
            "error" => Level::Error,
            _ => return Err(Error::Contract("log level")),
        };
        logger.emit(log_site!(), Record::text(level, text))?;
    }
    Ok(())
}
pub fn run(mut remaining: Option<u64>, memory_root: Option<PathBuf>) -> Result<(), Error> {
    ffi::configure_scheduler(!Path::new("/TICI").is_file())?;
    let debug = flag("DEBUG")?;
    let replay = flag("REPLAY")?;
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))?;
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))?;
    let mut publisher = PubMaster::for_runtime(&["liveParameters"])?;
    let mut params = Params::for_runtime()?;
    let gps = if Store::get(&mut params, "UbloxAvailable").as_deref() == Some(b"1") {
        "gpsLocationExternal"
    } else {
        "gpsLocation"
    };
    let mut subscriber = SubMaster::for_runtime(
        &["livePose", "liveCalibration", "carState", gps],
        Options {
            poll: Poll::One("livePose".into()),
            ignore_alive: vec![gps.into()],
            ignore_valid: vec![gps.into()],
            ..Options::default()
        },
    )?;
    let car = loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Some(bytes) = Store::get(&mut params, "CarParams") {
            break wire::car(&bytes)?;
        }
        thread::sleep(Duration::from_millis(100));
    };
    let mut logger = Factory::for_runtime()?.logger();
    let mut logs = Vec::new();
    cache::migrate(&mut params, monotonic(), &mut logs);
    let requested_ratio = |params: &mut Params| {
        let percent = Store::get(params, "CenterToFrontRatio")
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|text| text.trim().parse::<i64>().ok())
            .unwrap_or(0);
        openpilot_control_policy::geometry::requested_ratio(
            percent,
            car.globals[2],
            car.wheelbase(),
        )
    };
    let geometry_ratio = if replay {
        car.center_to_front_ratio()
    } else {
        requested_ratio(&mut params)
    };
    let initial = cache::retrieve(&mut params, &car, replay, debug, geometry_ratio, &mut logs);
    emit(&mut logger, &mut logs)?;
    let estimator = Estimator::new(
        &car,
        initial.ratio,
        initial.stiffness,
        initial.offset_degrees.to_radians(),
        initial.covariance,
        geometry_ratio,
    )?;
    let mut state = LoopState {
        estimator,
        gps_service: gps.into(),
        simulation: flag("SIMULATION")?,
        debug,
    };
    let memory_root = memory_root.unwrap_or_else(|| PathBuf::from("/dev/shm/params"));
    let mut memory = Params::for_runtime_at(&memory_root)?;
    Store::remove(&mut memory, "LastGPSPosition");
    let memory = PendingWrites::new(memory, "LastGPSPosition")?;
    let mut geometry_params = Params::for_runtime()?;
    let persistent = PendingWrites::new(params, "LiveParametersV2")?;
    let mut last_geometry_time = monotonic() as f64 * 1e-9;
    while !stop.load(Ordering::Relaxed) {
        subscriber.update(Duration::from_millis(100))?;
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let geometry_time = monotonic() as f64 * 1e-9;
        if !replay {
            let target = requested_ratio(&mut geometry_params);
            state
                .estimator
                .update_geometry(target, geometry_time - last_geometry_time)?;
        }
        last_geometry_time = geometry_time;
        let output = state.step(&subscriber.state, monotonic())?;
        emit(&mut logger, &mut state.estimator.logs)?;
        if let Some(bytes) = output.gps {
            memory.put(bytes)?;
        }
        if let Some(bytes) = output.packet {
            if output.cache {
                persistent.put(bytes.clone())?;
            }
            publisher.send("liveParameters", &bytes)?;
            if let Some(count) = &mut remaining {
                *count -= 1;
                if *count == 0 {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_writes_coalesces_to_latest_and_throttles_error_logs() -> Result<(), Error> {
        let now = Instant::now();
        assert!(should_log_write_error(None, now));
        assert!(!should_log_write_error(
            Some(now),
            now + Duration::from_secs(59)
        ));
        assert!(should_log_write_error(Some(now), now + WRITE_ERROR_LOG_INTERVAL));

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&written);
        let mut first = true;
        let writer = PendingWrites::with_writer("paramsd-test".to_owned(), move |bytes| {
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

        let unique = format!(
            "paramsd-writer-{}-{}",
            std::process::id(),
            monotonic()
        );
        let dir = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(Error::Io)?;
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let params = Params::open(&dir, "d")?;
        std::fs::create_dir(params.directory().join("LiveParametersV2")).map_err(Error::Io)?;
        let failing = PendingWrites::new(params, "LiveParametersV2")?;
        failing.put(b"payload".to_vec())?;
        failing.put(b"payload-2".to_vec())?;
        drop(failing);
        Ok(())
    }
}
