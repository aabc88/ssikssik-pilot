use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplayTurn {
    pub info: u8,
    pub display_type: u8,
    pub distance_m: f64,
    pub degrees: f64,
    pub fork: Option<[f64; 2]>,
    pub path_fresh: bool,
    #[serde(default)]
    pub curves: Option<[[i16; 10]; 2]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplayIcon {
    pub zone: u8,
    pub kind: u8,
    pub distance: f64,
    pub lateral: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Surround {
    pub turn: Option<DisplayTurn>,
    pub total: u8,
    pub current: u8,
    pub rear_lamps: Option<[bool; 3]>,
    pub icons: Vec<DisplayIcon>,
    pub icon_stamp: u64,
    pub brake_lights: bool,
    pub assist: Option<[bool; 2]>,
    pub radar_time: Option<f64>,
}
impl Surround {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}
