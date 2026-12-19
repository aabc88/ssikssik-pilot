//! Unit tests for the robot face state machine, animation/geometry math,
//! parameter & layout switching policy, tap behavior, and `Draw` output.
use super::*;
use crate::paint::color;
use openpilot_params::Params;
use openpilot_ui_framework::{
    draw::{Draw, TextDraw},
    geometry::{MouseEvent, Point, Rect},
    keys::KeyboardInput,
    text::{Font, Measure},
    widget::{Frame, NavigationQueue, RenderResult, Widget, WidgetState},
    Error,
};
use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
};
use tempfile::tempdir;

const BIG_VIEW: Rect = Rect {
    x: 0.0,
    y: 0.0,
    width: 2160.0,
    height: 1080.0,
};

const COMPACT_VIEW: Rect = Rect {
    x: 0.0,
    y: 0.0,
    width: 536.0,
    height: 240.0,
};

#[derive(Clone, Debug, PartialEq)]
enum Op {
    Fill {
        rect: (f32, f32, f32, f32),
        color: u32,
    },
    Rounded {
        rect: (f32, f32, f32, f32),
        roundness: f32,
        segments: i32,
        color: u32,
    },
    Circle {
        center: (f32, f32),
        radius: f32,
        color: u32,
    },
    Line {
        start: (f32, f32),
        end: (f32, f32),
        thick: f32,
        color: u32,
    },
    TriangleStrip {
        points: Vec<(f32, f32)>,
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
struct Recorder {
    ops: Vec<Op>,
}

impl Recorder {
    fn rounded(&self) -> Vec<((f32, f32, f32, f32), f32, i32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Rounded {
                    rect,
                    roundness,
                    segments,
                    color,
                } => Some((*rect, *roundness, *segments, *color)),
                _ => None,
            })
            .collect()
    }

    fn circles(&self) -> Vec<((f32, f32), f32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Circle {
                    center,
                    radius,
                    color,
                } => Some((*center, *radius, *color)),
                _ => None,
            })
            .collect()
    }

    fn lines(&self) -> Vec<((f32, f32), (f32, f32), f32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Line {
                    start,
                    end,
                    thick,
                    color,
                } => Some((*start, *end, *thick, *color)),
                _ => None,
            })
            .collect()
    }

    fn triangle_strips(&self) -> Vec<(usize, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::TriangleStrip { points, color } => Some((points.len(), *color)),
                _ => None,
            })
            .collect()
    }

    /// Returns main (non-black outline/shadow) styled text draws.
    fn primary_texts(&self) -> Vec<(String, (f32, f32), f32, u32)> {
        let black = color(0, 0, 0, 255);
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Text {
                    text,
                    position,
                    size,
                    color,
                    font,
                } if *color != black => {
                    assert_eq!(*font, Font::Display);
                    Some((text.clone(), *position, *size, *color))
                }
                _ => None,
            })
            .collect()
    }
}

impl Measure for Recorder {
    fn measure(&self, _: Font, text: &str, size: f32, _: f32) -> Point {
        Point {
            x: 0.5 * size * text.chars().count() as f32,
            y: size,
        }
    }
}

impl Draw for Recorder {
    fn text(&mut self, text: TextDraw<'_>) -> Result<(), Error> {
        self.ops.push(Op::Text {
            text: text.text.into(),
            position: (text.position.x, text.position.y),
            size: text.size,
            color: text.color,
            font: text.font,
        });
        Ok(())
    }

    fn rounded(&mut self, rect: Rect, roundness: f32, color: u32) -> Result<(), Error> {
        assert_eq!(roundness, 0.0);
        self.ops.push(Op::Fill {
            rect: (rect.x, rect.y, rect.width, rect.height),
            color,
        });
        Ok(())
    }

    fn rounded_segments(
        &mut self,
        rect: Rect,
        roundness: f32,
        segments: i32,
        color: u32,
        border: bool,
    ) -> Result<(), Error> {
        assert!(!border);
        self.ops.push(Op::Rounded {
            rect: (rect.x, rect.y, rect.width, rect.height),
            roundness,
            segments,
            color,
        });
        Ok(())
    }

    fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
        unreachable!("robot face draws no borders")
    }

    fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
        unreachable!("robot face uses no spinner texture")
    }

    fn scissor(&mut self, _: Option<Rect>) -> Result<(), Error> {
        unreachable!("robot face does not change scissor")
    }

    fn circle(&mut self, center: Point, radius: f32, color: u32) -> Result<(), Error> {
        self.ops.push(Op::Circle {
            center: (center.x, center.y),
            radius,
            color,
        });
        Ok(())
    }

    fn line(&mut self, start: Point, end: Point, thick: f32, color: u32) -> Result<(), Error> {
        self.ops.push(Op::Line {
            start: (start.x, start.y),
            end: (end.x, end.y),
            thick,
            color,
        });
        Ok(())
    }

    fn triangle_strip(&mut self, points: &[Point], color: u32) -> Result<(), Error> {
        self.ops.push(Op::TriangleStrip {
            points: points.iter().map(|p| (p.x, p.y)).collect(),
            color,
        });
        Ok(())
    }
}

#[derive(Default)]
struct MapParams {
    values: HashMap<String, Vec<u8>>,
}

impl MapParams {
    fn set(&mut self, key: &str, value: &[u8]) {
        self.values.insert(key.into(), value.to_vec());
    }
}

impl Read for MapParams {
    fn bytes(&self, key: &str) -> Result<Option<Vec<u8>>, crate::Error> {
        Ok(self.values.get(key).cloned())
    }
}

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-6,
        "{actual} != {expected}"
    );
}

fn moving_signals() -> Signals {
    Signals {
        v_ego: 15.0,
        v_ego_display: 15.0,
        ..Signals::default()
    }
}

#[test]
fn all_25_face_states_round_trip_test_codes_and_have_palettes() {
    assert_eq!(FaceState::from_test_code(0), None);
    assert_eq!(FaceState::from_test_code(-1), None);
    assert_eq!(FaceState::from_test_code(26), None);

    for code in 1..=25 {
        let state = FaceState::from_test_code(code).expect("valid FaceState code");
        assert_eq!(state as i32, code);
        assert!(!state.name().is_empty(), "missing name for {state:?}");
        let palette = eye_palette(state);
        let mid = palette.mid_color().to_le_bytes();
        assert_eq!(mid[0], ((u16::from(palette.center[0]) + u16::from(palette.edge[0])) / 2) as u8);
        assert_eq!(mid[1], ((u16::from(palette.center[1]) + u16::from(palette.edge[1])) / 2) as u8);
        assert_eq!(mid[2], ((u16::from(palette.center[2]) + u16::from(palette.edge[2])) / 2) as u8);
        assert_eq!(mid[3], 255);
    }
    assert_eq!(FaceState::Idle.name(), "평소");
    assert_eq!(FaceState::Engaged.name(), "인게이지");
    assert_eq!(FaceState::Hazard.name(), "비상등");
}

#[test]
fn offroad_live_mode_stays_idle_while_test_mode_shows_expression() {
    let mut engine = Engine::new();
    let sig = Signals {
        dm_alert: true,
        a_ego: -5.0,
        reverse: true,
        engaged: true,
        ..Signals::default()
    };
    engine.update(
        sig,
        false,
        RobotFaceParams {
            enabled: true,
            test: 0,
        },
        10.0,
    );
    assert_eq!(engine.face_state, FaceState::Idle);

    engine.update(
        sig,
        false,
        RobotFaceParams {
            enabled: true,
            test: FaceState::Reverse as i32,
        },
        10.5,
    );
    assert_eq!(engine.face_state, FaceState::Reverse);

    // Invalid out-of-range test code falls back to Idle.
    engine.update(
        sig,
        false,
        RobotFaceParams {
            enabled: true,
            test: 99,
        },
        11.0,
    );
    assert_eq!(engine.face_state, FaceState::Idle);
}

