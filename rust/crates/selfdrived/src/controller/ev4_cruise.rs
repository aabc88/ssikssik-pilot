//! EV4 ALT2: a remote or pedal request cannot itself grant cruise authority.
use super::{config::Config, views::Views, Error};
use crate::car_specific::{ButtonType, CarState, GearShifter};
use openpilot_cereal::{
    car_capnp::car_params::SafetyModel,
    log_capnp::{
        onroad_event::EventName as E,
        panda_state::{FaultStatus, FaultType as Fault},
    },
};
use openpilot_messaging::state::State;

// Same model-specific wire bit as card::brands::hyundai::flags::safety.
const CANFD_EV4_ALT2: u16 = 8192;
const EV4_BRAKE_RESUME: i16 = 32;
const EV4_GAS_RESUME: i16 = 128;
const BRAKE_RELEASE_REQUEST: i16 = 2;
const STOPPED_BRAKE_MIN_NS: u64 = 600_000_000;
const GAS_TAP_REQUEST: i16 = 3;
const GAS_TAP_MAX_NS: u64 = 400_000_000;

#[derive(Clone, Copy, Default)]
pub(super) struct CruiseFrame {
    pub enabled: bool,
    pub regen_braking: bool,
    pub can_timeout: bool,
    pub cancel_latched: bool,
    pub car_time: f64,
    pub now: f64,
}

struct BrakeHistory {
    last_ns: u64,
    // None marks a confirmed engagement on the immediately preceding frame.
    start_ns: Option<u64>,
}

struct StandstillBrakeHistory {
    last_ns: u64,
    start_ns: u64,
}

struct GasHistory {
    last_ns: u64,
    // None marks a clean disengaged neutral-gas sample on the immediately preceding frame.
    start_ns: Option<u64>,
}

#[derive(Clone, Copy)]
struct PandaStatus {
    stamp_ns: u64,
    allowed: bool,
}

pub(super) struct Ev4CruiseGate {
    index: usize,
    parameter: u16,
    experience: i16,
    last_inhibit: f64,
    pressed: Option<ButtonType>,
    brake_history: Option<BrakeHistory>,
    standstill_brake_history: Option<StandstillBrakeHistory>,
    standstill_brake_blocked: bool,
    gas_history: Option<GasHistory>,
    // A brake/gas-derived permission cannot authorize an unrelated automatic
    // request, even after invalidation. Only an accepted physical edge resets it.
    block_other_auto: bool,
}

impl Ev4CruiseGate {
    pub(super) fn new(config: &Config) -> Option<Self> {
        let (index, cfg) = config.safety.iter().enumerate().find(|(_, cfg)| {
            cfg.model == SafetyModel::HyundaiCanfd && cfg.parameter & CANFD_EV4_ALT2 != 0
        })?;
        Some(Self {
            index,
            parameter: cfg.parameter,
            experience: config.alternative_experience,
            last_inhibit: 0.,
            pressed: None,
            brake_history: None,
            standstill_brake_history: None,
            standstill_brake_blocked: false,
            gas_history: None,
            // Do not inherit a grant from an unobserved resume after restart.
            block_other_auto: config.alternative_experience
                & (EV4_BRAKE_RESUME | EV4_GAS_RESUME)
                != 0,
        })
    }

    pub(super) fn invalidate(&mut self, car_time: f64) {
        self.last_inhibit = car_time;
        self.pressed = None;
        self.brake_history = None;
        self.standstill_brake_history = None;
        self.standstill_brake_blocked = true;
        self.gas_history = None;
    }

