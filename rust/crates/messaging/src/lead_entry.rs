//! Port of `selfdrive/ssikssik/lead_entry.py`: previews the braking a closing
//! lead needs at the pedal-to-cruise handover. card may request an earlier
//! low-speed engagement from it; controlsd only bounds its own command.
use crate::state;
use openpilot_cereal::{
    car_capnp::car_state,
    log_capnp::{event, longitudinal_plan::LongitudinalPlanSource as Source, radar_state},
};

pub const CRAWL_LIMIT: f64 = 3.; // m/s
/// Applies only to the extra handover term.
pub const MAX_ENTRY_BRAKE: f64 = 0.35; // m/s^2

const FRESH: f64 = 0.12;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    State(#[from] state::Error),
    #[error(transparent)]
    Schema(#[from] capnp::Error),
    #[error("unexpected event for {0}")]
    Event(&'static str),
}

/// Current measurements of one control cycle. Exists only while both
/// radarState and longitudinalPlan are fresh.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// radarState publication time (ns).
    pub stamp: u64,
    pub speed: f64,
    pub accel: f64,
    pub gas: bool,
    pub activate: i16,
    pub cancelled: bool,
    /// Car, plan and radar conditions which do not depend on the preview mode.
    pub clear: bool,
    pub track: i32,
    pub distance: f64,
    pub relative_speed: f64,
    pub lead_speed: f64,
    pub lead_accel: f64,
    pub desired_distance: f64,
    pub lead_source: bool,
    pub cruise_source: bool,
}

pub fn fresh(state: &state::State, name: &str, now: f64) -> Result<bool, Error> {
    let topic = state.topic(name)?;
    let window = 0. ..=FRESH;
    Ok(topic.fresh(now, FRESH) && window.contains(&(now - topic.log_mono_time as f64 * 1e-9)))
}

fn car_clear(cs: car_state::Reader<'_>) -> Result<bool, capnp::Error> {
    let cruise = cs.get_cruise_state()?;
    Ok(cs.get_can_valid()
        && matches!(cs.get_gear_shifter(), Ok(car_state::GearShifter::Drive))
        && cruise.get_available()
        && !(cruise.get_standstill()
            || cs.get_brake_pressed()
            || cs.get_standstill()
            || cs.get_brake_hold_active()
            || cs.get_parking_brake()
            || cs.get_soft_hold_active() != 0
            || cs.get_stock_aeb()
            || cs.get_stock_fcw()
            || cs.get_acc_faulted()
            || cs.get_door_open()
            || cs.get_seatbelt_unlatched()
            || cs.get_carrot_cruise() != 0
            || cs.get_left_blinker()
            || cs.get_right_blinker()
            || cs.get_steering_pressed()
            || !cs.get_button_events()?.is_empty())
        && cs.get_steering_angle_deg().abs() < 15.)
}

fn radar_clear(radar: radar_state::Reader<'_>, speed: f64) -> Result<bool, capnp::Error> {
    let errors = radar.get_radar_errors()?;
    let lead = radar.get_lead_one()?;
    let lead_speed = f64::from(lead.get_v_lead());
    let accel = f64::from(lead.get_a_lead_k());
    Ok(!(errors.get_can_error()
        || errors.get_radar_fault()
        || errors.get_wrong_config()
        || errors.get_radar_unavailable_temporary()
        || radar.get_lead_two()?.get_status()
        || radar.get_lead_cut_in_risk()?.get_status()
        || !radar.get_leads_cut_in()?.is_empty())
        && lead.get_status()
        && lead.get_radar()
        && lead.get_radar_track_id() >= 0
        && (0.9..=1.).contains(&f64::from(lead.get_model_prob()))
        && f64::from(lead.get_y_rel()).abs() < 0.6
        && accel > -3.
        && accel < -0.25
        && lead_speed >= 0.
        && lead_speed < speed
        && (lead_speed - speed - f64::from(lead.get_v_rel())).abs() < 0.5)
}

pub fn decode(
    state: &state::State,
    cs: car_state::Reader<'_>,
    now: f64,
) -> Result<Option<Frame>, Error> {
    if !fresh(state, "radarState", now)? || !fresh(state, "longitudinalPlan", now)? {
        return Ok(None);
    }
    let topic = state.topic("radarState")?;
    let Ok(event::Which::RadarState(radar)) = topic.event()?.which() else {
        return Err(Error::Event("radarState"));
    };
    let radar = radar?;
    let Ok(event::Which::LongitudinalPlan(plan)) = state.topic("longitudinalPlan")?.event()?.which()
    else {
        return Err(Error::Event("longitudinalPlan"));
    };
    let plan = plan?;
    let lead = radar.get_lead_one()?;
    let speed = f64::from(cs.get_v_ego());
    let source = plan.get_longitudinal_plan_source();
    Ok(Some(Frame {
        stamp: topic.log_mono_time,
        speed,
        accel: f64::from(cs.get_a_ego()),
        gas: cs.get_gas_pressed(),
        activate: cs.get_activate_cruise(),
        cancelled: cs.get_cruise_cancel_state(),
        clear: car_clear(cs)?
            && plan.get_x_state() == 0
            && plan.get_signal_assist_action() == 0
            && !matches!(plan.get_signal_observation_color(), 1 | 3)
            && !plan.get_should_stop()
            && !plan.get_fcw()
            && radar_clear(radar, speed)?,
        track: lead.get_radar_track_id(),
        distance: f64::from(lead.get_d_rel()),
        relative_speed: f64::from(lead.get_v_rel()),
        lead_speed: f64::from(lead.get_v_lead()),
        lead_accel: f64::from(lead.get_a_lead_k()),
        desired_distance: f64::from(plan.get_desired_distance()),
        lead_source: matches!(source, Ok(Source::Lead0)),
        cruise_source: matches!(source, Ok(Source::Cruise)),
    }))
}

/// Estimate demand at a stable lead. Observing a pedal override never permits
/// actuation.
fn entry_accel(f: &Frame, moving: bool, observing: bool) -> Option<f64> {
    let in_range = if moving {
        // The planner already accounts for speed, TF and relative braking
        // distance. Do not extend the low-speed auto-engage threshold to
        // highway distances.
        (CRAWL_LIMIT..=40.).contains(&f.speed)
            && f.accel > -0.4
            && f.accel < 1.5
            && f.distance > 4.
            && f.distance <= 120.
            && f.relative_speed > -12.
            && f.relative_speed < -0.45
            && f.desired_distance > 4.
            && f.desired_distance <= 150.
            && (f.lead_source || f.cruise_source)
    } else {
        f.speed > 0.8
            && f.speed < CRAWL_LIMIT
            && f.accel > -0.4
            && f.accel < 0.8
            && f.distance > 4.
            && f.distance < 8.
            && f.relative_speed > -3.
            && f.relative_speed < -0.45
            && f.lead_source
    };
    if !in_range || !f.clear || (f.gas && !(moving && observing)) {
        return None;
    }
    // Project the gap and closing speed over the handover. Stop integrating a
    // decelerating lead at zero velocity. Never extrapolate a reversing lead.
    const HORIZON: f64 = 0.45;
    let closing = -f.relative_speed;
    let travel = HORIZON.min(f.lead_speed / -f.lead_accel);
    let lost = closing * HORIZON - f.lead_accel * travel * (HORIZON - 0.5 * travel);
    let predicted = f.speed.min(closing - f.lead_accel * travel);
    let boundary = if moving {
        f.desired_distance
    } else {
        4. + (f.speed * f.speed + predicted * predicted) / 3.
    };
    if f.distance - lost >= boundary {
        return None;
    }
    Some(-MAX_ENTRY_BRAKE.min(closing * closing / (2. * (f.distance - 4.))))
}

/// One observer per process. card requests engagement, controlsd never does.
#[derive(Debug, Default)]
pub struct Preview {
    controller: bool,
    track: i32,
    moving: bool,
    distance: f64,
    first: u64,
    last: Option<u64>,
    request: Option<f64>,
    start: Option<f64>,
    accel: Option<f64>,
}

impl Preview {
    pub fn new(controller: bool) -> Self {
        Self {
            controller,
            track: -1,
            ..Self::default()
        }
    }

    fn clear(&mut self) -> Option<f64> {
        *self = Self::new(self.controller);
        None
    }

    pub fn update(
        &mut self,
        frame: Option<&Frame>,
        now: f64,
        allowed: bool,
        active: bool,
    ) -> Option<f64> {
        let Some(f) = frame.filter(|_| allowed) else {
            return self.clear();
        };
        let moving = self.controller && f.speed >= CRAWL_LIMIT;
        let Some(accel) = entry_accel(f, moving, !active) else {
            return self.clear();
        };
        if f.stamp == 0 || self.last.is_some_and(|last| f.stamp < last) {
            return self.clear();
        }
        let dt = self
            .last
            .map_or(0., |last| (f.stamp - last) as f64 * 1e-9);
        if self.track != f.track
            || self.moving != moving
            || self.last.is_none()
            || dt > 0.12
            || (f.distance - self.distance - f.relative_speed * dt).abs() > 0.6
        {
            self.clear();
            if active {
                return None;
            }
            (self.track, self.first, self.moving) = (f.track, f.stamp, moving);
        }
        (self.last, self.distance) = (Some(f.stamp), f.distance);
        if !active {
            if self.start.is_some() {
                return self.clear();
            }
            // A repeated radar packet cannot establish a track.
            self.accel = (f.stamp - self.first >= 90_000_000).then_some(accel);
            if self.accel.is_some() && f.activate > 0 {
                self.request = Some(now);
            }
            // The controller can only consume a preview on an OFF -> ON edge.
            return self.accel.filter(|_| !self.controller);
        }

        // Bridge only the initial reset samples following an actual request.
        if (moving || f.activate > 0) && self.start.is_none() {
            self.request = Some(now);
        }
        let (Some(observed), Some(request)) = (self.accel, self.request) else {
            return self.clear();
        };
        if self.start.is_none() && !(0. ..=0.10).contains(&(now - request)) {
            return self.clear();
        }
        let elapsed = now - *self.start.get_or_insert(now);
        if !(0. ..0.30).contains(&elapsed) {
            return self.clear();
        }
        // Only the preview ramps in and out. A stronger normal command wins.
        Some(
            observed
                .max(accel)
                .max(-2. * (elapsed + 0.01))
                .max(-3.5 * (0.30 - elapsed)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crawl(ms: u64) -> Frame {
        let t = ms as f64 * 1e-3;
        Frame {
            stamp: 1_000_000_000 + ms * 1_000_000,
            speed: 2.4,
            accel: 0.1,
            gas: false,
            activate: 0,
            cancelled: false,
            clear: true,
            track: 7,
            distance: 6. - t,
            relative_speed: -1.,
            lead_speed: 1.4,
            lead_accel: -0.8,
            desired_distance: 6.,
            lead_source: true,
            cruise_source: false,
        }
    }

    fn moving(ms: u64) -> Frame {
        Frame {
            speed: 10.,
            distance: 16. - 2. * ms as f64 * 1e-3,
            relative_speed: -2.,
            lead_speed: 8.,
            desired_distance: 20.,
            gas: true,
            ..crawl(ms)
        }
    }

    #[test]
    fn card_needs_two_distinct_radar_samples_of_one_track() {
        let mut p = Preview::new(false);
        assert_eq!(p.update(Some(&crawl(0)), 0., true, false), None);
        // Repeated delivery of the same packet proves nothing.
        assert_eq!(p.update(Some(&crawl(0)), 0.1, true, false), None);
        assert_eq!(p.update(Some(&crawl(50)), 0.05, true, false), None);
        let accel = p.update(Some(&crawl(100)), 0.1, true, false).unwrap();
        assert!((accel + 1. / 3.8).abs() < 1e-12);
        let other = Frame { track: 8, ..crawl(150) };
        assert_eq!(p.update(Some(&other), 0.15, true, false), None);
        assert_eq!(p.update(Some(&crawl(200)), 0.2, false, false), None);
        assert_eq!(p.last, None);
    }

    #[test]
    fn rejects_uncertain_or_opening_situations() {
        assert!(entry_accel(&crawl(0), false, false).is_some());
        let cases: [(&str, fn(&mut Frame)); 8] = [
            ("not clear", |f| f.clear = false),
            ("gas", |f| f.gas = true),
            ("cruise source", |f| (f.lead_source, f.cruise_source) = (false, true)),
            ("far", |f| f.distance = 8.),
            ("too close", |f| f.distance = 4.),
            ("opening", |f| f.relative_speed = 0.2),
            ("nan", |f| f.distance = f64::NAN),
            ("fast", |f| f.speed = 3.),
        ];
        for (name, change) in cases {
            let mut f = crawl(0);
            change(&mut f);
            assert_eq!(entry_accel(&f, false, false), None, "{name}");
        }
        assert!(entry_accel(&moving(0), true, true).is_some());
        // A pedal override can be observed, never actuated.
        assert_eq!(entry_accel(&moving(0), true, false), None);
    }

    #[test]
    fn controller_only_bridges_the_engagement_edge() {
        let mut p = Preview::new(true);
        for ms in [0, 50, 100] {
            assert_eq!(p.update(Some(&moving(ms)), ms as f64 * 1e-3, true, false), None);
        }
        let mut out = Vec::new();
        for ms in (110..460).step_by(10) {
            let f = Frame { gas: false, ..moving(ms / 50 * 50) };
            out.push(p.update(Some(&f), ms as f64 * 1e-3, true, true));
        }
        assert_eq!(out[0], Some(-0.02));
        assert!(out[..30].iter().all(|v| v.is_some_and(|v| (-0.35..0.).contains(&v))));
        assert!(out[31..].iter().all(Option::is_none));
    }

    #[test]
    fn controller_requires_a_recent_request_at_crawl_speed() {
        for (delay, expected) in [(0.05, true), (0.2, false)] {
            let mut p = Preview::new(true);
            for ms in [0, 50, 100] {
                let f = Frame { activate: i16::from(ms == 100), ..crawl(ms) };
                p.update(Some(&f), ms as f64 * 1e-3, true, false);
            }
            let result = p.update(Some(&crawl(100)), 0.1 + delay, true, true);
            assert_eq!(result.is_some(), expected);
        }
    }
}
