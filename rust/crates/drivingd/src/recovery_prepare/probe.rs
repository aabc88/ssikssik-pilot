use std::time::Duration;

pub(super) const WARMUP: usize = 5;
pub(super) const LIMIT: Duration = Duration::from_millis(50);
const REQUIRED: usize = 3;
const MAX_LATE: usize = 3;

#[derive(Default)]
pub(super) struct Probe {
    pub(super) frames: usize,
    consecutive: usize,
    late: usize,
}

#[derive(Debug, PartialEq)]
pub(super) enum Step {
    Warmup,
    Measuring,
    Retry,
    Ready,
    Failed,
}

impl Probe {
    // Count only successful inferences. A slow sample starts a fresh run
    // on the same worker. Three misses bound this to at most nine samples.
    pub(super) fn observe(&mut self, elapsed: Duration) -> Step {
        self.frames += 1;
        if self.frames <= WARMUP {
            return Step::Warmup;
        }
        if elapsed > LIMIT {
            self.consecutive = 0;
            self.late += 1;
            return if self.late == MAX_LATE {
                Step::Failed
            } else {
                Step::Retry
            };
        }
        self.consecutive += 1;
        if self.consecutive == REQUIRED {
            Step::Ready
        } else {
            Step::Measuring
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn warmed() -> Probe {
        let mut p = Probe::default();
        for ms in [95, 123, 65, 58, 51] {
            assert_eq!(p.observe(Duration::from_millis(ms)), Step::Warmup);
        }
        p
    }
    #[test]
    fn late_sample_discards_prior_successes() {
        let mut p = warmed();
        for _ in 0..2 {
            assert_eq!(p.observe(LIMIT), Step::Measuring);
            assert_eq!(p.observe(LIMIT), Step::Measuring);
            assert_eq!(p.observe(LIMIT + Duration::from_nanos(1)), Step::Retry);
        }
        assert_eq!(p.observe(LIMIT), Step::Measuring);
        assert_eq!(p.observe(LIMIT), Step::Measuring);
        assert_eq!(p.observe(LIMIT), Step::Ready);
        assert_eq!(p.frames, 14);
    }
    #[test]
    fn slow_or_intermittent_worker_cannot_keep_retrying() {
        for good in 0..=2 {
            let mut p = warmed();
            for expected in [Step::Retry, Step::Retry, Step::Failed] {
                for _ in 0..good {
                    assert_eq!(p.observe(Duration::from_millis(42)), Step::Measuring);
                }
                assert_eq!(p.observe(Duration::from_millis(51)), expected);
            }
            assert!(p.frames <= 14);
        }
    }
}
