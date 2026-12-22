//! Screen-only stock direction cues. Model geometry is solid, inferred
//! geometry is broken. A bare junction, unconfirmed route, or stale model
//! must never generate a fork.
use crate::{
    config::{cluster_camera_view_is_road_camera, EGO_FORWARD_M},
    models::{ClusterUiState, DisplayTurn},
    renderer::{ClusterUiRenderer, Result},
    scene::{
        longitudinal_render_distance_scale, model_line_lateral_at_forward,
        model_path_lateral_at_forward, strip_from_centerline, ClusterScene, Vec3,
    },
};
use num_traits::ToPrimitive;
const Z: f64 = 0.156;

pub(super) fn angle(turn: DisplayTurn) -> f64 {
    match turn.info {
        7 => -180.,
        1 | 2 if turn.degrees != 0. => turn.degrees,
        1 | 2 => {
            let gentle = matches!(turn.display_type, 0x47 | 0x0D | 0x42 | 0x51 | 0x2C);
            let value = if gentle { 35. } else { 90. };
            if turn.info == 1 {
                -value
            } else {
                value
            }
        }
        3 => -28.,
        4 => 28.,
        10 => match turn.display_type {
            0x43 => 60.,
            0x44 => 35.,
            0x45 => -70.,
            _ => 0.,
        },
        _ => 0.,
    }
}
#[derive(Default)]
pub(super) struct Route {
    info: u8,
    since: f64,
    distance: f64,
    last: f64,
    entered: bool,
    straight: Option<f64>,
    finished: bool,
    show: bool,
    follow: bool,
}

impl Route {
    pub fn update(&mut self, s: &ClusterUiState, t: f64) {
        self.show = false;
        let Some(turn) = s.surround.turn else {
            *self = Self::default();
            return;
        };
        let is_fork = turn.fork.is_some() && turn.curves.is_some();
        let limit = if is_fork { 105. } else { 90. };
        if !matches!(turn.info,1..=4|6..=8|10)
            || turn.distance_m <= 0.
            || turn.distance_m > limit
            || s.external_nav_active
            || s.surround_view_active
            || cluster_camera_view_is_road_camera(s.camera_view_mode)
        {
            *self = Self::default();
            return;
        }
        let dt = t - self.last;
        let jump = turn.distance_m - self.distance;
        if self.info != turn.info
            || !(0.0..0.35).contains(&dt)
            || jump > 12.
            || (is_fork && (jump > 2. || jump < -(60. * dt).max(5.)))
        {
            *self = Self {
                since: t,
                info: turn.info,
                ..Self::default()
            };
        }
        self.last = t;
        self.distance = turn.distance_m;
        let degrees = angle(turn);
        let preparing = s.lane_change_phase == "preparing"
            && s.lane_change_progress == 0.
            && matches!(turn.info, 1 | 2 | 7)
            && s.lane_change.as_deref() == Some(if degrees < 0. { "left" } else { "right" });
        if self.finished
            || !turn.path_fresh
            || s.model_path.len() < 2
            || (s.lane_change_phase != "idle" && !preparing)
            || (degrees > 0. && s.left_signal)
            || (degrees < 0. && s.right_signal)
        {
            self.straight = None;
            return;
        }
        if is_fork {
            self.show = t - self.since >= 0.16;
            return;
        }
        let side = degrees.signum();
        let steer = s.steering_angle_deg.unwrap_or(0.);
        let lateral = |d| model_path_lateral_at_forward(s, d).unwrap_or(0.);
        let bend = side * (lateral(7.) - lateral(3.)) >= 0.12
            && side * (lateral(12.) - lateral(7.)) >= 1.2;
        if matches!(turn.info, 1 | 2 | 7) {
            if bend && self.distance <= 55. && -side * steer >= 35. {
                self.entered = true;
            }
            if self.entered && !bend && steer.abs() < 25. {
                if t - *self.straight.get_or_insert(t) >= 0.25 {
                    self.finished = true;
                }
                return;
            }
            self.straight = None;
        }
        self.follow = (bend || self.entered) && self.distance < 58. && degrees != 0.;
        self.show = true;
    }
}

