use super::*;
use crate::params::store::Store;
use openpilot_params::Params;
use tempfile::tempdir;

fn active(frame: i64) -> Input {
    Input {
        frame,
        now: 10.0 + frame as f64 / 20.0,
        fps: 20,
        device_started: true,
        panda_updated: true,
        pandas: vec![Panda {
            panda_type: 1,
            ignition_line: true,
            ignition_can: false,
        }],
        selfdrive_updated: true,
        lat_active: true,
        ..Input::default()
    }
}

#[test]
fn display_does_not_hold_the_last_indicator_when_inputs_stop() {
    let tmp = tempdir().unwrap();
    let params = Params::open(tmp.path(), "ui").unwrap();
    let mut ui = UiState::new(&params, 10.0, ModelStatus::default()).unwrap();
    ui.update(&active(1), &params, ModelStatus::default())
        .unwrap();
    assert!(ui.lat_active);
    let mut input = active(2);
    input.selfdrive_updated = false;
    input.lat_active = false;
    ui.update(&input, &params, ModelStatus::default()).unwrap();
    assert!(!ui.lat_active);
    input.frame = 3;
    input.lat_active = true;
    ui.update(&input, &params, ModelStatus::default()).unwrap();
    assert!(ui.lat_active);
    input.frame = 4;
    input.device_started = false;
    ui.update(&input, &params, ModelStatus::default()).unwrap();
    assert!(!ui.lat_active);
}

#[test]
fn each_ui_reads_saved_preferences_but_starts_without_old_events_or_badges() {
    let tmp = tempdir().unwrap();
    let open = || Store::new(Params::open(tmp.path(), "ui").unwrap());
    let saved = open();
    saved.put_bool("IsMetric", true).unwrap();
    saved.put_bool("RecordAudio", true).unwrap();
    saved.put_int("ShowDateTime", 2).unwrap();
    let mut old = UiState::new(
        &saved,
        10.0,
        ModelStatus {
            compiled: true,
            ..ModelStatus::default()
        },
    )
    .unwrap();
    let mut input = active(1);
    input.enabled = true;
    input.wide_updated = true;
    input.exposure_percent = 20.0;
    assert_eq!(
        old.update(&input, &saved, ModelStatus::default()).unwrap(),
        [Transition::Engaged, Transition::Offroad]
    );
    assert!(old.engaged && old.recording_audio && old.lat_active);
    assert_eq!(old.light_sensor, 80.0);
    saved.put_bool_nonblocking("AlwaysOnDM", true).unwrap();
    saved.flush().unwrap();
    drop(saved);
    drop(old);

    // A failed startup must not truncate the settings used for fallback.
    let failed = open();
    failed.put("ShowDateTime", b"invalid").unwrap();
    assert!(UiState::new(&failed, 20.0, ModelStatus::default()).is_err());
    assert_eq!(failed.raw.get("ShowDateTime").unwrap().unwrap(), b"invalid");
    failed.put_int("ShowDateTime", 2).unwrap();
    drop(failed);
    for _ in 0..2 {
        let params = open();
        let mut ui = UiState::new(&params, 30.0, ModelStatus::default()).unwrap();
        assert!(ui.realtime.value.is_metric && ui.realtime.value.always_on_dm);
        assert_eq!(ui.slow.show_date_time, 2);
        assert!(!ui.slow.usbgpu_compiled);
        assert!(!ui.started && !ui.engaged && !ui.recording_audio && !ui.lat_active);
        assert_eq!(ui.light_sensor, -1.0);
        for frame in 1..=3 {
            let idle = Input {
                frame,
                fps: 20,
                now: 30.0 + frame as f64 / 20.0,
                ..Input::default()
            };
            let events = ui.update(&idle, &params, ModelStatus::default()).unwrap();
            if frame == 1 {
                assert_eq!(events, [Transition::Offroad]);
            } else {
                assert!(events.is_empty());
            }
        }
    }
}

#[test]
fn only_live_valid_samples_from_this_drive_can_light_the_indicator() {
    use openpilot_messaging::state::State;
    let tmp = tempdir().unwrap();
    let params = Params::open(tmp.path(), "ui").unwrap();
    for alive in [false, true] {
        for valid in [false, true] {
            for updated in [false, true] {
                for same_drive in [false, true] {
                    let mut sm = State::new(&["carControl"], Default::default()).unwrap();
                    let mut message = capnp::message::Builder::new_default();
                    let mut event =
                        message.init_root::<openpilot_cereal::log_capnp::event::Builder<'_>>();
                    event.set_valid(valid);
                    event.init_car_control().set_lat_active(true);
                    let bytes = capnp::serialize::write_message_to_words(&message);
                    // Frame zero precedes Python’s explicit frame-one transition.
                    sm.update(9.95, &[]).unwrap();
                    sm.update(10.0, &[bytes]).unwrap();
                    let mut ui = UiState::new(&params, 10.0, ModelStatus::default()).unwrap();
                    let mut input = active(sm.frame());
                    input.device_started = same_drive;
                    ui.update_from_messages(&input, &sm, &params, ModelStatus::default())
                        .unwrap();
                    sm.update(if alive { 10.01 } else { 11.0 }, &[]).unwrap();
                    input = active(sm.frame());
                    input.selfdrive_updated = updated;
                    input.lat_active = messages::car_control(&sm).unwrap().get_lat_active();
                    assert!(input.lat_active);
                    ui.update_from_messages(&input, &sm, &params, ModelStatus::default())
                        .unwrap();
                    assert_eq!(ui.lat_active, alive && valid && same_drive);
                }
            }
        }
    }
}

#[test]
fn slow_param_updates_alternate_two_phases_every_two_and_a_half_seconds() {
    let tmp = tempdir().unwrap();
    let params = Params::open(tmp.path(), "ui").unwrap();
    let mut ui = UiState::new(&params, 10.0, ModelStatus::default()).unwrap();
    assert_eq!(ui.param_update_phase, 0);

    params.put("ShowRadarInfo", b"3").unwrap();
    params.put_bool("ParallaxHorn", true).unwrap();
    params.put_bool("UsbGpuActive", true).unwrap();

    // At +2.5s (not strictly > 2.5s), neither phase has run yet.
    let mut input = active(1);
    input.now = 12.5;
    ui.update(&input, &params, ModelStatus::default()).unwrap();
    assert_eq!(ui.slow.show_radar_info, 0);
    assert!(!ui.slow.parallax_horn);
    assert!(!ui.slow.usbgpu_active);

    // At +2.6s (> 2.5s), phase 0 refreshes display params only; phase 1 waits.
    input.frame = 2;
    input.now = 12.6;
    ui.update(&input, &params, ModelStatus::default()).unwrap();
    assert_eq!(ui.slow.show_radar_info, 3);
    assert!(ui.slow.parallax_horn);
    assert!(!ui.slow.usbgpu_active);
    assert_eq!(ui.param_update_phase, 1);

    // At +5.2s (> 2.5s after 12.6), phase 1 refreshes eGPU/model status.
    input.frame = 3;
    input.now = 15.2;
    ui.update(
        &input,
        &params,
        ModelStatus {
            compiled: true,
            ..ModelStatus::default()
        },
    )
    .unwrap();
    assert!(ui.slow.usbgpu_active);
    assert!(ui.slow.usbgpu_compiled);
    assert_eq!(ui.param_update_phase, 0);
}
