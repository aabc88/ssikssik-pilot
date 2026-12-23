use super::{
    obstacles::Obstacles, trajectory, Input, LongitudinalMpc, MpcSource, PlannerMode, TIMES,
};
use crate::gap_recovery::{GapForecast, GapSample};
use openpilot_control_policy::math::maximum;

/// Only shift the soft distance residual, never the obstacle or danger
/// constraint. Spend no more than the predicted reserve and fade out within
/// three seconds.
fn queue_relief(
    rolling: f64,
    gaps: &[f64; 13],
    danger: &[f64; 13],
    stop_distance: f64,
) -> Option<[f64; 13]> {
    let reserve: [f64; 13] =
        std::array::from_fn(|i| (gaps[i] - stop_distance).min(danger[i] - 0.5));
    let finite = gaps.iter().chain(danger).all(|v| v.is_finite());
    let near = TIMES.iter().zip(&reserve).all(|(t, r)| *t > 3. || *r >= 0.);
    (finite && near).then(|| {
        std::array::from_fn(|i| rolling.min(reserve[i].max(0.)) * (3. - TIMES[i]).clamp(0., 1.))
    })
}

/// The solved trajectory must still keep the stop distance and the danger
/// reserve for the next three seconds.
pub(super) fn queue_path_has_reserve(
    gaps: &[f64; 13],
    danger: &[f64; 13],
    stop_distance: f64,
) -> bool {
    gaps.iter().chain(danger).all(|v| v.is_finite())
        && TIMES
            .iter()
            .enumerate()
            .all(|(i, t)| *t > 3. || (gaps[i] >= stop_distance && danger[i] >= 0.5))
}

impl LongitudinalMpc {
    pub(super) fn gaps(
        &mut self,
        input: &Input<'_>,
        mode: PlannerMode,
        following: f64,
        trajectories: &[[[f64; 2]; 13]; 2],
        physical: &[[f64; 2]; 13],
        obstacles: &Obstacles,
    ) -> ([[f64; 2]; 13], bool) {
        let speed = self.initial[1];
        let predicted_speed = self
            .x
            .map(|row| trajectory::numpy_max_zero(row[1] + speed - self.x[0][1]));
        self.gap_predicted_speed = predicted_speed;
        let mut integral = 0.;
        let mut previous_time = 0.;
        let predicted_distance: [f64; 13] = std::array::from_fn(|i| {
            let velocity = if i == 0 {
                predicted_speed[0]
            } else {
                (predicted_speed[i] + predicted_speed[i - 1]) * 0.5
            };
            integral += (TIMES[i] - previous_time) * velocity;
            previous_time = TIMES[i];
            integral
        });
        self.gap_margins.fill([0.; 2]);
        let mut reliefs = [[0.; 2]; 13];
        let mut queue_trial = false;
        for (index, lead) in [&input.radar.lead_one, &input.radar.lead_two]
            .into_iter()
            .enumerate()
        {
            let eligible = mode == PlannerMode::Acc
                && input.gap_enabled
                && !input.reset
                && !input.carrot.lane_change_active
                && input.track_frames[index] >= 3
                && lead.status
                && lead.radar;
            self.gap_states[index].update(GapSample {
                level: input.carrot.lead_response,
                track_id: lead.radar_track_id,
                enabled: eligible,
                dt: self.dt,
                ego_speed: speed,
                lead_speed: if eligible { lead.v_lead } else { 0. },
                relative_speed: if eligible { lead.v_rel } else { 0. },
                distance: if eligible { lead.d_rel } else { 0. },
                desired_distance: self.base_desired_distances[index],
                base_tf: following,
                stop_distance: input.carrot.config.stop_distance,
            });
            let lead_speeds = trajectories[index].map(|row| row[1]);
            let distances =
                std::array::from_fn(|i| trajectories[index][i][0] - predicted_distance[i]);
            let desired = std::array::from_fn(|i| {
                trajectory::desired_distance(
                    predicted_speed[i],
                    lead_speeds[i],
                    following,
                    input.carrot.comfort_brake,
                    input.carrot.config.stop_distance,
                )
            });
            let margins = self.gap_states[index].margins(GapForecast {
                level: input.carrot.lead_response,
                times: &TIMES,
                ego_speeds: &predicted_speed,
                lead_speeds: &lead_speeds,
                base_tf: following,
                stop_distance: input.carrot.config.stop_distance,
                lead_distances: Some(&distances),
                desired_distances: Some(&desired),
            });
            let danger = std::array::from_fn(|i| {
                physical[i][index]
                    - predicted_distance[i]
                    - self.parameters[0][5]
                        * trajectory::safe_distance(
                            predicted_speed[i],
                            following,
                            input.carrot.comfort_brake,
                            input.carrot.config.stop_distance,
                        )
            });
            let comfort = &mut self.comfort_states[index];
            comfort.update(crate::braking_gap::Observation {
                enabled: eligible,
                track_id: lead.radar_track_id,
                dt: self.dt,
                distance: if eligible { lead.d_rel } else { 0. },
                relative_speed: if eligible { lead.v_rel } else { 0. },
            });
            let mut relief = comfort.comfort_relief(crate::braking_gap::ComfortInput {
                dt: self.dt,
                enabled: eligible && margins[0] <= 0.01,
                base_tf: following,
                ego_speeds: &predicted_speed,
                lead_speeds: &lead_speeds,
                lead_accel: if eligible { lead.a_lead_k } else { 0. },
                physical_gaps: &distances,
                danger_margins: &danger,
                times: &TIMES,
                stop_distance: input.carrot.config.stop_distance,
            });
            if index == 0
                && eligible
                && relief.iter().all(|v| *v == 0.)
                && self.queue_eligible(input, physical, obstacles)
            {
                if let Some(rolling) = queue_relief(
                    input.rolling_relief,
                    &distances,
                    &danger,
                    input.carrot.config.stop_distance,
                ) {
                    relief = rolling;
                    queue_trial = relief.iter().any(|v| *v != 0.);
                }
            }
            for (i, margin) in margins.into_iter().enumerate() {
                self.gap_margins[i][index] = margin - relief[i];
                reliefs[i][index] = relief[i];
            }
        }
        self.displayed_gap(input, physical, obstacles);
        self.gap_reference(&predicted_speed, obstacles);
        (reliefs, queue_trial)
    }