fn fork_join(s: &ClusterUiState, d: f64) -> Option<(f64, f64)> {
    let find = |side: f64| {
        s.lanes
            .iter()
            .find(|l| l.visible && (0.2..0.8).contains(&(l.offset * side)))
    };
    let left = find(-1.)?;
    let right = find(1.)?;
    let mut end = 93_f64;
    for points in [&s.model_path, &left.model_points, &right.model_points] {
        if points.first()?.forward_m > 4.
            || points.windows(2).any(|w| w[0].forward_m >= w[1].forward_m)
        {
            return None;
        }
        end = end.min(points.last()?.forward_m - 2.);
    }
    if end < 24. || d > end {
        return None;
    }
    let mid = |y| {
        let a = model_line_lateral_at_forward(&left.model_points, y, left.model_lateral_shift_m)?;
        let b = model_line_lateral_at_forward(&right.model_points, y, right.model_lateral_shift_m)?;
        let x = (a + b) * 0.5;
        ((2.5..=4.65).contains(&(b - a)) && x.abs() <= 24.).then_some(x)
    };
    if mid(3.)?.abs() >= 0.91 || (mid(14.)? - model_path_lateral_at_forward(s, 14.)?).abs() >= 0.95
    {
        return None;
    }
    for i in 0..=d.to_i32()? {
        mid(f64::from(i))?;
    }
    let a = (d - 12.).max(0.);
    let b = if d < 12. { d + 6. } else { d };
    Some((
        mid(d)?,
        ((mid(b)? - mid(a)?) / (b - a)).clamp(-0.27, 0.27).atan(),
    ))
}

fn fork_leg(
    angles: [f64; 2],
    curve: [i16; 10],
    selected: bool,
    origin: Vec3,
    tangent: f64,
    scale: f64,
) -> Vec<Vec3> {
    let [a, b] = angles;
    let sign = (a - b).signum() * if selected { 1. } else { -1. };
    let spread = ((a - b).abs() * 0.68).clamp(8., 18.).to_radians();
    let bend = if b == 0. {
        if sign * a > 0. {
            sign * (2. * spread).min(30_f64.to_radians())
        } else {
            0.
        }
    } else {
        sign * spread + ((a + b) * 0.12).to_radians()
    };
    let mut points = Vec::with_capacity(41);
    let mut pos = origin;
    let mut integrated = 0.;
    points.push(pos);
    for step in 0_u16..40 {
        let k = usize::from(step / 5);
        let f = f64::from(step % 5) / 5.;
        integrated += (f64::from(curve[k]) * (1. - f) + f64::from(curve[k + 1]) * f) * 0.00002;
        let heading =
            (tangent + bend * (f64::from(step) / 4.).min(1.) + integrated).clamp(-0.66, 0.66);
        pos.x += 2. * heading.sin();
        pos.y += 2. * heading.cos() * scale;
        points.push(pos);
    }
    points
}