#[test]
fn expression_priority_order_matches_source() {
    let engine = Engine::new();
    let now = 100.0;

    let mut sig = Signals {
        v_ego: 15.0,
        dm_alert: true,
        a_ego: -4.0,
        reverse: true,
        lead_close: true,
        blind_spot: true,
        lane_changing: true,
        lane_change_dir: 1,
        hazard: true,
        left_blinker: true,
        right_blinker: true,
        gas_pressed: true,
        engaged: true,
        sharp_curve: true,
        clamp_active: true,
        parked: true,
        traffic_jam: true,
        standstill: true,
        ..Signals::default()
    };
    assert_eq!(engine.pick_state(sig, true, now), FaceState::DmAlert);

    sig.dm_alert = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::HardBrake);

    sig.a_ego = 0.0;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::Reverse);

    sig.reverse = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::LeadClose);

    sig.lead_close = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::BlindSpot);

    sig.blind_spot = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::LaneChangeRight);
    sig.lane_change_dir = -1;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::LaneChangeLeft);
    sig.lane_change_dir = 0;
    sig.left_blinker = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::LaneChangeRight);
    sig.right_blinker = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::LaneChangeLeft);

    sig.lane_changing = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::Hazard);

    sig.hazard = false;
    sig.left_blinker = true;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::BlinkerLeft);

    sig.left_blinker = false;
    sig.right_blinker = true;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::BlinkerRight);

    sig.right_blinker = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::GasOverride);

    sig.gas_pressed = false;
    sig.a_ego = 2.5;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::HardAccel);

    sig.a_ego = 0.0;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::SharpCurve);

    sig.sharp_curve = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::Clamp);

    sig.clamp_active = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::Parked);

    sig.parked = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::TrafficJam);

    sig.traffic_jam = false;
    // Engaged + standstill stays Engaged so the HUD remains visible.
    assert_eq!(engine.pick_state(sig, true, now), FaceState::Engaged);

    sig.engaged = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::Waiting);

    sig.standstill = false;
    assert_eq!(engine.pick_state(sig, true, now), FaceState::Idle);
}

#[test]
fn transient_transitions_trigger_cleanly_and_expire() {
    let live = RobotFaceParams {
        enabled: true,
        test: 0,
    };
    let mut engine = Engine::new();

    // First frame establishes baselines without firing transient expressions.
    let base = Signals {
        v_ego: 0.0,
        standstill: true,
        engaged: false,
        dm_alert: false,
        lead_present: false,
        ..Signals::default()
    };
    engine.update(base, true, live, 10.0);
    assert_eq!(engine.face_state, FaceState::Waiting);

    // First departure of the drive shows Hello (not Departing) for 3s.
    let moving = moving_signals();
    engine.update(moving, true, live, 11.0);
    assert_eq!(engine.face_state, FaceState::Hello);
    engine.update(moving, true, live, 13.9);
    assert_eq!(engine.face_state, FaceState::Hello);
    engine.update(moving, true, live, 14.0);
    assert_eq!(engine.face_state, FaceState::Idle);

    // Second departure in the same drive shows Departing (already greeted).
    engine.update(base, true, live, 15.0);
    engine.update(moving, true, live, 16.0);
    assert_eq!(engine.face_state, FaceState::Departing);
    engine.update(moving, true, live, 19.0);
    assert_eq!(engine.face_state, FaceState::Idle);

    // Going offroad resets greeting for the next drive.
    engine.update(base, false, live, 20.0);
    engine.update(moving, true, live, 21.0);
    assert_eq!(engine.face_state, FaceState::Hello);

    // Engage -> Disengage triggers Disengaged for 3s and records engage_time.
    let mut engaged = moving;
    engaged.engaged = true;
    engine.update(engaged, true, live, 25.0);
    assert_eq!(engine.face_state, FaceState::Engaged);
    close(engine.engage_time, 25.0);
    engine.update(moving, true, live, 26.0);
    assert_eq!(engine.face_state, FaceState::Disengaged);
    engine.update(moving, true, live, 29.0);
    assert_eq!(engine.face_state, FaceState::Idle);

    // DM alert -> clear triggers DmClear for 3s.
    let mut dm = moving;
    dm.dm_alert = true;
    engine.update(dm, true, live, 30.0);
    assert_eq!(engine.face_state, FaceState::DmAlert);
    engine.update(moving, true, live, 31.0);
    assert_eq!(engine.face_state, FaceState::DmClear);
    engine.update(moving, true, live, 34.0);
    assert_eq!(engine.face_state, FaceState::Idle);

    // Cut-in: sudden lead within 25m shows CutIn for 2s.
    let mut cut_in = moving;
    cut_in.lead_present = true;
    cut_in.lead_d_rel = 18.0;
    cut_in.lead_v_lead = 14.0;
    engine.update(cut_in, true, live, 40.0);
    assert_eq!(engine.face_state, FaceState::CutIn);
    engine.update(cut_in, true, live, 41.9);
    assert_eq!(engine.face_state, FaceState::CutIn);
    engine.update(cut_in, true, live, 42.0);
    assert_eq!(engine.face_state, FaceState::Idle);

    // Lead departed while ego is stopped shows LeadDeparted for 3s.
    let mut stopped_lead = base;
    stopped_lead.lead_present = true;
    stopped_lead.lead_d_rel = 10.0;
    stopped_lead.lead_v_lead = 0.2;
    engine.update(stopped_lead, true, live, 50.0);
    stopped_lead.lead_v_lead = 2.0;
    engine.update(stopped_lead, true, live, 51.0);
    assert_eq!(engine.face_state, FaceState::LeadDeparted);
    engine.update(stopped_lead, true, live, 54.0);
    assert_eq!(engine.face_state, FaceState::Waiting);
}

