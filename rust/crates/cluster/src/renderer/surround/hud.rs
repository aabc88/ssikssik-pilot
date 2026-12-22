use super::road::angle;
use crate::{
    models::{ClusterUiState, CruiseDisplayState, DisplayTurn},
    renderer::{
        display::{display_speed, format_navi_distance, format_radar_distance, speed_unit},
        graphics::{color, rect},
        Anchor, ClusterUiRenderer, Point, Rect, Result,
    },
};
use num_traits::ToPrimitive;

type Rgb = [u8; 3];
const LEFT: f64 = 60.;
const RIGHT: f64 = 1856.;

#[derive(Clone, Copy)]
struct Palette {
    dark: bool,
    ko: bool,
    text: Rgb,
    muted: Rgb,
    accent: Rgb,
    track: Rgb,
    green: Rgb,
}
impl Palette {
    fn new(dark: bool, ko: bool) -> Self {
        if dark {
            Self {
                dark,
                ko,
                text: [245, 249, 252],
                muted: [187, 202, 216],
                accent: [111, 220, 232],
                track: [78, 93, 108],
                green: [89, 229, 204],
            }
        } else {
            Self {
                dark,
                ko,
                text: [20, 32, 44],
                muted: [55, 60, 64],
                accent: [0, 87, 102],
                track: [142, 157, 166],
                green: [0, 96, 84],
            }
        }
    }
}
fn point(x: f64, y: f64) -> Point {
    Point { x, y }
}
fn tint(rgb: Rgb, a: u8) -> [u8; 4] {
    [rgb[0], rgb[1], rgb[2], a]
}

fn distance(m: f64, metric: bool) -> String {
    if !metric {
        return format_navi_distance(m.max(1.), false);
    }
    let unit = if m < 30. {
        5.
    } else if m < 500. {
        50.
    } else {
        100.
    };
    let rounded = (m / unit).round().max(1.) * unit;
    if m >= 1000. {
        format!("{:.1} km", rounded / 1000.)
    } else {
        format!("{rounded:.0} m")
    }
}

fn label(t: DisplayTurn, ko: bool) -> &'static str {
    let labels = match (t.info, t.display_type) {
        (10, 0x43) => ("회전교차로 출구", "Roundabout exit"),
        (10, 0x44) => ("회전교차로 우측 연결로", "Roundabout right"),
        (10, 0x45) => ("회전교차로 좌측 방향 출구", "Roundabout left"),
        (10, 0x66) => ("회전교차로 통과", "Roundabout"),
        (10, 0x60 | 0x61 | 0x68 | 0x69 | 0x6B) => ("회전교차로 진입", "Enter roundabout"),
        (10, _) => ("회전교차로", "Roundabout"),
        (1, 0x47 | 0x0D) => ("좌측 방향", "Slight left"),
        (9, _) => ("직진", "Straight"),
        (_, 0xA4 | 0x11 | 0x51 | 0x93 | 0x95) | (2 | 4, 0x2C) => ("우측 출구", "Right exit"),
        (_, 0xA1) => ("고속도로 진입", "Highway entry"),
        (1, _) => ("좌회전", "Left turn"),
        (2, _) => ("우회전", "Right turn"),
        (3, _) => ("좌측 분기", "Left fork"),
        (4, _) => ("우측 분기", "Right fork"),
        (6, _) => ("톨게이트", "Tollgate"),
        (7, _) => ("유턴", "U-turn"),
        (8, _) => ("목적지", "Destination"),
        _ => ("", ""),
    };
    if ko {
        labels.0
    } else {
        labels.1
    }
}

impl ClusterUiRenderer {
    pub(in crate::renderer) fn draw_surround_background(&mut self, dark: bool) -> Result<()> {
        let (top, bottom) = if dark {
            ([23, 30, 40], [47, 54, 64])
        } else {
            ([201, 208, 214], [155, 164, 171])
        };
        self.gfx.backend()?.gradient(
            rect(Rect::new(0., 0., self.width, self.height))?,
            [color(top), color(bottom), color(bottom), color(top)],
        );
        Ok(())
    }

