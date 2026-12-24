use crate::{Error, Limits};
use std::{fs, path::Path};

pub fn configure() -> Result<Limits, Error> {
    if !Path::new("/TICI").is_file() {
        return Ok(Limits::standard());
    }
    openpilot_platform::scheduler::fifo(5)?;
    let mut cores = rustix::thread::CpuSet::new();
    for core in 0..4 {
        cores.set(core);
    }
    rustix::thread::sched_setaffinity(None, &cores).map_err(std::io::Error::from)?;
    let model = fs::read_to_string("/sys/firmware/devicetree/base/model")?;
    Ok(
        if model.trim_matches('\0').rsplit("comma ").next() == Some("mici") {
            Limits::mici()
        } else {
            Limits::standard()
        },
    )
}

pub fn timestamp() -> Result<u64, Error> {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(now.tv_sec)
        .ok()
        .and_then(|seconds| seconds.checked_mul(1_000_000_000))
        .and_then(|seconds| seconds.checked_add(u64::try_from(now.tv_nsec).ok()?))
        .ok_or(Error::Contract("monotonic timestamp overflow"))
}