#[test]
fn test_preview_times_out_after_10s_only_when_toggle_off() {
    let mut engine = Engine::new();

    // When RobotFaceUI is ON, test mode never times out.
    let toggled_on = RobotFaceParams {
        enabled: true,
        test: FaceState::Hello as i32,
    };
    assert!(!engine.check_test_timeout(toggled_on, 100.0));
    assert!(!engine.check_test_timeout(toggled_on, 200.0));
    assert_eq!(engine.test_since, None);

    // When RobotFaceUI is OFF, test mode previews for 10s then requests reset.
    let preview = RobotFaceParams {
        enabled: false,
        test: FaceState::HardBrake as i32,
    };
    assert!(!engine.check_test_timeout(preview, 10.0));
    assert_eq!(engine.test_since, Some(10.0));
    assert!(!engine.check_test_timeout(preview, 19.5));
    // Changing the test selection restarts the 10s timer.
    let preview2 = RobotFaceParams {
        enabled: false,
        test: FaceState::Hazard as i32,
    };
    assert!(!engine.check_test_timeout(preview2, 19.5));
    assert_eq!(engine.test_since, Some(19.5));
    assert!(!engine.check_test_timeout(preview2, 29.0));
    assert!(engine.check_test_timeout(preview2, 29.5));
    assert_eq!(engine.test_since, None);
}

#[test]
fn scales_and_lean_offset_match_source() {
    let (scale, hud, motion) = compute_scales(1080.0);
    close(scale, 1.0);
    close(hud, 1.0);
    close(motion, 1.0);

    let (scale, hud, motion) = compute_scales(240.0);
    close(scale, 240.0 / 1080.0);
    close(hud, HUD_SCALE_MIN);
    close(motion, MOTION_SCALE_MIN);

    // Clamps to SCALE_MIN and SCALE_MAX.
    close(compute_scales(10.0).0, SCALE_MIN);
    close(compute_scales(5000.0).0, SCALE_MAX);

    // Positive lateral accel (right turn) leans face to the left (negative x).
    close(lean_offset(1.0, 1.0), -70.0);
    close(lean_offset(-1.0, 1.0), 70.0);
    close(lean_offset(5.0, 1.0), -180.0);
    close(lean_offset(-5.0, 0.5), 90.0);
    close(lean_offset(f64::NAN, 1.0), 0.0);
    close(lean_offset(f64::INFINITY, 1.0), 0.0);
}

