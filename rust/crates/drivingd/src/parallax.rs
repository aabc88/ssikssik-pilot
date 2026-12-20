//! Per-frame Parallax selection matching `openpilot/selfdrive/modeld/parallax/policy.py`.
//! Missing, late, or ineligible predictions always leave the stock action intact.
use crate::bus;
use openpilot_cereal::car_capnp::car_state;
use openpilot_jetlink::parallax::{encode_motion_with_blindspots, HORN_T, MOTION_FLOATS};
use openpilot_messaging::state::State;
use openpilot_modeld::action::Action;

pub const FRAME_BUDGET: f64 = 0.050;
pub const FRESHNESS_LIMIT: f64 = 0.15;
pub const SOF_SKEW_LIMIT_NS: u64 = 10_000_000;

#[derive(Clone, Copy, Debug)]
pub struct FrameMeta {
    pub frame_id: u32,
    pub timestamp_eof: u64,
    pub main_sof: u64,
    pub extra_sof: u64,
}

pub struct PublishContext<'a> {
    pub mode: i32,
    pub state: &'a State,
    pub car: car_state::Reader<'a>,
    pub frame: FrameMeta,
    pub calibrated: bool,
    pub started: f64,
}

fn engaged(mode: i32, car: car_state::Reader<'_>) -> bool {
    let selected = if mode == 3 {
        matches!(car.get_parallax_auto_state(), 1 | 3 | 4 | 5)
    } else {
        car.get_carrot_cruise() > 0
    };
    selected
        && !car.get_gas_pressed()
        && !car.get_brake_pressed()
        && car.get_soft_hold_active() == 0
}

fn motion_speed(car: car_state::Reader<'_>) -> Option<f32> {
    if car.get_gear_shifter() != Ok(car_state::GearShifter::Drive) {
        return None;
    }
    let speed = car.get_v_ego();
    if (-0.002..0.0).contains(&speed) && car.get_standstill() && car.get_v_ego_raw() == 0.0 {
        return Some(0.0);
    }
    (speed.is_finite() && speed >= 0.0).then_some(speed)
}

fn wire_mode(mode: i32, car: car_state::Reader<'_>) -> u8 {
    if mode == 3 && matches!(car.get_parallax_auto_state(), 4 | 5) {
        1
    } else {
        mode.min(2) as u8
    }
}

pub fn valid_motion(
    mode: i32,
    state: &State,
    car: car_state::Reader<'_>,
    frame: FrameMeta,
    calibrated: bool,
    now: f64,
) -> Option<(f32, f32)> {
    if !matches!(mode, 1..=3) || !calibrated {
        return None;
    }
    if !state
        .topic("liveCalibration")
        .is_ok_and(|t| t.valid && t.alive)
    {
        return None;
    }
    for key in ["carState", "controlsState"] {
        let fresh = state.topic(key).is_ok_and(|t| {
            t.valid && t.alive && (0.0..FRESHNESS_LIMIT).contains(&(now - t.receive_time))
        });
        if !fresh {
            return None;
        }
    }
    let camera_age = now - (frame.timestamp_eof as f64) * 1e-9;
    if !(0.0..FRESHNESS_LIMIT).contains(&camera_age)
        || frame.main_sof.abs_diff(frame.extra_sof) > SOF_SKEW_LIMIT_NS
    {
        return None;
    }
    let curvature = bus::controls_curvature(state).filter(|v| v.is_finite())?;
    Some((motion_speed(car)?, curvature))
}

#[must_use]
pub fn eligible(
    mode: i32,
    state: &State,
    car: car_state::Reader<'_>,
    frame: FrameMeta,
    calibrated: bool,
    now: f64,
) -> bool {
    engaged(mode, car) && valid_motion(mode, state, car, frame, calibrated, now).is_some()
}

#[must_use]
pub fn request(
    mode: i32,
    state: &State,
    car: car_state::Reader<'_>,
    frame: FrameMeta,
    calibrated: bool,
    now: f64,
) -> Option<[f32; MOTION_FLOATS]> {
    let (speed, curvature) = valid_motion(mode, state, car, frame, calibrated, now)?;
    Some(encode_motion_with_blindspots(
        if engaged(mode, car) {
            wire_mode(mode, car)
        } else {
            0
        },
        speed,
        curvature,
        car.get_left_blinker(),
        car.get_right_blinker(),
        frame.frame_id,
        frame.timestamp_eof,
        [car.get_left_blindspot(), car.get_right_blindspot()],
    ))
}

