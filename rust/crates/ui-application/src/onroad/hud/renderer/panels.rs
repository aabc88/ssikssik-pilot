use super::*;
use crate::{
    onroad::hud::presentation::{
        external_connected, vehicle_navi_junction, Navigation, Override, SetSpeed,
    },
    paint::color,
};

const CURVE_SLOT_LABELS: &[&str] = &["curve", "ramp", "vturn"];
const VEHICLE_NAVI_LAVENDER: u32 = color(199, 125, 255, 230);

fn external_nav_active(sm: &openpilot_messaging::state::State) -> Result<bool, Error> {
    let man = messages::carrot_man(sm)?;
    let remote = man
        .get_remote()
        .map_err(crate::Error::from)?
        .to_str()
        .map_err(crate::Error::from)?;
    let carrot_navi_connected = sm
        .topic("carrotNavi")
        .is_ok_and(|topic| topic.alive && topic.valid)
        && messages::carrot_navi(sm).is_ok_and(|navi| navi.get_connected());
    Ok(external_connected(remote, carrot_navi_connected))
}

fn is_curve_override(override_: &Override) -> bool {
    let base = override_
        .label
        .rsplit(' ')
        .next()
        .unwrap_or(override_.label.as_str());
    override_.active && CURVE_SLOT_LABELS.contains(&base)
}

fn format_vehicle_navi_fork_preview(side: u8, distance: f64, guidance_matches: bool) -> String {
    if !matches!(side, 1 | 2 | 3) || !distance.is_finite() || !(distance > 0.0 && distance <= 2000.0)
    {
        return String::new();
    }
    let dist = if distance >= 1000.0 {
        format!("{:.1}km", distance / 1000.0)
    } else {
        format!("{}m", distance.round_ties_even().max(1.0) as i32)
    };
    if side == 3 {
        return if guidance_matches {
            format!("MAIN {dist}")
        } else {
            String::new()
        };
    }
    if !guidance_matches {
        return format!("FORK {dist}");
    }
    if side == 1 {
        format!("<- NAV {dist}")
    } else {
        format!("NAV -> {dist}")
    }
}