    // The app may accept an existing brake-release edge only for the same
    // driving session. It never queues a request or grants Panda authority.
    fn brake_release(
        &mut self,
        cs: &CarState,
        frame: CruiseFrame,
        status: Option<PandaStatus>,
    ) -> bool {
        if self.experience & EV4_BRAKE_RESUME == 0 {
            return false;
        }
        if !cs.v_ego.is_finite()
            || frame.car_time <= 0.
            || !(0. ..0.12).contains(&(frame.now - frame.car_time))
        {
            self.invalidate(frame.car_time);
            return false;
        }
        let previous = self.brake_history.take();
        let previous_stopped = self.standstill_brake_history.take();
        let stopped_blocked = self.standstill_brake_blocked;
        if !cs.brake_pressed {
            self.standstill_brake_blocked = false;
        }
        let Some(panda) = status else {
            if cs.brake_pressed {
                self.standstill_brake_blocked = true;
            }
            return false;
        };
        if frame.can_timeout
            || frame.cancel_latched
            || frame.regen_braking
            || cs.gear_shifter != GearShifter::Drive
            || !cs.cruise_state.available
            || cs.brake_hold_active
            || cs.parking_brake
            || cs.gas_pressed
            || cs.button_enable
            || !cs.button_events.is_empty()
            || cs.door_open
            || cs.seatbelt_unlatched
            || cs.esp_active
            || cs.esp_disabled
            || cs.acc_faulted
            || cs.vehicle_sensors_invalid
            || cs.invalid_lkas_setting
            || cs.steer_fault_temporary
            || cs.steer_fault_permanent
            || cs.stock_aeb
            || cs.stock_fcw
        {
            if cs.brake_pressed {
                self.standstill_brake_blocked = true;
            }
            return false;
        }
        let last_ns = (frame.car_time * 1e9).round() as u64;
        if !cs.brake_pressed && cs.activate_cruise == 0 {
            if frame.enabled && panda.allowed && panda.stamp_ns as f64 * 1e-9 > self.last_inhibit {
                self.brake_history = Some(BrakeHistory {
                    last_ns,
                    start_ns: None,
                });
            }
            return false;
        }
        let engaged_resume = if let Some(previous) = previous {
            if (1..120_000_000).contains(&last_ns.saturating_sub(previous.last_ns)) {
                let start = previous.start_ns.unwrap_or(last_ns);
                let duration = last_ns - start;
                if cs.brake_pressed {
                    if cs.activate_cruise == 0 && duration < 60_000_000_000 {
                        self.brake_history = Some(BrakeHistory {
                            last_ns,
                            start_ns: Some(start),
                        });
                    } else {
                        self.standstill_brake_blocked = true;
                    }
                    return false;
                }
                // Consume the first release even when a different event suppresses
                // ButtonEnable. A later report cannot resurrect it.
                cs.activate_cruise == BRAKE_RELEASE_REQUEST
                    && !frame.enabled
                    && (200_000_000..60_000_000_000).contains(&duration)
                    && panda.stamp_ns > start
                    && !panda.allowed
                    && ((!cs.standstill && cs.v_ego > 0.3 && cs.soft_hold_active == 0)
                        || (cs.standstill && cs.soft_hold_active == 2))
            } else {
                if cs.brake_pressed {
                    self.standstill_brake_blocked = true;
                    return false;
                }
                false
            }
        } else {
            false
        };
        if cs.brake_pressed {
            if frame.enabled || panda.allowed || cs.activate_cruise != 0 {
                self.standstill_brake_blocked = true;
            } else if cs.standstill && !stopped_blocked {
                if let Some(prev) = previous_stopped {
                    if !(1..120_000_000).contains(&last_ns.saturating_sub(prev.last_ns))
                        || last_ns - prev.start_ns >= 60_000_000_000
                    {
                        self.standstill_brake_blocked = true;
                    } else {
                        self.standstill_brake_history = Some(StandstillBrakeHistory {
                            last_ns,
                            start_ns: prev.start_ns,
                        });
                    }
                } else {
                    self.standstill_brake_history = Some(StandstillBrakeHistory {
                        last_ns,
                        start_ns: last_ns,
                    });
                }
            }
            return false;
        }
        let stopped_resume = previous_stopped.is_some_and(|prev| {
            !stopped_blocked
                && (1..120_000_000).contains(&last_ns.saturating_sub(prev.last_ns))
                && (STOPPED_BRAKE_MIN_NS..60_000_000_000)
                    .contains(&last_ns.saturating_sub(prev.start_ns))
                && cs.activate_cruise == BRAKE_RELEASE_REQUEST
                && !frame.enabled
                && !panda.allowed
                && panda.stamp_ns > prev.start_ns
                && cs.standstill
                && cs.soft_hold_active == 2
        });
        engaged_resume || stopped_resume
    }

    fn gas_release(
        &mut self,
        cs: &CarState,
        frame: CruiseFrame,
        status: Option<PandaStatus>,
    ) -> bool {
        if self.experience & EV4_GAS_RESUME == 0 || self.experience & 1 == 0 {
            return false;
        }
        if !cs.v_ego.is_finite()
            || frame.car_time <= 0.
            || !(0. ..0.12).contains(&(frame.now - frame.car_time))
        {
            self.invalidate(frame.car_time);
            return false;
        }
        let previous = self.gas_history.take();
        let Some(panda) = status else {
            return false;
        };
        if frame.enabled
            || panda.allowed
            || panda.stamp_ns as f64 * 1e-9 <= self.last_inhibit
            || frame.can_timeout
            || frame.cancel_latched
            || frame.regen_braking
            || cs.gear_shifter != GearShifter::Drive
            || !cs.cruise_state.available
            || cs.standstill
            || cs.v_ego <= 0.3
            || cs.brake_pressed
            || cs.brake_hold_active
            || cs.parking_brake
            || cs.button_enable
            || !cs.button_events.is_empty()
            || cs.activate_cruise < 0
            || cs.door_open
            || cs.seatbelt_unlatched
            || cs.esp_active
            || cs.esp_disabled
            || cs.acc_faulted
            || cs.vehicle_sensors_invalid
            || cs.invalid_lkas_setting
            || cs.steer_fault_temporary
            || cs.steer_fault_permanent
            || cs.stock_aeb
            || cs.stock_fcw
        {
            return false;
        }
        let last_ns = (frame.car_time * 1e9).round() as u64;
        if cs.gas_pressed {
            if let Some(previous) = previous {
                if (1..120_000_000).contains(&last_ns.saturating_sub(previous.last_ns))
                    && cs.activate_cruise == 0
                {
                    let start = previous.start_ns.unwrap_or(last_ns);
                    if last_ns - start < GAS_TAP_MAX_NS {
                        self.gas_history = Some(GasHistory {
                            last_ns,
                            start_ns: Some(start),
                        });
                    }
                }
            }
            return false;
        }
        let resumed = previous.is_some_and(|previous| {
            previous.start_ns.is_some_and(|start| {
                (1..120_000_000).contains(&last_ns.saturating_sub(previous.last_ns))
                    && (1..GAS_TAP_MAX_NS).contains(&last_ns.saturating_sub(start))
                    && cs.activate_cruise == GAS_TAP_REQUEST
            })
        });
        if !resumed && cs.activate_cruise == 0 {
            self.gas_history = Some(GasHistory {
                last_ns,
                start_ns: None,
            });
        }
        resumed
    }