pub fn publish(result: Option<[f32; 4]>, action: &mut Action, ctx: &PublishContext<'_>, now: f64) {
    let Some([actual, accel, curvature, stop]) = result else {
        return;
    };
    let elapsed = now - ctx.started;
    if !(0.0..FRAME_BUDGET).contains(&elapsed)
        || !eligible(ctx.mode, ctx.state, ctx.car, ctx.frame, ctx.calibrated, now)
    {
        return;
    }
    if actual != f32::from(wire_mode(ctx.mode, ctx.car))
        || !(-3.5..=2.0).contains(&accel)
        || !curvature.is_finite()
        || (stop != 0.0 && stop != 1.0)
        || (actual == 1.0 && curvature != 0.0)
    {
        return;
    }
    action.parallax_acceleration = f64::from(accel);
    action.parallax_section = if ctx.mode == 3 {
        ctx.car.get_parallax_auto_state()
    } else {
        0
    };
    action.parallax_should_stop = stop != 0.0 && !(ctx.mode == 3 && actual == 1.0);
    if actual == 2.0 {
        action.parallax_curvature = f64::from(curvature);
    }
    action.parallax_mode = ctx.mode as u8;
}

pub fn publish_horn(
    model: openpilot_cereal::log_capnp::model_data_v2::Builder<'_>,
    values: &[f32; 6],
) -> capnp::Result<()> {
    if values.iter().all(|v| (0.0..=1.0).contains(v)) {
        let mut requests = model.init_model_requests();
        requests.set_t(&HORN_T[..])?;
        requests.set_horn_probs(&values[..])?;
    }
    Ok(())
}

