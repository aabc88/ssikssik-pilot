//! Read-only, bounded automatic-indicator presentation shared by all
//! displays, and the persistent Carrot-B1 link badge. Port of carrot's
//! `common/indicator_display.py` and `selfdrive/ui/b1_badge.py`.
use crate::paint::color;
use openpilot_ui_framework::{
    draw::{Draw, TextDraw},
    geometry::{Point, Rect},
    text::Font,
    text_layout::{float, measure},
    Error,
};
use serde_json::Value;
use std::{cell::RefCell, io::Read, os::unix::fs::MetadataExt, path::Path};

pub const PATH: &str = "/dev/shm/carrot-indicator-display.json";
const MAX_BYTES: u64 = 1024;
const MAX_AGE: f64 = 0.6;

fn origin(key: &str) -> Option<&'static str> {
    Some(match key {
        "turn" => "TBT 턴",
        "lane" => "ATC 차선변경",
        "tbt" => "TBT 우측",
        "manual" => "운전자 차선접근",
        "manual_turn" => "운전자 수동 턴",
        "model_path" => "모델 경로",
        "model_desire" => "모델 차선변경",
        "model_turn" => "모델 턴",
        "bluetooth" => "BT 리모컨",
        _ => return None,
    })
}

fn reason(key: &str) -> Option<&'static str> {
    Some(match key {
        "confirming" => "조건 확인 중",
        "approach" => "턴 지점 접근",
        "turning" => "턴 진행 중",
        "boundary" => "차선 경계 접근 중",
        "waiting_conditions" => "차선·주변 조건 대기",
        "front" => "전방 거리·상대속도 조건 대기",
        "bsd" => "우측 BSD 감지",
        "admission" => "송신 조건 확인 중",
        "inputs" => "입력 상태 대기",
        "peer" => "수신 장치 확인 대기",
        "completed" => "완료",
        "returned" => "차선 안으로 복귀",
        "geometry" => "차선 위치 불확실",
        "relabel" => "차선 위치 변경",
        "driver_opposite" => "운전자 반대 조향",
        "driver" | "driver_override" => "운전자 조작",
        "route_or_distance" => "경로·거리 조건 종료",
        "route" => "경로 조건 종료",
        "timeout" => "유지 시간 종료",
        "cancelled" | "ended" => "요청 종료",
        "disabled" => "기능 꺼짐",
        "start" => "시작 조건 종료",
        "atc" => "다른 ATC 동작",
        "start_timeout" => "차선변경 시작 대기 초과",
        "isolation" => "이전 표시 방향지시등 종료 대기",
        "turn_started" => "턴 시작",
        "maneuver" => "차선변경 조건 종료",
        "interrupted" => "차선변경 중단",
        "route_jump" => "경로 거리 변경",
        "invalid" => "입력 무효",
        "active" => "유지 중",
        "waiting" => "시작 대기",
        "changing" => "차선변경 중",
        "finishing" => "차선변경 마무리",
        "trigger" => "조건 충족",
        _ => return None,
    })
}

fn state_label(key: &str) -> Option<(&'static str, (u8, u8, u8))> {
    Some(match key {
        "prepare" => ("준비", (255, 200, 80)),
        "request" => ("점등 요청", (120, 200, 255)),
        "confirmed" => ("점등 확인", (100, 240, 150)),
        "ended" => ("종료", (190, 190, 190)),
        _ => return None,
    })
}

/// A validated record: `(state, origin, direction, reason, lamp)`.
#[derive(Clone, Debug, PartialEq)]
pub struct Indication {
    state: String,
    origin: String,
    direction: String,
    reason: String,
    lamp: String,
}

/// `indicator_display.clean`.
pub fn clean(value: &Value, now: f64) -> Option<Indication> {
    let stamp = value.get("stamp")?.as_f64()?;
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let record = Indication {
        state: text("state")?,
        origin: text("origin")?,
        direction: text("direction")?,
        reason: text("reason")?,
        lamp: text("lamp")?,
    };
    (stamp.is_finite()
        && (0. ..MAX_AGE).contains(&(now - stamp))
        && value.get("version").and_then(Value::as_i64) == Some(1)
        && state_label(&record.state).is_some()
        && origin(&record.origin).is_some()
        && matches!(record.direction.as_str(), "left" | "right")
        && reason(&record.reason).is_some()
        && matches!(
            record.lamp.as_str(),
            "left" | "right" | "both" | "off" | "unknown"
        ))
    .then_some(record)
}