    pub(in crate::renderer) fn draw_surround_hud(&mut self, s: &ClusterUiState) -> Result<()> {
        let p = Palette::new(self.current_theme().is_dark, self.language == "ko");
        let shade = if p.dark {
            [12, 20, 30]
        } else {
            [244, 248, 251]
        };
        for (x, w, a, b) in [(0., 455., 220, 160), (455., 155., 160, 0)] {
            let start = color(tint(shade, a));
            let end = color(tint(shade, b));
            self.gfx
                .backend()?
                .gradient(rect(Rect::new(x, 0., w, 480.))?, [start, start, end, end]);
            self.gfx.backend()?.gradient(
                rect(Rect::new(1920. - x - w, 0., w, 480.))?,
                [end, end, start, start],
            );
        }
        self.draw_edge_signals(p.dark)?;
        for x in [LEFT, RIGHT - 290.] {
            self.gfx
                .rectangle(Rect::new(x, 294., 290., 2.), tint(p.muted, 90))?;
        }
        self.draw_speed_readout(s, p)?;
        self.draw_follow_readout(s, p)?;
        if !s.external_nav_active && !matches!(s.gear_text.as_deref(), Some("P" | "R" | "N")) {
            if let Some(t) = s.surround.turn {
                self.draw_turn_readout(t, p)?;
            }
            if (1..=14).contains(&s.surround.total) {
                self.draw_lane_readout(s.surround.total, s.surround.current, p)?;
            }
        }
        Ok(())
    }

    fn draw_speed_readout(&mut self, s: &ClusterUiState, p: Palette) -> Result<()> {
        if let Some(g) = s.gear_text.as_deref().filter(|g| !g.is_empty()) {
            let gear = if g.len() == 1 && "12345678".contains(g) {
                format!("D{g}")
            } else {
                g.chars().take(2).collect()
            };
            self.rounded_rect(Rect::new(LEFT, 36., 64., 44.), 21., p.text, None, 0.)?;
            self.draw_text(
                &gear,
                LEFT + 32.,
                58.,
                27.,
                if p.dark { [22, 31, 41] } else { [255; 3] },
                Anchor::Center,
            )?;
        }
        let clock = s.center_clock_text.as_deref().unwrap_or("");
        self.draw_text(clock, LEFT + 85., 58., 30., p.text, Anchor::Left)?;
        if s.ev_mode_valid && s.ev_mode_active {
            let x = LEFT + 111. + self.measure_text(clock, 30., None)?.0;
            self.draw_text("EV", x, 58., 28., p.green, Anchor::Left)?;
        }
        let value = display_speed(
            s.display_speed_kph.unwrap_or(s.speed_kph).clamp(0., 260.),
            self.is_metric,
        )
        .round_ties_even();
        let limit = display_speed(
            s.speed_limit_kph.and_then(|v| v.to_f64()).unwrap_or(0.),
            self.is_metric,
        )
        .round_ties_even();
        let speed = format!("{value:.0}");
        let font = if speed.len() <= 2 { 188. } else { 147. };
        let text = if limit <= 0. || value <= limit {
            p.text
        } else if value >= limit + display_speed(10., self.is_metric) {
            [238, 64, 62]
        } else if p.dark {
            [255, 190, 49]
        } else {
            [147, 76, 0]
        };
        self.draw_text(&speed, LEFT - 5., 195., font, text, Anchor::Left)?;
        let x = LEFT + self.measure_text(&speed, font, None)?.0 + 7.;
        self.draw_text(
            speed_unit(self.is_metric),
            x,
            183. + font * 0.36,
            25.,
            p.muted,
            Anchor::Left,
        )?;
        if limit > 0. {
            let c = point(LEFT + 35., 350.);
            self.gfx.circle(c, 35., [235, 48, 62])?;
            self.gfx.circle(c, 29., [255; 3])?;
            self.draw_text(
                &format!("{limit:.0}"),
                c.x,
                c.y,
                if limit < 100. { 34. } else { 26. },
                [29, 34, 40],
                Anchor::Center,
            )?;
        }
        if let Some(v) = s
            .cruise_kph
            .filter(|_| s.cruise_display_state != CruiseDisplayState::Off)
        {
            let paused = s.cruise_display_state == CruiseDisplayState::Paused;
            let caption = match (p.ko, paused) {
                (true, true) => "대기",
                (true, false) => "설정",
                (false, true) => "Hold",
                _ => "Set",
            };
            self.draw_text(caption, LEFT + 98., 350., 27., p.muted, Anchor::Left)?;
            let value = display_speed(v.to_f64().unwrap_or(0.), self.is_metric);
            self.draw_text(
                &format!("{value:.0}"),
                LEFT + 290.,
                348.,
                54.,
                if paused { p.muted } else { p.accent },
                Anchor::Right,
            )?;
        }
        let mut x = LEFT;
        if let Some(v) = s
            .cruise_override_kph
            .filter(|_| s.cruise_display_state != CruiseDisplayState::Off)
        {
            let name = s.cruise_override_label.as_deref().unwrap_or("");
            let badge = format!("{name} {:.0}", display_speed(v, self.is_metric));
            let ink = if matches!(name, "vturn" | "vTurn" | "bump") {
                [237, 136, 37]
            } else {
                p.accent
            };
            self.draw_text(&badge, x, 428., 26., ink, Anchor::Left)?;
            x += self.measure_text(&badge, 26., None)?.0 + 20.;
        }
        if !s.vehicle_navi_junction_badge.is_empty() {
            self.draw_text(
                &s.vehicle_navi_junction_badge,
                x,
                428.,
                24.,
                p.muted,
                Anchor::Left,
            )?;
        }
        Ok(())
    }

