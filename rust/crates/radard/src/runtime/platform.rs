use std::{io, path::Path};
pub(super) fn configure() -> io::Result<()> {
    if Path::new("/TICI").is_file() {
        openpilot_platform::scheduler::fifo(51)?;
        let mut cores = rustix::thread::CpuSet::new();
        cores.set(4);
        rustix::thread::sched_setaffinity(None, &cores).map_err(io::Error::from)?;
    }
    Ok(())
}
