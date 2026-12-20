//! EV4, 100 Hz. See opendbc/car/hyundai/shudder_damping.py.
use super::Error;
use openpilot_control_policy::math::interp;
use std::collections::VecDeque;

const DT: f64 = 0.01;
const FULL: f64 = 250.;

#[derive(Default)]
pub struct Smoother {
    value: Option<f64>,
    history: VecDeque<f64>,
}
impl Smoother {
    pub fn update(&mut self, target: f64, speed: f64, active: bool) -> Result<f64, Error> {
        self.update_profile(target, speed, active, false)
    }
    pub fn update_profile(
        &mut self,
        target: f64,
        speed: f64,
        active: bool,
        gt: bool,
    ) -> Result<f64, Error> {
        if !target.is_finite() || !speed.is_finite() {
            return Err(Error::Numeric);
        }
        let tau = interp(speed, &[0., 11.1, 13.9], &[0.018, 0.015, 0.])?;
        let angle = match self.value {
            Some(previous) if active && tau > 0. => {
                previous + DT / (tau + DT) * (target - previous)
            }
            _ => target,
        };
        let first = self.value.is_none();
        self.value = Some(angle);
        let blend = ((40. - speed * 3.6) / 10.).clamp(0., 1.);
        if first || !gt || !active || blend == 0. {
            self.history.clear();
            return Ok(angle);
        }
        // Five ticks are half a cycle at 10 Hz. Cancel constant-rate turns
        // and never extrapolate past the uncorrected midpoint.
        let correction = if self.history.len() == 10 {
            let middle = self.history[5];
            let oldest = self.history.pop_front().ok_or(Error::Numeric)?;
            let span = middle - angle;
            (0.1 * (2. * middle - oldest - angle))
                .clamp(span.min(0.), span.max(0.))
                .clamp(-0.25, 0.25)
        } else {
            0.
        };
        self.history.push_back(angle);
        Ok(angle + blend * correction)
    }
}

pub struct Damper {
    low: Option<f64>,
    energy: f64,
    sign: i8,
    last_flip: u64,
    flips: VecDeque<u64>,
    frame: u64,
    hold: u8,
    cap: f64,
}
impl Default for Damper {
    fn default() -> Self {
        Self {
            low: None,
            energy: 0.,
            sign: 0,
            last_flip: 0,
            flips: VecDeque::new(),
            frame: 0,
            hold: 0,
            cap: FULL,
        }
    }
}
impl Damper {
    pub fn update(&mut self, torque: f64, speed: f64, active: bool) -> Result<f64, Error> {
        if !active {
            if self.low.is_some() {
                *self = Self::default();
            }
            return Ok(FULL);
        }
        if !speed.is_finite() || !torque.is_finite() {
            return Err(Error::Numeric);
        }
        self.frame += 1;
        let low = self.low.get_or_insert(torque);
        *low += DT / (0.03 + DT) * (torque - *low);
        let high = torque - *low;
        self.energy += DT / (0.10 + DT) * (high * high - self.energy);
        if !low.is_finite() || !self.energy.is_finite() {
            *self = Self::default();
            return Err(Error::Numeric);
        }
        let sign = if high > 12. {
            1
        } else if high < -12. {
            -1
        } else {
            0
        };
        if sign != 0 && self.sign != sign {
            if self.sign != 0 && (3..=8).contains(&(self.frame - self.last_flip)) {
                self.flips.push_back(self.frame);
            }
            self.last_flip = self.frame;
            self.sign = sign;
        }
        while self
            .flips
            .front()
            .is_some_and(|first| self.frame - first > 40)
        {
            self.flips.pop_front();
        }
        let threshold = if self.hold > 0 { 18. } else { 30. };
        self.hold = if self.flips.len() >= 5 && self.energy.sqrt() >= threshold {
            30
        } else {
            self.hold.saturating_sub(1)
        };
        let target = if self.hold > 0 {
            interp(speed, &[8.3, 16.7], &[150., 190.])?
        } else {
            FULL
        };
        self.cap = target.clamp(self.cap - 10., self.cap + 4.);
        Ok(self.cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gt_filter_bounds_lag_and_clears_history() {
        let mut stock = Smoother::default();
        let mut gt = Smoother::default();
        let mut energy = [0., 0.];
        for tick in 0..300 {
            let target = (tick as f64 * std::f64::consts::TAU * 0.1).sin();
            let a = stock.update(target, 5., true).unwrap();
            let b = gt.update_profile(target, 5., true, true).unwrap();
            assert!((a - b).abs() <= 0.25);
            if tick >= 100 {
                energy[0] += a * a;
                energy[1] += b * b;
            }
        }
        assert!(energy[1] < 0.50 * energy[0]);
        assert_eq!(gt.update_profile(100., 5., false, true).unwrap(), 100.);
        assert_eq!(gt.update_profile(100., 5., true, true).unwrap(), 100.);
    }

    #[test]
    fn only_sustained_oscillation_reduces_cap_and_driver_resets_filter() {
        let mut damper = Damper::default();
        for i in 0..120 {
            let cap = damper
                .update(if i % 10 < 5 { 100. } else { -100. }, 4., true)
                .unwrap();
            if i < 25 {
                assert_eq!(cap, FULL);
            }
            if i > 50 {
                assert_eq!(cap, 150.);
            }
        }
        assert_eq!(damper.update(100., 4., false).unwrap(), FULL);
        for _ in 0..60 {
            assert_eq!(damper.update(110., 4., true).unwrap(), FULL);
        }
    }
}
