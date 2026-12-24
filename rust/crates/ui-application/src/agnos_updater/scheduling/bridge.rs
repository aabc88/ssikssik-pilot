//! SCHED_FIFO for the updater (formerly `updater_scheduling.cc`).
pub(super) mod ffi {
    pub struct Result {
        pub error: i32,
    }

    pub fn set_fifo(priority: i32) -> Result {
        Result {
            error: match openpilot_platform::scheduler::fifo(priority) {
                Ok(()) => 0,
                Err(error) => error.raw_os_error().unwrap_or(0),
            },
        }
    }
}