#[test]
fn eye_transform_and_geometry_match_source() {
    let moving = moving_signals();
    let stopped = Signals {
        v_ego: 0.0,
        standstill: true,
        ..Signals::default()
    };

    // Engaged moving vs standstill.
    let tr_move = eye_transform(FaceState::Engaged, moving, 0.0, 293.76, 367.2, 1.0);
    close(tr_move.scale_y, 0.72);
    close(tr_move.off_y, -367.2 * 0.04);

    let tr_stop = eye_transform(FaceState::Engaged, stopped, 0.0, 293.76, 367.2, 1.0);
    close(tr_stop.scale_y, 0.55);

    // Blinkers and lane changes shift gaze/offset in the turn direction.
    let tr_left = eye_transform(FaceState::BlinkerLeft, moving, 0.0, 200.0, 250.0, 1.0);
    close(tr_left.gaze_x, -70.0);
    let tr_lc_right = eye_transform(FaceState::LaneChangeRight, moving, 0.0, 200.0, 250.0, 1.0);
    close(tr_lc_right.off_x, 20.0);
    close(tr_lc_right.gaze_x, 80.0);

    // Normal blink closes eyes during the last 0.12s of the 2.2s period.
    let mid_blink = BLINK_PERIOD_SEC - BLINK_DURATION_SEC * 0.5;
    let open = eye_geometry(BIG_VIEW, FaceState::Idle, moving, 0.0, 1.0);
    let closed = eye_geometry(BIG_VIEW, FaceState::Idle, moving, mid_blink, 1.0);
    assert!(closed.scale_y < open.scale_y * 0.1);

    // TrafficJam uses the slower 4.0s blink period (open at 2.14s, closed at 3.94s).
    let jam_open = eye_geometry(BIG_VIEW, FaceState::TrafficJam, moving, mid_blink, 1.0);
    let jam_closed = eye_geometry(
        BIG_VIEW,
        FaceState::TrafficJam,
        moving,
        TRAFFIC_JAM_BLINK_PERIOD - BLINK_DURATION_SEC * 0.5,
        1.0,
    );
    assert!(jam_closed.scale_y < jam_open.scale_y * 0.1);

    // Alert/parked states do not blink or breathe.
    let brake = eye_geometry(BIG_VIEW, FaceState::HardBrake, moving, mid_blink, 1.0);
    close(brake.scale_x, 1.35);
    close(brake.scale_y, 1.35);
    let parked = eye_geometry(BIG_VIEW, FaceState::Parked, stopped, mid_blink, 1.0);
    close(parked.scale_x, 1.0);
    close(parked.scale_y, 0.10);
}

#[test]
fn lane_flow_advances_with_speed_and_clamps_dt() {
    let mut engine = Engine::new();
    let live = RobotFaceParams {
        enabled: true,
        test: 0,
    };
    let mut sig = moving_signals();
    sig.v_ego = 10.0;
    sig.engaged = true;
    engine.update(sig, true, live, 1.0);

    // First call initializes timestamp with dt = 0.
    engine.advance_lane_flow(1.0);
    close(engine.lane_flow, 0.0);

    // 0.05s at 10 m/s: +0.05 * 10 * 0.18 = 0.09.
    engine.advance_lane_flow(1.05);
    close(engine.lane_flow, 0.09);

    // Large pause clamps dt to 0.1s: +0.1 * 10 * 0.18 = 0.18 -> 0.27.
    engine.advance_lane_flow(5.0);
    close(engine.lane_flow, 0.27);

    // Stopped car freezes flow.
    engine.sig.v_ego = 0.0;
    engine.advance_lane_flow(5.05);
    close(engine.lane_flow, 0.27);
}

#[test]
fn replaces_main_content_matches_big_ui_layout_policy() {
    let off = RobotFaceParams {
        enabled: false,
        test: 0,
    };
    let on = RobotFaceParams {
        enabled: true,
        test: 0,
    };
    let test_only = RobotFaceParams {
        enabled: false,
        test: FaceState::Hello as i32,
    };

    assert!(!off.is_active());
    assert!(on.is_active());
    assert!(test_only.is_active());

    // Home/Onroad replaced when active; Settings is never replaced.
    assert!(!replaces_main_content(off.is_active(), false));
    assert!(!replaces_main_content(off.is_active(), true));
    assert!(replaces_main_content(on.is_active(), false));
    assert!(!replaces_main_content(on.is_active(), true));
    assert!(replaces_main_content(test_only.is_active(), false));
    assert!(!replaces_main_content(test_only.is_active(), true));
}

