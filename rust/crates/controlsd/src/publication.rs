use crate::{
    controller::{Command, Controls},
    inputs::Inputs,
    lateral::Log,
    longitudinal::State,
    parameters::Parameters,
    Error,
};
use capnp::{message::Builder, serialize};
use openpilot_cereal::{
    car_capnp::car_control::actuators::LongControlState,
    log_capnp::{controls_state, event},
};
use openpilot_control_policy::math::minimum;

pub fn state(state: State) -> LongControlState {
    match state {
        State::Off => LongControlState::Off,
        State::Pid => LongControlState::Pid,
        State::Stopping => LongControlState::Stopping,
        State::Starting => LongControlState::Starting,
    }
}
pub fn publish(
    controls: &mut Controls,
    input: &Inputs,
    command: &Command,
    params: &mut impl Parameters,
    mut clock: impl FnMut() -> u64,
) -> Result<[Vec<u8>; 2], Error> {
    let mut car = Builder::new_default();
    {
        let mut event = car.init_root::<event::Builder<'_>>();
        event.set_valid(input.car.can_valid && input.selfdrive.current);

        let mut cc = event.init_car_control();
        cc.set_enabled(command.enabled);
        cc.set_lat_active(command.lateral);
        cc.set_long_active(command.longitudinal);
        cc.set_left_blinker(command.left);
        cc.set_right_blinker(command.right);
        cc.set_assistant_lane_signal_id(command.assistant_id.as_str());
        write_actuators(
            controls.longitudinal.state,
            controls.longitudinal.smooth_lead,
            command,
            cc.reborrow().init_actuators(),
        );
        cc.set_current_curvature(controls.curvature as f32);
        if let Some(pose) = &controls.pose {
            let mut orientation = cc.reborrow().init_orientation_n_e_d(3);
            for (i, value) in pose.orientation.iter().enumerate() {
                orientation.set(i as u32, *value as f32);
            }
            let mut angular = cc.reborrow().init_angular_velocity(3);
            for (i, value) in pose.angular.iter().enumerate() {
                angular.set(i as u32, *value as f32);
            }
        }
        let desired = if input.carrot_fresh {
            minimum(input.car.cluster, input.carrot.desired)
        } else {
            input.car.cluster
        };
        let mut speed = desired * (1. / 3.6);
        {
            let mut cruise = cc.reborrow().init_cruise_control();
            cruise.set_override(
                command.enabled && !command.longitudinal && controls.config.openpilot_long,
            );
            cruise.set_cancel(
                input.car.cruise_enabled && (!command.enabled || !controls.config.pcm_cruise),
            );
            if let Some(last) = input.longitudinal.speeds.last() {
                cruise.set_resume(command.enabled && input.car.cruise_standstill && *last > 0.1);
                speed = last
                    / if input.car.cluster_ratio > 0.5 {
                        input.car.cluster_ratio
                    } else {
                        1.
                    };
            }
        }
        crate::hud::write(
            controls,
            input,
            command,
            params,
            cc.init_hud_control(),
            desired,
            speed,
        )?;
    }
    controls.feedback(input, command);
    let mut message = Builder::new_default();
    {
        let mut event = message.init_root::<event::Builder<'_>>();
        event.set_valid(input.car.can_valid);
        event.set_log_mono_time(clock());
        let mut cs = event.init_controls_state();
        cs.set_parallax_steering_active(controls.parallax_lat_active);
        cs.set_clamp_steer_active(clamp_steer_active(
            controls.ev4_path.alert,
            command.lateral,
            controls.config.meb(),
            controls.lane_lines,
            controls.parallax_lat_active,
        ));
        cs.set_curvature(controls.curvature as f32);
        write_input_times(
            cs.reborrow(),
            input,
            controls.config.fingerprint == "KIA_EV4",
            if command.lateral {
                controls.ev4_path.cycle_clamp
            } else {
                None
            },
        );
        cs.set_desired_curvature(controls.desired as f32);
        cs.set_desired_curvature_target(controls.target as f32);
        cs.set_long_control_state(state(controls.longitudinal.state));
        cs.set_up_accel_cmd(controls.longitudinal.pid.p as f32);
        cs.set_ui_accel_cmd(controls.longitudinal.pid.i as f32);
        cs.set_uf_accel_cmd(controls.longitudinal.pid.f as f32);
        write_monitoring_decel(input, cs.reborrow());
        cs.set_active_lane_line(controls.lane_lines);
        lateral(controls, &command.log, cs.init_lateral_control_state());
    }
    car.get_root::<event::Builder<'_>>()?
        .set_log_mono_time(clock());
    Ok([
        serialize::write_message_to_words(&message),
        serialize::write_message_to_words(&car),
    ])
}
fn write_actuators(
    long_state: State,
    smooth_lead: bool,
    command: &Command,
    mut actuators: openpilot_cereal::car_capnp::car_control::actuators::Builder<'_>,
) {
    actuators.set_long_control_state(state(long_state));
    actuators.set_smooth_lead_stop(smooth_lead && command.longitudinal);
    actuators.set_parallax_active(command.parallax_active);
    actuators.set_accel(command.accel);
    actuators.set_a_target(command.target);
    actuators.set_jerk(command.jerk);
    actuators.set_curvature(command.curvature);
    actuators.set_torque(command.torque);
    actuators.set_steering_angle_deg(command.angle);
}
fn clamp_steer_active(
    alert: bool,
    lateral: bool,
    meb: bool,
    lane_lines: bool,
    parallax_lat_active: bool,
) -> bool {
    alert && lateral && !meb && !lane_lines && !parallax_lat_active
}
fn write_input_times(
    mut cs: controls_state::Builder<'_>,
    input: &Inputs,
    ev4: bool,
    clamp: Option<f64>,
) {
    cs.set_longitudinal_plan_mono_time(input.long_time);
    cs.set_lateral_plan_mono_time(input.model_time);
    if ev4 {
        let mut times = cs.reborrow().init_ev4_inputs();
        times.set_car_state(input.times.car);
        times.set_live_parameters(input.times.live);
        times.set_carrot_man(input.times.nav);
        times.set_radar_state(input.times.radar);
        times.set_lateral_plan(input.times.lateral);
        times.set_selfdrive_state(input.times.selfdrive);
        times.set_onroad_events(input.times.events);
        times.set_evaluation((input.now * 1e9).round() as u64);
        if let Some(t) = clamp.filter(|&t| t.is_finite() && t >= input.now) {
            times.set_clamp((t * 1e9).round() as u64);
        }
    }
}
fn write_monitoring_decel(input: &Inputs, mut state: controls_state::Builder<'_>) {
    state.set_force_decel(
        (!input.monitoring_disabled && input.distracted) || input.selfdrive.soft_disabling,
    );
}

