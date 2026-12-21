use super::{Io, Metrics, Reason};
use crate::{
    batch::{Batches, Ego, MAX_AGE_NS},
    data::Data,
    decoder::{Config, Interface},
    scalar, Error,
};

pub const STARTUP_STALE_GRACE_NS: u64 = 1_000_000_000;

pub fn should_suppress_startup_stale(
    primed: bool,
    reason: Reason,
    now_ns: u64,
    started_ns: u64,
) -> bool {
    !primed
        && reason == Reason::Batch(crate::batch::Reason::StaleEgoState)
        && (0..=i128::from(STARTUP_STALE_GRACE_NS)).contains(&elapsed(now_ns, started_ns))
}

pub struct Engine {
    pub batches: Batches,
    pub radar: Interface,
    config: Config,
    pub radar_track_flip: bool,
    pub started_ns: u64,
    pub primed: bool,
    pub error_logged: bool,
    pub last_input_ns: u64,
    pub last_can_input_ns: u64,
    pub last_error_publish_ns: u64,
    pub needs_reset: bool,
    pub replay: bool,
    pub replay_ns: u64,
}

impl Engine {
    pub fn new(config: Config, io: &mut impl Io, replay: bool) -> Result<Self, Error> {
        let radar = io.create_interface(&config)?;
        let radar_track_flip = io.track_flip()?;
        let started = io.monotonic_ns();
        Ok(Self {
            batches: Batches::default(),
            radar,
            config,
            radar_track_flip,
            started_ns: started,
            primed: false,
            error_logged: false,
            last_input_ns: started,
            last_can_input_ns: started,
            last_error_publish_ns: 0,
            needs_reset: false,
            replay,
            replay_ns: started,
        })
    }

    pub fn add_state(&mut self, ego: Ego) {
        self.batches.add_state(ego);
        if self.replay {
            self.replay_ns = ego.receive_ns;
        }
    }

    fn now(&self, io: &mut impl Io) -> u64 {
        if self.replay {
            self.replay_ns
        } else {
            io.monotonic_ns()
        }
    }

    fn publish_error(&mut self, reason: Reason, now: u64, io: &mut impl Io) -> Result<(), Error> {
        if !self.error_logged
            && !should_suppress_startup_stale(self.primed, reason, now, self.started_ns)
        {
            io.input_error(reason)?;
            self.error_logged = true;
        }
        self.needs_reset = true;
        if elapsed(now, self.last_error_publish_ns) >= 50_000_000 {
            let mut data = Data::default();
            data.errors.can_error = true;
            data.has_display_data = self.radar.supports_display();
            data.radar_track_flipped = self.radar_track_flip;
            io.publish(data, false)?;
            self.last_error_publish_ns = now;
        }
        Ok(())
    }

    pub fn process(&mut self, io: &mut impl Io) -> Result<Metrics, Error> {
        let mut metrics = Metrics::default();
        loop {
            let now = self.now(io);
            let Some(batch) = self.batches.take(now) else {
                break;
            };
            let now = self.now(io);
            if let Some(reason) = batch.error {
                self.publish_error(Reason::Batch(reason), now, io)?;
                continue;
            }
            if !batch.packets.is_empty() {
                self.last_can_input_ns = batch.ego.receive_ns;
            } else if elapsed(now, self.last_can_input_ns) > i128::from(MAX_AGE_NS) {
                self.publish_error(Reason::CanTimeout, now, io)?;
                continue;
            }
            if self.needs_reset {
                let mut radar = io.create_interface(&self.config)?;
                radar.recover_from_input_fault(&self.radar)?;
                self.radar = radar;
                self.needs_reset = false;
                self.error_logged = false;
            }
            self.primed = true;
            self.last_input_ns = batch.ego.receive_ns;
            metrics.input_age_ms = scalar::maximum(
                metrics.input_age_ms,
                elapsed(now, batch.ego.receive_ns) as f64 / 1e6,
            );
            let result = io.update(&mut self.radar, batch.ego, &batch.packets)?;
            metrics.processed_batches += 1;
            if elapsed(self.now(io), batch.ego.receive_ns) > i128::from(MAX_AGE_NS) {
                let now = self.now(io);
                self.publish_error(Reason::ProcessingTimeout, now, io)?;
                continue;
            }
            if let Some(mut result) = result {
                let valid = !result.errors.any();
                result.set_flip(self.radar_track_flip);
                io.publish(result, valid)?;
            }
        }
        let now = self.now(io);
        if elapsed(now, self.last_input_ns.min(self.last_can_input_ns)) > i128::from(MAX_AGE_NS) {
            self.publish_error(Reason::InputTimeout, now, io)?;
        }
        metrics.invalid = self.needs_reset;
        metrics.pending_states = self.batches.states.len();
        metrics.pending_can = self.batches.can.len();
        Ok(metrics)
    }
}

