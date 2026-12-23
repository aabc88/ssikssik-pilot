use super::options::Options;
use crate::{manifest::MapConfig, Error};
use openpilot_beepd::integer;
use openpilot_params::{Error as ParamsError, Params};

pub struct MapReader {
    params: Params,
    options: Options,
}

impl MapReader {
    pub fn new(options: Options) -> Result<Self, Error> {
        Ok(Self {
            params: Params::for_runtime()
                .map_err(|error| Error::typed("ParamsError", error.to_string()))?,
            options,
        })
    }
    fn read_int(&self, key: &str, default: i32) -> Result<i32, Error> {
        let bytes = match self.params.get(key) {
            Ok(Some(bytes)) if !bytes.is_empty() => bytes,
            Ok(_) | Err(ParamsError::Io(_)) => return Ok(default),
            Err(error) => return Err(Error::typed("ParamsError", error.to_string())),
        };
        // Match ClusterNaviMapParamReader: a damaged setting must not stop reception.
        Ok(integer(&bytes).unwrap_or(default))
    }
    pub fn read(&self) -> Result<MapConfig, Error> {
        let theme = match self.read_int("ClusterNaviMapTheme", 1)? {
            0 => "auto",
            2 => "light",
            _ => "dark",
        };
        let map_type = if self.read_int("ClusterNaviMapType", 0)? == 1 {
            "satellite"
        } else {
            "normal"
        };
        let hz = match self.read_int("ClusterNaviMapFps", 1)? {
            0 => 5,
            2 => 20,
            3 => 30,
            _ => 10,
        };
        let screen_center_y_ratio = if self.read_int("SsikssikNaviHudMapProfile", 0)? == 1 {
            0.68
        } else {
            0.8
        };
        Ok(MapConfig {
            theme: self
                .options
                .map_theme
                .clone()
                .unwrap_or_else(|| theme.into()),
            map_type: self
                .options
                .map_type
                .clone()
                .unwrap_or_else(|| map_type.into()),
            hz,
            bitrate_kbps: match hz {
                5 => 1500,
                30 => 6000,
                _ => 3000,
            },
            screen_center_y_ratio,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "openpilot-ssikssik-navi-{prefix}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn absent_empty_corrupt_and_io_error_params_return_defaults() {
        let dir = TempDir::new("map-params");
        let params = Params::open(&dir.0, "d").unwrap();
        let reader = MapReader {
            params: params.clone(),
            options: Options::default(),
        };

        // Missing files must return defaults (dark theme, normal type, 10 Hz, 3000 kbps, 0.8),
        // not zero ("auto" / 5 Hz).
        let defaults = reader.read().unwrap();
        assert_eq!(defaults.theme, "dark");
        assert_eq!(defaults.map_type, "normal");
        assert_eq!(defaults.hz, 10);
        assert_eq!(defaults.bitrate_kbps, 3000);
        assert_eq!(defaults.screen_center_y_ratio, 0.8);

        // Empty and corrupt files also fall back to defaults.
        params.put("ClusterNaviMapTheme", b"").unwrap();
        params.put("ClusterNaviMapFps", b"not-a-number").unwrap();
        let after_empty = reader.read().unwrap();
        assert_eq!(after_empty.theme, "dark");
        assert_eq!(after_empty.hz, 10);

        // An I/O error (e.g. a directory in place of a param file) falls back to default.
        let io_dir = TempDir::new("map-params-io");
        let io_params = Params::open(&io_dir.0, "d").unwrap();
        std::fs::create_dir(io_params.directory().join("ClusterNaviMapFps")).unwrap();
        let io_reader = MapReader {
            params: io_params,
            options: Options::default(),
        };
        assert_eq!(io_reader.read_int("ClusterNaviMapFps", 1).unwrap(), 1);

        // Explicit "0" values still select auto theme and 5 Hz.
        params.put("ClusterNaviMapTheme", b"0").unwrap();
        params.put("ClusterNaviMapFps", b"0").unwrap();
        let explicit_zero = reader.read().unwrap();
        assert_eq!(explicit_zero.theme, "auto");
        assert_eq!(explicit_zero.hz, 5);
        assert_eq!(explicit_zero.bitrate_kbps, 1500);
    }
}
