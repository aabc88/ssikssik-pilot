//! ssikK8 object classes are visual hints. Only a unique, spatially
//! compatible OEM icon is allowed to relabel a visible track.
use crate::{
    config::{CLUSTER_RADAR_SOURCE_COLOR_DEFAULT, CLUSTER_SCREEN_MODE_SURROUND},
    models::{ClusterUiState, DisplayIcon},
    renderer::{
        gear::vehicle::{bake, park_material, MODELS},
        world::obj::ObjMesh,
        ClusterUiRenderer, Result,
    },
    scene::{
        longitudinal_render_distance_scale, model_line_lateral_at_forward,
        render_relative_forward_m_from_scene, ClusterScene, Vec3, VehicleBox,
    },
};
use num_traits::ToPrimitive;
use std::collections::BTreeMap;

const MESHES: [(&str, [f64; 3]); 7] = [
    ("k8/k8_cluster.obj", [1.88 * 0.85, 5.05 * 0.85, 1.48 * 0.85]),
    ("road_users/sedan.obj", [1.82, 4.35, 1.35]),
    ("road_users/truck.obj", [2.32, 6.59, 3.0]),
    ("road_users/person.obj", [0.62, 0.59, 1.73]),
    ("road_users/bicycle.obj", [0.61, 1.77, 1.59]),
    ("road_users/motorcycle.obj", [0.81, 1.99, 1.51]),
    ("road_users/cone.obj", [0.45, 0.45, 0.72]),
];

fn matches(icon: &DisplayIcon, x: f64, y: f64) -> bool {
    if icon.distance <= 0.2 || x.abs() <= 0.2 || (x < 0.) != (icon.zone >= 4) {
        return false;
    }
    if icon.zone >= 2 {
        if icon.lateral < 0.4 || (y < 0.) != matches!(icon.zone, 2 | 4) {
            return false;
        }
    } else if y.abs() > 1.9 {
        return false;
    }
    let truck = icon.kind == 2 && matches!(icon.zone, 2 | 3);
    (x.abs() - icon.distance).abs() <= if truck { 2.65 } else { 1.5 }
        && (y.abs() - icon.lateral).abs() <= if truck { 0.85 } else { 1. }
}

#[derive(Default)]
struct Shape {
    last: f64,
    x: f64,
    y: f64,
    candidate: u8,
    since: u64,
    stamp: u64,
    samples: u8,
    confirmed: u8,
    confirmed_at: f64,
}
impl Shape {
    fn observe(&mut self, t: f64, x: f64, y: f64, stamp: u64, kind: u8, direct: bool) -> usize {
        if (self.x - x).abs() > 2. + 45. * (t - self.last)
            || (self.y - y).abs() > 1.5
            || (t - self.last) > 0.3
            || t < self.last
        {
            *self = Self::default();
        }
        self.last = t;
        self.x = x;
        self.y = y;
        if kind > 0 && stamp > self.stamp {
            if kind != self.candidate || stamp - self.stamp > 300_000_000 {
                self.candidate = kind;
                self.since = stamp;
                self.samples = 0;
            }
            self.stamp = stamp;
            self.samples = self.samples.saturating_add(1);
            let vulnerable = matches!(kind, 3..=5);
            let initial = self.confirmed == 0;
            let fast = initial || (vulnerable && !matches!(self.confirmed, 3..=5));
            if kind == self.confirmed
                || (initial && direct && vulnerable)
                || (fast && self.samples >= 2)
                || (self.samples >= 3 && stamp - self.since >= 200_000_000)
            {
                self.confirmed = kind;
                self.confirmed_at = t;
            }
        }
        if self.confirmed > 2 && t - self.confirmed_at > 0.30 {
            self.confirmed = 0;
        }
        usize::from(self.confirmed.max(1))
    }
}

