use crate::{
    models::ClusterUiState,
    renderer::{
        graphics::{color, rect, scalar},
        tokens::NV12_PACK_VERTEX_SHADER,
        ClusterUiRenderer, Rect, Result,
    },
    scene::{Vec3, VehicleBox},
};
use num_traits::ToPrimitive;

#[derive(Default)]
pub(super) struct Pulse {
    sides: [bool; 2],
    start: Option<f64>,
    end: Option<f64>,
    age: f64,
    level: f64,
}
impl Pulse {
    pub fn update(&mut self, t: f64, lamps: [bool; 3]) {
        let sides = [lamps[0], lamps[1]];
        if sides != [false, false] {
            if self.sides != sides || self.end.is_some() {
                self.sides = sides;
                self.start = Some(t);
                self.end = None;
            }
        } else if self.start.is_some() {
            self.end.get_or_insert(t);
        }
        let Some(start) = self.start else {
            return;
        };
        let fade = self.end.map_or(1., |end| (1. - (t - end) / 0.345).max(0.));
        if fade <= 0. || t < start {
            *self = Self::default();
            return;
        }
        self.age = (t - start).min(0.46);
        self.level =
            fade * fade * (3. - 2. * fade) * (1. - (-((t - start + 0.03) / 0.097).powi(2)).exp());
    }
}

#[derive(Default)]
pub(super) struct Lead {
    previous: Option<(i64, f64, f64, f64)>,
    stopped: Option<(f64, f64)>,
    moving: Option<(f64, f64)>,
    armed: Option<f64>,
    steps: u8,
    peak: f64,
    cue: Option<f64>,
}
impl Lead {
    pub fn visible(&self, t: f64) -> bool {
        self.cue
            .is_some_and(|start| (0.0..2.6).contains(&(t - start)))
    }
    pub fn update(&mut self, t: f64, s: &ClusterUiState) {
        let lead = s
            .detected_vehicles
            .iter()
            .find(|v| v.primary && v.label == "L1" && v.source == "radarState");
        let sample = lead.and_then(|v| {
            Some((
                v.radar_track_id?,
                s.surround.radar_time?,
                v.longitudinal_m,
                v.relative_speed_mps?,
            ))
        });
        let Some((id, stamp, distance, speed)) = sample.filter(|&(id, _, d, v)| {
            id >= 0 && (1.0..=45.0).contains(&d) && v.is_finite() && s.speed_kph.abs() <= 0.6
        }) else {
            *self = Self::default();
            return;
        };
        if let Some((old, time, d, v)) = self.previous {
            let dt = stamp - time;
            if old != id
                || !(0.0..=0.3).contains(&dt)
                || (distance - d - (v + speed) * dt * 0.5).abs() > 0.45
            {
                *self = Self::default();
            } else if dt <= 0. {
                return;
            }
        }
        self.previous = sample;
        if speed.abs() <= 0.25 {
            self.moving = None;
            let (since, d) = *self.stopped.get_or_insert((stamp, distance));
            if (distance - d).abs() > 0.35 {
                self.stopped = Some((stamp, distance));
                self.armed = None;
            } else if stamp - since >= 0.65 {
                self.armed = Some(d);
            }
        } else {
            self.stopped = None;
            if speed < 0.55 {
                self.moving = None;
                return;
            }
            let Some(base) = self.armed else {
                return;
            };
            let (start, d) = *self.moving.get_or_insert_with(|| {
                self.steps = 0;
                self.peak = distance;
                (stamp, distance)
            });
            if distance - self.peak >= 0.025 {
                self.peak = distance;
                self.steps = self.steps.saturating_add(1);
            }
            if self.steps >= 2
                && stamp - start >= 0.15
                && distance - base >= 0.45
                && distance - d >= 0.15
            {
                self.cue = Some(t);
                self.armed = None;
                self.moving = None;
            }
        }
    }
}