impl ClusterUiRenderer {
    pub(in crate::renderer) fn draw_surround_route(
        &mut self,
        scene: &ClusterScene,
        s: &ClusterUiState,
    ) -> Result<()> {
        if !self.surround.motion.active || !self.surround.motion.route.show {
            return Ok(());
        }
        let Some(turn) = s.surround.turn else {
            return Ok(());
        };
        let scale = longitudinal_render_distance_scale(s);
        let distance = turn.distance_m;
        let anchor = -scene.scene_shift_x_m;
        let ink = if self.current_theme().is_dark {
            [19, 188, 160, 217]
        } else {
            [0, 132, 114, 225]
        };
        if let (Some(angles), Some(curves)) = (turn.fork, turn.curves) {
            let Some((x, tangent)) = fork_join(s, distance) else {
                return Ok(());
            };
            let origin = Vec3::new(anchor + x, EGO_FORWARD_M + distance * scale, Z);
            let other = fork_leg(angles, curves[1], false, origin, tangent, scale);
            self.draw_strip(&strip_from_centerline(&other, 1.35, [134, 151, 168, 125]))?;
            let mut main = fork_leg(angles, curves[0], true, origin, tangent, scale);
            for p in &mut main {
                p.z += 0.005;
            }
            self.draw_strip(&strip_from_centerline(&main, 1.15, ink))?;
            return self.route_arrows(&main);
        }
        let degrees = angle(turn);
        let end = (distance * scale).max(4.5);
        let size = (0.67 + end / 42.).min(1.35);
        let radius = if turn.info == 7 { 2.65 } else { 3.5 } * size;
        let follow = self.surround.motion.route.follow;
        let start = if follow {
            20.
        } else {
            (end - (degrees.abs() / 90.).min(1.) * radius).max(4.)
        };
        let mut trace = Vec::with_capacity(34);
        trace.push(Vec3::new(anchor, EGO_FORWARD_M, Z));
        let mut last = trace[0];
        for p in &s.model_path {
            if !p.forward_m.is_finite() || !p.lateral_m.is_finite() {
                return Ok(());
            }
            let y = EGO_FORWARD_M + p.forward_m * scale;
            if y <= last.y + 0.05 {
                continue;
            }
            if p.lateral_m.abs() > 6. + 0.095 * p.forward_m {
                break;
            }
            let limit = EGO_FORWARD_M + start;
            let ratio = ((limit - last.y) / (y - last.y)).min(1.);
            last = Vec3::new(
                last.x + (anchor + p.lateral_m - last.x) * ratio,
                y.min(limit),
                Z,
            );
            trace.push(last);
            if y >= limit {
                break;
            }
        }
        if trace.len() < 2 || last.y < EGO_FORWARD_M + 1. {
            return Ok(());
        }
        self.draw_strip(&strip_from_centerline(&trace, 1.04, ink))?;
        if follow {
            return self.route_arrows(&trace);
        }
        let prev = trace
            .iter()
            .rev()
            .find(|p| p.y <= last.y - 4.)
            .unwrap_or(&trace[0]);
        let heading = (last.x - prev.x).atan2(last.y - prev.y).clamp(-0.5, 0.5);
        let mut future = vec![last];
        let extra = EGO_FORWARD_M + start - last.y;
        if extra > 0.01 {
            last.x += extra * heading.tan();
            last.y += extra;
            future.push(last);
        }
        if degrees != 0. {
            let sweep = degrees.to_radians();
            let r = radius * sweep.signum();
            for step in 1..=24 {
                let a = heading + sweep * f64::from(step) / 24.;
                future.push(Vec3::new(
                    last.x + r * (heading.cos() - a.cos()),
                    last.y + r * (a.sin() - heading.sin()),
                    Z,
                ));
            }
            let tail = if turn.info == 7 { 2.3 } else { 4.1 } * size;
            last = future[future.len() - 1];
            future.push(Vec3::new(
                last.x + tail * (heading + sweep).sin(),
                last.y + tail * (heading + sweep).cos(),
                Z,
            ));
        }
        self.draw_dashed_direction(&future, ink)?;
        self.route_arrows(&future)
    }

    fn draw_dashed_direction(&mut self, points: &[Vec3], ink: [u8; 4]) -> Result<()> {
        let mut progress = 0_f64;
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let (x, y) = (b.x - a.x, b.y - a.y);
            let len = x.hypot(y);
            if len < 0.001 {
                continue;
            }
            let at = |d: f64| Vec3::new(a.x + x * d / len, a.y + y * d / len, Z);
            let mut start = 0.;
            while start < len - 0.0001 {
                let phase = progress % 1.5;
                let step = (len - start)
                    .min(if phase < 0.88 {
                        0.88 - phase
                    } else {
                        1.5 - phase
                    })
                    .max(0.0001);
                if phase < 0.88 {
                    let u = 0.36 * y / len;
                    let v = 0.36 * x / len;
                    let (p, q) = (at(start), at(start + step));
                    self.draw_quad(
                        [
                            Vec3::new(p.x - u, p.y + v, Z),
                            Vec3::new(p.x + u, p.y - v, Z),
                            Vec3::new(q.x + u, q.y - v, Z),
                            Vec3::new(q.x - u, q.y + v, Z),
                        ],
                        ink,
                    )?;
                }
                start += step;
                progress += step;
            }
        }
        Ok(())
    }
    fn route_arrows(&mut self, points: &[Vec3]) -> Result<()> {
        let mut target = 2.6;
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let (x, y) = (b.x - a.x, b.y - a.y);
            let len = x.hypot(y);
            if len < 0.001 {
                continue;
            }
            let (u, v) = (x / len, y / len);
            while target <= len {
                let tip = Vec3::new(a.x + target * u, a.y + target * v, Z + 0.018);
                let wing = |side: f64| {
                    Vec3::new(
                        tip.x - u * 0.48 + v * side,
                        tip.y - v * 0.48 - u * side,
                        tip.z,
                    )
                };
                self.draw_strip(&strip_from_centerline(
                    &[wing(-0.34), tip, wing(0.34)],
                    0.15,
                    [236, 255, 251, 251],
                ))?;
                target += 3.5;
            }
            target -= len;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_fork_preserves_through_road() {
        let start = Vec3::default();
        let through = fork_leg([18., 0.], [0; 10], false, start, 0., 0.5);
        let chosen = fork_leg([18., 0.], [0; 10], true, start, 0., 0.5);
        assert!(through.last().unwrap().x.abs() < 0.01);
        assert!(chosen.last().unwrap().x > 10.);
    }
}