    pub(super) fn filter_events(
        &mut self,
        events: &mut Vec<E>,
        cs: &CarState,
        state: &State,
        frame: CruiseFrame,
    ) -> Result<(), Error> {
        let enable = events.contains(&E::ButtonEnable);
        let observe_brake = self.experience & EV4_BRAKE_RESUME != 0
            && (frame.enabled
                || self.brake_history.is_some()
                || self.standstill_brake_history.is_some()
                || (!self.standstill_brake_blocked && cs.brake_pressed && cs.standstill));
        let observe_gas = self.experience & EV4_GAS_RESUME != 0
            && self.experience & 1 != 0
            && (!frame.enabled || self.gas_history.is_some());
        let status = if enable || observe_brake || observe_gas {
            self.panda_status(state, frame.now)?
        } else {
            None
        };
        let resume = self.brake_release(cs, frame, status);
        let gas_resume = self.gas_release(cs, frame, status);
        let inhibit = cs.gear_shifter != GearShifter::Drive
            || cs.brake_pressed
            || (cs.gas_pressed && self.experience & 1 == 0)
            || frame.regen_braking
            || cs.activate_cruise < 0
            || cs.button_events.len() > 1
            || cs
                .button_events
                .iter()
                .any(|b| matches!(b.kind, ButtonType::Cancel | ButtonType::MainCruise));
        // A release+press in one sample is a switch without neutral.
        // Discard both the old press and the new, unarmed one.
        let mut manual = false;
        if inhibit {
            self.last_inhibit = frame.car_time;
            self.pressed = None;
        } else if let Some(button) = cs.button_events.first() {
            manual = cs.button_enable && !button.pressed && self.pressed == Some(button.kind);
            self.pressed = (button.pressed
                && matches!(
                    button.kind,
                    ButtonType::AccelCruise | ButtonType::DecelCruise
                ))
            .then_some(button.kind);
        }
        if !enable {
            return Ok(());
        }
        let granted = if cs.activate_cruise == BRAKE_RELEASE_REQUEST {
            resume
        } else if cs.activate_cruise == GAS_TAP_REQUEST {
            gas_resume
        } else {
            (manual || !self.block_other_auto) && self.authorized(status, manual)
        };
        if inhibit || (cs.button_enable && !manual) || !granted {
            // Keep the original CS as history so a later grant cannot replay this edge.
            events.retain(|e| *e != E::ButtonEnable);
        } else if resume || gas_resume {
            self.block_other_auto = true;
        } else if manual {
            self.block_other_auto = false;
        }
        Ok(())
    }

    fn authorized(&self, status: Option<PandaStatus>, manual: bool) -> bool {
        // The 10 Hz grant may lag a physical release. Always verify identity and health.
        status.is_some_and(|panda| {
            manual || (panda.stamp_ns as f64 * 1e-9 > self.last_inhibit && panda.allowed)
        })
    }