impl ClusterUiRenderer {
    fn shader_signals(&mut self, dark: bool) -> Result<()> {
        let pulse = &self.surround.motion.pulse;
        let hazard = pulse.sides == [true, true];
        let native = self.gfx.backend()?;
        if self.surround.shader.is_none() {
            self.surround.shader =
                Some(native.load_shader(NV12_PACK_VERTEX_SHADER, include_str!("signal.frag"))?);
        }
        let Some(shader) = self.surround.shader.as_ref() else {
            return Ok(());
        };
        native.begin_shader(shader)?;
        let result = (|| -> Result<()> {
            native.shader_vec2(
                shader,
                "pixels",
                [scalar(1920. / self.width)?, scalar(480. / self.height)?],
            )?;
            native.shader_vec2(shader, "timing", [scalar(pulse.age)?, scalar(pulse.level)?])?;
            native.shader_vec2(
                shader,
                "mode",
                [f32::from(u8::from(hazard)), f32::from(u8::from(!dark))],
            )?;
            if hazard {
                native.rectangle(rect(Rect::new(895., 0., 130., 65.))?, u32::MAX);
            }
            for (active, x) in pulse.sides.into_iter().zip([0., 1472.]) {
                if active {
                    native.rectangle(rect(Rect::new(x, 0., 448., 480.))?, u32::MAX);
                }
            }
            Ok(())
        })();
        native.end_shader();
        result
    }

