use super::{
    catalog,
    media::{positive, remove, Media},
    paths, Failure,
};
use crate::Value;
use std::{
    ffi::OsString,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

impl Media {
    pub fn video(&self, segment: &Value) -> Result<(PathBuf, &'static str), Failure> {
        let directory = self.paths.segment_dir(segment)?;
        let (source, name) = catalog::source_video(&directory)?;
        if name.ends_with(".mp4") {
            return Ok((source, "video/mp4"));
        }
        let output = self.paths.cache_path("video", segment, ".mp4")?;
        if paths::take_from_cache(&output) {
            return Ok((output, "video/mp4"));
        }
        // Made under its own name: the player loads the next minute ahead, and a half-made copy
        // must not be served.
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let made = output.with_extension(format!(
            "{}-{}.mp4",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        for silent in [false, true] {
            let mut args = vec![
                OsString::from("-i"),
                source.clone().into_os_string(),
                OsString::from("-c"),
                OsString::from("copy"),
            ];
            if silent {
                args.push(OsString::from("-an"));
            }
            args.extend([
                OsString::from("-movflags"),
                OsString::from("+faststart"),
                made.clone().into_os_string(),
            ]);
            if self.run(&args, 180)?.success() && positive(&made) {
                fs::rename(&made, &output)
                    .map_err(|error| crate::state::io_error(error, &output))?;
                return Ok((output, "video/mp4"));
            }
            remove(&made);
        }
        Ok((source, "video/mp2t"))
    }
}
