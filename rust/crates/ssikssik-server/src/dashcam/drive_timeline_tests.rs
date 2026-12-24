use super::*;
use std::{fs, io::Write};

const T0: f64 = 100.; // log clock of the first video frame

#[derive(Default)]
struct Log(Vec<(u64, Vec<u8>)>);
impl Log {
    fn add(&mut self, t: f64, fill: impl FnOnce(event::Builder<'_>)) {
        let mono = ((T0 + t) * 1e9).round() as u64;
        let mut message = capnp::message::Builder::new_default();
        let mut event = message.init_root::<event::Builder<'_>>();
        event.set_log_mono_time(mono);
        fill(event);
        let mut bytes = Vec::new();
        capnp::serialize::write_message(&mut bytes, &message).unwrap();
        self.0.push((mono, bytes));
    }
    fn video(&mut self, seconds: u32) {
        for i in 0..seconds * 20 {
            let at = f64::from(i) * 0.05;
            self.add(at + 0.04, |event| {
                event
                    .init_q_road_encode_idx()
                    .set_timestamp_eof(((T0 + at) * 1e9).round() as u64);
            });
        }
    }
    fn times(start: f64, end: f64) -> impl Iterator<Item = f64> {
        (0..((end - start) * 10.).round() as u32).map(move |i| start + f64::from(i) / 10.)
    }
    fn state(&mut self, start: f64, end: f64, enabled: bool) {
        for t in Self::times(start, end) {
            self.add(t, |event| event.init_selfdrive_state().set_enabled(enabled));
        }
    }
    fn alert(
        &mut self,
        start: f64,
        end: f64,
        text: &str,
        status: AlertStatus,
        size: AlertSize,
        kind: &str,
    ) {
        for t in Self::times(start, end) {
            self.add(t, |event| {
                let mut state = event.init_selfdrive_state();
                state.set_alert_text1(text);
                state.set_alert_text2("둘째 줄");
                state.set_alert_status(status);
                state.set_alert_size(size);
                state.set_alert_type(kind);
            });
        }
    }
    fn car(&mut self, start: f64, end: f64, accel: f32, brake: bool, gear: GearShifter) {
        for t in Self::times(start, end) {
            self.add(t + 0.03, |event| {
                let mut car = event.init_car_state();
                car.set_a_ego(accel);
                car.set_brake_pressed(brake);
                car.set_gear_shifter(gear);
            });
        }
    }
    fn bytes(&self) -> Vec<u8> {
        let mut messages = self.0.clone();
        messages.sort_by_key(|(mono, _)| *mono);
        messages.into_iter().flat_map(|(_, bytes)| bytes).collect()
    }
    fn result(&self) -> Value {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("qlog"), self.bytes()).unwrap();
        segment(folder.path(), || true).unwrap().unwrap()
    }
}
fn kinds(result: &Value) -> Vec<&str> {
    let events = result["events"].as_array().unwrap();
    events.iter().map(|e| e["kind"].as_str().unwrap()).collect()
}

#[test]
fn times_count_from_the_first_video_frame() {
    let mut log = Log::default();
    log.add(-1., |event| {
        event.init_car_control();
    });
    log.video(60);
    log.state(-1., 20., false);
    log.alert(
        20.,
        23.,
        "전방 주의",
        AlertStatus::UserPrompt,
        AlertSize::Small,
        "lead/warning",
    );
    log.state(23., 60., false);
    let result = log.result();
    assert_eq!(result["duration"], 60.);
    assert_eq!(result["spans"], json!([[0., 60., 0]]));
    assert_eq!(
        result["events"],
        json!([{"t":20., "end":22.9, "kind":"alert", "level":"warn", "type":"lead",
                "text":"전방 주의", "text2":"둘째 줄"}])
    );
}

