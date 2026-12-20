//! Poll the ignition-session marker without restarting the resident driver model.
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct SessionPause {
    next_poll: Option<Instant>,
    paused: bool,
}

impl SessionPause {
    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn update<E>(
        &mut self,
        now: Instant,
        mut get_bool: impl FnMut(&str) -> Result<bool, E>,
    ) -> Result<bool, E> {
        if self.next_poll.is_none_or(|deadline| now >= deadline) {
            self.paused =
                get_bool("DriverMonitoringSessionDisabled")? && !get_bool("IsDriverViewEnabled")?;
            self.next_poll = Some(now + Duration::from_millis(500));
        }
        Ok(self.paused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_resume_and_driver_view_follow_half_second_polling() {
        let mut pause = SessionPause::default();
        let start = Instant::now();
        let mut reads = 0;
        for i in 0..40 {
            let now = start + Duration::from_millis(i * 50);
            let paused = pause
                .update(now, |key| {
                    reads += 1;
                    Ok::<_, ()>(match key {
                        "DriverMonitoringSessionDisabled" => i == 0 || i >= 20,
                        "IsDriverViewEnabled" => (20..30).contains(&i),
                        _ => panic!("unexpected param {key}"),
                    })
                })
                .unwrap();
            assert_eq!(paused, !(10..30).contains(&i));
            assert_eq!(pause.paused(), paused);
        }
        assert_eq!(reads, 7); // 4 marker reads; Driver View only checked for the 3 set markers.
    }
}
