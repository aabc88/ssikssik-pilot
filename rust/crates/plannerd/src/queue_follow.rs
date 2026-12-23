//! Port of `controls/lib/queue_follow.py`: short-gap queue comfort preference.
//! Never generates a launch or cancels a stop.
use crate::{car_state::CarState, lead::Lead};

#[derive(Debug, Default)]
pub struct QueueFollow {
    track: Option<i32>,
    last_time: Option<f64>,
    distance: f64,
    slow_time: f64,
    relief: f64,
}

impl QueueFollow {
    /// The rolling comfort distance adjustment in metres.
    pub fn update(
        &mut self,
        car: &CarState,
        lead: &Lead,
        now: f64,
        stop_distance: f64,
        enabled: bool,
        stopping: bool,
    ) -> f64 {
        let finite = [
            car.v_ego,
            car.a_ego,
            lead.v_lead,
            lead.v_rel,
            lead.a_lead_k,
            lead.d_rel,
            stop_distance,
            now,
        ]
        .into_iter()
        .all(f64::is_finite);
        if !enabled
            || !lead.status
            || !lead.radar
            || lead.radar_track_id < 0
            || !finite
            || now <= 0.
            || car.gas_pressed
            || car.brake_pressed
            || car.soft_hold_active != 0
            || car.brake_hold_active
            || car.parking_brake
            || !car.can_valid
            || !(-0.1..2.3).contains(&car.v_ego)
            || lead.d_rel <= 0.
            || lead.d_rel >= 12.
            || stop_distance <= 0.
        {
            *self = Self::default();
            return 0.;
        }

        let mut dt = self.last_time.map_or(0., |last| now - last);
        if self.track != Some(lead.radar_track_id)
            || dt <= 0.
            || dt > 0.15
            || (lead.d_rel - self.distance - lead.v_rel * dt).abs() > 0.45
        {
            *self = Self {
                track: Some(lead.radar_track_id),
                ..Self::default()
            };
            dt = 0.;
        }
        self.last_time = Some(now);
        self.distance = lead.d_rel;
        self.slow_time += dt;
        if stopping || car.standstill {
            self.relief = 0.;
            return 0.;
        }

        // Distinguish sustained crawling from the last metres of a faster
        // approach. Change only the lead cost. Do not spend this preference on
        // a stopped object, hard braking, a short gap, or appreciable closing.
        let v = car.v_ego;
        self.relief = if self.slow_time < 2.
            || v <= 0.1
            || lead.v_lead <= 0.1
            || lead.v_lead > 2.5
            || car.a_ego < -0.6
            || lead.a_lead_k < -0.5
            || lead.v_rel < -0.45
        {
            0.
        } else {
            let weight = 1_f64
                .min((v - 0.1) / 0.3)
                .min((2.3 - v) / 1.3)
                .min((lead.v_lead - 0.1) / 0.3);
            let target = (0.5 * weight)
                .min(stop_distance - 4.5)
                .min(lead.d_rel - stop_distance + lead.v_rel.min(0.));
            (self.relief + 0.25 * dt).min(target).max(0.)
        };
        self.relief
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn car() -> CarState {
        CarState {
            v_ego: 1.,
            can_valid: true,
            ..CarState::default()
        }
    }
    fn lead() -> Lead {
        Lead {
            status: true,
            radar: true,
            radar_track_id: 3,
            d_rel: 7.,
            v_lead: 1.,
            ..Lead::default()
        }
    }
    fn settle(q: &mut QueueFollow, until: u32) -> f64 {
        (0..until).fold(0., |_, i| {
            q.update(&car(), &lead(), 1. + f64::from(i) * 0.05, 6., true, false)
        })
    }

    #[test]
    fn relief_needs_two_seconds_and_ramps_to_a_bounded_limit() {
        let mut q = QueueFollow::default();
        assert_eq!(settle(&mut q, 40), 0.);
        let early = settle(&mut QueueFollow::default(), 60);
        assert!(early > 0. && early < 0.5, "{early}");
        assert!((settle(&mut QueueFollow::default(), 200) - 0.5).abs() < 1e-12);
    }

    #[test]
    fn unsafe_or_uncertain_inputs_clear_the_relief() {
        type Change = fn(&mut CarState, &mut Lead);
        let cases: [(&str, Change); 14] = [
            ("gas", |c, _| c.gas_pressed = true),
            ("brake", |c, _| c.brake_pressed = true),
            ("soft hold", |c, _| c.soft_hold_active = 1),
            ("brake hold", |c, _| c.brake_hold_active = true),
            ("parking brake", |c, _| c.parking_brake = true),
            ("can", |c, _| c.can_valid = false),
            ("fast", |c, _| c.v_ego = 2.3),
            ("standstill", |c, _| c.standstill = true),
            ("lead lost", |_, l| l.status = false),
            ("vision only", |_, l| l.radar = false),
            ("other track", |_, l| l.radar_track_id = 4),
            ("jump", |_, l| l.d_rel = 7.6),
            ("lead braking", |_, l| l.a_lead_k = -0.6),
            ("nan", |_, l| l.v_rel = f64::NAN),
        ];
        for (name, change) in cases {
            let mut q = QueueFollow::default();
            settle(&mut q, 200);
            let (mut c, mut l) = (car(), lead());
            change(&mut c, &mut l);
            assert_eq!(q.update(&c, &l, 11., 6., true, false), 0., "{name}");
        }
        for (enabled, stopping) in [(false, false), (true, true)] {
            let mut q = QueueFollow::default();
            settle(&mut q, 200);
            assert_eq!(q.update(&car(), &lead(), 11., 6., enabled, stopping), 0.);
        }
    }
}