    pub(super) fn draw_edge_signals(&mut self, dark: bool) -> Result<()> {
        if !self.surround.motion.active || self.surround.motion.pulse.level < 0.001 {
            return Ok(());
        }
        if !self.surround.failed {
            match self.shader_signals(dark) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    self.surround.failed = true;
                    eprintln!("Screen 8 uses edge gradients: {error}");
                }
            }
        }
        let pulse = &self.surround.motion.pulse;
        let mut tint = if pulse.sides == [true, true] {
            [255, 62, 38, 0]
        } else {
            [255, 172, 41, 0]
        };
        tint[3] = (pulse.level * 185.).to_u8().unwrap_or(0);
        let edge = color(tint);
        let clear = color([tint[0], tint[1], tint[2], 0]);
        for ((active, x), colors) in pulse
            .sides
            .into_iter()
            .zip([0., 1800.])
            .zip([[edge, edge, clear, clear], [clear, clear, edge, edge]])
        {
            if active {
                self.gfx
                    .backend()?
                    .gradient(rect(Rect::new(x, 0., 120., 480.))?, colors);
            }
        }
        Ok(())
    }

    pub(super) fn draw_vehicle_glow(&mut self, v: &VehicleBox, ego: bool) -> Result<()> {
        let m = &self.surround.motion;
        let lamps = m.lamps;
        let lead = m.lead.visible(m.now);
        let blind = m.blind;
        let y = -0.5 * v.length_m + 0.4;
        if ego {
            if lamps[2] {
                self.glow(v, [0., y], [1.38, 0.80], [255, 51, 64, 144])?;
            }
            for ((lit, amount), side) in lamps[..2].iter().zip(blind).zip([-1., 1.]) {
                if *lit {
                    self.glow(
                        v,
                        [side * v.width_m * 0.51, y],
                        [0.81, 0.79],
                        [255, 157, 30, 145],
                    )?;
                }
                if amount > 0. {
                    let power = amount * if *lit { 215. } else { 124. };
                    self.glow(
                        v,
                        [side * 2.35, 0.8],
                        [0.95, 3.6],
                        [255, 132, 35, power.to_u8().unwrap_or(0)],
                    )?;
                }
            }
        } else if lead && v.primary && v.label == "L1" {
            self.glow(v, [0., y], [1.45, 1.65], [40, 223, 183, 146])?;
        }
        Ok(())
    }

    fn glow(
        &mut self,
        v: &VehicleBox,
        center: [f64; 2],
        radius: [f64; 2],
        tint: [u8; 4],
    ) -> Result<()> {
        let at = |angle: f64, f: f64| {
            local(
                v,
                center[0] + radius[0] * angle.cos() * f,
                center[1] + radius[1] * angle.sin() * f,
                0.019,
            )
        };
        for (inner, outer, opacity) in [
            (0., 0.27, 0.95),
            (0.27, 0.54, 0.66),
            (0.54, 0.78, 0.31),
            (0.78, 1., 0.08),
        ] {
            let mut color = tint;
            color[3] = (f64::from(tint[3]) * opacity).to_u8().unwrap_or(0);
            for step in 0..24 {
                let a = f64::from(step) * std::f64::consts::TAU / 24.;
                let b = f64::from(step + 1) * std::f64::consts::TAU / 24.;
                self.draw_quad(
                    [at(a, inner), at(a, outer), at(b, outer), at(b, inner)],
                    color,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn draw_lamps(&mut self, v: &VehicleBox, surround: bool) -> Result<()> {
        let lamps = self.surround.motion.lamps;
        let n = 2
            + (self.surround.motion.pulse.age / 0.065)
                .to_usize()
                .unwrap_or(0)
                .min(3);
        for (active, side) in lamps[..2].iter().zip([-1., 1.]) {
            let mut draw = |line: &[[f64; 3]], dx: f64, dz: f64, color: [u8; 4]| -> Result<()> {
                for pair in line.windows(2) {
                    let at = |p: [f64; 3], dir: f64| {
                        local(
                            v,
                            side * (p[0] + dir * dx) * v.width_m,
                            p[1] * v.length_m,
                            0.035 + (p[2] + dir * dz) * v.height_m,
                        )
                    };
                    self.draw_quad(
                        [
                            at(pair[0], -1.),
                            at(pair[1], -1.),
                            at(pair[1], 1.),
                            at(pair[0], 1.),
                        ],
                        color,
                    )?;
                }
                Ok(())
            };
            if lamps[2] {
                draw(BRAKE, 0., 0.026, [255, 23, 38, 75])?;
                draw(BRAKE, 0., 0.014, [255, 64, 72, 255])?;
                draw(TIP, 0.016, 0., [255, 75, 78, 247])?;
            }
            if *active {
                draw(&BAR[..n], 0., 0.030, [255, 139, 13, 85])?;
                draw(&BAR[..n], 0., 0.016, [255, 183, 45, 255])?;
                if surround {
                    for strip in [MIRROR, BUMPER] {
                        draw(strip, 0., 0.014, [255, 188, 70, 255])?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn local(v: &VehicleBox, x: f64, y: f64, z: f64) -> Vec3 {
    Vec3::new(
        v.center.x + v.right_x * x + v.forward_x * y,
        v.center.y + v.right_y * x + v.forward_y * y,
        z,
    )
}

const BRAKE: &[[f64; 3]] = &[
    [0.071, -0.492, 0.677],
    [0.257, -0.492, 0.678],
    [0.405, -0.480, 0.679],
];
const TIP: &[[f64; 3]] = &[
    [0.403, -0.479, 0.678],
    [0.420, -0.471, 0.643],
    [0.435, -0.463, 0.606],
    [0.449, -0.459, 0.568],
];
const BAR: &[[f64; 3]] = &[
    [0.235, -0.497, 0.693],
    [0.275, -0.496, 0.693],
    [0.315, -0.495, 0.694],
    [0.355, -0.491, 0.694],
    [0.395, -0.487, 0.695],
];
const MIRROR: &[[f64; 3]] = &[
    [0.475, 0.130, 0.765],
    [0.494, 0.126, 0.765],
    [0.513, 0.123, 0.765],
    [0.535, 0.124, 0.763],
    [0.551, 0.126, 0.759],
    [0.562, 0.132, 0.751],
];
const BUMPER: &[[f64; 3]] = &[
    [0.247, -0.500, 0.283],
    [0.287, -0.495, 0.283],
    [0.329, -0.487, 0.283],
    [0.368, -0.477, 0.285],
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hazards_fade_as_one_pair() {
        let mut pulse = Pulse::default();
        pulse.update(1., [true, true, false]);
        pulse.update(1.25, [false; 3]);
        assert_eq!(pulse.sides, [true, true]);
        assert!(pulse.level > 0.9);
        pulse.update(1.60, [false; 3]);
        assert!(pulse.level < 0.001);
    }
}