fn elapsed(now: u64, then: u64) -> i128 {
    i128::from(now) - i128::from(then)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{batch::Reason as BatchReason, databases::Databases};
    use openpilot_can::Packet;
    use std::path::PathBuf;

    struct FakeIo {
        now: u64,
        errors: Vec<Reason>,
        published: Vec<(Data, bool)>,
        databases: Databases,
    }

    impl FakeIo {
        fn new(now: u64) -> Self {
            Self {
                now,
                errors: Vec::new(),
                published: Vec::new(),
                databases: Databases::new(PathBuf::new()),
            }
        }
    }

    impl Io for FakeIo {
        fn monotonic_ns(&mut self) -> u64 {
            self.now
        }
        fn create_interface(&mut self, config: &Config) -> Result<Interface, Error> {
            let now = self.now;
            Interface::new(
                config.clone(),
                &mut self.databases,
                &mut || now,
                &mut |_| {},
            )
        }
        fn track_flip(&mut self) -> Result<bool, Error> {
            Ok(false)
        }
        fn update(
            &mut self,
            _state: &mut Interface,
            _ego: Ego,
            _packets: &[Packet],
        ) -> Result<Option<Data>, Error> {
            Ok(Some(Data::default()))
        }
        fn publish(&mut self, data: Data, valid: bool) -> Result<(), Error> {
            self.published.push((data, valid));
            Ok(())
        }
        fn input_error(&mut self, reason: Reason) -> Result<(), Error> {
            self.errors.push(reason);
            Ok(())
        }
    }

    fn mock_config() -> Config {
        Config {
            candidate: "MOCK".to_owned(),
            brand: Some("mock".to_owned()),
            delay: 0.0,
            period: 0.05,
            unavailable: true,
            flags: 0,
            ext_flags: 0,
            safety_count: 1,
        }
    }

    fn ego(first_can_ns: u64, last_can_ns: u64, packet_count: u32, receive_ns: u64) -> Ego {
        Ego {
            first_can_ns,
            last_can_ns,
            packet_count,
            receive_ns,
            v_ego: 10.0,
            a_ego: 0.0,
        }
    }

    #[test]
    fn startup_stale_ego_suppresses_only_unprimed_grace_log() {
        let started = 1_000_000_000;
        let mut io = FakeIo::new(started);
        let mut engine = Engine::new(mock_config(), &mut io, false).unwrap();

        // Queued stale carState 30 ms after startup drops without L40,
        // but still marks invalid and publishes invalid liveTracks.
        io.now = started + 30_000_000;
        engine.add_state(ego(0, 0, 0, started - 150_000_000));
        let metrics = engine.process(&mut io).unwrap();
        assert!(metrics.invalid);
        assert!(io.errors.is_empty());
        assert!(!engine.error_logged);
        assert_eq!(io.published.len(), 1);
        assert!(!io.published[0].1);

        // After the 1s startup grace window, unprimed staleEgoState still logs.
        io.now = started + STARTUP_STALE_GRACE_NS + 1;
        engine.add_state(ego(0, 0, 0, io.now - MAX_AGE_NS - 1));
        engine.process(&mut io).unwrap();
        assert_eq!(io.errors, vec![Reason::Batch(BatchReason::StaleEgoState)]);
        assert!(engine.error_logged);
    }

    #[test]
    fn primed_stale_ego_and_other_startup_errors_still_log_immediately() {
        let started = 1_000_000_000;
        let mut io = FakeIo::new(started);
        let mut engine = Engine::new(mock_config(), &mut io, false).unwrap();

        // Prime with one valid empty batch 30 ms after startup.
        io.now = started + 30_000_000;
        engine.add_state(ego(0, 0, 0, io.now));
        engine.process(&mut io).unwrap();
        assert!(engine.primed);
        assert!(io.errors.is_empty());

        // Still within the first second, a stale ego state must log immediately.
        io.now = started + 200_000_000;
        engine.add_state(ego(0, 0, 0, io.now - MAX_AGE_NS - 1));
        engine.process(&mut io).unwrap();
        assert_eq!(io.errors, vec![Reason::Batch(BatchReason::StaleEgoState)]);

        // Other batch errors on unprimed startup are never suppressed.
        let mut io = FakeIo::new(started);
        let mut engine = Engine::new(mock_config(), &mut io, false).unwrap();
        io.now = started + 30_000_000;
        engine.add_state(ego(0, 0, 0, 0));
        engine.process(&mut io).unwrap();
        assert_eq!(
            io.errors,
            vec![Reason::Batch(BatchReason::MissingBatchMetadata)]
        );
    }
}