/// Publish display-only fields independently from the stock plan, lines, and leads.
pub fn publish_scene(
    model: openpilot_cereal::log_capnp::model_data_v2::Builder<'_>,
    values: &[f32; openpilot_jetlink::parallax::SCENE_SIZE],
) -> capnp::Result<()> {
    if !values.iter().all(|v| v.is_finite())
        || !values[..5].windows(2).all(|w| w[0] < w[1])
        || !values[45..49]
            .iter()
            .chain(&values[69..72])
            .all(|p| (0.0..=1.0).contains(p))
        || values[25..45]
            .iter()
            .chain(&values[59..69])
            .any(|&v| v < 0.)
    {
        return Ok(());
    }
    let mut scene = model.init_parallax_scene();
    scene.set_x(&values[..5])?;
    scene.set_lane_lines_y(&values[5..25])?;
    scene.set_lane_line_stds(&values[25..45])?;
    scene.set_lane_line_probs(&values[45..49])?;
    scene.set_road_edges_y(&values[49..59])?;
    scene.set_road_edge_stds(&values[59..69])?;
    let mut leads = scene.init_leads(3);
    for i in 0..3 {
        let mut lead = leads.reborrow().get(i as u32);
        lead.set_prob(values[69 + i]);
        lead.set_t(&[0., 2., 4., 6., 8., 10.][..])?;
        let column =
            |j: usize| -> [f32; 6] { std::array::from_fn(|t| values[72 + 24 * i + 4 * t + j]) };
        lead.set_x(&column(0)[..])?;
        lead.set_y(&column(1)[..])?;
        lead.set_v(&column(2)[..])?;
        lead.set_a(&column(3)[..])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::log_capnp::event;
    use openpilot_jetlink::parallax::encode_motion;
    use openpilot_messaging::state::Options;

    #[test]
    fn horn_prediction_is_optional_and_display_only() {
        use openpilot_cereal::log_capnp::model_data_v2;
        let mut msg = capnp::message::Builder::new_default();
        let mut model = msg.init_root::<model_data_v2::Builder>();
        for bad in [f32::NAN, -0.1, 1.01] {
            publish_horn(model.reborrow(), &[bad; 6]).unwrap();
            assert!(!model.has_model_requests());
        }
        publish_horn(model.reborrow(), &[0., 0.25, 0.5, 0.6, 0.7, 1.]).unwrap();
        assert!(!model.has_action());
        let requests = model.into_reader().get_model_requests().unwrap();
        assert_eq!(requests.get_t().unwrap().get(5), 10.);
        assert_eq!(requests.get_horn_probs().unwrap().get(2), 0.5);
        assert!(!requests.has_left_blinker_probs());
    }

    #[test]
    fn scene_geometry_is_validated_and_leads_are_transposed() {
        use openpilot_cereal::log_capnp::model_data_v2;
        let mut values = [0.; 144];
        values[..5].copy_from_slice(&[0., 6.75, 18.75, 36.75, 60.75]);
        values[71] = 0.76;
        values[142] = 18.5;
        let mut msg = capnp::message::Builder::new_default();
        let mut model = msg.init_root::<model_data_v2::Builder>();
        for (i, invalid) in [
            (1, 0.),
            (45, -0.1),
            (69, 1.1),
            (34, -1.),
            (60, -1.),
            (133, f32::NAN),
        ] {
            let mut bad = values;
            bad[i] = invalid;
            publish_scene(model.reborrow(), &bad).unwrap();
            assert!(!model.has_parallax_scene());
        }
        publish_scene(model.reborrow(), &values).unwrap();
        let scene = model.into_reader().get_parallax_scene().unwrap();
        assert_eq!(scene.get_x().unwrap().get(4), 60.75);
        let lead = scene.get_leads().unwrap().get(2);
        assert_eq!(lead.get_prob(), 0.76);
        assert_eq!(lead.get_t().unwrap().get(5), 10.);
        assert_eq!(lead.get_v().unwrap().get(5), 18.5);
    }

    fn make_car_state(
        carrot_cruise: i16,
        v_ego: f32,
        gas: bool,
        brake: bool,
        soft_hold: i16,
        left: bool,
        right: bool,
    ) -> capnp::message::Builder<capnp::message::HeapAllocator> {
        let mut msg = capnp::message::Builder::new_default();
        let mut ev = msg.init_root::<event::Builder<'_>>();
        ev.set_valid(true);
        ev.set_log_mono_time(20_000_000_000);
        let mut cs = ev.init_car_state();
        cs.set_gear_shifter(car_state::GearShifter::Drive);
        cs.set_carrot_cruise(carrot_cruise);
        cs.set_v_ego(v_ego);
        cs.set_gas_pressed(gas);
        cs.set_brake_pressed(brake);
        cs.set_soft_hold_active(soft_hold);
        cs.set_left_blinker(left);
        cs.set_right_blinker(right);
        msg
    }

    fn make_controls_state(curvature: f32) -> Vec<u8> {
        let mut msg = capnp::message::Builder::new_default();
        let mut ev = msg.init_root::<event::Builder<'_>>();
        ev.set_valid(true);
        ev.set_log_mono_time(20_000_000_000);
        ev.init_controls_state().set_curvature(curvature);
        capnp::serialize::write_message_to_words(&msg)
    }

    fn make_live_calib(valid: bool) -> Vec<u8> {
        let mut msg = capnp::message::Builder::new_default();
        let mut ev = msg.init_root::<event::Builder<'_>>();
        ev.set_valid(valid);
        ev.set_log_mono_time(20_000_000_000);
        let _ = ev.init_live_calibration();
        capnp::serialize::write_message_to_words(&msg)
    }

    fn make_state(now: f64, cs_bytes: Vec<u8>, curvature: f32, calib_valid: bool) -> State {
        let mut state = State::new(
            &["carState", "controlsState", "liveCalibration"],
            Options::default(),
        )
        .unwrap();
        state
            .update(
                now,
                &[
                    cs_bytes,
                    make_controls_state(curvature),
                    make_live_calib(calib_valid),
                ],
            )
            .unwrap();
        state
    }

    #[test]
    fn modes_and_stock_action_preservation() {
        let now = 20.0;
        let car_msg = make_car_state(1, 13.0, false, false, 0, true, false);
        let car_bytes = capnp::serialize::write_message_to_words(&car_msg);
        let state = make_state(now, car_bytes, 0.002, true);
        let event::CarState(car_res) = car_msg
            .get_root_as_reader::<event::Reader<'_>>()
            .unwrap()
            .which()
            .unwrap()
        else {
            panic!("carState");
        };
        let car = car_res.unwrap();
        let frame = FrameMeta {
            frame_id: 31,
            timestamp_eof: 19_950_000_000,
            main_sof: 19_930_000_000,
            extra_sof: 19_930_000_000,
        };

        assert!(request(0, &state, car, frame, true, now).is_none());
        assert_eq!(request(3, &state, car, frame, true, now).unwrap()[0], 0.);
        let mut msg = capnp::message::Builder::new_default();
        let mut selected = msg.init_root::<car_state::Builder>();
        selected.set_gear_shifter(car_state::GearShifter::Drive);
        selected.set_v_ego(13.);
        selected.set_parallax_auto_state(1);
        let selected = selected.into_reader();
        assert_eq!(
            request(3, &state, selected, frame, true, now).unwrap()[0],
            2.
        );
        let ctx3 = PublishContext {
            mode: 3,
            state: &state,
            car: selected,
            frame,
            calibrated: true,
            started: 19.965,
        };
        let mut auto = Action::default();
        publish(Some([3., -0.4, 0.003, 0.]), &mut auto, &ctx3, now);
        assert_eq!(auto.parallax_mode, 0);
        publish(Some([2., -0.4, 0.003, 0.]), &mut auto, &ctx3, now);
        assert_eq!(auto.parallax_mode, 3);
        assert_eq!(auto.parallax_curvature, f64::from(0.003f32));
        assert_eq!(auto.parallax_section, 1);
        for (section, wire) in [(2, 0.), (3, 2.), (4, 1.), (5, 1.), (6, 0.)] {
            let mut msg = capnp::message::Builder::new_default();
            let mut selected = msg.init_root::<car_state::Builder>();
            selected.set_gear_shifter(car_state::GearShifter::Drive);
            selected.set_v_ego(13.);
            selected.set_parallax_auto_state(section);
            let selected = selected.into_reader();
            let context = PublishContext {
                car: selected,
                ..ctx3
            };
            assert_eq!(
                request(3, &state, selected, frame, true, now).unwrap()[0],
                wire
            );
            let mut auto = Action::default();
            publish(Some([2., -0.4, 0.003, 1.]), &mut auto, &context, now);
            assert_eq!(auto.parallax_mode, if section == 3 { 3 } else { 0 });
            if wire == 1. {
                publish(Some([1., -0.4, 0.003, 1.]), &mut auto, &context, now);
                assert_eq!(auto.parallax_mode, 0);
                publish(Some([1., -0.4, 0., 1.]), &mut auto, &context, now);
                assert_eq!(auto.parallax_mode, 3);
                assert_eq!(auto.parallax_curvature, 0.);
                assert!(!auto.parallax_should_stop);
            }
            assert_eq!(auto.parallax_section, if wire > 0. { section } else { 0 });
        }
        let req2 = request(2, &state, car, frame, true, now).unwrap();
        assert_eq!(req2[0], 2.0);
        assert_eq!(req2[1], 13.0);
        assert_eq!(req2[2], 0.002);
        assert_eq!(req2[3], 1.0); // left blinker

        // Mode 2 publishes accel, curvature, stop while leaving stock fields untouched.
        let mut action = Action {
            desired_curvature: 0.001,
            desired_acceleration: 0.5,
            should_stop: false,
            desired_velocity: 14.0,
            ..Action::default()
        };
        let ctx2 = PublishContext {
            mode: 2,
            state: &state,
            car,
            frame,
            calibrated: true,
            started: 19.965,
        };
        publish(Some([2.0, -0.4, 0.003, 0.0]), &mut action, &ctx2, now);
        assert_eq!(action.desired_acceleration, 0.5);
        assert_eq!(action.desired_curvature, 0.001);
        assert_eq!(action.desired_velocity, 14.0);
        assert_eq!(action.parallax_mode, 2);
        assert!((action.parallax_acceleration - (-0.4)).abs() < 1e-6);
        assert!((action.parallax_curvature - 0.003).abs() < 1e-6);
        assert!(!action.parallax_should_stop);

        // Mode 1 rejects non-zero curvature and accepts zero curvature.
        let mut a1_bad = Action::default();
        let ctx1 = PublishContext { mode: 1, ..ctx2 };
        publish(Some([1.0, -0.4, 0.001, 0.0]), &mut a1_bad, &ctx1, now);
        assert_eq!(a1_bad.parallax_mode, 0);

        let mut a1_ok = Action::default();
        publish(Some([1.0, -0.4, 0.0, 1.0]), &mut a1_ok, &ctx1, now);
        assert_eq!(a1_ok.parallax_mode, 1);
        assert!((a1_ok.parallax_acceleration - (-0.4)).abs() < 1e-6);
        assert_eq!(a1_ok.parallax_curvature, 0.0);
        assert!(a1_ok.parallax_should_stop);
    }

    #[test]
    fn filtered_residue_only_at_standstill_in_drive_with_stationary_wheels() {
        use car_state::GearShifter::{Drive, Park, Reverse};
        for (gear, speed, raw, stopped, expected) in [
            (Drive, -0.002, 0.0, true, Some(0.0)),
            (Drive, -0.0021, 0.0, true, None),
            (Drive, -0.001, 0.01, true, None),
            (Drive, -0.001, 0.0, false, None),
            (Reverse, -0.001, 0.0, true, None),
            (Reverse, 0.0, 0.0, true, None),
            (Park, 0.0, 0.0, true, None),
            (Drive, f32::NAN, 0.0, true, None),
            (Drive, 1.0, 1.0, false, Some(1.0)),
        ] {
            let mut msg = capnp::message::Builder::new_default();
            let mut car = msg.init_root::<car_state::Builder>();
            car.set_gear_shifter(gear);
            car.set_v_ego(speed);
            car.set_v_ego_raw(raw);
            car.set_standstill(stopped);
            assert_eq!(motion_speed(car.into_reader()), expected);
        }
    }

    #[test]
    fn invalid_commands_block_publish_and_only_fresh_passive_input_keeps_history() {
        for fault in [
            "skew",
            "calibration",
            "budget",
            "deadline",
            "stale_state",
            "pedal",
            "gas",
            "lost",
            "cruise_off",
            "bad_row",
            "soft_hold",
            "nan_curv",
        ] {
            let tick_now = 20.0;
            let publish_now = if fault == "deadline" { 20.16 } else { 20.0 };
            let car_msg = make_car_state(
                if fault == "cruise_off" { 0 } else { 1 },
                13.0,
                fault == "gas",
                fault == "pedal",
                if fault == "soft_hold" { 1 } else { 0 },
                false,
                false,
            );
            let car_bytes = capnp::serialize::write_message_to_words(&car_msg);
            let state = make_state(
                if fault == "stale_state" {
                    tick_now - 0.16
                } else {
                    tick_now
                },
                car_bytes,
                if fault == "nan_curv" { f32::NAN } else { 0.0 },
                true,
            );
            let event::CarState(car_res) = car_msg
                .get_root_as_reader::<event::Reader<'_>>()
                .unwrap()
                .which()
                .unwrap()
            else {
                panic!("carState");
            };
            let car = car_res.unwrap();
            let main_sof = 19_930_000_000_u64;
            let frame = FrameMeta {
                frame_id: 31,
                timestamp_eof: 19_950_000_000,
                main_sof,
                extra_sof: main_sof + if fault == "skew" { 11_000_000 } else { 0 },
            };
            let result = if fault == "lost" {
                None
            } else {
                Some([
                    2.0,
                    0.25,
                    if fault == "bad_row" { f32::NAN } else { 0.001 },
                    0.0,
                ])
            };
            let ctx = PublishContext {
                mode: 2,
                state: &state,
                car,
                frame,
                calibrated: fault != "calibration",
                started: if fault == "budget" { 19.949 } else { 19.965 },
            };
            let sample = request(2, &state, car, frame, ctx.calibrated, publish_now);
            match fault {
                "gas" | "pedal" | "soft_hold" | "cruise_off" => {
                    assert_eq!(
                        sample,
                        Some(encode_motion(
                            0,
                            13.0,
                            0.0,
                            false,
                            false,
                            31,
                            frame.timestamp_eof,
                        ))
                    );
                }
                "skew" | "calibration" | "deadline" | "stale_state" | "nan_curv" => {
                    assert!(sample.is_none())
                }
                _ => assert_eq!(sample.unwrap()[0], 2.0),
            }
            let mut action = Action::default();
            publish(result, &mut action, &ctx, publish_now);
            assert_eq!(action.parallax_mode, 0, "fault={fault} must block publish");
        }
    }
}
