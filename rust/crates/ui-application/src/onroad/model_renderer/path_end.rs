use super::{
    input::Input,
    math::{clip, index, integer},
    points::SamplePoint,
    ModelRenderer,
};
use crate::Error;
use openpilot_cereal::log_capnp::model_data_v2;

// The vision estimate is display-only. Radar still owns the tracked target.
fn vision_distance(model: model_data_v2::Reader<'_>) -> Result<f64, Error> {
    let (prob, xs) = if let Some(leads) = super::common::v4_scene(model)
        .and_then(|scene| scene.get_leads().ok())
        .filter(|leads| !leads.is_empty())
    {
        let lead = leads.get(0);
        (lead.get_prob(), lead.get_x().ok())
    } else {
        let leads = model.get_leads_v3()?;
        if leads.is_empty() {
            return Ok(0.);
        }
        let lead = leads.get(0);
        (lead.get_prob(), Some(lead.get_x()?))
    };
    Ok(match xs {
        Some(x) if prob.is_finite() && prob > 0.5 && !x.is_empty() && x.get(0).is_finite() => {
            f64::from(x.get(0)) - 1.52
        }
        _ => 0.,
    })
}

impl ModelRenderer {
    pub(super) fn update_path_end(&mut self, input: &Input<'_>) -> Result<(), Error> {
        let line = &self.common.path.raw;
        if line.is_empty() {
            return Ok(());
        }
        let lead_one = if input.valid("radarState")? {
            Some(input.radar.get_lead_one()?)
        } else {
            None
        };
        let lead_two = if input.valid("radarState")? {
            Some(input.radar.get_lead_two()?)
        } else {
            None
        };
        let c = &mut self.carrot;
        c.speed = f64::from(input.car.get_v_ego());
        c.brake_hold = input.car.get_brake_hold_active();
        c.soft_hold = input.car.get_soft_hold_active();
        c.cruise = input.car.get_carrot_cruise();
        c.long_active = input.selfdrive.get_enabled();
        c.x_state = input.longitudinal.get_x_state();
        c.traffic_state = input.longitudinal.get_traffic_state();
        let mut distance = clip(f64::from(line[line.len() - 1].0[0]), 10., 100.);
        let idx = index(line, distance);
        let mut y = f64::from(line[idx].0[1]);
        let mut z = f64::from(line[idx].0[2]);
        c.vision_distance = vision_distance(input.model)?;
        c.lead_status = false;
        c.track_id = -1;
        c.radar_distance = 0.;
        if let Some(lead) = lead_one.filter(|lead| lead.get_status()) {
            z = f64::from(line[index(line, f64::from(lead.get_d_rel()))].0[2]);
            distance = f64::from(lead.get_d_rel());
            y = -f64::from(lead.get_y_rel());
            c.track_id = lead.get_radar_track_id();
            c.radar_distance = if lead.get_radar() { distance } else { 0. };
            c.lead_status = true;
        }
        let projection = &self.common.projection;
        let left = projection.point(SamplePoint([distance, y - 1.2, z + 1.22]));
        let right = projection.point(SamplePoint([distance, y + 1.2, z + 1.22]));
        if let (Some(left), Some(right)) = (left, right) {
            let width = right.0[0] - left.0[0];
            let x = clip(
                (left.0[0] + right.0[0]) / 2.,
                350.,
                f64::from(self.widget.rect.width) - 350.,
            );
            let y = clip(
                (left.0[1] + right.0[1]) / 2.,
                200.,
                f64::from(self.widget.rect.height) - 80.,
            );
            let retain = self.clock.retention(0.85);
            c.filtered_x = c.filtered_x * retain + x * (1. - retain);
            c.filtered_y = c.filtered_y * retain + y * (1. - retain);
            let width = clip(width, 120., 800.);
            c.filtered_width = c.filtered_width * retain + width * (1. - retain);
            c.path_x = integer(c.filtered_x)?;
            c.path_y = integer(c.filtered_y)?;
            c.path_width = integer(c.filtered_width)?;
        }
        c.t_follow = f64::from(input.longitudinal.get_t_follow());
        c.follow_distance = f64::from(input.longitudinal.get_desired_distance());
        let point = line[index(line, c.follow_distance)].0;
        c.follow_left = projection.point(SamplePoint([
            c.follow_distance,
            f64::from(point[1]) - 1.,
            f64::from(point[2]) + 1.22,
        ]));
        c.follow_right = projection.point(SamplePoint([
            c.follow_distance,
            f64::from(point[1]) + 1.,
            f64::from(point[2]) + 1.22,
        ]));
        if let (Some(one), Some(two)) = (lead_one, lead_two) {
            if two.get_radar() && f64::from(two.get_d_rel()) > f64::from(one.get_d_rel()) + 3. {
                let z = f64::from(line[index(line, f64::from(two.get_d_rel()))].0[2]);
                let y = -f64::from(two.get_y_rel());
                let left =
                    projection.point(SamplePoint([f64::from(two.get_d_rel()), y - 1.2, z + 1.22]));
                let right =
                    projection.point(SamplePoint([f64::from(two.get_d_rel()), y + 1.2, z + 1.22]));
                if let (Some(left), Some(right)) = (left, right) {
                    if c.lead_two_status > 0 {
                        let retain = self.clock.retention(0.8);
                        c.lead_two_left = c.lead_two_left * retain + left.0[0] * (1. - retain);
                        c.lead_two_right = c.lead_two_right * retain + right.0[0] * (1. - retain);
                        c.lead_two_y = c.lead_two_y * retain + left.0[1] * (1. - retain);
                    } else {
                        c.lead_two_left = left.0[0];
                        c.lead_two_right = right.0[0];
                        c.lead_two_y = left.0[1];
                    }
                    c.lead_two_status =
                        if u16::from(input.longitudinal.get_longitudinal_plan_source()?) == 1 {
                            2
                        } else {
                            1
                        };
                }
            } else {
                c.lead_two_status = 0;
            }
        } else {
            c.lead_two_status = 0;
        }
        Ok(())
    }
}

#[test]
fn vision_prefers_v4_scene_only_for_a_matching_head_and_nonempty_leads() {
    for (head, prob, x, expected) in [
        ("", Some(0.9), Some(20.), 40. - 1.52),
        ("V4.1.0", Some(0.9), Some(20.), 20. - 1.52),
        ("V4.1.1", Some(0.9), Some(20.), 20. - 1.52),
        ("V4.1.2", Some(0.9), Some(20.), 20. - 1.52),
        ("V4.1.3", Some(0.9), Some(20.), 20. - 1.52),
        ("V4.0.7", None, None, 40. - 1.52),
        ("V4.0.7", Some(0.9), Some(20.), 20. - 1.52),
        ("V4.0.7", Some(0.5), Some(20.), 0.),
        ("V4.0.7", Some(0.9), None, 0.),
        ("V4.0.7", Some(0.9), Some(f32::NAN), 0.),
    ] {
        let mut msg = capnp::message::Builder::new_default();
        let mut model = msg.init_root::<model_data_v2::Builder>();
        model.set_parallax_head(head);
        let mut camera = model.reborrow().init_leads_v3(1).get(0);
        camera.set_prob(0.9);
        camera.set_x(&[40.][..]).unwrap();
        if let Some(prob) = prob {
            let mut lead = model.reborrow().init_parallax_scene().init_leads(1).get(0);
            lead.set_prob(prob);
            if let Some(x) = x {
                lead.set_x(&[x][..]).unwrap();
            }
        }
        assert_eq!(vision_distance(model.into_reader()).unwrap(), expected);
    }
}
