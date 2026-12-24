//! Source stall reporting policy, sampled without per-frame file reads.
use super::{seconds, Words, STAGES};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
};

pub struct Watchdog {
    words: Option<Arc<Words>>,
    path: Option<PathBuf>,
    reported: HashSet<u64>,
}
/// A consistent (stage, frame, stage start), or `None` while the worker updates it.
fn read(words: &Words) -> Option<(usize, u64, f64)> {
    let generation = words[0].load(Ordering::SeqCst);
    if generation == 0 || !generation.is_multiple_of(2) {
        return None;
    }
    let stage = usize::try_from(words[1].load(Ordering::SeqCst)).ok()?;
    let frame = words[2].load(Ordering::SeqCst);
    let started = f64::from_bits(words[3].load(Ordering::SeqCst));
    if words[0].load(Ordering::SeqCst) != generation || stage >= STAGES.len() {
        return None;
    }
    Some((stage, frame, started))
}
impl Watchdog {
    pub fn new(path: Option<PathBuf>, words: Option<Arc<Words>>) -> Self {
        Self {
            words,
            path,
            reported: HashSet::new(),
        }
    }
    fn observe(&mut self, stage: usize, frame: u64, age: f64) -> bool {
        frame > 0
            && matches!(
                STAGES[stage],
                "input_upload" | "warp" | "model_call" | "output_read"
            )
            && age > 0.075
            && self.reported.len() < 3
            && self.reported.insert(frame)
    }
    pub fn tick(&mut self) {
        let Some((stage, frame, started)) = self.words.as_deref().and_then(read) else {
            return;
        };
        let age = seconds(rustix::time::ClockId::Monotonic) - started;
        if self.observe(stage, frame, age) {
            let worker = self
                .path
                .as_deref()
                .map(|path| super::snapshot(path, std::process::id(), Path::new("/proc")));
            eprintln!(
                "{}",
                serde_json::json!({"precompiledWorkerStall":{"stage":STAGES[stage],"frame":frame,"age_ms":(age*1000.).round_ties_even()},"nativeWorker":worker})
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_stall_report_is_strict75ms_and_limited_to_three_distinct_frames() {
        let mut watch = Watchdog::new(None, None);
        for stage in 0..STAGES.len() {
            assert!(!watch.observe(stage, 0, 1.));
            assert!(!watch.observe(stage, 1, 0.075));
        }
        for (frame, stage) in [(1, 6), (2, 7), (3, 8)] {
            assert!(watch.observe(stage, frame, 0.076));
            assert!(!watch.observe(9, frame, 1.));
        }
        assert!(!watch.observe(9, 4, 1.));
        let mut watch = Watchdog::new(None, None);
        for stage in [0, 1, 2, 3, 4, 5, 10, 11] {
            assert!(!watch.observe(stage, 1, 1.));
        }
    }
    #[test]
    fn the_watchdog_thread_reads_the_actual_worker_record_without_file_polls() {
        let file = tempfile::NamedTempFile::new().unwrap();
        super::super::initialize(file.path());
        super::super::next_frame();
        super::super::mark("model_call");
        let watch = Watchdog::new(Some(file.path().to_owned()), super::super::current());
        // Unlinking the file proves the watchdog does not depend on it.
        drop(file);
        let words = watch.words.unwrap();
        let (stage, frame, _) = std::thread::spawn(move || read(&words))
            .join()
            .unwrap()
            .unwrap();
        assert_eq!(STAGES[stage], "model_call");
        assert_eq!(frame, 1);
    }
}
