//! Source: drive_timeline.py; what was shown and done in one segment, on its video's clock.
//! Reads only the qlog: selfdriveState (10 Hz) has the alert text exactly as the screen showed it.
use openpilot_cereal::{
    car_capnp::car_state::{self, GearShifter},
    log_capnp::{
        event,
        onroad_event::EventName,
        selfdrive_state::{self, AlertSize, AlertStatus},
    },
};
use serde_json::{json, Map, Value};
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

pub(super) const VERSION: u64 = 1; // results of another version are made again
pub(super) const QLOG_NAMES: [&str; 3] = ["qlog.zst", "qlog.bz2", "qlog"];
const MAX_LOG_BYTES: u64 = 256 << 20;
const FRAME_S: f64 = 0.05;
const MERGE_GAP_S: f64 = 2.; // the same alert again within this is one alert
const HARD_DECEL: f64 = -3.; // m/s^2, the threshold of the drive report
const HARD_DECEL_MIN_S: f64 = 0.2;
const SAMPLE_GAP_S: f64 = 0.25; // carState comes 10 times a second: a longer gap is a break

// What the driver did around the end of control is why it ended. After it too: the 10 Hz carState
// shows the pedal a moment later than selfdriveState its effect.
const CAUSE_BEFORE_S: f64 = 1.;
const CAUSE_AFTER_S: f64 = 0.5;
const MANUAL: u8 = 0;
const STEERING: u8 = 1;
const ENGAGED: u8 = 2;
const CAUSES: [&str; 4] = ["brake", "gear", "button", "gas"]; // the first one seen wins
const BRAKE: usize = 0;
const GEAR: usize = 1;
const BUTTON: usize = 2;
const GAS: usize = 3;

enum Kind {
    Alert {
        key: (String, &'static str),
        name: String,
        text: String,
        text2: String,
    },
    Control {
        engaged: bool,
        cause: &'static str,
    },
    Brake {
        peak: f64,
        driver: bool,
        run: Option<f64>, // since when without a break; None: let go in between
        held: bool,
    },
    Bookmark,
}
struct Mark {
    t: f64,
    end: f64,
    kind: Kind,
}
struct Ended {
    index: usize,
    critical: bool,
}

/// One segment. Times come in as seconds on the log's clock and leave as seconds into the video.
#[derive(Default)]
struct Timeline {
    frames: Option<(f64, f64)>,
    log: Option<(f64, f64)>,
    spans: Vec<(f64, f64, u8)>,
    marks: Vec<Mark>,
    enabled: Option<bool>,
    lat_active: bool,
    shown: Option<usize>,
    braking: Option<usize>,
    driver: [Option<f64>; 4],
    ended: Option<Ended>, // the end of control whose cause is still open
}

fn seconds(nanos: u64) -> f64 {
    nanos as f64 * 1e-9
}
fn text(value: capnp::Result<capnp::text::Reader<'_>>) -> String {
    value
        .map(|value| String::from_utf8_lossy(value.as_bytes()).trim().to_owned())
        .unwrap_or_default()
}
/// As Python's round(value, 1), which looks at the exact value: 0.25 gives 0.2.
pub(super) fn tenth(value: f64) -> f64 {
    format!("{value:.1}").parse().unwrap_or(value)
}

impl Timeline {
    fn add(&mut self, message: event::Reader<'_>) -> capnp::Result<()> {
        let t = seconds(message.get_log_mono_time());
        self.log = Some((self.log.map_or(t, |(first, _)| first), t));
        if self
            .ended
            .as_ref()
            .is_some_and(|ended| t - self.marks[ended.index].t > CAUSE_AFTER_S)
        {
            self.close_end();
        }
        // An event this build does not know is only skipped.
        let Ok(which) = message.which() else {
            return Ok(());
        };
        match which {
            event::QRoadEncodeIdx(index) => {
                let eof = seconds(index?.get_timestamp_eof());
                let frame = if eof > 0. { eof } else { t };
                self.frames = Some((self.frames.map_or(frame, |(first, _)| first), frame));
            }
            event::SelfdriveState(state) => self.state(t, state?),
            event::CarControl(control) => self.lat_active = control?.get_lat_active(),
            event::CarState(car) => self.car(t, car?),
            event::OnroadEvents(events) => {
                if events?
                    .iter()
                    .any(|event| matches!(event.get_name(), Ok(EventName::ButtonCancel)))
                {
                    self.driver[BUTTON] = Some(t);
                }
            }
            event::BookmarkButton(_) => self.mark(t, Kind::Bookmark),
            _ => {}
        }
        Ok(())
    }

