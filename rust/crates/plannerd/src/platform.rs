use crate::Error;
use num_traits::ToPrimitive;
use std::path::Path;

pub fn configure() -> Result<(), Error> {
    if Path::new("/TICI").is_file() {
        openpilot_platform::scheduler::fifo(51)?;
        let mut cores = rustix::thread::CpuSet::new();
        cores.set(4);
        rustix::thread::sched_setaffinity(None, &cores).map_err(std::io::Error::from)?;
    }
    Ok(())
}

pub trait Clock {
    fn monotonic(&self) -> f64;
    fn wall(&self) -> f64;
    fn thread_cpu(&self) -> f64;
    fn message_time(&self) -> Result<u64, Error> {
        (self.monotonic() * 1e9)
            .to_u64()
            .ok_or(Error::Contract("message clock conversion"))
    }
}

pub struct SystemClock;
fn seconds(clock: rustix::time::ClockId) -> f64 {
    let now = rustix::time::clock_gettime(clock);
    now.tv_sec as f64 + now.tv_nsec as f64 * 1e-9
}
impl Clock for SystemClock {
    fn monotonic(&self) -> f64 {
        seconds(rustix::time::ClockId::Monotonic)
    }
    fn wall(&self) -> f64 {
        seconds(rustix::time::ClockId::Realtime)
    }
    fn thread_cpu(&self) -> f64 {
        seconds(rustix::time::ClockId::ThreadCPUTime)
    }
}