    fn draw_follow_readout(&mut self, s: &ClusterUiState, p: Palette) -> Result<()> {
        if let Some([lat, long]) = s.surround.assist {
            let text = match (lat, long, p.ko) {
                (true, true, true) => "조향     가감속",
                (true, false, true) => "조향",
                (false, true, true) => "가감속",
                (true, true, false) => "Steering    Speed",
                (true, false, false) => "Steering",
                (false, true, false) => "Speed",
                (_, _, true) if s.cruise_display_state == CruiseDisplayState::Paused => "보조 대기",
                _ if s.cruise_display_state == CruiseDisplayState::Paused => "Assist standby",
                _ => "",
            };
            self.draw_text(
                text,
                RIGHT,
                58.,
                27.,
                if lat || long { p.accent } else { p.muted },
                Anchor::Right,
            )?;
        }
        if self.surround.motion.lead.visible(self.surround.motion.now) {
            self.draw_text(
                if p.ko { "앞차 출발" } else { "Lead moving" },
                RIGHT,
                104.,
                26.,
                p.green,
                Anchor::Right,
            )?;
        }
        self.draw_text(
            if p.ko {
                "앞차 거리"
            } else {
                "Lead distance"
            },
            RIGHT,
            165.,
            26.,
            p.muted,
            Anchor::Right,
        )?;
        let lead = s.detected_vehicles.iter().find(|v| {
            v.primary && v.label == "L1" && v.longitudinal_m.is_finite() && v.longitudinal_m > 0.
        });
        if let Some(v) = lead {
            let value = format_radar_distance(v.longitudinal_m, self.is_metric);
            if let Some((digits, unit)) = value.split_once(' ') {
                self.draw_text(unit, RIGHT, 256., 30., p.muted, Anchor::Right)?;
                let x = RIGHT - 12. - self.measure_text(unit, 30., None)?.0;
                self.draw_text(digits, x, 231., 100., p.text, Anchor::Right)?;
            }
        } else {
            self.rounded_rect(Rect::new(RIGHT - 57., 230., 57., 6.), 6., p.track, None, 0.)?;
        }
        if let Some(gap) = s.cruise_gap.filter(|g| {
            (1..=4).contains(g)
                && s.cruise_kph.is_some()
                && s.cruise_display_state != CruiseDisplayState::Off
        }) {
            self.draw_text(
                if p.ko { "차간 단계" } else { "Set gap" },
                RIGHT - 165.,
                350.,
                26.,
                p.muted,
                Anchor::Right,
            )?;
            for i in 0..4 {
                self.rounded_rect(
                    Rect::new(RIGHT - 143. + 38. * f64::from(i), 344., 29., 12.),
                    7.,
                    if i64::from(i) < gap {
                        p.accent
                    } else {
                        p.track
                    },
                    None,
                    0.,
                )?;
            }
        }
        if s.left_blindspot || s.right_blindspot {
            let name = match (s.left_blindspot, s.right_blindspot, p.ko) {
                (true, true, true) => "양쪽 사각지대",
                (true, false, true) => "좌측 사각지대",
                (_, _, true) => "우측 사각지대",
                (true, true, false) => "Blind spots: both sides",
                (true, false, false) => "Left blind spot",
                _ => "Right blind spot",
            };
            self.draw_text(
                name,
                RIGHT,
                429.,
                29.,
                if p.dark { [255, 176, 49] } else { [119, 64, 0] },
                Anchor::Right,
            )?;
        }
        Ok(())
    }