    fn mark(&mut self, t: f64, kind: Kind) {
        self.marks.push(Mark { t, end: t, kind });
    }

    fn state(&mut self, t: f64, state: selfdrive_state::Reader<'_>) {
        let enabled = state.get_enabled();
        let status = state.get_alert_status().unwrap_or(AlertStatus::Normal);
        if self.enabled.is_some_and(|before| before != enabled) {
            self.close_end();
            self.mark(
                t,
                Kind::Control {
                    engaged: enabled,
                    cause: "",
                },
            );
            if !enabled {
                self.ended = Some(Ended {
                    index: self.marks.len() - 1,
                    critical: status == AlertStatus::Critical,
                });
            }
        }
        self.enabled = Some(enabled);
        let level = if enabled {
            ENGAGED
        } else if self.lat_active {
            STEERING
        } else {
            MANUAL
        };
        if let Some(last) = self.spans.last_mut() {
            last.1 = t;
        }
        if self.spans.last().is_none_or(|last| last.2 != level) {
            self.spans.push((t, t, level));
        }

        let text1 = text(state.get_alert_text1());
        // Size none: selfdrived knows it, the screen does not show it.
        if text1.is_empty() || matches!(state.get_alert_size(), Ok(AlertSize::None)) {
            self.shown = None;
            return;
        }
        let severity = match status {
            AlertStatus::Critical => "critical",
            AlertStatus::UserPrompt => "warn",
            AlertStatus::Normal => "info",
        };
        let alert_type = text(state.get_alert_type());
        let name = alert_type.split('/').next().unwrap_or_default().to_owned();
        let key = (
            if name.is_empty() {
                text1.clone()
            } else {
                name.clone()
            },
            severity,
        );
        let same =
            |mark: &Mark| matches!(&mark.kind, Kind::Alert { key: seen, .. } if *seen == key);
        let shown = match self.shown.filter(|index| same(&self.marks[*index])) {
            Some(index) => index,
            None => match self
                .marks
                .iter()
                .rposition(|mark| same(mark) && t - mark.end <= MERGE_GAP_S)
            {
                Some(index) => index,
                None => {
                    self.mark(
                        t,
                        Kind::Alert {
                            key,
                            name,
                            text: text1,
                            text2: text(state.get_alert_text2()),
                        },
                    );
                    self.marks.len() - 1
                }
            },
        };
        self.shown = Some(shown);
        self.marks[shown].end = t;
    }

    fn close_end(&mut self) {
        let Some(ended) = self.ended.take() else {
            return;
        };
        let since = self.marks[ended.index].t - CAUSE_BEFORE_S;
        let found = CAUSES
            .iter()
            .zip(self.driver)
            .find(|(_, at)| at.is_some_and(|at| at >= since))
            .map(|(name, _)| *name);
        if let Kind::Control { cause, .. } = &mut self.marks[ended.index].kind {
            *cause = found.unwrap_or(if ended.critical { "alert" } else { "" });
        }
    }

    fn car(&mut self, t: f64, car: car_state::Reader<'_>) {
        let pressed = car.get_brake_pressed();
        if pressed {
            self.driver[BRAKE] = Some(t);
        }
        if car.get_gas_pressed() {
            self.driver[GAS] = Some(t);
        }
        if !matches!(
            car.get_gear_shifter(),
            Ok(GearShifter::Drive
                | GearShifter::Low
                | GearShifter::Sport
                | GearShifter::Eco
                | GearShifter::Manumatic
                | GearShifter::Brake)
        ) {
            self.driver[GEAR] = Some(t);
        }
        let accel = f64::from(car.get_a_ego());
        let hard = accel <= HARD_DECEL;
        let mut current = self.braking.map(|index| &mut self.marks[index]);
        if let Some(Mark {
            end,
            kind:
                Kind::Brake {
                    peak,
                    driver,
                    run,
                    held,
                },
            ..
        }) = &mut current
        {
            if !hard {
                *run = None;
                return;
            }
            // Pieces of one braking belong together, but bumps of a single sample do not add up.
            let gap = t - *end;
            let goes_on = gap <= SAMPLE_GAP_S && run.is_some();
            if goes_on || (gap <= MERGE_GAP_S && *held) {
                let since = if goes_on { run.unwrap_or(t) } else { t };
                *run = Some(since);
                *held |= t - since >= HARD_DECEL_MIN_S - 1e-6;
                *end = t;
                *peak = peak.min(accel);
                *driver |= pressed;
                return;
            }
        }
        if hard {
            self.mark(
                t,
                Kind::Brake {
                    peak: accel,
                    driver: pressed,
                    run: Some(t),
                    held: false,
                },
            );
            self.braking = Some(self.marks.len() - 1);
        }
    }