#[test]
fn read_params_and_gap_refresh_follow_contract() {
    let mut mock = MapParams::default();
    assert_eq!(
        read_params(&mock).unwrap(),
        RobotFaceParams {
            enabled: false,
            test: 0
        }
    );

    mock.set("RobotFaceUI", b"1");
    mock.set("RobotFaceTest", b"99");
    assert_eq!(
        read_params(&mock).unwrap(),
        RobotFaceParams {
            enabled: true,
            test: 25
        }
    );

    mock.set("RobotFaceTest", b"not-a-number");
    assert_eq!(read_params(&mock).unwrap().test, 0);

    // Verify real openpilot_params registry accepts RobotFaceUI and RobotFaceTest.
    let tmp = tempdir().unwrap();
    let real = Params::open(tmp.path(), "d").unwrap();
    real.put_bool("RobotFaceUI", true).unwrap();
    real.put("RobotFaceTest", b"9").unwrap();
    assert_eq!(
        read_params(&real).unwrap(),
        RobotFaceParams {
            enabled: true,
            test: 9
        }
    );

    // Gap refresh clamps LongitudinalPersonality + 1 to 1..=4 and throttles at 0.5s.
    let mut engine = Engine::new();
    assert_eq!(engine.gap_level, 3);
    mock.set("LongitudinalPersonality", b"0");
    engine.refresh_gap(1.0, &mock);
    assert_eq!(engine.gap_level, 1);
    mock.set("LongitudinalPersonality", b"3");
    engine.refresh_gap(1.2, &mock);
    assert_eq!(engine.gap_level, 1);
    engine.refresh_gap(1.5, &mock);
    assert_eq!(engine.gap_level, 4);
}

#[test]
fn tap_release_inside_face_rect_fires_sidebar_toggle() {
    struct TapHost {
        state: WidgetState,
        engine: Engine,
    }
    impl Widget for TapHost {
        fn state(&self) -> &WidgetState {
            &self.state
        }
        fn state_mut(&mut self) -> &mut WidgetState {
            &mut self.state
        }
        fn paint(&mut self, frame: &Frame<'_>, draw: &mut dyn Draw) -> Result<RenderResult, Error> {
            self.engine.paint(
                draw,
                self.state.rect,
                frame.monotonic,
                false,
                true,
                RobotFaceParams {
                    enabled: true,
                    test: 0,
                },
            )?;
            Ok(RenderResult::None)
        }
    }

    let toggled = Rc::new(Cell::new(0_u32));
    let counter = toggled.clone();
    let mut host = TapHost {
        state: WidgetState::default(),
        engine: Engine::new(),
    };
    host.set_rect(BIG_VIEW);
    host.state.click = Some(Box::new(move || counter.set(counter.get() + 1)));

    let keyboard = KeyboardInput::default();
    let navigation = NavigationQueue::default();
    let mut draw = Recorder::default();

    let run = |host: &mut TapHost, draw: &mut Recorder, events: &[MouseEvent]| {
        let frame = Frame {
            index: 1,
            now: 1.0,
            monotonic: 1.0,
            keyboard: &keyboard,
            navigation: &navigation,
            dt: 0.05,
            target_fps: 20.0,
            awake: true,
            events,
            last_event: events.last().copied().unwrap_or_default(),
            cursor: Point::default(),
            wheel: 0.0,
            show_touches: false,
        };
        host.render(&frame, draw).unwrap();
    };

    // Press + release inside the robot face triggers the click callback once.
    let inside = Point { x: 500.0, y: 500.0 };
    run(
        &mut host,
        &mut draw,
        &[MouseEvent {
            pos: inside,
            slot: 0,
            pressed: true,
            released: false,
            down: true,
            time: 1.0,
        }],
    );
    assert_eq!(toggled.get(), 0);
    run(
        &mut host,
        &mut draw,
        &[MouseEvent {
            pos: inside,
            slot: 0,
            pressed: false,
            released: true,
            down: false,
            time: 1.05,
        }],
    );
    assert_eq!(toggled.get(), 1);

    // Press inside, drag outside and release does not toggle sidebar.
    let outside = Point {
        x: 2500.0,
        y: 500.0,
    };
    run(
        &mut host,
        &mut draw,
        &[
            MouseEvent {
                pos: inside,
                slot: 0,
                pressed: true,
                released: false,
                down: true,
                time: 2.0,
            },
            MouseEvent {
                pos: outside,
                slot: 0,
                pressed: false,
                released: true,
                down: false,
                time: 2.05,
            },
        ],
    );
    assert_eq!(toggled.get(), 1);
}