    fn draw_lane_readout(&mut self, total: u8, current: u8, p: Palette) -> Result<()> {
        let active = (1..=total).contains(&current);
        let pos = if !active {
            "---".into()
        } else if p.ko {
            format!("{current}차로")
        } else {
            format!("Lane {current}")
        };
        let count = if p.ko {
            format!("전체 {total}차로")
        } else {
            format!("of {total}")
        };
        let split = 505.
            + (self.measure_text(&pos, 23., None)?.0 - self.measure_text(&count, 23., None)?.0)
                / 2.;
        self.draw_text(
            &pos,
            split - 11.,
            317.,
            23.,
            if active { p.green } else { p.muted },
            Anchor::Right,
        )?;
        self.draw_text(&count, split + 11., 317., 23., p.text, Anchor::Left)?;
        self.gfx
            .rectangle(Rect::new(split, 308., 2., 18.), tint(p.muted, 120))?;
        let pitch = (216. / f64::from(total)).min(59.);
        let x = |i: f64| (i - f64::from(total) * 0.5) * pitch;
        for i in 1..=total {
            let left = x(f64::from(i) - 1.);
            let right = x(f64::from(i));
            let a = point(505. + left * 0.78, 345.);
            let b = point(505. + left, 394.);
            let c = point(505. + right, 394.);
            let d = point(505. + right * 0.78, 345.);
            let ink = if current == i {
                tint(p.green, 82)
            } else {
                tint(p.track, 51)
            };
            self.gfx.triangle(a, b, c, ink)?;
            self.gfx.triangle(a, c, d, ink)?;
            if i == 1 {
                self.gfx.line(a, b, 2., p.track)?;
            }
            self.gfx.line(c, d, 1.7, p.track)?;
            if current == i {
                self.gfx.line(b, c, 3., p.green)?;
                let cx = 505. + (left + right) * 0.445;
                let width = (pitch * 0.55).min(17.);
                self.rounded_rect(
                    Rect::new(cx - width * 0.5, 354., width, 32.),
                    7.,
                    p.green,
                    None,
                    0.,
                )?;
                for (y, h) in [(360., 6.), (376., 4.)] {
                    self.rounded_rect(
                        Rect::new(cx - width * 0.37, y, width * 0.74, h),
                        2.,
                        if p.dark {
                            [18, 56, 62]
                        } else {
                            [217, 250, 246]
                        },
                        None,
                        0.,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn draw_turn_readout(&mut self, t: DisplayTurn, p: Palette) -> Result<()> {
        let cx = 505.;
        let navi = distance(t.distance_m, self.is_metric);
        self.draw_text(
            &navi,
            cx,
            220.,
            if navi.len() <= 5 { 51. } else { 43. },
            p.text,
            Anchor::Center,
        )?;
        let name = label(t, p.ko);
        let size = 27. * (202. / self.measure_text(name, 27., None)?.0.max(1.)).min(1.);
        self.draw_text(name, cx, 273., size, p.green, Anchor::Center)?;
        if let Some([a, b]) = t.fork {
            for (value, width, rgb) in [(b, 7., p.track), (a, 12., p.green)] {
                let dx = if value == 0. {
                    0.
                } else {
                    value.signum() * (29. + (value.abs() * 2.75).min(44.))
                };
                let mut prev = point(cx, 169.);
                for j in 0..=10 {
                    let u = f64::from(j) * 0.1;
                    let end = point(cx + dx * u * u * (1.5 - 0.5 * u), 141. - 75. * u);
                    self.gfx.line(prev, end, width, rgb)?;
                    prev = end;
                }
                self.arrow_head(prev, (dx * 1.5).atan2(75.), width, rgb)?;
            }
            return Ok(());
        }
        if t.info == 8 {
            self.gfx.circle(point(cx, 108.), 32., p.green)?;
            self.gfx.circle(point(cx, 108.), 13., p.text)?;
            self.gfx.triangle(
                point(cx - 26., 126.),
                point(cx, 166.),
                point(cx + 26., 126.),
                p.green,
            )?;
            return Ok(());
        }
        if t.info == 6 {
            for x in [cx - 40., cx + 40.] {
                self.gfx.line(point(x, 85.), point(x, 164.), 10., p.green)?;
            }
            self.gfx
                .line(point(cx - 56., 85.), point(cx + 56., 85.), 13., p.green)?;
            return Ok(());
        }
        let heading = angle(t).to_radians();
        if t.info == 10 {
            self.gfx.circle(point(cx, 128.), 30., p.green)?;
            self.gfx.circle(
                point(cx, 128.),
                20.,
                if p.dark {
                    [24, 33, 42]
                } else {
                    [228, 234, 239]
                },
            )?;
        }
        let x = if t.info == 7 {
            cx + 30.
        } else if heading == 0. {
            cx
        } else {
            cx - heading.signum() * 24.
        };
        let mut end = point(x, 130.);
        self.gfx.line(point(x, 174.), end, 12., p.green)?;
        if heading != 0. {
            let sign = heading.signum();
            for i in 1..=20 {
                let theta = heading * f64::from(i) / 20.;
                let next = point(
                    x + sign * 30. * (1. - theta.cos()),
                    130. - sign * 30. * theta.sin(),
                );
                self.gfx.line(end, next, 12., p.green)?;
                self.gfx.circle(next, 6., p.green)?;
                end = next;
            }
        }
        let tail = if t.info == 7 {
            29.
        } else if heading == 0. {
            60.
        } else {
            40.
        };
        let tip = point(end.x + heading.sin() * tail, end.y - heading.cos() * tail);
        self.gfx.line(end, tip, 12., p.green)?;
        self.arrow_head(tip, heading, 12., p.green)
    }

    fn arrow_head(&mut self, tip: Point, heading: f64, width: f64, rgb: Rgb) -> Result<()> {
        for sign in [-1., 1.] {
            let a = heading + sign * 0.77;
            self.gfx.line(
                tip,
                point(tip.x - 23. * a.sin(), tip.y + 23. * a.cos()),
                width,
                rgb,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn readout_rounding_never_moves_the_real_turn() {
        assert_eq!(distance(1., true), "5 m");
        assert_eq!(distance(24., true), "25 m");
        assert_eq!(distance(48., true), "50 m");
        assert_eq!(distance(477., true), "500 m");
        assert_eq!(distance(660., true), "700 m");
        assert_eq!(distance(1256., true), "1.3 km");
    }
}