    fn result(mut self) -> Option<Value> {
        let (first, last) = self.log?;
        self.close_end();
        let (zero, end) = self
            .frames
            .map_or((first, last), |(first, last)| (first, last + FRAME_S));
        let duration = (end - zero).max(0.);
        let at = |t: f64| tenth((t - zero).clamp(0., duration));
        let mut spans: Vec<_> = self
            .spans
            .iter()
            .map(|(from, to, level)| (at(*from), at(*to), *level))
            .collect();
        // The state's first and last message are not the video's first and last frame.
        if let Some(span) = spans.first_mut() {
            span.0 = 0.;
        }
        if let Some(span) = spans.last_mut() {
            span.1 = tenth(duration);
        }
        spans.retain(|span| span.1 > span.0);

        // By the time that is shown, so that what came up in the same tenth stays in its order.
        self.marks.sort_by(|a, b| at(a.t).total_cmp(&at(b.t)));
        let mut events = Vec::new();
        for mark in self.marks {
            let mut out = Map::new();
            let mut put = |name: &str, value: Value| {
                if value != "" {
                    out.insert(name.to_owned(), value);
                }
            };
            put("t", json!(at(mark.t)));
            put("end", json!(at(mark.end)));
            match mark.kind {
                Kind::Brake { held: false, .. } => continue,
                Kind::Brake { peak, driver, .. } => {
                    put("kind", json!("brake"));
                    put("peak", json!(tenth(peak)));
                    put("driver", json!(driver));
                }
                Kind::Alert {
                    key,
                    name,
                    text,
                    text2,
                } => {
                    put("kind", json!("alert"));
                    put("level", json!(key.1));
                    put("type", json!(name));
                    put("text", json!(text));
                    put("text2", json!(text2));
                }
                Kind::Control { engaged, cause } => {
                    put("kind", json!(if engaged { "engage" } else { "disengage" }));
                    put("cause", json!(cause));
                }
                Kind::Bookmark => put("kind", json!("bookmark")),
            }
            events.push(Value::Object(out));
        }
        Some(json!({"v":VERSION, "duration":tenth(duration), "spans":spans, "events":events}))
    }
}

/// The log's bytes, of all streams in it; of a file cut off by a power loss, the part that can be
/// read. None when `watch` said no.
fn log_bytes(path: &Path, watch: &mut impl FnMut() -> bool) -> io::Result<Option<Vec<u8>>> {
    if !watch() {
        return Ok(None);
    }
    if fs::metadata(path)?.len() > MAX_LOG_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let packed = fs::read(path)?;
    let mut reader: Box<dyn Read + '_> = if packed.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Box::new(zstd::stream::read::Decoder::new(packed.as_slice())?)
    } else if packed.starts_with(b"BZh") {
        Box::new(bzip2::bufread::MultiBzDecoder::new(packed.as_slice()))
    } else {
        return Ok(Some(packed));
    };
    let mut data = Vec::new();
    let mut chunk = vec![0; 1 << 16];
    loop {
        if !watch() {
            return Ok(None);
        }
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => return Ok(Some(data)),
            Ok(count) => data.extend_from_slice(&chunk[..count]),
        }
        if data.len() as u64 > MAX_LOG_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
}

/// `watch` says whether to go on; Ok(None) when it said no.
pub(super) fn segment(
    directory: &Path,
    mut watch: impl FnMut() -> bool,
) -> io::Result<Option<Value>> {
    let path = QLOG_NAMES
        .iter()
        .map(|name| directory.join(name))
        .find(|path| path.is_file())
        .ok_or(io::ErrorKind::NotFound)?;
    let Some(data) = log_bytes(&path, &mut watch)? else {
        return Ok(None);
    };
    let mut input = data.as_slice();
    let mut timeline = Timeline::default();
    while !input.is_empty() {
        if !watch() {
            return Ok(None);
        }
        // The last message of a log cut off by a power loss ends it.
        let Ok(message) = capnp::serialize::read_message(&mut input, Default::default()) else {
            break;
        };
        // One damaged message must not hide the rest of the minute.
        if let Ok(event) = message.get_root::<event::Reader<'_>>() {
            let _ = timeline.add(event);
        }
    }
    // Nothing in the log is not a minute in which nothing came up.
    timeline
        .result()
        .map(Some)
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
#[path = "drive_timeline_tests.rs"]
mod tests;