#[test]
fn alerts_are_what_the_screen_showed_once_each() {
    let mut log = Log::default();
    log.video(30);
    let info = AlertStatus::Normal;
    log.alert(0., 1., "안 보임", info, AlertSize::None, "hidden/warning");
    for start in [2., 4.5, 13.] {
        // 1.5 s and then 7.5 s without it
        log.alert(
            start,
            start + 1.,
            "꺼짐",
            info,
            AlertSize::Small,
            "slow/warning",
        );
        log.state(start + 1., start + 1.3, false);
    }
    log.alert(
        20.,
        21.,
        "보세요",
        AlertStatus::UserPrompt,
        AlertSize::Mid,
        "eyes/warning",
    );
    log.alert(
        21.,
        22.,
        "보세요",
        AlertStatus::Critical,
        AlertSize::Full,
        "eyes/warning",
    );
    let result = log.result();
    let events: Vec<_> = result["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["t"].as_f64().unwrap(), e["level"].as_str().unwrap()))
        .collect();
    assert_eq!(
        events,
        [
            (2., "info"),
            (13., "info"),
            (20., "warn"),
            (21., "critical")
        ]
    );
    assert_eq!(result["events"][0]["end"], 5.4);
}

#[test]
fn the_end_of_control_says_what_the_driver_did() {
    for (cause, at) in [
        ("brake", 10.),
        ("brake", 10.2),
        ("gear", 9.8),
        ("button", 9.9),
        ("", 0.),
    ] {
        let mut log = Log::default();
        log.video(20);
        log.state(0., 5., false);
        log.state(5., 10., true);
        log.state(10., 20., false);
        let gear = if cause == "gear" {
            GearShifter::Neutral
        } else {
            GearShifter::Drive
        };
        log.car(0., at, 0., false, GearShifter::Drive);
        log.car(at, at + 2., 0., cause == "brake", gear);
        if cause == "button" {
            log.add(at, |event| {
                event
                    .init_onroad_events(1)
                    .get(0)
                    .set_name(EventName::ButtonCancel);
            });
        }
        let result = log.result();
        assert_eq!(kinds(&result), ["engage", "disengage"]);
        assert_eq!(result["events"][1]["cause"].as_str().unwrap_or(""), cause);
        assert_eq!(
            result["spans"],
            json!([[0., 5., 0], [5., 10., 2], [10., 20., 0]])
        );
    }
}

#[test]
fn steering_without_cruise_and_bookmarks() {
    let mut log = Log::default();
    log.video(10);
    log.state(0., 10., false);
    log.add(3.95, |event| event.init_car_control().set_lat_active(true));
    log.add(6.95, |event| event.init_car_control().set_lat_active(false));
    log.add(4., |event| {
        event.init_bookmark_button();
    });
    let result = log.result();
    assert_eq!(
        result["spans"],
        json!([[0., 4., 0], [4., 7., 1], [7., 10., 0]])
    );
    assert_eq!(
        result["events"],
        json!([{"t":4., "end":4., "kind":"bookmark"}])
    );
}

#[test]
fn hard_braking_is_one_event_with_its_peak_and_who_braked() {
    let mut log = Log::default();
    log.video(20);
    let mut car = |start, end, accel, brake| log.car(start, end, accel, brake, GearShifter::Drive);
    car(0., 5., 0., false);
    car(5., 6., -3.4, false);
    car(6., 7., -1., false);
    car(7., 8., -4.2, true);
    car(8., 12., 0., false);
    car(12., 12.1, -3.1, false); // one sample is a bump, not braking,
    car(12.1, 13.5, 0., false);
    car(13.5, 13.6, -4., false); // nor are two of them 1.5 s apart,
    for i in 0..6 {
        // nor a row of them that lets go in between
        let at = 16. + f64::from(i) * 0.1;
        car(at, at + 0.1, if i % 2 == 0 { -4. } else { 0. }, false);
    }
    assert_eq!(
        log.result()["events"],
        json!([{"t":5., "end":7.9, "kind":"brake", "peak":-4.2, "driver":true}])
    );
}

#[test]
fn a_cut_off_log_keeps_what_can_be_read_and_an_empty_one_is_an_error() {
    let mut log = Log::default();
    log.video(60);
    log.state(0., 60., true);
    let bytes = log.bytes();
    let folder = tempfile::tempdir().unwrap();
    // The comma writes block by block; the power goes off after one.
    let mut writer = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
    writer.write_all(&bytes[..bytes.len() / 2]).unwrap();
    writer.flush().unwrap();
    let mut packed = writer.get_ref().clone();
    packed.push(0);
    fs::write(folder.path().join("qlog.zst"), packed).unwrap();
    let result = segment(folder.path(), || true).unwrap().unwrap();
    let duration = result["duration"].as_f64().unwrap();
    assert!(duration > 28. && duration < 32., "{duration}");

    let mut asked = 0;
    let stopped = segment(folder.path(), || {
        asked += 1;
        asked < 20
    });
    assert!(stopped.unwrap().is_none() && asked == 20);

    // bzip2 as well: only the end of the stream is missing.
    let packed = bz2(&bytes);
    fs::write(folder.path().join("qlog.zst"), &packed[..packed.len() - 1]).unwrap();
    let result = segment(folder.path(), || true).unwrap().unwrap();
    assert_eq!(result["duration"], 60.);

    for content in [&b"not a log"[..], &zstd::encode_all(&b""[..], 1).unwrap()] {
        fs::write(folder.path().join("qlog.zst"), content).unwrap();
        assert!(segment(folder.path(), || true).is_err());
    }
    fs::remove_file(folder.path().join("qlog.zst")).unwrap();
    assert!(segment(folder.path(), || true).is_err());
}

fn bz2(bytes: &[u8]) -> Vec<u8> {
    let mut writer = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    writer.write_all(bytes).unwrap();
    writer.finish().unwrap()
}

#[test]
fn times_round_as_in_python_and_keep_their_order() {
    assert_eq!(
        [0.25, 0.35, -3.25, 1.04].map(tenth),
        [0.2, 0.3, -3.2, 1.0] // 0.35 is a little less than that
    );
    let mut timeline = Timeline {
        log: Some((0., 60.)),
        ..Timeline::default()
    };
    for (t, engaged) in [(1.04, true), (1.01, false), (0.5, true)] {
        timeline.marks.push(Mark {
            t,
            end: t,
            kind: Kind::Control { engaged, cause: "" },
        });
    }
    let events = timeline.result().unwrap()["events"].clone();
    let kinds = [0, 1, 2].map(|i| events[i]["kind"].as_str().unwrap().to_owned());
    assert_eq!(kinds, ["engage", "engage", "disengage"]);
}