    fn queue_eligible(
        &self,
        input: &Input<'_>,
        physical: &[[f64; 2]; 13],
        obstacles: &Obstacles,
    ) -> bool {
        let lead = &input.radar.lead_one;
        let speed = self.initial[1];
        input.rolling_relief > 0.
            && input.rolling_relief <= 0.5
            && input.tesla_stop_distance.is_none()
            && speed > 0.1
            && speed < 2.3
            && lead.v_lead > 0.1
            && lead.v_lead <= 2.5
            && lead.v_rel >= -0.45
            && input.carrot.config.stop_distance >= 4.5 + input.rolling_relief
            && matches!(self.source, MpcSource::Lead0 | MpcSource::Cruise)
            && input.carrot.lead_response == 5
            && !input.radar.lead_two.status
            && (0..13).all(|i| obstacles.rows[i][0] == physical[i][0])
    }

    pub(super) fn displayed_gap(
        &mut self,
        input: &Input<'_>,
        physical: &[[f64; 2]; 13],
        obstacles: &Obstacles,
    ) {
        let preferred: [f64; 2] =
            std::array::from_fn(|index| obstacles.rows[0][index] - self.gap_margins[0][index]);
        let statuses = [input.radar.lead_one.status, input.radar.lead_two.status];
        let valid: [bool; 2] = std::array::from_fn(|i| {
            statuses[i]
                && preferred[i].is_finite()
                && self.base_desired_distances[i].is_finite()
                && physical[0][i].is_finite()
        });
        self.desired_distance = if valid.iter().any(|v| *v) {
            let selected = trajectory::argmin(&std::array::from_fn::<_, 2, _>(|i| {
                if valid[i] {
                    preferred[i]
                } else {
                    f64::INFINITY
                }
            }));
            let relief = physical[0][selected] - obstacles.rows[0][selected];
            maximum(
                0.,
                self.base_desired_distances[selected] + self.gap_margins[0][selected] + relief,
            )
        } else {
            0.
        };
    }

    pub(super) fn gap_reference(&mut self, predicted_speed: &[f64; 13], obstacles: &Obstacles) {
        for (i, speed) in predicted_speed.iter().enumerate() {
            let mut preferred = obstacles.rows[i];
            for (column, value) in preferred[..2].iter_mut().enumerate() {
                *value -= self.gap_margins[i][column];
            }
            let shift = trajectory::numpy_min(&obstacles.rows[i][..obstacles.columns])
                - trajectory::numpy_min(&preferred[..obstacles.columns]);
            self.reference[i][0] = shift / (trajectory::numpy_max_zero(*speed) + 10.);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_relief_spends_only_the_near_reserve_and_fades_out() {
        let relief = queue_relief(0.4, &[6.3; 13], &[5.; 13], 6.).unwrap();
        for (time, value) in TIMES.iter().zip(relief) {
            assert!((value - 0.3 * (3. - time).clamp(0., 1.)).abs() < 1e-9, "{time}");
        }
        assert_eq!(queue_relief(0.4, &[5.9; 13], &[5.; 13], 6.), None);
        assert_eq!(queue_relief(0.4, &[7.; 13], &[0.4; 13], 6.), None);
        let mut far = [7.; 13];
        far[12] = 1.;
        assert!(queue_relief(0.4, &far, &[5.; 13], 6.).is_some());
        far[12] = f64::NAN;
        assert_eq!(queue_relief(0.4, &far, &[5.; 13], 6.), None);
    }

    #[test]
    fn a_queue_trial_is_dropped_when_the_solution_spends_the_reserve() {
        assert!(queue_path_has_reserve(&[6.; 13], &[0.5; 13], 6.));
        assert!(!queue_path_has_reserve(&[5.99; 13], &[0.5; 13], 6.));
        assert!(!queue_path_has_reserve(&[6.; 13], &[0.49; 13], 6.));
        let mut gaps = [6.; 13];
        gaps[12] = 0.;
        assert!(queue_path_has_reserve(&gaps, &[0.5; 13], 6.));
    }
}
