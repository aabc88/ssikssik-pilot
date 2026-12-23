//! Bounded per-stage timing of live eGPU frames, printed about every 10 s.
use std::time::Duration;

const FRAMES: u32 = 200;
const BUDGET: Duration = Duration::from_millis(50);
const NAMES: [&str; 5] = ["image", "inputs", "model", "output", "total"];

#[derive(Default)]
pub(crate) struct Timing {
    frames: u32,
    late: u32,
    sum: [Duration; 5],
    max: [Duration; 5],
}
impl Timing {
    /// Record one frame's stage durations; return a summary for a full window.
    pub fn record(&mut self, stages: [Duration; 4]) -> Option<String> {
        let total = stages.iter().sum();
        let [image, inputs, model, output] = stages;
        for (index, value) in [image, inputs, model, output, total]
            .into_iter()
            .enumerate()
        {
            self.sum[index] += value;
            self.max[index] = self.max[index].max(value);
        }
        self.late += u32::from(total > BUDGET);
        self.frames += 1;
        if self.frames < FRAMES {
            return None;
        }
        let ms = |value: Duration| value.as_secs_f64() * 1000.;
        let mut text = format!("eGPU timing frames={} over_50ms={}", self.frames, self.late);
        for (index, name) in NAMES.iter().enumerate() {
            text += &format!(
                " {name}_ms={:.1}/{:.1}",
                ms(self.sum[index] / self.frames),
                ms(self.max[index])
            );
        }
        *self = Self::default();
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_mean_and_maximum_once_per_window() {
        let mut timing = Timing::default();
        let frame = |image| [image, 4, 3, 11].map(Duration::from_millis);
        for _ in 0..2 {
            for _ in 1..FRAMES {
                assert!(timing.record(frame(14)).is_none());
            }
            assert_eq!(
                timing.record(frame(34)).unwrap(),
                "eGPU timing frames=200 over_50ms=1 image_ms=14.1/34.0 inputs_ms=4.0/4.0 \
                 model_ms=3.0/3.0 output_ms=11.0/11.0 total_ms=32.1/52.0"
            );
        }
    }
}
