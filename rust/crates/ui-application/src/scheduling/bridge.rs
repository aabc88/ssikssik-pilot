//! Scheduler syscalls (formerly the C++ shim `native/scheduling.cc`).
pub(super) mod ffi {
    pub struct SchedulerResult {
        pub value: i32,
        pub error: i32,
    }

    fn result(value: std::io::Result<i32>) -> SchedulerResult {
        match value {
            Ok(value) => SchedulerResult { value, error: 0 },
            Err(error) => SchedulerResult { value: -1, error: error.raw_os_error().unwrap_or(0) },
        }
    }

    pub fn get_policy(tid: i32) -> SchedulerResult {
        result(openpilot_platform::scheduler::policy(tid))
    }

    pub fn set_other(tid: i32) -> SchedulerResult {
        result(openpilot_platform::scheduler::other(tid).map(|()| 0))
    }
}