/// `indicator_display.lines`.
pub fn lines(value: &Indication) -> (String, String) {
    let direction = if value.direction == "left" {
        "좌"
    } else {
        "우"
    };
    let lamp = match value.lamp.as_str() {
        "left" => "좌 ON",
        "right" => "우 ON",
        "both" => "양쪽 ON",
        "off" => "OFF",
        _ => "미확인",
    };
    (
        format!(
            "{direction} · {} · {}",
            origin(&value.origin).unwrap_or_default(),
            state_label(&value.state).map_or("", |s| s.0)
        ),
        format!(
            "{} / 차량 램프 {lamp}",
            reason(&value.reason).unwrap_or_default()
        ),
    )
}

fn read_bounded(path: &Path, limit: u64) -> Option<Value> {
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > limit {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

#[derive(Default)]
struct Reader {
    next_read: f64,
    value: Option<Value>,
}

thread_local! {
    static READER: RefCell<Reader> = RefCell::new(Reader::default());
    static BADGE: RefCell<B1Reader> = RefCell::new(B1Reader::default());
}

/// The current indication, re-read at most every 0.2 s.
pub fn current(now: f64) -> Option<Indication> {
    READER.with(|reader| {
        let mut reader = reader.borrow_mut();
        if now >= reader.next_read {
            reader.next_read = now + 0.2;
            reader.value = read_bounded(Path::new(PATH), MAX_BYTES);
        }
        reader.value.as_ref().and_then(|v| clean(v, now))
    })
}

/// Bounded two-line badge, the same on C3, C4 and the narrow USB panel.
pub fn draw(
    draw: &mut dyn Draw,
    now: f64,
    x: f64,
    y: f64,
    width: f64,
    size: f64,
) -> Result<(), Error> {
    let Some(value) = current(now) else {
        return Ok(());
    };
    let (r, g, b) = state_label(&value.state).map_or((255, 255, 255), |s| s.1);
    draw.rounded(
        Rect {
            x: float(x),
            y: float(y),
            width: float(width),
            height: float(size * 2.7),
        },
        0.,
        color(0, 0, 0, 180),
    )?;
    let (first, second) = lines(&value);
    for (i, text) in [first, second].iter().enumerate() {
        let measured = f64::from(measure(draw, Font::Display, text, size, 0.).x);
        let fitted = size.min(size * (width - 16.) / measured.max(1.));
        draw.text(TextDraw {
            font: Font::Display,
            text,
            position: Point {
                x: float(x + 8.),
                y: float(y + 4. + i as f64 * size * 1.25),
            },
            size: float(fitted),
            spacing: 0.,
            color: if i == 0 {
                color(r, g, b, 255)
            } else {
                color(255, 255, 255, 255)
            },
        })?;
    }
    Ok(())
}

const B1_ENROLLED: &str = "/data/carrot/b1-monitor.json";
const B1_STATUS: &str = "/dev/shm/carrot-b1-link.json";
const B1_UNENROLLED_BACKOFF: f64 = 3.0;
const B1_POLL_INTERVAL: f64 = 0.35;

fn b1_label(state: &str) -> Option<(&'static str, (u8, u8, u8))> {
    Some(match state {
        "updating" => ("S3 · 업데이트", (96, 218, 243)),
        "offline" => ("S3 · 연결 대기", (170, 178, 188)),
        "auth" => ("S3 · 인증 중", (255, 197, 89)),
        "missing" => ("S3 · CAN 대기", (202, 147, 255)),
        "ready" | "waiting" => ("S3 · CAN 연결", (96, 232, 162)),
        "sending" => ("S3 · 송신", (96, 218, 243)),
        "driver_override" => ("S3 · 레버 우선", (255, 197, 89)),
        "error" => ("S3 · CAN 오류", (252, 128, 110)),
        _ => return None,
    })
}

const B1_STATES: [&str; 9] = [
    "updating",
    "offline",
    "auth",
    "missing",
    "ready",
    "waiting",
    "sending",
    "driver_override",
    "error",
];

#[derive(Default)]
pub(crate) struct B1Reader {
    next_read: f64,
    state: Option<&'static str>,
    status_sig: Option<(i64, i64, u64, u64)>,
    status_record: Option<Value>,
}

impl B1Reader {
    fn parse_state(record: &Value, now: f64) -> Option<&'static str> {
        let time = record.get("time")?.as_f64()?;
        let state = record.get("state")?.as_str()?;
        if !time.is_finite() || !(0. ..2.).contains(&(now - time)) {
            return None;
        }
        B1_STATES.iter().copied().find(|s| *s == state)
    }

    /// `b1_badge._read_status_cached`: `None` without an enrolled board,
    /// otherwise a valid recent state or `"offline"`, skipping JSON parsing
    /// when the status file's `(mtime, mtime_nsec, size, ino)` is unchanged.
    fn read_status_cached(
        &mut self,
        now: f64,
        enrolled: &Path,
        status: &Path,
    ) -> Option<&'static str> {
        if !enrolled.is_file() {
            self.status_sig = None;
            self.status_record = None;
            return None;
        }
        let Ok(meta) = std::fs::metadata(status) else {
            self.status_sig = None;
            self.status_record = None;
            return Some("offline");
        };
        let sig = (meta.mtime(), meta.mtime_nsec(), meta.size(), meta.ino());
        if self.status_sig != Some(sig) || self.status_record.is_none() {
            match read_bounded(status, 256) {
                Some(record) => {
                    self.status_sig = Some(sig);
                    self.status_record = Some(record);
                }
                None => {
                    self.status_sig = None;
                    self.status_record = None;
                    return Some("offline");
                }
            }
        }
        let state = self
            .status_record
            .as_ref()
            .and_then(|record| Self::parse_state(record, now));
        Some(state.unwrap_or("offline"))
    }

    /// `b1_badge.current_status`: backs off to 3.0 s while unenrolled and polls
    /// at most every 0.35 s while enrolled.
    pub(crate) fn poll(&mut self, now: f64, enrolled: &Path, status: &Path) -> Option<&'static str> {
        if now >= self.next_read {
            self.state = self.read_status_cached(now, enrolled, status);
            self.next_read = now
                + if self.state.is_none() {
                    B1_UNENROLLED_BACKOFF
                } else {
                    B1_POLL_INTERVAL
                };
        }
        self.state
    }
}