    fn panda_status(&self, state: &State, now: f64) -> Result<Option<PandaStatus>, Error> {
        let stamp_ns = state.topic("pandaStates")?.log_mono_time;
        let stamp = stamp_ns as f64 * 1e-9;
        if stamp <= 0.
            || !(0. ..=0.2).contains(&(now - stamp))
            || !state.all_checks(&["pandaStates"])?
        {
            return Ok(None);
        }
        let Some(panda) = (Views { state }).pandas()?.iter().nth(self.index) else {
            return Ok(None);
        };
        // CAN rate flags can outlive the fault. Check current bus state and
        // leave sustained-fault detection to the existing VehicleFaultMonitor.
        if panda.get_fault_status()? == FaultStatus::FaultPerm
            || panda.get_faults()?.iter().any(|f| {
                !matches!(
                    f,
                    Ok(Fault::InterruptRateCan1
                        | Fault::InterruptRateCan2
                        | Fault::InterruptRateCan3)
                )
            })
            || [
                panda.get_can_state0()?,
                panda.get_can_state1()?,
                panda.get_can_state2()?,
            ]
            .iter()
            .any(|bus| bus.get_bus_off() || bus.get_error_passive())
        {
            return Ok(None);
        }
        let valid = panda.get_safety_model()? == SafetyModel::HyundaiCanfd
            && panda.get_safety_param() == self.parameter
            && panda.get_alternative_experience() == self.experience
            && !panda.get_safety_rx_checks_invalid()
            && !panda.get_heartbeat_lost();
        Ok(valid.then_some(PandaStatus {
            stamp_ns,
            allowed: panda.get_controls_allowed(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{car_specific::Button, controller::car_frame::CarFrame};
    use openpilot_cereal::{car_capnp::car_params, log_capnp::event};
    use openpilot_messaging::state::Options;

    const PARAM: u16 = 189 | CANFD_EV4_ALT2;

    fn sample(now: f64) -> CruiseFrame {
        CruiseFrame {
            car_time: now,
            now,
            ..CruiseFrame::default()
        }
    }

    fn authorized(gate: &Ev4CruiseGate, state: &State, now: f64, manual: bool) -> bool {
        gate.authorized(gate.panda_status(state, now).unwrap(), manual)
    }

    fn gate(model: SafetyModel, param: u16) -> Option<Ev4CruiseGate> {
        gate_with_experience(model, param, 1)
    }

    fn gate_with_experience(
        model: SafetyModel,
        param: u16,
        experience: i16,
    ) -> Option<Ev4CruiseGate> {
        let mut cp = capnp::message::Builder::new_default();
        let mut params = cp.init_root::<car_params::Builder>();
        params.set_alternative_experience(experience);
        let mut config = params.init_safety_configs(1).get(0);
        config.set_safety_model(model);
        config.set_safety_param(param);
        Ev4CruiseGate::new(&Config::read(cp.get_root_as_reader().unwrap()).unwrap())
    }

    fn status(param: u16, allowed: bool, stamp: u64) -> State {
        status_with_bus(param, allowed, stamp, None)
    }

    fn status_with_bus(param: u16, allowed: bool, stamp: u64, passive: Option<bool>) -> State {
        report(param, allowed, stamp, passive, 1)
    }

    fn report(
        param: u16,
        allowed: bool,
        stamp: u64,
        passive: Option<bool>,
        experience: i16,
    ) -> State {
        let mut msg = capnp::message::Builder::new_default();
        let mut root = msg.init_root::<event::Builder>();
        root.set_valid(true);
        root.set_log_mono_time(stamp);
        let mut panda = root.init_panda_states(1).get(0);
        panda.set_safety_model(SafetyModel::HyundaiCanfd);
        panda.set_safety_param(param);
        panda.set_alternative_experience(experience);
        panda.set_controls_allowed(allowed);
        if let Some(passive) = passive {
            panda.set_fault_status(FaultStatus::FaultTemp);
            panda
                .reborrow()
                .init_faults(1)
                .set(0, Fault::InterruptRateCan1);
            panda
                .reborrow()
                .init_can_state0()
                .set_error_passive(passive);
        }
        let mut state = State::new(
            &["pandaStates"],
            Options {
                ignore_frequency: vec!["pandaStates".into()],
                ..Options::default()
            },
        )
        .unwrap();
        state
            .update(1.1, &[capnp::serialize::write_message_to_words(&msg)])
            .unwrap();
        state
    }

    #[test]
    fn ev4_latched_rate_flag_does_not_mask_live_errors() {
        let gate = gate(SafetyModel::HyundaiCanfd, PARAM).unwrap();
        for passive in [false, true] {
            let status = status_with_bus(PARAM, false, 1_000_000_000, Some(passive));
            assert_eq!(authorized(&gate, &status, 1.1, true), !passive);
        }
    }

    #[test]
    fn ev4_automatic_enable_needs_a_post_brake_grant_and_keeps_disables() {
        assert!(gate(SafetyModel::Hyundai, PARAM).is_none());
        assert!(gate(SafetyModel::HyundaiCanfd, 189).is_none());
        let mut gate = gate(SafetyModel::HyundaiCanfd, PARAM).unwrap();
        let mut cs = CarState::read(CarFrame::initial().unwrap().state().unwrap()).unwrap();
        cs.gear_shifter = GearShifter::Drive;
        let valid = status(PARAM, true, 1_000_000_000);
        assert!(authorized(&gate, &valid, 1.1, false));
        assert!(!authorized(&gate, &valid, 1.21, false));
        assert!(!authorized(&gate, &valid, 0.99, false));
        assert!(!authorized(
            &gate,
            &status(189, true, 1_000_000_000),
            1.1,
            false
        ));
        gate.pressed = Some(ButtonType::AccelCruise);
        gate.invalidate(1.01);
        assert!(gate.pressed.is_none());
        assert!(!authorized(&gate, &valid, 1.1, false));
        assert!(!authorized(
            &gate,
            &status(189, false, 1_050_000_000),
            1.1,
            true
        ));
        cs.brake_pressed = true;
        gate.filter_events(&mut vec![], &cs, &valid, sample(1.02))
            .unwrap();
        cs.brake_pressed = false;
        cs.activate_cruise = 1;
        let mut events = vec![
            E::ButtonEnable,
            E::ButtonCancel,
            E::PedalPressed,
            E::ControlsMismatch,
        ];
        gate.filter_events(&mut events, &cs, &valid, sample(1.1))
            .unwrap();
        assert_eq!(
            events,
            [E::ButtonCancel, E::PedalPressed, E::ControlsMismatch]
        );
        assert_eq!(cs.activate_cruise, 1);
        assert!(authorized(
            &gate,
            &status(PARAM, true, 1_050_000_000),
            1.1,
            false
        ));
    }

    #[test]
    fn ev4_only_physical_res_set_releases_can_precede_panda_status() {
        let mut gate = gate(SafetyModel::HyundaiCanfd, PARAM).unwrap();
        let mut cs = CarState::read(CarFrame::initial().unwrap().state().unwrap()).unwrap();
        cs.gear_shifter = GearShifter::Drive;
        let denied = status(PARAM, false, 1_000_000_000);
        for (kind, pressed, enabled, allowed) in [
            (ButtonType::AccelCruise, false, true, true),
            (ButtonType::DecelCruise, false, true, true),
            (ButtonType::AccelCruise, true, true, false),
            (ButtonType::DecelCruise, false, false, false),
            (ButtonType::GapAdjustCruise, false, true, false),
        ] {
            cs.button_enable = false;
            cs.button_events = vec![Button {
                kind,
                pressed: true,
            }];
            gate.filter_events(&mut vec![], &cs, &denied, sample(1.01))
                .unwrap();
            cs.button_events = vec![Button { kind, pressed }];
            cs.button_enable = enabled;
            let mut events = vec![E::ButtonEnable];
            gate.filter_events(&mut events, &cs, &denied, sample(1.1))
                .unwrap();
            assert_eq!(events.contains(&E::ButtonEnable), allowed);
        }
        cs.button_events = vec![Button {
            kind: ButtonType::AccelCruise,
            pressed: false,
        }];
        for (gear, brake, regen, gas, experience, allowed) in [
            (GearShifter::Reverse, false, false, false, 1, false),
            (GearShifter::Drive, true, false, false, 1, false),
            (GearShifter::Drive, false, true, false, 1, false),
            (GearShifter::Drive, false, false, true, 0, false),
            (GearShifter::Drive, false, false, true, 1, true),
        ] {
            gate.pressed = Some(ButtonType::AccelCruise);
            gate.experience = experience;
            cs.gear_shifter = gear;
            cs.brake_pressed = brake;
            cs.gas_pressed = gas;
            let mut events = vec![E::ButtonEnable];
            let mut frame = sample(1.1);
            frame.regen_braking = regen;
            gate.filter_events(&mut events, &cs, &denied, frame)
                .unwrap();
            assert_eq!(events.contains(&E::ButtonEnable), allowed);
        }
    }

    fn drive() -> CarState {
        let mut cs = CarState::read(CarFrame::initial().unwrap().state().unwrap()).unwrap();
        cs.gear_shifter = GearShifter::Drive;
        cs.cruise_state.available = true;
        cs.v_ego = 8.;
        cs
    }

    fn resume_gate() -> Ev4CruiseGate {
        gate_with_experience(SafetyModel::HyundaiCanfd, PARAM, 1 | EV4_BRAKE_RESUME).unwrap()
    }

    fn tick(gate: &mut Ev4CruiseGate, cs: &CarState, t: u64, on: bool, allowed: bool) -> bool {
        let mut frame = sample(t as f64 * 1e-9);
        frame.enabled = on;
        let state = report(PARAM, allowed, t, None, gate.experience);
        let mut events = if cs.activate_cruise > 0 {
            vec![E::ButtonEnable]
        } else {
            vec![]
        };
        gate.filter_events(&mut events, cs, &state, frame).unwrap();
        events.contains(&E::ButtonEnable)
    }

    #[test]
    fn brake_release_requires_a_live_confirmed_session_and_is_consumed_once() {
        for (prior, grant, enabled, standstill, hold, expected) in [
            (true, true, false, false, 0, true),
            (true, true, false, true, 2, true),
            (false, true, false, false, 0, false),
            (true, false, false, false, 0, false),
            (true, true, true, false, 0, false),
            (true, true, false, true, 0, false),
            (true, true, false, false, 2, false),
        ] {
            let mut gate = resume_gate();
            let mut cs = drive();
            tick(&mut gate, &cs, 1_000_000_000, prior, grant);
            cs.brake_pressed = true;
            tick(&mut gate, &cs, 1_010_000_000, true, true);
            tick(&mut gate, &cs, 1_110_000_000, false, false);
            cs.brake_pressed = false;
            cs.standstill = standstill;
            if standstill {
                cs.v_ego = 0.;
            }
            cs.soft_hold_active = hold;
            cs.activate_cruise = BRAKE_RELEASE_REQUEST;
            assert_eq!(
                tick(&mut gate, &cs, 1_210_000_000, enabled, false),
                expected
            );
            assert!(!tick(&mut gate, &cs, 1_220_000_000, false, true));
        }
    }

    #[test]
    fn restart_blocks_an_inherited_grant_for_automatic_requests() {
        let mut gate = resume_gate();
        let mut cs = drive();
        cs.activate_cruise = 1;
        assert!(!tick(&mut gate, &cs, 1_000_000_000, false, true));
    }

    #[test]
    fn a_resumed_session_cannot_grant_an_unrelated_automatic_request() {
        let mut gate = resume_gate();
        let mut cs = drive();
        for start in [1_000_000_000, 2_000_000_000] {
            cs.activate_cruise = 0;
            tick(&mut gate, &cs, start, true, true);
            cs.brake_pressed = true;
            tick(&mut gate, &cs, start + 10_000_000, true, true);
            tick(&mut gate, &cs, start + 110_000_000, false, false);
            cs.brake_pressed = false;
            cs.activate_cruise = BRAKE_RELEASE_REQUEST;
            assert!(tick(&mut gate, &cs, start + 210_000_000, false, false));
            assert!(gate.block_other_auto);
            cs.activate_cruise = 1;
            assert!(!tick(&mut gate, &cs, start + 220_000_000, false, true));
        }
        gate.invalidate(2.23);
        assert!(!tick(&mut gate, &cs, 2_240_000_000, false, true));
        cs.activate_cruise = 0;
        cs.button_events = vec![Button {
            kind: ButtonType::AccelCruise,
            pressed: true,
        }];
        tick(&mut gate, &cs, 2_250_000_000, false, false);
        assert!(gate.block_other_auto);
        cs.button_enable = true;
        cs.button_events[0].pressed = false;
        let mut events = vec![E::ButtonEnable];
        let status = report(PARAM, false, 2_260_000_000, None, gate.experience);
        gate.filter_events(&mut events, &cs, &status, sample(2.261))
            .unwrap();
        assert_eq!(events, [E::ButtonEnable]);
        assert!(!gate.block_other_auto);
        cs.button_enable = false;
        cs.button_events.clear();
        cs.activate_cruise = 1;
        assert!(tick(&mut gate, &cs, 2_270_000_000, false, true));
    }

    #[test]
    fn brake_release_cannot_fall_back_to_normal_automatic_authority() {
        for (experience, grant) in [(1, false), (1, true), (1 | EV4_BRAKE_RESUME, true)] {
            let mut gate =
                gate_with_experience(SafetyModel::HyundaiCanfd, PARAM, experience).unwrap();
            let mut cs = drive();
            tick(&mut gate, &cs, 1_000_000_000, true, true);
            cs.brake_pressed = true;
            tick(&mut gate, &cs, 1_010_000_000, false, false);
            tick(&mut gate, &cs, 1_110_000_000, false, false);
            cs.brake_pressed = false;
            cs.activate_cruise = BRAKE_RELEASE_REQUEST;
            assert!(!tick(&mut gate, &cs, 1_210_000_000, false, grant));
            cs.activate_cruise = 1;
            // No physical release was observed since boot. Only the legacy
            // configuration can use an inherited grant for a generic request.
            assert_eq!(
                tick(&mut gate, &cs, 1_220_000_000, false, true),
                experience & EV4_BRAKE_RESUME == 0
            );
        }
    }

    #[test]
    fn a_brake_interval_is_lost_on_any_interruption_or_suppressed_edge() {
        for fault in 0..25 {
            let mut gate = resume_gate();
            let mut cs = drive();
            tick(&mut gate, &cs, 1_000_000_000, true, true);
            cs.brake_pressed = true;
            tick(&mut gate, &cs, 1_010_000_000, false, true);
            let mut mid = cs.clone();
            let mut frame = sample(1.11);
            let mut status = report(PARAM, false, 1_100_000_000, None, gate.experience);
            match fault {
                0 => mid.gas_pressed = true,
                1 => mid.parking_brake = true,
                2 => mid.brake_hold_active = true,
                3 => mid.activate_cruise = -1,
                4 => mid.cruise_state.available = false,
                5 => mid.gear_shifter = GearShifter::Neutral,
                6 => mid.button_events.push(Button {
                    kind: ButtonType::AccelCruise,
                    pressed: true,
                }),
                7 => mid.esp_active = true,
                8 => frame.regen_braking = true,
                9 => frame.cancel_latched = true,
                10 => frame.can_timeout = true,
                11 => gate.invalidate(1.1),
                12 => frame = sample(1.13), // exactly 120 ms after brake onset
                13 => status = report(PARAM, false, 1_100_000_000, Some(true), gate.experience),
                14 => status = report(PARAM, false, 800_000_000, None, gate.experience),
                15 => status = report(PARAM, false, 1_100_000_000, None, 1),
                16 => mid.door_open = true,
                17 => mid.seatbelt_unlatched = true,
                18 => mid.steer_fault_temporary = true,
                19 => status = report(189, false, 1_100_000_000, None, gate.experience),
                20 => mid.activate_cruise = 1,
                21 => mid.v_ego = f64::NAN,
                22 => frame.now += 0.13,
                23 => frame.car_time = 1.01,
                _ => {
                    mid.brake_pressed = false;
                    mid.activate_cruise = BRAKE_RELEASE_REQUEST;
                }
            }
            let mut events = vec![E::WrongGear];
            gate.filter_events(&mut events, &mid, &status, frame)
                .unwrap();
            assert_eq!(events, [E::WrongGear]);
            cs.brake_pressed = false;
            cs.activate_cruise = BRAKE_RELEASE_REQUEST;
            assert!(
                !tick(&mut gate, &cs, 1_210_000_000, false, false),
                "case {fault}"
            );
        }
    }

    #[test]
    fn brake_release_uses_strict_time_speed_and_report_boundaries() {
        for (duration, speed, report_age, expected) in [
            (199_999_999, 5., 0, false),
            (200_000_000, 5., 0, true),
            (200_000_000, 0.3, 0, false),
            (200_000_000, 5., 200_000_000, false),
            (59_999_999_999, 5., 0, true),
            (60_000_000_000, 5., 0, false),
        ] {
            let mut gate = resume_gate();
            let mut cs = drive();
            cs.v_ego = speed;
            cs.activate_cruise = BRAKE_RELEASE_REQUEST;
            let start_ns = 1_000_000_000;
            let end = start_ns + duration;
            gate.brake_history = Some(BrakeHistory {
                last_ns: end - 10_000_000,
                start_ns: Some(start_ns),
            });
            let frame = sample(end as f64 * 1e-9);
            let status = PandaStatus {
                stamp_ns: end - report_age,
                allowed: false,
            };
            assert_eq!(gate.brake_release(&cs, frame, Some(status)), expected);
        }
    }

    #[test]
    fn stopped_brake_soft_hold_without_prior_cruise_accepts_once_and_respects_guards() {
        for moving_first in [false, true] {
            let mut gate = resume_gate();
            let mut cs = drive();
            cs.standstill = !moving_first;
            cs.v_ego = if moving_first { 5. } else { 0. };
            let mut t = 1_000_000_000;
            tick(&mut gate, &cs, t, false, false);
            cs.brake_pressed = true;
            if moving_first {
                for _ in 0..3 {
                    t += 50_000_000;
                    tick(&mut gate, &cs, t, false, false);
                }
            }
            cs.standstill = true;
            cs.v_ego = 0.;
            for _ in 0..13 {
                t += 50_000_000;
                tick(&mut gate, &cs, t, false, false);
            }
            cs.brake_pressed = false;
            cs.soft_hold_active = 2;
            cs.activate_cruise = BRAKE_RELEASE_REQUEST;
            assert!(
                tick(&mut gate, &cs, t + 50_000_000, false, false),
                "moving_first={moving_first}"
            );
            assert!(gate.block_other_auto);
            assert!(!tick(&mut gate, &cs, t + 60_000_000, false, true));
            cs.activate_cruise = 1;
            assert!(!tick(&mut gate, &cs, t + 70_000_000, false, true));
        }

        // Strict duration boundaries: 599 ms rejected, 600 ms accepted, 60 s rejected.
        for (duration_ns, standstill, hold, expected) in [
            (599_999_999, true, 2, false),
            (600_000_000, true, 2, true),
            (59_999_999_999, true, 2, true),
            (60_000_000_000, true, 2, false),
            (600_000_000, false, 2, false),
            (600_000_000, true, 0, false),
        ] {
            let mut gate = resume_gate();
            let mut cs = drive();
            cs.standstill = standstill;
            cs.v_ego = if standstill { 0. } else { 0.5 };
            cs.soft_hold_active = hold;
            cs.activate_cruise = BRAKE_RELEASE_REQUEST;
            let start_ns = 1_000_000_000;
            let end = start_ns + duration_ns;
            gate.standstill_brake_history = Some(StandstillBrakeHistory {
                last_ns: end - 10_000_000,
                start_ns,
            });
            let frame = sample(end as f64 * 1e-9);
            let status = PandaStatus {
                stamp_ns: end,
                allowed: false,
            };
            assert_eq!(gate.brake_release(&cs, frame, Some(status)), expected);
        }

        // Interruptions during stationary braking block re-arming for the entire brake press.
        for fault in 0..9 {
            let mut gate = resume_gate();
            let mut cs = drive();
            cs.standstill = true;
            cs.v_ego = 0.;
            cs.brake_pressed = true;
            let mut t = 1_000_000_000;
            tick(&mut gate, &cs, t, false, false);
            let mut mid = cs.clone();
            let mut frame = sample(1.05);
            let mut status = report(PARAM, false, 1_050_000_000, None, gate.experience);
            match fault {
                0 => mid.gas_pressed = true,
                1 => frame.cancel_latched = true,
                2 => mid.button_events.push(Button {
                    kind: ButtonType::AccelCruise,
                    pressed: true,
                }),
                3 => mid.gear_shifter = GearShifter::Reverse,
                4 => frame.regen_braking = true,
                5 => frame.enabled = true,
                6 => status = report(PARAM, true, 1_050_000_000, None, gate.experience),
                7 => status = report(PARAM, false, 800_000_000, None, gate.experience),
                _ => frame = sample(1.13), // 130 ms gap
            }
            gate.filter_events(&mut vec![], &mid, &status, frame)
                .unwrap();
            t = 1_150_000_000;
            for _ in 0..14 {
                t += 50_000_000;
                tick(&mut gate, &cs, t, false, false);
            }
            cs.brake_pressed = false;
            cs.soft_hold_active = 2;
            cs.activate_cruise = BRAKE_RELEASE_REQUEST;
            assert!(
                !tick(&mut gate, &cs, t + 50_000_000, false, false),
                "fault={fault}"
            );
        }
    }

    fn gas_resume_gate() -> Ev4CruiseGate {
        gate_with_experience(
            SafetyModel::HyundaiCanfd,
            PARAM,
            1 | EV4_BRAKE_RESUME | EV4_GAS_RESUME,
        )
        .unwrap()
    }

    #[test]
    fn gas_tap_release_accepts_short_moving_tap_once_even_within_one_panda_period() {
        let mut gate = gas_resume_gate();
        let mut cs = drive();
        // Arm at t=1.00, press at t=1.01..1.05, release at t=1.07 with unchanged 10 Hz panda stamp.
        let panda_state = report(PARAM, false, 1_000_000_000, None, gate.experience);
        gate.filter_events(&mut vec![], &cs, &panda_state, sample(1.00))
            .unwrap();
        cs.gas_pressed = true;
        gate.filter_events(&mut vec![], &cs, &panda_state, sample(1.01))
            .unwrap();
        gate.filter_events(&mut vec![], &cs, &panda_state, sample(1.05))
            .unwrap();
        cs.gas_pressed = false;
        cs.activate_cruise = GAS_TAP_REQUEST;
        let mut events = vec![E::ButtonEnable];
        gate.filter_events(&mut events, &cs, &panda_state, sample(1.07))
            .unwrap();
        assert_eq!(events, [E::ButtonEnable]);
        assert!(gate.block_other_auto);
        // One edge only; cannot replay or authorize generic activateCruise=1.
        assert!(!tick(&mut gate, &cs, 1_080_000_000, false, true));
        cs.activate_cruise = 1;
        assert!(!tick(&mut gate, &cs, 1_090_000_000, false, true));
    }

    #[test]
    fn gas_tap_requires_opt_in_strict_duration_and_clean_moving_state() {
        // Duration boundaries: 10 ms and 399 ms accepted; 400 ms rejected.
        for (experience, duration_ns, speed, standstill, expected) in [
            (1 | EV4_BRAKE_RESUME | EV4_GAS_RESUME, 10_000_000, 8., false, true),
            (1 | EV4_BRAKE_RESUME | EV4_GAS_RESUME, 399_999_999, 8., false, true),
            (1 | EV4_BRAKE_RESUME | EV4_GAS_RESUME, 400_000_000, 8., false, false),
            (1 | EV4_BRAKE_RESUME, 100_000_000, 8., false, false),
            (EV4_GAS_RESUME, 100_000_000, 8., false, false),
            (1 | EV4_GAS_RESUME, 100_000_000, 0.3, false, false),
            (1 | EV4_GAS_RESUME, 100_000_000, 0., true, false),
        ] {
            let mut gate =
                gate_with_experience(SafetyModel::HyundaiCanfd, PARAM, experience).unwrap();
            let mut cs = drive();
            cs.v_ego = speed;
            cs.standstill = standstill;
            cs.activate_cruise = GAS_TAP_REQUEST;
            let start_ns = 1_000_000_000;
            let end = start_ns + duration_ns;
            gate.gas_history = Some(GasHistory {
                last_ns: end - 10_000_000,
                start_ns: Some(start_ns),
            });
            let frame = sample(end as f64 * 1e-9);
            let status = PandaStatus {
                stamp_ns: end,
                allowed: false,
            };
            assert_eq!(
                gate.gas_release(&cs, frame, Some(status)),
                expected,
                "exp={experience} dur={duration_ns} v={speed} standstill={standstill}"
            );
        }

        // Interruptions during a gas tap discard the cycle.
        for fault in 0..10 {
            let mut gate = gas_resume_gate();
            let mut cs = drive();
            tick(&mut gate, &cs, 1_000_000_000, false, false);
            cs.gas_pressed = true;
            tick(&mut gate, &cs, 1_010_000_000, false, false);
            let mut mid = cs.clone();
            let mut frame = sample(1.06);
            let mut status = report(PARAM, false, 1_060_000_000, None, gate.experience);
            match fault {
                0 => mid.brake_pressed = true,
                1 => mid.gear_shifter = GearShifter::Reverse,
                2 => frame.cancel_latched = true,
                3 => frame.regen_braking = true,
                4 => frame.enabled = true,
                5 => status = report(PARAM, true, 1_060_000_000, None, gate.experience),
                6 => mid.v_ego = 0.2,
                7 => mid.standstill = true,
                8 => mid.button_events.push(Button {
                    kind: ButtonType::Cancel,
                    pressed: true,
                }),
                _ => frame = sample(1.13), // 120 ms gap
            }
            gate.filter_events(&mut vec![], &mid, &status, frame)
                .unwrap();
            cs.gas_pressed = false;
            cs.activate_cruise = GAS_TAP_REQUEST;
            assert!(
                !tick(&mut gate, &cs, 1_100_000_000, false, false),
                "fault={fault}"
            );
        }
    }
}