#[test]
fn paint_idle_draws_background_two_eyes_highlights_and_sparkles() {
    let mut engine = Engine::new();
    let mut draw = Recorder::default();
    let snap = RobotFaceParams {
        enabled: true,
        test: 0,
    };
    engine
        .paint(&mut draw, BIG_VIEW, 0.5, false, true, snap)
        .unwrap();

    assert_eq!(
        draw.ops[0],
        Op::Fill {
            rect: (0.0, 0.0, 2160.0, 1080.0),
            color: color(0, 0, 0, 255),
        }
    );
    // 2 eyes x (glow + edge + mid + center + upper shadow band) = 10 rounded rects.
    let rounded = draw.rounded();
    assert_eq!(rounded.len(), 10);
    let palette = eye_palette(FaceState::Idle);
    assert_eq!((rounded[0].1, rounded[0].2, rounded[0].3), (0.6, 16, palette.glow_color()));
    assert_eq!((rounded[1].1, rounded[1].2, rounded[1].3), (0.55, 16, palette.edge_color()));
    assert_eq!(rounded[2].3, palette.mid_color());
    assert_eq!(rounded[3].3, palette.center_color());
    assert_eq!((rounded[4].1, rounded[4].2, rounded[4].3), (0.5, 12, color(120, 80, 50, 45)));

    // Sparkles drawn as 4-vertex diamond triangle strips; no HUD or banner text in live Idle.
    assert!(!draw.triangle_strips().is_empty());
    assert!(draw.triangle_strips().iter().all(|(len, _)| *len == 4));
    assert!(draw.primary_texts().is_empty());
}

#[test]
fn paint_engaged_draws_wheel_flash_then_eyes_lane_lines_and_hud() {
    let mut engine = Engine::new();
    let live = RobotFaceParams {
        enabled: true,
        test: 0,
    };
    // Prime engaged_prev = false, then transition to engaged at t = 10.0.
    let mut sig = moving_signals();
    sig.v_ego = 20.0;
    sig.v_ego_display = 20.0; // 72 km/h
    sig.v_cruise_kph = 80.0;
    engine.update(sig, true, live, 9.5);
    sig.engaged = true;
    engine.gap_level = 2;
    engine.update(sig, true, live, 10.0);

    // At t = 10.2 (< 0.8s after engage): wheel flash + lane lines + HUD, no eye layers.
    let mut draw = Recorder::default();
    engine
        .paint(&mut draw, BIG_VIEW, 10.2, true, true, live)
        .unwrap();
    // Only the 4 HUD gap bars use rounded_segments during wheel flash.
    let bars = draw.rounded();
    assert_eq!(bars.len(), 4);
    assert_eq!(bars[0].3, color(0x16, 0x7F, 0x40, 255));
    assert_eq!(bars[1].3, color(0x16, 0x7F, 0x40, 255));
    assert_eq!(bars[2].3, color(255, 255, 255, 60));
    assert_eq!(bars[3].3, color(255, 255, 255, 60));

    // Wheel flash + HUD wheel draw spokes and lane lines.
    assert!(draw.lines().len() >= 16 + 3 + 3);
    let texts: Vec<_> = draw
        .primary_texts()
        .into_iter()
        .map(|(text, _, _, _)| text)
        .collect();
    assert_eq!(texts, ["72", "km/h", "SET", "80"]);

    // At t = 11.3 (>= 0.8s after engage, outside blink window): mint eyes replace wheel flash.
    let mut draw = Recorder::default();
    engine
        .paint(&mut draw, BIG_VIEW, 11.3, true, false, live)
        .unwrap();
    // 10 eye rounded rects + 4 HUD gap bars = 14.
    assert_eq!(draw.rounded().len(), 14);
    let texts: Vec<_> = draw
        .primary_texts()
        .into_iter()
        .map(|(text, _, _, _)| text)
        .collect();
    // 20 m/s * 2.23694 = 44.7388 -> 45 mph; 80 kph * 0.621371 = 49.70968 -> 50.
    assert_eq!(texts, ["45", "mph", "SET", "50"]);

    // Without cruise set speed (0.0), SET label and target speed are hidden.
    engine.sig.v_cruise_kph = 0.0;
    let mut draw = Recorder::default();
    engine
        .paint(&mut draw, BIG_VIEW, 11.5, true, true, live)
        .unwrap();
    let texts: Vec<_> = draw
        .primary_texts()
        .into_iter()
        .map(|(text, _, _, _)| text)
        .collect();
    assert_eq!(texts, ["72", "km/h"]);
}

