//! Screen 8 is a presentation layer. Nothing here updates planning or control.
mod cues;
mod hud;
mod road;
mod vehicles;

use crate::{
    config::CLUSTER_SCREEN_MODE_SURROUND,
    models::ClusterUiState,
    renderer::{ClusterUiRenderer, FrameClock, ModelResource},
    scene::{ClusterScene, MeshStrip},
};
use openpilot_startup_ui::renderer::ShaderResource;
use std::sync::Arc;

pub(super) struct Lines {
    pub shift: f64,
    pub edges: Vec<MeshStrip>,
    pub markings: Vec<MeshStrip>,
}

#[derive(Default)]
struct Stop {
    since: Option<f64>,
    pending: Option<(u64, f64)>,
    layout: u64,
    lines: Option<Arc<Lines>>,
}

#[derive(Default)]
pub(super) struct Display {
    models: [Option<ModelResource>; 7],
    attempted: [bool; 7],
    shader: Option<ShaderResource>,
    failed: bool,
    motion: Motion,
}
#[derive(Default)]
struct Motion {
    active: bool,
    k8: bool,
    now: f64,
    last: Option<f64>,
    stop: Stop,
    pulse: cues::Pulse,
    lead: cues::Lead,
    shapes: vehicles::Shapes,
    route: road::Route,
    lamps: [bool; 3],
    blind: [f64; 2],
}

impl Display {
    pub(super) fn reset_motion(&mut self) {
        if self.motion.active {
            self.motion = Motion::default();
        }
    }
    /// Retain only geometry, not the surrounding targets or path. Layout
    /// changes must persist so a transient missing line does not flash.
    pub(super) fn lines_for(
        &mut self,
        s: &ClusterUiState,
        scene: &ClusterScene,
        enabled: bool,
    ) -> Option<Arc<Lines>> {
        let t = self.motion.now;
        let stop = &mut self.motion.stop;
        if !enabled
            || !self.motion.active
            || !(0.0..=0.18).contains(&s.speed_kph)
            || s.lane_change_phase == "changing"
            || s.surround_view_active
        {
            *stop = Stop::default();
            return None;
        }
        if t - *stop.since.get_or_insert(t) < 0.35 {
            return None;
        }
        let layout = s.lanes.iter().take(10).fold(0u64, |key, lane| {
            (key << 5)
                | (u64::from(lane.visible) << 4)
                | (u64::from(lane.style == "solid") << 3)
                | (u64::from(lane.color == crate::config::YELLOW) << 2)
                | (u64::from(s.left_road_edge_points.is_empty()) << 1)
                | u64::from(s.right_road_edge_points.is_empty())
        });
        if stop.lines.is_some() {
            if stop.layout == layout {
                stop.pending = None;
                return stop.lines.clone();
            }
            if stop.pending.is_none_or(|(id, _)| id != layout) {
                stop.pending = Some((layout, t));
            }
            if stop.pending.is_some_and(|(_, since)| t - since < 0.6) {
                return stop.lines.clone();
            }
        }
        stop.layout = layout;
        stop.pending = None;
        stop.lines = Some(Arc::new(Lines {
            shift: scene.scene_shift_x_m,
            edges: scene.road_edges.clone(),
            markings: scene.lane_markings.clone(),
        }));
        stop.lines.clone()
    }
}

impl ClusterUiRenderer {
    pub(super) fn prepare_surround(
        &mut self,
        s: &ClusterUiState,
        clock: FrameClock,
        lights: (bool, bool),
    ) {
        let t = clock.monotonic;
        let enabled = self.screen_mode == CLUSTER_SCREEN_MODE_SURROUND;
        let k8 = s.car_fingerprint == "KIA_K8_HEV_PE";
        if k8 {
            self.load_display_model(0);
        }
        if enabled {
            self.load_display_model(1);
        }
        let drive = s.onroad
            && matches!(
                s.gear_text.as_deref(),
                Some("D" | "L" | "B" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8")
            );
        let m = &mut self.surround.motion;
        if !drive
            || m.active != enabled
            || m.k8 != k8
            || m.last
                .is_some_and(|last| !(0.0..=0.4).contains(&(t - last)))
        {
            *m = Motion::default();
        }
        m.active = drive && enabled;
        m.k8 = k8;
        let dt = m.last.map_or(1. / 30., |last| t - last);
        m.now = t;
        m.last = Some(t);
        m.lamps = if drive && k8 {
            s.surround
                .rear_lamps
                .unwrap_or([lights.0, lights.1, s.surround.brake_lights])
        } else {
            [lights.0, lights.1, false]
        };
        if drive {
            m.pulse.update(t, m.lamps);
        }
        if !m.active {
            return;
        }
        for (value, active) in m
            .blind
            .iter_mut()
            .zip([s.left_blindspot, s.right_blindspot])
        {
            *value = (*value + if active { dt / 0.47 } else { -dt / 0.70 }).clamp(0., 1.);
        }
        m.lead.update(t, s);
        m.route.update(s, t);
        m.shapes.advance(t);
        for icon in &s.surround.icons {
            if (2..=6).contains(&icon.kind) {
                self.load_display_model(usize::from(icon.kind));
            }
        }
    }
}
