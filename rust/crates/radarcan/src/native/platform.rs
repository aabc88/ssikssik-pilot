use std::{io, path::Path};

pub fn configure() -> io::Result<()> {
    if Path::new("/TICI").is_file() {
        openpilot_platform::scheduler::fifo(51)?;
        let mut cores = rustix::thread::CpuSet::new();
        cores.set(4);
        rustix::thread::sched_setaffinity(None, &cores).map_err(io::Error::from)?;
    }
    Ok(())
}

#[expect(
    clippy::expect_used,
    reason = "Linux monotonic clock is nonnegative and within the wire u64 nanosecond range"
)]
pub fn monotonic_ns() -> u64 {
    let value = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(i128::from(value.tv_sec) * 1_000_000_000 + i128::from(value.tv_nsec))
        .expect("monotonic timestamp fits wire u64")
}

pub fn seconds(id: rustix::time::ClockId) -> f64 {
    let value = rustix::time::clock_gettime(id);
    value.tv_sec as f64 + value.tv_nsec as f64 / 1e9
}