#[test]
fn paint_onroad_curve_shows_lat_accel_and_offroad_hides_it() {
    let mut engine = Engine::new();
    let live = RobotFaceParams {
        enabled: true,
        test: 0,
    };
    let mut sig = moving_signals();
    sig.lat_accel = -1.54;
    engine.update(sig, true, live, 5.0);

    let mut onroad = Recorder::default();
    engine
        .paint(&mut onroad, BIG_VIEW, 5.0, true, true, live)
        .unwrap();
    let primary = onroad.primary_texts();
    assert_eq!(primary.len(), 1);
    assert_eq!(primary[0].0, "횡가속도 1.5 m/s²");
    assert!(primary[0].1 .1 < 250.0);
    assert_eq!(primary[0].2, 48.0);

    // Offroad never renders lateral acceleration text.
    let mut offroad = Recorder::default();
    engine
        .paint(&mut offroad, BIG_VIEW, 5.0, false, true, live)
        .unwrap();
    assert!(offroad.primary_texts().is_empty());
}

#[test]
fn paint_blinker_hazard_hard_accel_parked_and_test_banner() {
    let mut engine = Engine::new();

    // BlinkerLeft draws orange chevron lines on the left side.
    let snap = RobotFaceParams {
        enabled: false,
        test: FaceState::BlinkerLeft as i32,
    };
    engine.check_test_timeout(snap, 10.0);
    engine.update(Signals::default(), false, snap, 10.0);
    let mut draw = Recorder::default();
    engine
        .paint(&mut draw, BIG_VIEW, 12.2, false, true, snap)
        .unwrap();
    let chevron_lines = draw.lines();
    assert_eq!(chevron_lines.len(), 6);
    for pair in chevron_lines.chunks_exact(2) {
        let ((b0_x, _), (tip0_x, tip0_y), _, _) = pair[0];
        let ((tip1_x, tip1_y), (b1_x, _), _, _) = pair[1];
        assert_eq!((tip0_x, tip0_y), (tip1_x, tip1_y));
        assert!(tip0_x < b0_x && tip1_x < b1_x);
        assert!(b0_x < BIG_VIEW.width / 2.0);
    }
    let texts: Vec<_> = draw
        .primary_texts()
        .into_iter()
        .map(|(text, _, _, _)| text)
        .collect();
    assert_eq!(texts, ["표정 테스트: 왼쪽 방향지시등 (8초 후 자동 복귀)"]);

    // When toggle is ON, test banner omits countdown suffix.
    let snap_on = RobotFaceParams {
        enabled: true,
        test: FaceState::Hazard as i32,
    };
    engine.check_test_timeout(snap_on, 12.2);
    engine.update(Signals::default(), false, snap_on, 12.2);
    let mut draw = Recorder::default();
    engine
        .paint(&mut draw, BIG_VIEW, 12.2, false, true, snap_on)
        .unwrap();
    // Hazard draws chevrons on both sides and suppresses sparkles.
    assert_eq!(draw.lines().len(), 10);
    assert!(draw.triangle_strips().is_empty());
    let texts: Vec<_> = draw
        .primary_texts()
        .into_iter()
        .map(|(text, _, _, _)| text)
        .collect();
    assert_eq!(texts, ["표정 테스트: 비상등"]);

    // HardAccel draws 4 speed lines and suppresses sparkles.
    let snap_accel = RobotFaceParams {
        enabled: true,
        test: FaceState::HardAccel as i32,
    };
    engine.update(Signals::default(), false, snap_accel, 13.0);
    let mut draw = Recorder::default();
    engine
        .paint(&mut draw, BIG_VIEW, 13.0, false, true, snap_accel)
        .unwrap();
    assert_eq!(draw.lines().len(), 4);
    assert!(draw.triangle_strips().is_empty());

    // Parked on compact height (240px): eye height 240*0.34*0.10 = 8.16 < 20*0.5 = 10,
    // so shadow band and highlights are omitted (8 rounded rects, 0 circles, 0 sparkles).
    let snap_parked = RobotFaceParams {
        enabled: true,
        test: FaceState::Parked as i32,
    };
    engine.update(Signals::default(), false, snap_parked, 14.0);
    let mut draw = Recorder::default();
    engine
        .paint(&mut draw, COMPACT_VIEW, 14.0, false, true, snap_parked)
        .unwrap();
    assert_eq!(draw.rounded().len(), 8);
    assert!(draw.circles().is_empty());
    assert!(draw.triangle_strips().is_empty());
}
