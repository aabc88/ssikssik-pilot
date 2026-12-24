use std::{io, path::Path};

fn configure_with(
    tici: bool,
    scheduler: impl FnOnce() -> io::Result<()>,
    affinity: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if tici {
        scheduler()?;
        affinity()?;
    }
    Ok(())
}

pub fn configure() -> io::Result<()> {
    configure_with(
        Path::new("/TICI").is_file(),
        || openpilot_platform::scheduler::fifo(53),
        || {
            let mut cores = rustix::thread::CpuSet::new();
            cores.set(5);
            Ok(rustix::thread::sched_setaffinity(None, &cores)?)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn pc_bypass_and_tici_scheduler_before_affinity_preserve_source_failure() {
        let calls = RefCell::new(Vec::new());
        for tici in [false, true] {
            configure_with(
                tici,
                || {
                    calls.borrow_mut().push("fifo");
                    Ok(())
                },
                || {
                    calls.borrow_mut().push("affinity");
                    Ok(())
                },
            )
            .unwrap();
        }
        assert_eq!(*calls.borrow(), ["fifo", "affinity"]);
        calls.borrow_mut().clear();
        assert!(configure_with(
            true,
            || Err(rustix::io::Errno::PERM.into()),
            || {
                calls.borrow_mut().push("affinity");
                Ok(())
            }
        )
        .is_err());
        assert!(calls.borrow().is_empty());
        let mut cores = rustix::thread::CpuSet::new();
        cores.set(5);
        assert!(cores.is_set(5));
        assert_eq!(cores.count(), 1);
    }
}
