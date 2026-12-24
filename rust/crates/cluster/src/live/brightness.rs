use super::{Error, Input};
use num_traits::ToPrimitive;
use openpilot_cereal::log_capnp::event;

fn rounded(value: f64) -> Option<i32> {
    value
        .is_finite()
        .then(|| value.clamp(0.0, 100.0).round_ties_even().to_i32())
        .flatten()
}

impl Input {
    /// # Errors
    /// Returns errors for malformed live car events.
    pub fn ambient(&self) -> Result<Option<(u16, bool)>, Error> {
        let car = self.subscriber.state.topic("carState")?;
        if car.alive && car.valid {
            if let event::CarState(data) = car.event()?.which()? {
                let state = data?;
                return Ok(Some((
                    state.get_stock_ambient_level(),
                    state.get_stock_ambient_dark(),
                )));
            }
        }
        Ok(None)
    }

    /// # Errors
    /// Returns malformed device-state events or subscription errors.
    pub fn brightness(&self) -> Result<Option<i32>, Error> {
        let device = self.subscriber.state.topic("deviceState")?;
        if !device.alive || !device.valid {
            return Ok(None);
        }
        match device.event()?.which()? {
            event::DeviceState(data) => {
                let data = data?;
                Ok(if data.get_started() {
                    rounded(f64::from(data.get_screen_brightness_percent()))
                } else {
                    Some(0)
                })
            }
            _ => Ok(None),
        }
    }
}