fn vehicle_navi_fork_preview_badge(
    sm: &openpilot_messaging::state::State,
    external_active: bool,
) -> Result<String, Error> {
    let fresh = |name: &str| sm.topic(name).is_ok_and(|t| t.alive && t.valid);
    if !fresh("carState") || !fresh("carrotMan") {
        return Ok(String::new());
    }
    let man = messages::carrot_man(sm)?;
    if man.get_external_route_active() || external_active {
        return Ok(String::new());
    }
    let cs = messages::car_state(sm)?;
    if !cs.get_can_valid() {
        return Ok(String::new());
    }
    let preview = cs.get_vehicle_navi_fork_preview().map_err(crate::Error::from)?;
    Ok(format_vehicle_navi_fork_preview(
        preview.get_side(),
        f64::from(preview.get_distance()),
        preview.get_guidance_matches(),
    ))
}
impl Hud {
    pub(super) fn panels(&mut self, draw: &mut dyn Draw) -> Result<(), Error> {
        let rect = self.state.rect;
        let x = (f64::from(rect.x) + 140.0).trunc();
        let y = (f64::from(rect.y) + f64::from(rect.height) - 230.0).trunc();
        let context = self.context.clone();
        let sm = context.messages.borrow();
        let man = messages::carrot_man(&sm.state)?;
        let limit = man.get_x_spd_limit();
        let sign = 0;
        let road_limit = man.get_n_road_limit_speed();
        let cam_detected = limit > 0 && !matches!(sign, 22 | 4);
        let bg = if cam_detected && self.blink > 8 {
            color(255, 0, 0, 180)
        } else {
            color(0, 0, 0, 90)
        };
        let device = self.settings[0] > 0;
        Self::box_(
            draw,
            Rect {
                x: math::float(x - 120.0),
                y: math::float(y - if device { 270.0 } else { 130.0 }),
                width: 475.0,
                height: if device { 495.0 } else { 355.0 },
            },
            bg,
            (
                if device { 30.0 / 495.0 } else { 30.0 / 355.0 },
                12,
                2.0,
                common::WHITE,
            ),
        )?;
        let red = man.get_traffic_state() == 1;
        let green = man.get_traffic_state() == 2;
        let (red_size, green_size) = (64.0, 64.0);
        let signal = crate::signal_status::Status::from_messages(&sm.state)?;
        if signal.paused {
            crate::signal_status::draw_pause(draw, x, y + 270., 32.)?;
        } else if red {
            Self::image(
                draw,
                self.traffic_red,
                [
                    x - red_size / 2.0,
                    y + 270.0 - red_size / 2.0,
                    red_size,
                    red_size,
                ],
            )?;
        } else if green {
            Self::image(
                draw,
                self.traffic_green,
                [
                    x - green_size / 2.0,
                    y + 270.0 - green_size / 2.0,
                    green_size,
                    green_size,
                ],
            )?;
        }
        if !signal.paused {
            signal.draw_assist(draw, x, y + 270., 32.)?;
        }
        Self::image(draw, self.speed_bg, [x - 100.0, y - 60.0, 350.0, 150.0])?;
        let speed = if self.debug_speed {
            "123".into()
        } else {
            format!("{:.0}", self.speed)
        };
        Self::text(
            draw,
            &speed,
            [x, y + 50.0],
            120.0,
            common::WHITE,
            [3.0, 8.0],
        )?;
        let metric = self.context.ui.borrow().realtime.value.is_metric;
        let scale = if metric { 1.0 } else { 0.621371 };
        let cruise = if self.engaged && self.cruise_set {
            format!("{:.0}", self.set_speed * scale)
        } else {
            "--".into()
        };

        Self::text(
            draw,
            &cruise,
            [x + 170.0, y + 15.0],
            60.0,
            color(0, 203, 0, 255),
            [1.0, 5.0],
        )?;
        let external_active = external_nav_active(&sm.state)?;
        let vehicle_navi_active = man.get_vehicle_navi_available() && !external_active;
        let override_ = SetSpeed {
            cruise_target: Some(f64::from(
                messages::longitudinal_plan(&sm.state)?.get_cruise_target(),
            )),
            desired_speed: Some(f64::from(man.get_desired_speed())),
            source: man
                .get_desired_source()
                .map_err(crate::Error::from)?
                .to_str()
                .map_err(crate::Error::from)?,
            provider: man
                .get_decel_provider()
                .map_err(crate::Error::from)?
                .to_str()
                .map_err(crate::Error::from)?,
            set_speed_kph: self.set_speed,
            max_label: &self.context.tr("MAX"),
            vehicle_navi_active,
        }
        .compute();
        let ov_is_curve = is_curve_override(&override_);
        let (ov_text, ov_label, ov_tint) = if override_.active {
            let tint = match override_.speed_color_mode {
                2 => color(255, 165, 0, 230),
                3 => VEHICLE_NAVI_LAVENDER,
                4 => color(244, 172, 54, 230),
                _ => color(0, 228, 48, 255),
            };
            let (value, label) = if self.debug_speed {
                ("111".into(), "vturn".into())
            } else {
                (
                    format!("{:.0}", override_.speed_kph * scale),
                    override_.label,
                )
            };
            (value, label, tint)
        } else {
            (String::new(), String::new(), color(0, 228, 48, 255))
        };
        if override_.active && !ov_is_curve {
            Self::text(
                draw,
                &ov_text,
                [x + 250.0, y - 45.0],
                50.0,
                ov_tint,
                [1.0, 5.0],
            )?;
            Self::text(
                draw,
                &ov_label,
                [x + 250.0, y - 100.0],
                30.0,
                ov_tint,
                [1.0, 5.0],
            )?;
        }
        let curve_speed = f64::from(man.get_vehicle_navi_curve_current_speed());
        let curve_is_ramp = man.get_vehicle_navi_curve_is_ramp();
        let curve_slot = if ov_is_curve {
            Some((ov_text, ov_label, ov_tint))
        } else if curve_speed.is_finite() && curve_speed > 0.0 && curve_speed < 250.0 {
            Some((
                format!("{:.0}", curve_speed * scale),
                if curve_is_ramp {
                    "ramp".into()
                } else {
                    "curve".into()
                },
                VEHICLE_NAVI_LAVENDER,
            ))
        } else {
            None
        };
        if let Some((curve_text, curve_label, curve_color)) = curve_slot {
            Self::text(
                draw,
                &curve_text,
                [x + 345.0, y - 45.0],
                44.0,
                curve_color,
                [1.0, 5.0],
            )?;
            Self::text(
                draw,
                &curve_label,
                [x + 345.0, y - 96.0],
                26.0,
                curve_color,
                [1.0, 5.0],
            )?;
        }
        let mut junction_badge = vehicle_navi_junction(
            u64::from(man.get_vehicle_navi_junction_type()),
            u64::from(man.get_vehicle_navi_junction_side()),
            f64::from(man.get_vehicle_navi_junction_distance()),
        );
        if junction_badge.is_empty() {
            junction_badge = vehicle_navi_fork_preview_badge(&sm.state, external_active)?;
        }
        if !junction_badge.is_empty() {
            Self::text(
                draw,
                &junction_badge,
                [x + 250.0, y - 135.0],
                24.0,
                VEHICLE_NAVI_LAVENDER,
                [1.0, 4.0],
            )?;
        }
        let (mode, tint, size, ink) = if self.debug_speed {
            ("safe".into(), color(255, 165, 0, 230), 32.0, common::WHITE)
        } else if let Some((label, [r, g, b])) = common::cruise_label(&sm.state)? {
            (label.into(), color(0, 0, 0, 166), 28.0, color(r, g, b, 230))
        } else {
            let (label, background) = common::driving_mode(&self.context)?;
            (label, background, 32.0, common::WHITE)
        };
        if !mode.is_empty() {
            Self::box_(
                draw,
                Rect {
                    x: math::float(x - 105.0),
                    y: math::float(y + 137.0),
                    width: 110.0,
                    height: 48.0,
                },
                tint,
                (0.25, 8, 2.0, common::WHITE),
            )?;
            Self::text(
                draw,
                &mode,
                [x - 50.0, y + 173.0],
                size,
                ink,
                [2.0, 4.0],
            )?;
            if messages::gps_location(&sm.state)?.get_has_fix() {
                Self::text(
                    draw,
                    "GPS",
                    [x - 50.0, y + 130.0],
                    30.0,
                    color(0, 228, 48, 255),
                    [2.0, 4.0],
                )?;
            }
        }
        let gap = i64::from(self.settings[4]) + 1;
        Self::text(
            draw,
            &gap.to_string(),
            [x + 220.0, y + 77.0],
            40.0,
            common::WHITE,
            [2.0, 4.0],
        )?;
        for i in 0..gap.clamp(0, 4) {
            let i = i32::try_from(i).map_err(|_| Error::Contract("HUD gap"))?;
            Self::box_(
                draw,
                Rect {
                    x: math::float(x + 270.0),
                    y: math::float(y + 185.0 - 20.0 * f64::from(i + 1) + 2.0),
                    width: 70.0,
                    height: 18.0,
                },
                color(0, 255, 0, 210),
                (0.12, 4, 2.0, common::WHITE),
            )?;
        }
        Self::box_(
            draw,
            Rect {
                x: math::float(x + 270.0),
                y: math::float(y - 10.0),
                width: 70.0,
                height: 80.0,
            },
            color(0, 255, 0, 210),
            (0.2, 8, 3.0, common::WHITE),
        )?;
        Self::text(
            draw,
            &common::gear(&self.context)?,
            [x + 305.0, y + 65.0],
            70.0,
            common::WHITE,
            [2.0, 4.0],
        )?;
        let lifecycle = man
            .get_navi_lifecycle()
            .map_err(crate::Error::from)?
            .to_str()
            .map_err(crate::Error::from)?;
        let status = if lifecycle.is_empty() {
            None
        } else {
            Navigation {
                vehicle_available: man.get_vehicle_navi_available(),
                external_active,
                owner: man
                    .get_navi_owner()
                    .map_err(crate::Error::from)?
                    .to_str()
                    .map_err(crate::Error::from)?,
                lifecycle,
            }
            .status()
        };
        let active = if lifecycle.is_empty() {
            man.get_active_carrot()
        } else {
            0
        };
        if status.is_some() || active >= 1 {
            let (label, size, tint) = if let Some((label, _)) = status {
                (label, 29.0, color(0, 228, 48, 255))
            } else if active >= 2 {
                ("APN", 40.0, color(0, 228, 48, 255))
            } else {
                ("APM", 40.0, color(0, 120, 255, 210))
            };
            Self::box_(
                draw,
                Rect {
                    x: math::float(x + 145.0),
                    y: math::float(y + 137.0),
                    width: 110.0,
                    height: 48.0,
                },
                tint,
                (0.25, 8, 2.0, common::WHITE),
            )?;
            Self::text(
                draw,
                label,
                [x + 200.0, y + 175.0],
                size,
                common::WHITE,
                [2.0, 4.0],
            )?;
        }
        let (label, display, tint) = if limit > 0 && sign != 22 {
            (
                "CAM",
                Some(if metric {
                    limit
                } else {
                    math::integer(f64::from(limit) * 0.621371 + 0.5)?
                }),
                if self.blink <= 8 {
                    color(255, 0, 0, 210)
                } else {
                    color(255, 255, 0, 210)
                },
            )
        } else if road_limit > 0 {
            let limit = if metric {
                road_limit
            } else {
                math::integer(f64::from(road_limit) * 0.621371 + 0.5)?
            };
            (
                "LIMIT",
                Some(limit),
                if self.speed > f64::from(limit) + 2.0 {
                    color(255, 0, 0, 210)
                } else {
                    color(255, 255, 255, 210)
                },
            )
        } else {
            ("LIMIT", None, color(255, 255, 255, 210))
        };
        Self::text(
            draw,
            label,
            [x + 75.0, y + 130.0],
            30.0,
            common::WHITE,
            [2.0, 4.0],
        )?;
        Self::box_(
            draw,
            Rect {
                x: math::float(x + 20.0),
                y: math::float(y + 137.0),
                width: 110.0,
                height: 48.0,
            },
            tint,
            (0.25, 8, 2.0, common::WHITE),
        )?;
        Self::text(
            draw,
            &display.map_or_else(|| "--".into(), |value| value.to_string()),
            [x + 75.0, y + 175.0],
            40.0,
            common::WHITE,
            [2.0, 4.0],
        )?;
        if device {
            self.device_panels(draw, [x, y])?;
        }
        drop(sm);
        self.travel(draw)
    }
    fn device_panels(&self, draw: &mut dyn Draw, position: [f64; 2]) -> Result<(), Error> {
        let [x, y] = position;
        let disk = self.display < 32;
        let cards = [
            (
                "CPU",
                format!("{:.0}°C", self.cpu_temp),
                self.cpu_temp > 80.0,
            ),
            (
                "MEM",
                format!("{}%", self.memory_usage),
                self.memory_usage > 85,
            ),
            (
                if disk { "DISK" } else { "VOLT" },
                if disk {
                    format!("{:.0}%", 100.0 - self.free_space)
                } else {
                    format!("{:.1}V", self.voltage)
                },
                false,
            ),
        ];
        for (i, (label, value, hot)) in cards.iter().enumerate() {
            let offset =
                f64::from(i32::try_from(i).map_err(|_| Error::Contract("HUD device card index"))?)
                    * 150.0;
            let dx = x - 35.0 + offset;
            let dy = y - 200.0;
            Self::box_(
                draw,
                Rect {
                    x: math::float(dx - 65.0),
                    y: math::float(dy - 38.0),
                    width: 130.0,
                    height: 90.0,
                },
                if *hot && self.blink <= 8 {
                    color(255, 0, 0, 255)
                } else {
                    color(0, 255, 0, 190)
                },
                (0.16, 8, 2.0, common::WHITE),
            )?;
            Self::text(draw, label, [dx, dy - 5.0], 25.0, common::WHITE, [1.0, 4.0])?;
            Self::text(
                draw,
                value,
                [dx, dy + 40.0],
                40.0,
                common::WHITE,
                [1.0, 4.0],
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::log_capnp::event;
    use openpilot_messaging::state::State;

    fn msg(fill: impl FnOnce(event::Builder<'_>)) -> Vec<u8> {
        let mut builder = capnp::message::Builder::new_default();
        let mut ev = builder.init_root::<event::Builder<'_>>();
        ev.set_valid(true);
        fill(ev);
        capnp::serialize::write_message_to_words(&builder)
    }

    #[test]
    fn external_nav_and_fork_preview_badge_match_python_rules() {
        let mut sm = State::new(&["carState", "carrotMan", "carrotNavi"], Default::default())
            .unwrap();
        sm.update(
            10.0,
            &[
                msg(|e| {
                    let mut cs = e.init_car_state();
                    cs.set_can_valid(true);
                    let mut preview = cs.init_vehicle_navi_fork_preview();
                    preview.set_side(2);
                    preview.set_distance(383.0);
                    preview.set_guidance_matches(true);
                }),
                msg(|e| {
                    let mut cm = e.init_carrot_man();
                    cm.set_vehicle_navi_available(true);
                }),
                msg(|e| {
                    e.init_carrot_navi().set_connected(false);
                }),
            ],
        )
        .unwrap();
        let external = external_nav_active(&sm).unwrap();
        assert!(!external);
        assert_eq!(
            vehicle_navi_fork_preview_badge(&sm, external).unwrap(),
            "NAV -> 383m"
        );

        // Connected carrotNavi activates external navigation and suppresses stock fork preview.
        sm.update(
            10.1,
            &[msg(|e| {
                e.init_carrot_navi().set_connected(true);
            })],
        )
        .unwrap();
        let external = external_nav_active(&sm).unwrap();
        assert!(external);
        assert_eq!(
            vehicle_navi_fork_preview_badge(&sm, external).unwrap(),
            ""
        );

        // Standalone formatting matches deceleration_source.py.
        assert_eq!(format_vehicle_navi_fork_preview(1, 383.0, true), "<- NAV 383m");
        assert_eq!(format_vehicle_navi_fork_preview(2, 2000.0, false), "FORK 2.0km");
        assert_eq!(format_vehicle_navi_fork_preview(3, 381.0, true), "MAIN 381m");
        assert_eq!(format_vehicle_navi_fork_preview(3, 381.0, false), "");
        assert_eq!(format_vehicle_navi_fork_preview(2, 0.0, false), "");
    }

    #[test]
    fn curve_override_and_vehicle_navi_gas_color_match_python() {
        let gas_vnavi = SetSpeed {
            cruise_target: None,
            desired_speed: Some(50.0),
            source: "gas",
            provider: "",
            set_speed_kph: 80.0,
            max_label: "MAX",
            vehicle_navi_active: true,
        }
        .compute();
        assert!(gas_vnavi.active);
        assert_eq!(gas_vnavi.label, "gas");
        assert_eq!(gas_vnavi.speed_color_mode, 3);
        assert!(!is_curve_override(&gas_vnavi));

        for source in ["hda_curve", "hda_ramp", "vturn"] {
            let curve = SetSpeed {
                cruise_target: None,
                desired_speed: Some(45.0),
                source,
                provider: "",
                set_speed_kph: 80.0,
                max_label: "MAX",
                vehicle_navi_active: true,
            }
            .compute();
            assert!(is_curve_override(&curve), "source={source}");
        }
    }
}