#[derive(Default)]
pub(super) struct Shapes(BTreeMap<String, Shape>);
impl Shapes {
    pub fn advance(&mut self, t: f64) {
        self.0.retain(|_, v| (0.0..=0.30).contains(&(t - v.last)));
    }
    fn classify(
        &mut self,
        t: f64,
        v: &VehicleBox,
        s: &ClusterUiState,
        scene: &ClusterScene,
    ) -> usize {
        if s.car_fingerprint != "KIA_K8_HEV_PE"
            || v.label.is_empty()
            || v.source.starts_with("modelV2")
        {
            return 1;
        }
        let direct = matches!(v.source.as_str(), "carState" | "CAN 0x162" | "CAN 0x1ea");
        let detection = s
            .detected_vehicles
            .iter()
            .find(|d| d.label == v.label && d.source == v.source);
        let point = s
            .radar_points
            .iter()
            .find(|p| p.label == v.label && p.valid == Some(1));
        let (x, y) = if let Some(d) = detection {
            (d.longitudinal_m, d.lateral_m)
        } else if let Some(p) = point {
            (p.longitudinal_m, p.lateral_m)
        } else {
            return 1;
        };
        let labels = ["FF", "FF_ALT", "LF", "RF", "LR", "RR"];
        let mut candidates = s.surround.icons.iter().filter(|i| {
            matches(i, x, y)
                && (!direct
                    || labels
                        .get(usize::from(i.zone))
                        .is_some_and(|label| *label == v.label))
        });
        let mut kind = 0;
        if let (Some(icon), None) = (candidates.next(), candidates.next()) {
            let duplicate = scene.vehicles.iter().any(|other| {
                other.source == v.source
                    && other.label != v.label
                    && matches(
                        icon,
                        other.longitudinal_m.unwrap_or(0.),
                        other.center.x + scene.scene_shift_x_m,
                    )
            });
            if !duplicate {
                kind = icon.kind;
            }
        }
        let key = detection.and_then(|d| d.radar_track_id).map_or_else(
            || format!("{}:{}", v.source, v.label),
            |id| format!("track:{id}"),
        );
        self.0
            .entry(key)
            .or_default()
            .observe(t, x, y, s.surround.icon_stamp, kind, direct)
    }
}

fn road_heading(v: &mut VehicleBox, s: &ClusterUiState) {
    if v.cut_in
        || v.forward_y <= 0.
        || v.longitudinal_m.unwrap_or(0.) <= 0.
        || v.absolute_speed_kph.is_some_and(|speed| speed < 0.)
        || v.source == "carState"
        || s.detected_vehicles.iter().any(|d| {
            d.label == v.label && d.lateral_speed_mps.is_some_and(|speed| speed.abs() >= 2.)
        })
        || s.radar_points.iter().any(|p| {
            p.label == v.label && p.lateral_speed_mps.is_some_and(|speed| speed.abs() >= 2.)
        })
    {
        return;
    }
    let scale = longitudinal_render_distance_scale(s);
    let y = render_relative_forward_m_from_scene(v.center.y, scale);
    let half = 0.30 * v.length_m / scale;
    let width = s.lane_width_m.clamp(2.4, 4.6);
    let mut adjacent: [Option<(f64, f64)>; 2] = [None, None];
    for l in s.lanes.iter().filter(|l| l.visible) {
        let p = &l.model_points;
        let (Some(first), Some(last)) = (p.first(), p.last()) else {
            continue;
        };
        let a = (y - half).max(first.forward_m);
        let b = (y + half).min(last.forward_m);
        if b - a < 2. || !(first.forward_m..=last.forward_m).contains(&y) {
            continue;
        }
        let x = |d| model_line_lateral_at_forward(p, d, l.model_lateral_shift_m);
        let (Some(mid), Some(near), Some(far)) = (x(y), x(a), x(b)) else {
            continue;
        };
        let offset = mid - v.center.x;
        let slot = &mut adjacent[usize::from(offset > 0.)];
        if offset.abs() < width && slot.is_none_or(|(prev, _)| prev.abs() > offset.abs()) {
            *slot = Some((offset, (far - near) / ((b - a) * scale)));
        }
    }
    let (angle, weight) = match adjacent {
        [Some((l, m)), Some((r, n))] if r - l > 0.01 => ((m + (n - m) * (-l / (r - l))).atan(), 1.),
        [Some((x, m)), _] | [_, Some((x, m))] => {
            (m.atan(), (2. * (1. - x.abs() / width)).clamp(0., 1.))
        }
        _ => return,
    };
    let heading = v.forward_x.atan2(v.forward_y);
    let (sin, cos) = (heading + (angle - heading) * weight).sin_cos();
    v.forward_x = sin;
    v.forward_y = cos;
    v.right_x = cos;
    v.right_y = -sin;
}

