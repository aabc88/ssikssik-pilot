use crate::action::Action;
use openpilot_cereal::log_capnp::{model_data_v2, x_y_z_t_data as xyzt_data};

pub(crate) fn float(value: f64) -> f32 {
    // Match cereal's IEEE Float32 narrowing after the original f64 calculation.
    value as f32
}

pub(crate) fn action(mut target: model_data_v2::action::Builder<'_>, value: Action) {
    target.set_desired_curvature(float(value.desired_curvature));
    target.set_desired_acceleration(float(value.desired_acceleration));
    target.set_desired_velocity(float(value.desired_velocity));
    target.set_should_stop(value.should_stop);
    target.set_parallax_mode(value.parallax_mode);
    target.set_parallax_acceleration(float(value.parallax_acceleration));
    target.set_parallax_curvature(float(value.parallax_curvature));
    target.set_parallax_should_stop(value.parallax_should_stop);
    target.set_parallax_section(value.parallax_section);
    target.set_head_curvature(float(value.head_curvature));
    target.set_lane_assist_on(value.lane_assist_on);
}

pub(crate) fn xyzt(
    mut target: xyzt_data::Builder<'_>,
    time: &[f32],
    points: &[[f32; 3]; 33],
) -> capnp::Result<()> {
    target.set_t(time)?;
    target.set_x(&points.map(|point| point[0])[..])?;
    target.set_y(&points.map(|point| point[1])[..])?;
    target.set_z(&points.map(|point| point[2])[..])
}

pub(crate) fn xyz_std(
    mut target: xyzt_data::Builder<'_>,
    points: &[[f32; 3]; 33],
) -> capnp::Result<()> {
    target.set_x_std(&points.map(|point| point[0])[..])?;
    target.set_y_std(&points.map(|point| point[1])[..])?;
    target.set_z_std(&points.map(|point| point[2])[..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::log_capnp::model_data_v2;

    #[test]
    fn action_serializes_stock_and_parallax_fields() {
        let mut msg = capnp::message::Builder::new_default();
        let builder = msg.init_root::<model_data_v2::action::Builder<'_>>();
        action(
            builder,
            Action {
                desired_curvature: 0.001,
                desired_acceleration: 0.5,
                should_stop: false,
                desired_velocity: 12.0,
                parallax_mode: 2,
                parallax_acceleration: -0.75,
                parallax_curvature: 0.0025,
                parallax_should_stop: true,
                parallax_section: 3,
                head_curvature: 0.0019,
                lane_assist_on: true,
            },
        );
        let reader = msg
            .get_root_as_reader::<model_data_v2::action::Reader<'_>>()
            .unwrap();
        assert!((reader.get_desired_curvature() - 0.001).abs() < 1e-6);
        assert!((reader.get_desired_acceleration() - 0.5).abs() < 1e-6);
        assert!(!reader.get_should_stop());
        assert!((reader.get_desired_velocity() - 12.0).abs() < 1e-6);
        assert_eq!(reader.get_parallax_mode(), 2);
        assert!((reader.get_parallax_acceleration() - (-0.75)).abs() < 1e-6);
        assert!((reader.get_parallax_curvature() - 0.0025).abs() < 1e-6);
        assert!(reader.get_parallax_should_stop());
        assert_eq!(reader.get_parallax_section(), 3);
        assert!((reader.get_head_curvature() - 0.0019).abs() < 1e-7);
        assert!(reader.get_lane_assist_on());
    }
}
