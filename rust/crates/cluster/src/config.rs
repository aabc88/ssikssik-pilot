mod camera;
mod colors;
mod constants;
mod geometry;
mod lighting;
pub use lighting::{Ambient, Lighting};
mod normalize;
mod theme;
pub use camera::{
    cluster_camera_view_is_road_camera, cluster_camera_view_prefers_wide,
    cluster_wide_camera_zoom_factor,
};
pub use colors::*;
pub use constants::*;
pub use geometry::*;
pub use normalize::{normalize_cluster_panel_layout, normalize_cluster_screen_mode};
pub use theme::{dark_theme, light_theme, ClusterTheme};

#[must_use]
pub fn local_minute() -> i64 {
    use chrono::Timelike;
    let now = chrono::Local::now();
    i64::from(now.hour() * 60 + now.minute())
}

#[must_use]
pub fn is_daytime() -> bool {
    (450..1010).contains(&local_minute())
}
