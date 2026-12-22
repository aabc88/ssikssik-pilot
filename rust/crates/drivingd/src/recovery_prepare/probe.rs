use std::time::Duration;

const WARMUP: usize = 2;
const LIMIT: Duration = Duration::from_millis(50);
const REQUIRED: usize = 3;

#[derive(Default)]
pub(super) struct Probe {
    pub(super) frames: usize,
}

#[derive(Debug, PartialEq)]
pub(super) enum Step {
    Warmup,
    Measuring,
    Ready,
    Failed,
}

impl Probe {
    pub(super) fn observe(&mut self, elapsed: Duration) -> Step {
        self.frames += 1;
        if self.frames <= WARMUP {
            Step::Warmup
        } else if elapsed > LIMIT {
            Step::Failed
        } else if self.frames == WARMUP + REQUIRED {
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
        let mut probe = Probe::default();
        for ms in [95, 123] {
            assert_eq!(probe.observe(Duration::from_millis(ms)), Step::Warmup);
        }
        probe
    }

    #[test]
    fn exactly_five_frames_including_two_warmups() {
        let mut probe = warmed();
        assert_eq!(probe.observe(LIMIT), Step::Measuring);
        assert_eq!(probe.observe(LIMIT), Step::Measuring);
        assert_eq!(probe.observe(LIMIT), Step::Ready);
        assert_eq!(probe.frames, 5);
    }

    #[test]
    fn any_late_measured_frame_fails_the_probe() {
        for good in 0..3 {
            let mut probe = warmed();
            for _ in 0..good {
                assert_eq!(probe.observe(LIMIT), Step::Measuring);
            }
            assert_eq!(probe.observe(LIMIT + Duration::from_nanos(1)), Step::Failed);
        }
    }
}