/// `b1_badge.current_status`: re-read at most every 3.0 s while unenrolled or
/// 0.35 s while enrolled.
pub(crate) fn b1_current_status(now: f64) -> Option<&'static str> {
    BADGE.with(|badge| {
        badge
            .borrow_mut()
            .poll(now, Path::new(B1_ENROLLED), Path::new(B1_STATUS))
    })
}

/// Draws the persistent B1 link badge for an already-resolved link state.
pub(crate) fn draw_b1_badge_state(
    draw: &mut dyn Draw,
    state: Option<&str>,
    rect: Rect,
    top: Option<f64>,
    right_margin: Option<f64>,
) -> Result<(), Error> {
    let Some((label, (r, g, b))) = state.and_then(b1_label) else {
        return Ok(());
    };
    let (rx, ry, rw) = (f64::from(rect.x), f64::from(rect.y), f64::from(rect.width));
    let size = if rw >= 1200. { 24. } else { 16. };
    let width = size * 8.;
    let mut x = rx + rw * 0.72 - width / 2.;
    let mut y = ry + size * 0.55;
    if let Some(top) = top {
        y = ry + top;
    }
    if let Some(margin) = right_margin {
        x = rx + rw - margin - width;
    }
    draw.rounded(
        Rect {
            x: float(x),
            y: float(y),
            width: float(width),
            height: float(size * 1.55),
        },
        0.7,
        color(10, 18, 25, 220),
    )?;
    draw.circle(
        Point {
            x: float(x + size * 0.62),
            y: float(y + size * 0.77),
        },
        float(size * 0.19),
        color(r, g, b, 255),
    )?;
    draw.text(TextDraw {
        font: Font::Display,
        text: label,
        position: Point {
            x: float(x + size * 1.05),
            y: float(y + size * 0.24),
        },
        size: float(size),
        spacing: 0.,
        color: color(255, 255, 255, 255),
    })
}

