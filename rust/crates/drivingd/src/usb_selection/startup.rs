//! Cold boot only. Once modeld starts publishing, monitor + Recovery own all joins.
use super::{clear_activity, fail, refresh_status, Configuration};
use crate::{recovery::Recovery, recovery_prepare::Preparation, usb_model::UsbModel, Error};
use openpilot_params::Params;
use openpilot_usbgpu::{model, model_delivery::failure::pcie_not_ready};
use std::{
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(100);
const DISCOVERY: Duration = Duration::from_secs(5);
const LOAD: Duration = Duration::from_secs(120);

#[derive(Default)]
pub struct Initial {
    pub model: Option<UsbModel>,
    pub recovery: Option<Recovery>,
}

pub fn initial(
    config: &Configuration,
    params: &Params,
    camera: [u32; 2],
) -> Result<Initial, Error> {
    clear_activity(params)?;
    // Match modeld.py: the cold worker inherits modeld's CPU and FIFO
    // policy. Only concurrent discovery and recovery yield to live inference.
    let result = thread::scope(|scope| {
        thread::Builder::new()
            .name("egpu-boot".into())
            .spawn_scoped(scope, || load(config, params, camera))?
            .join()
            .map_err(|_| Error::Contract("eGPU loader panicked"))?
    });
    match result {
        Ok(initial) => Ok(initial),
        Err(error) => {
            eprintln!("eGPU startup unavailable, using internal model: {error}");
            if config.cancelled.load(Ordering::Acquire) {
                clear_activity(params)?;
            } else {
                fail(params)?;
            }
            Ok(Initial::default())
        }
    }
}

fn load(config: &Configuration, params: &Params, camera: [u32; 2]) -> Result<Initial, Error> {
    let path = model::compiled_path(&config.paths);
    refresh_status(params, "UsbGpuCompiled", path.is_some())?;
    let blocked = params.get_bool("UsbGpuStartupFailed")?;
    let seen = params.get_bool("UsbGpuHardwareSeen")?;
    let cancelled = || config.cancelled.load(Ordering::Acquire);
    let mut present = config.present()?;
    let start = Instant::now();
    while should_wait(present, path.is_some(), seen, blocked, start.elapsed()) && !cancelled() {
        thread::sleep(POLL);
        present = config.present()?;
    }
    refresh_status(params, "UsbGpuPresent", present)?;
    if present {
        refresh_status(params, "UsbGpuHardwareSeen", true)?;
    }
    let Some(path) = path.filter(|_| present && !blocked && !cancelled()) else {
        return Ok(Initial::default());
    };
    params.put_bool("UsbGpuLoading", true)?;
    let deadline = Instant::now() + LOAD;
    let prep = Preparation::capture(&path, &config.worker, &config.paths.assets, camera)?;
    let mut recovery = Recovery::new(prep.clone())?;
    // The saved budget belongs to background retries, never to cold boot.
    // Do not reset it here: runtime failures still respect exhausted budgets.
    eprintln!("eGPU startup: loading before internal standby");
    let mut result = prep.launch_initial(config.cancelled.clone(), deadline);
    if result
        .as_ref()
        .is_err_and(|e| pcie_not_ready(&e.to_string()))
        && !cancelled()
    {
        eprintln!("eGPU startup: PCIe not ready, retrying once");
        for _ in 0..20 {
            if cancelled() || Instant::now() >= deadline {
                break;
            }
            thread::sleep(POLL);
        }
        if !cancelled() && Instant::now() < deadline {
            result = prep.launch_initial(config.cancelled.clone(), deadline);
        }
    }
    if cancelled() {
        clear_activity(params)?;
        return Ok(Initial::default());
    }
    let model = match result {
        Ok(model) => {
            // Active selects the backend. Loading stays true until publication.
            params.put_bool("UsbGpuActive", true)?;
            Some(model)
        }
        Err(error) => {
            fail(params)?;
            recovery.initial_load_failed(crate::clock::monotonic(), &error.to_string())?;
            None
        }
    };
    Ok(Initial {
        model,
        recovery: Some(recovery),
    })
}

fn should_wait(
    present: bool,
    compiled: bool,
    seen: bool,
    blocked: bool,
    elapsed: Duration,
) -> bool {
    !present && compiled && seen && !blocked && elapsed < DISCOVERY
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wait_only_for_known_missing_device_with_ready_model() {
        for bits in 0..16 {
            let wait = |elapsed| {
                should_wait(
                    bits & 1 != 0,
                    bits & 2 != 0,
                    bits & 4 != 0,
                    bits & 8 != 0,
                    elapsed,
                )
            };
            assert_eq!(wait(Duration::ZERO), bits == 6);
            assert_eq!(wait(DISCOVERY - POLL), bits == 6);
            assert!(!wait(DISCOVERY));
        }
    }
}
