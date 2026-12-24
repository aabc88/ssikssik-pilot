use crate::controller::Error;
use std::path::Path;

pub fn configure() -> Result<(), Error> {
    if !cfg!(target_os = "linux") || !Path::new("/TICI").is_file() {
        return Ok(());
    }
    openpilot_platform::scheduler::fifo(53)?;
    let mut cores = rustix::thread::CpuSet::new();
    cores.set(6);
    rustix::thread::sched_setaffinity(None, &cores).map_err(std::io::Error::from)?;
    Ok(())
}