/// Persistent B1 link indicator on the home and driving screens.
pub fn draw_b1_badge(
    draw: &mut dyn Draw,
    now: f64,
    rect: Rect,
    top: Option<f64>,
    right_margin: Option<f64>,
) -> Result<(), Error> {
    draw_b1_badge_state(draw, b1_current_status(now), rect, top, right_margin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_ui_framework::text::Measure;
    use serde_json::json;
    use tempfile::tempdir;

    #[derive(Clone, Debug, PartialEq)]
    enum BadgeOp {
        Rounded {
            rect: (f32, f32, f32, f32),
            roundness: f32,
            color: u32,
        },
        Circle {
            center: (f32, f32),
            radius: f32,
            color: u32,
        },
        Text {
            text: String,
            position: (f32, f32),
            size: f32,
            color: u32,
            font: Font,
        },
    }

    #[derive(Default)]
    struct BadgeRecorder {
        ops: Vec<BadgeOp>,
    }

    impl Measure for BadgeRecorder {
        fn measure(&self, _: Font, text: &str, size: f32, _: f32) -> Point {
            Point {
                x: 0.5 * size * text.chars().count() as f32,
                y: size,
            }
        }
    }

    impl Draw for BadgeRecorder {
        fn text(&mut self, text: TextDraw<'_>) -> Result<(), Error> {
            self.ops.push(BadgeOp::Text {
                text: text.text.into(),
                position: (text.position.x, text.position.y),
                size: text.size,
                color: text.color,
                font: text.font,
            });
            Ok(())
        }
        fn rounded(&mut self, rect: Rect, roundness: f32, color: u32) -> Result<(), Error> {
            self.ops.push(BadgeOp::Rounded {
                rect: (rect.x, rect.y, rect.width, rect.height),
                roundness,
                color,
            });
            Ok(())
        }
        fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
            unreachable!("b1 badge draws no borders")
        }
        fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
            unreachable!("b1 badge uses no textures")
        }
        fn scissor(&mut self, _: Option<Rect>) -> Result<(), Error> {
            unreachable!("b1 badge does not change scissor")
        }
        fn circle(&mut self, center: Point, radius: f32, color: u32) -> Result<(), Error> {
            self.ops.push(BadgeOp::Circle {
                center: (center.x, center.y),
                radius,
                color,
            });
            Ok(())
        }
    }

    #[test]
    fn clean_validates_and_lines_describe() {
        let record = json!({"version": 1, "stamp": 10.0, "state": "confirmed", "origin": "turn",
            "direction": "left", "reason": "turning", "lamp": "left"});
        let value = clean(&record, 10.1).expect("valid");
        assert_eq!(
            lines(&value),
            (
                "좌 · TBT 턴 · 점등 확인".into(),
                "턴 진행 중 / 차량 램프 좌 ON".into()
            )
        );
        assert!(clean(&record, 10.7).is_none(), "stale");
        let mut bad = record;
        bad["reason"] = json!("idle");
        assert!(clean(&bad, 10.1).is_none());
    }

    #[test]
    fn b1_reader_backs_off_unenrolled_and_validates_status_freshness() {
        let tmp = tempdir().unwrap();
        let enrolled = tmp.path().join("b1-monitor.json");
        let status = tmp.path().join("carrot-b1-link.json");
        let mut reader = B1Reader::default();

        // Unenrolled returns None and backs off for 3.0 s.
        assert_eq!(reader.poll(10.0, &enrolled, &status), None);
        assert!((reader.next_read - 13.0).abs() < 1e-9);

        // Even if files appear before backoff expires, cached None is returned until 13.0.
        std::fs::write(&enrolled, "{}").unwrap();
        std::fs::write(&status, r#"{"time": 11.0, "state": "ready"}"#).unwrap();
        assert_eq!(reader.poll(11.0, &enrolled, &status), None);
        assert_eq!(reader.poll(12.99, &enrolled, &status), None);

        // At 13.0 with stale timestamp (13.0 - 11.0 == 2.0 >= 2.0), reports offline and polls at 0.35 s.
        assert_eq!(reader.poll(13.0, &enrolled, &status), Some("offline"));
        assert!((reader.next_read - 13.35).abs() < 1e-9);

        // Fresh status switches to ready and caches stat signature.
        // Use a distinct byte length so coarse-mtime filesystems always detect the write.
        std::fs::write(&status, r#"{"time": 13.45, "state": "ready"}"#).unwrap();
        assert_eq!(reader.poll(13.5, &enrolled, &status), Some("ready"));
        assert!((reader.next_read - 13.85).abs() < 1e-9);
        assert!(reader.status_sig.is_some());

        // Same file still fresh at +0.4 s stays ready using cached record.
        assert_eq!(reader.poll(13.9, &enrolled, &status), Some("ready"));

        // Same cached record expires to offline once age >= 2.0 s without rewriting disk.
        assert_eq!(reader.poll(15.5, &enrolled, &status), Some("offline"));

        // Corrupt JSON or unknown state falls back to offline.
        std::fs::write(&status, r#"{"time": 16.0, "state": "unknown_state"}"#).unwrap();
        assert_eq!(reader.poll(16.0, &enrolled, &status), Some("offline"));
        std::fs::write(&status, b"not-json").unwrap();
        assert_eq!(reader.poll(16.4, &enrolled, &status), Some("offline"));

        // Removing enrollment clears cache and restores 3.0 s backoff.
        std::fs::remove_file(&enrolled).unwrap();
        assert_eq!(reader.poll(16.8, &enrolled, &status), None);
        assert!(reader.status_sig.is_none());
        assert!(reader.status_record.is_none());
        assert!((reader.next_read - 19.8).abs() < 1e-9);
    }

    #[test]
    fn draw_b1_badge_state_matches_c4_and_c3_geometry_and_skips_inactive() {
        let compact = Rect {
            x: 0.0,
            y: 0.0,
            width: 536.0,
            height: 240.0,
        };
        let mut draw = BadgeRecorder::default();
        draw_b1_badge_state(&mut draw, None, compact, Some(52.0), Some(24.0)).unwrap();
        draw_b1_badge_state(&mut draw, Some("unknown"), compact, Some(52.0), Some(24.0)).unwrap();
        assert!(draw.ops.is_empty());

        draw_b1_badge_state(&mut draw, Some("ready"), compact, Some(52.0), Some(24.0)).unwrap();
        assert_eq!(draw.ops.len(), 3);
        // C4: width=536 (<1200) => size=16, badge width=128, x=536-24-128=384, y=52.
        assert_eq!(
            draw.ops[0],
            BadgeOp::Rounded {
                rect: (384.0, 52.0, 128.0, float(16.0 * 1.55)),
                roundness: 0.7,
                color: color(10, 18, 25, 220),
            }
        );
        assert_eq!(
            draw.ops[1],
            BadgeOp::Circle {
                center: (float(384.0 + 16.0 * 0.62), float(52.0 + 16.0 * 0.77)),
                radius: float(16.0 * 0.19),
                color: color(96, 232, 162, 255),
            }
        );
        assert_eq!(
            draw.ops[2],
            BadgeOp::Text {
                text: "S3 · CAN 연결".into(),
                position: (float(384.0 + 16.0 * 1.05), float(52.0 + 16.0 * 0.24)),
                size: 16.0,
                color: color(255, 255, 255, 255),
                font: Font::Display,
            }
        );

        // C3 (2160x1080) uses size=24, default x=2160*0.72 - 96 = 1459.2, y=24*0.55 = 13.2.
        let big = Rect {
            x: 0.0,
            y: 0.0,
            width: 2160.0,
            height: 1080.0,
        };
        let mut draw_big = BadgeRecorder::default();
        draw_b1_badge_state(&mut draw_big, Some("error"), big, None, None).unwrap();
        assert_eq!(draw_big.ops.len(), 3);
        assert_eq!(
            draw_big.ops[0],
            BadgeOp::Rounded {
                rect: (
                    float(2160.0 * 0.72 - 96.0),
                    float(24.0 * 0.55),
                    192.0,
                    float(24.0 * 1.55)
                ),
                roundness: 0.7,
                color: color(10, 18, 25, 220),
            }
        );
        assert_eq!(
            draw_big.ops[1],
            BadgeOp::Circle {
                center: (
                    float(2160.0 * 0.72 - 96.0 + 24.0 * 0.62),
                    float(24.0 * 0.55 + 24.0 * 0.77)
                ),
                radius: float(24.0 * 0.19),
                color: color(252, 128, 110, 255),
            }
        );
        assert_eq!(
            draw_big.ops[2],
            BadgeOp::Text {
                text: "S3 · CAN 오류".into(),
                position: (
                    float(2160.0 * 0.72 - 96.0 + 24.0 * 1.05),
                    float(24.0 * 0.55 + 24.0 * 0.24)
                ),
                size: 24.0,
                color: color(255, 255, 255, 255),
                font: Font::Display,
            }
        );
    }
}