impl ClusterUiRenderer {
    pub(super) fn load_display_model(&mut self, index: usize) {
        if self.surround.attempted[index] {
            return;
        }
        self.surround.attempted[index] = true;
        let (asset, size) = MESHES[index];
        let result = (|| -> Result<_> {
            let mut mesh = ObjMesh::load_with(&self.root.join(MODELS).join(asset), park_material)?;
            if index != 1 {
                let scale = if index == 0 { size } else { [1.; 3] };
                bake(&mut mesh, ([0.; 3], scale), [0., -9.3, 6.2]);
            }
            let mesh = self.gfx.mesh(&mesh.vertices, &mesh.normals, &mesh.colors)?;
            self.gfx.upload_mesh(&mesh, false)?;
            self.gfx.model_from_mesh(mesh)
        })();
        match result {
            Ok(model) => self.surround.models[index] = Some(model),
            Err(error) => eprintln!("Display mesh {asset} unavailable: {error}"),
        }
    }

    pub(in crate::renderer) fn draw_special_vehicle(
        &mut self,
        v: &VehicleBox,
        s: &ClusterUiState,
        scene: &ClusterScene,
    ) -> Result<bool> {
        let ego = v.source.is_empty();
        let mode8 = self.screen_mode == CLUSTER_SCREEN_MODE_SURROUND;
        if (ego && !self.surround.motion.k8) || (!ego && !mode8) {
            return Ok(false);
        }
        let m = &mut self.surround.motion;
        let mut idx = if ego {
            0
        } else {
            m.shapes.classify(m.now, v, s, scene)
        };
        if idx > 1 && self.surround.models[idx].is_none() {
            idx = 1;
        }
        if self.surround.models[idx].is_none() {
            return Ok(false);
        }
        let mut vehicle = v.clone();
        let [width, length, height] = MESHES[idx].1;
        vehicle.width_m = width;
        vehicle.length_m = length;
        vehicle.height_m = height;
        if !ego {
            road_heading(&mut vehicle, s);
        }
        if mode8 {
            self.draw_vehicle_glow(&vehicle, ego)?;
        }
        self.draw_vehicle_shadow(&vehicle)?;
        let Some(model) = self.surround.models[idx].as_ref() else {
            return Ok(false);
        };
        let mut tint = [255; 4];
        if !ego {
            if s.radar_source_color_mode != CLUSTER_RADAR_SOURCE_COLOR_DEFAULT {
                tint = v.body_color;
            }
            tint[3] = (92. + 163. * v.confidence.clamp(0., 1.))
                .to_u8()
                .unwrap_or(255);
        }
        self.gfx.culling(false)?;
        let result = self
            .gfx
            .draw_model_ex(
                model,
                Vec3::new(vehicle.center.x, vehicle.center.y, 0.035),
                Vec3::new(0., 0., 1.),
                (-vehicle.forward_x).atan2(vehicle.forward_y).to_degrees(),
                if ego {
                    Vec3::new(width, length, height)
                } else {
                    Vec3::new(1., 1., 1.)
                },
                tint,
            )
            .and_then(|()| {
                if ego {
                    self.draw_lamps(&vehicle, mode8)
                } else {
                    Ok(())
                }
            });
        let cleanup = self.gfx.culling(true);
        result.and(cleanup)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_render_is_not_new_evidence() {
        let mut shape = Shape::default();
        for t in [1., 1.03, 1.07] {
            assert_eq!(shape.observe(t, 3., 3., 10, 2, false), 1);
        }
        assert_eq!(shape.observe(1.1, 3., 3., 100_000_010, 2, false), 2);
        assert_eq!(shape.observe(1.15, 3., 3., 150_000_010, 1, false), 2);
        assert_eq!(shape.observe(1.35, 3., 3., 0, 0, false), 2);
        assert_eq!(shape.observe(1.75, 3., 3., 0, 0, false), 1);
    }
    #[test]
    fn no_class_leak_after_track_jump() {
        let mut shape = Shape::default();
        assert_eq!(shape.observe(0., 4., -3., 10, 5, true), 5);
        assert_eq!(shape.observe(0.1, 4., 3., 10, 0, true), 1);
    }
}
