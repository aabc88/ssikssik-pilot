//! Fresh vehicle evidence helper for parked-state diagnostics/tests.
//! Manual onroad apply/reboot no longer blocks on parking (issue #127).
use openpilot_cereal::log_capnp::event;
use openpilot_messaging::state::State;

#[cfg_attr(not(test), allow(dead_code))]
pub(super) const SERVICES: [&str; 3] = ["carState", "selfdriveState", "carControl"];

/// Match cereal `logMonoTime` (`CLOCK_BOOTTIME` on Linux; `Monotonic` fallback elsewhere).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn boottime_ns() -> u64 {
    #[cfg(target_os = "linux")]
    let clock = rustix::time::ClockId::Boottime;
    #[cfg(not(target_os = "linux"))]
    let clock = rustix::time::ClockId::Monotonic;
    let t = rustix::time::clock_gettime(clock);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn parked_sample(state: &State, now: u64) -> Option<bool> {
    let [car, drive, control] = SERVICES.map(|name| state.topic(name).ok());
    let (car, drive, control) = (car?, drive?, control?);
    if !openpilot_ssikssik::obd::parked(car, now)
        || ![drive, control].iter().all(|s| {
            s.seen
                && s.alive
                && s.valid
                && now
                    .checked_sub(s.log_mono_time)
                    .is_some_and(|age| age <= 100_000_000)
        })
    {
        return Some(false);
    }
    let event::CarState(Ok(car)) = car.event().ok()?.which().ok()? else {
        return None;
    };
    let event::SelfdriveState(Ok(drive)) = drive.event().ok()?.which().ok()? else {
        return None;
    };
    let event::CarControl(Ok(control)) = control.event().ok()?.which().ok()? else {
        return None;
    };
    Some(
        car.get_can_valid()
            && car.get_v_ego().abs() < 0.1
            && !drive.get_enabled()
            && !drive.get_active()
            && !control.get_lat_active()
            && !control.get_long_active(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::car_capnp::car_state::GearShifter;

    fn packet(valid: bool, set: impl FnOnce(event::Builder<'_>)) -> Vec<u8> {
        let mut message = capnp::message::Builder::new_default();
        let mut e = message.init_root::<event::Builder<'_>>();
        e.set_log_mono_time(1_000_000_000);
        e.set_valid(valid);
        set(e);
        capnp::serialize::write_message_to_words(&message)
    }

    #[test]
    fn requires_park_and_fresh_inactive_control() {
        for fault in [
            "none",
            "gear",
            "speed",
            "standstill",
            "can",
            "enabled",
            "active",
            "lat",
            "long",
            "invalid",
            "missing",
        ] {
            let mut state = State::new(&SERVICES, Default::default()).unwrap();
            let mut messages = vec![
                packet(true, |e| {
                    let mut cs = e.init_car_state();
                    cs.set_gear_shifter(if fault == "gear" {
                        GearShifter::Drive
                    } else {
                        GearShifter::Park
                    });
                    cs.set_standstill(fault != "standstill");
                    cs.set_can_valid(fault != "can");
                    cs.set_v_ego(if fault == "speed" { 10.0 } else { 0.0 });
                }),
                packet(fault != "invalid", |e| {
                    let mut sd = e.init_selfdrive_state();
                    sd.set_enabled(fault == "enabled");
                    sd.set_active(fault == "active");
                }),
                packet(true, |e| {
                    let mut cc = e.init_car_control();
                    cc.set_lat_active(fault == "lat");
                    cc.set_long_active(fault == "long");
                }),
            ];
            if fault == "missing" {
                messages.pop();
            }
            state.update(1., &messages).unwrap();
            assert_eq!(
                parked_sample(&state, 1_000_000_000),
                Some(fault == "none"),
                "{fault}"
            );
            assert_eq!(parked_sample(&state, 999_999_999), Some(false));
            assert_eq!(parked_sample(&state, 1_100_000_001), Some(false));
        }
        assert!(boottime_ns() > 0);
    }
}
