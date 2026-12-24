use crate::{params::Read, Error};
use serde::Serialize;
#[derive(Serialize)]
pub struct Settings {
    pub next_refresh: f64,
    pub lane_info: i32,
    pub radar_info: i32,
    pub tire_trajectory: i32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            next_refresh: 0.,
            lane_info: 1,
            radar_info: 0,
            tire_trajectory: 0,
        }
    }
}
impl Settings {
    pub fn refresh(&mut self, params: &impl Read, now: f64) -> Result<(), Error> {
        if now < self.next_refresh {
            return Ok(());
        }
        self.radar_info = params.integer("ShowRadarInfo")?;
        self.tire_trajectory = params.integer("SsikssikTireTrajectory")?;
        self.next_refresh = now + 1.;
        Ok(())
    }
}