fn lateral(
    controls: &Controls,
    log: &Log,
    builder: controls_state::lateral_control_state::Builder<'_>,
) {
    if controls.config.angle {
        let mut out = builder.init_angle_state();
        out.set_active(log.active);
        out.set_steering_angle_deg(log.angle as f32);
        out.set_steering_angle_desired_deg(log.desired as f32);
        out.set_saturated(log.saturated);
    } else if controls.lateral.torque.is_some() {
        let mut out = builder.init_torque_state();
        out.set_active(log.active);
        out.set_error(log.error as f32);
        out.set_p(log.p as f32);
        out.set_i(log.i as f32);
        out.set_d(log.d as f32);
        out.set_f(log.f as f32);
        out.set_output(log.output as f32);
        out.set_actual_lateral_accel(log.actual_accel as f32);
        out.set_desired_lateral_accel(log.desired_accel as f32);
        out.set_saturated(log.saturated);
    } else {
        let mut out = builder.init_pid_state();
        out.set_active(log.active);
        out.set_steering_angle_deg(log.angle as f32);
        out.set_steering_rate_deg(log.rate as f32);
        out.set_steering_angle_desired_deg(log.desired as f32);
        out.set_angle_error(log.error as f32);
        out.set_p(log.p as f32);
        out.set_i(log.i as f32);
        out.set_f(log.f as f32);
        out.set_output(log.output as f32);
        out.set_saturated(log.saturated);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ev4_records_selected_publications_and_distinguishes_evaluation_from_clamp() {
        let input = Inputs {
            times: crate::inputs::InputTimes {
                car: 101,
                live: 102,
                nav: 103,
                radar: 104,
                lateral: 105,
                selfdrive: 106,
                events: 107,
            },
            model_time: 108,
            long_time: 109,
            now: 1.000_000_021,
            ..Inputs::default()
        };
        for (ev4, clamp, expected) in [
            (false, None, 0),
            (true, None, 0),
            (true, Some(1.0), 0),
            (true, Some(input.now), 1_000_000_021),
            (true, Some(1.000_000_044), 1_000_000_044),
        ] {
            let mut message = Builder::new_default();
            let mut event = message.init_root::<event::Builder>();
            event.set_log_mono_time(1_000_000_099);
            write_input_times(event.init_controls_state(), &input, ev4, clamp);
            let bytes = serialize::write_message_to_words(&message);
            let reader = serialize::read_message(bytes.as_slice(), Default::default()).unwrap();
            let event::ControlsState(state) =
                reader.get_root::<event::Reader>().unwrap().which().unwrap()
            else {
                unreachable!()
            };
            let state = state.unwrap();
            assert_eq!(state.get_lateral_plan_mono_time(), 108);
            assert_eq!(state.get_longitudinal_plan_mono_time(), 109);
            assert_eq!(state.has_ev4_inputs(), ev4);
            if ev4 {
                let t = state.get_ev4_inputs().unwrap();
                assert_eq!(
                    [
                        t.get_car_state(),
                        t.get_live_parameters(),
                        t.get_carrot_man(),
                        t.get_radar_state(),
                        t.get_lateral_plan(),
                        t.get_selfdrive_state(),
                        t.get_onroad_events()
                    ],
                    [101, 102, 103, 104, 105, 106, 107]
                );
                assert_eq!(t.get_evaluation(), 1_000_000_021);
                assert_eq!(t.get_clamp(), expected);
            }
        }
    }

    #[test]
    fn monitoring_force_decel_packet_respects_published_disable_and_soft_disabling() {
        for disabled in [false, true] {
            for distracted in [false, true] {
                for soft in [false, true] {
                    let input = Inputs {
                        monitoring_disabled: disabled,
                        distracted,
                        selfdrive: crate::inputs::Selfdrive {
                            soft_disabling: soft,
                            ..Default::default()
                        },
                        ..Inputs::default()
                    };
                    let mut message = Builder::new_default();
                    let event = message.init_root::<event::Builder>();
                    write_monitoring_decel(&input, event.init_controls_state());
                    let bytes = serialize::write_message_to_words(&message);
                    let reader =
                        serialize::read_message(bytes.as_slice(), Default::default()).unwrap();
                    let event = reader.get_root::<event::Reader>().unwrap();
                    let event::ControlsState(state) = event.which().unwrap() else {
                        panic!("wrong event")
                    };
                    assert_eq!(
                        state.unwrap().get_force_decel(),
                        (!disabled && distracted) || soft
                    );
                }
            }
        }
    }

    #[test]
    fn actuators_publish_parallax_active_and_clamp_alert_yields_to_mode2() {
        for active in [false, true] {
            let command = Command {
                enabled: true,
                lateral: true,
                longitudinal: true,
                parallax_active: active,
                left: false,
                right: false,
                assistant_id: String::new(),
                accel: -0.5,
                target: -0.6,
                jerk: 0.1,
                curvature: 0.002,
                torque: 0.1,
                angle: 1.5,
                log: Log::default(),
                errors: Vec::new(),
            };
            let mut message = Builder::new_default();
            let event = message.init_root::<event::Builder>();
            let mut cc = event.init_car_control();
            write_actuators(State::Pid, false, &command, cc.reborrow().init_actuators());
            let bytes = serialize::write_message_to_words(&message);
            let reader = serialize::read_message(bytes.as_slice(), Default::default()).unwrap();
            let event::CarControl(cc) = reader.get_root::<event::Reader>().unwrap().which().unwrap()
            else {
                panic!("wrong event")
            };
            let actuators = cc.unwrap().get_actuators().unwrap();
            assert_eq!(actuators.get_parallax_active(), active);
        }
        assert!(clamp_steer_active(true, true, false, false, false));
        assert!(!clamp_steer_active(true, true, false, false, true));
        assert!(!clamp_steer_active(true, true, true, false, false));
        assert!(!clamp_steer_active(true, false, false, false, false));
    }
}
