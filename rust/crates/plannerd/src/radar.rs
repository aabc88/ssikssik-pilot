use crate::lead::Lead;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Radar {
    pub lead_one: Lead,
    pub lead_two: Lead,
    pub lead_left: Lead,
    pub lead_right: Lead,
    pub leads_left: Vec<Lead>,
    pub leads_right: Vec<Lead>,
    pub lead_cut_in_risk: Lead,
    /// `leadsCutIn` is not empty.
    pub cut_in: bool,
    pub closing_merge: bool,
    pub radar_fault: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(transparent)]
pub struct RadarSource(pub u16);

impl RadarSource {
    pub const FRONT_RADAR: Self = Self(0);
    pub const SCC: Self = Self(1);
    pub const CORNER235: Self = Self(2);

    pub const fn is_front_radar(self) -> bool {
        self.0 == Self::FRONT_RADAR.0
    }

    pub const fn is_scc(self) -> bool {
        self.0 == Self::SCC.0
    }

    pub const fn is_corner235(self) -> bool {
        self.0 == Self::CORNER235.0
    }

    pub const fn corner(self) -> bool {
        matches!(self.0, 2..=4)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct RadarPoint {
    pub track_id: u64,
    pub measured: bool,
    pub d_rel: f64,
    pub y_rel: f64,
    pub v_rel: f64,
    pub yv_rel: f64,
    pub a_rel: f64,
    pub a_lead: f64,
    pub j_lead: f64,
    pub radar_source: RadarSource,
    pub track_state: u8,
}
