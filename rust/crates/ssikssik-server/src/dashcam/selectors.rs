use super::{paths, Failure};
use crate::Value;
use rustix::fs::{open, openat, statat, AtFlags, Mode, OFlags};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(super) const RLOG_NAMES: [&str; 3] = ["rlog.zst", "rlog.bz2", "rlog"];
pub(super) const QLOG_NAMES: [&str; 3] = ["qlog.zst", "qlog.bz2", "qlog"];
const VIDEO_NAMES: [&str; 2] = ["qcamera.mp4", "qcamera.ts"];
const RECORDED_VIDEO_NAMES: [&str; 2] = ["qcamera.ts", "qcamera.mp4"];
fn positive_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}
const ROAD_NAMES: [&str; 3] = ["fcamera.hevc", "fcamera.ts", "fcamera.mp4"];
const WIDE_NAMES: [&str; 3] = ["ecamera.hevc", "ecamera.ts", "ecamera.mp4"];

fn unlocked(folder: &fs::File, name: &str) -> bool {
    let stem = name.split_once('.').map_or(name, |(stem, _)| stem);
    [
        "rlog.lock",
        &format!("{name}.lock"),
        &format!("{stem}.lock"),
    ]
    .iter()
    .all(|lock| {
        matches!(
            statat(folder, *lock, AtFlags::SYMLINK_NOFOLLOW),
            Err(rustix::io::Errno::NOENT)
        )
    })
}

fn directory_handle(path: &Path) -> io::Result<fs::File> {
    Ok(open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into())
}

fn source_handle(folder: &fs::File, name: &str) -> io::Result<(fs::File, fs::Metadata)> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = fs::File::from(openat(folder, name, flags, Mode::empty())?);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok((file, metadata))
}

// Recheck both the source and its locks at the time the archive member is opened.
// Keep the validated descriptor for every read, including HTTP byte ranges.
pub(super) fn open_recording(directory: &Path, name: &str) -> io::Result<(fs::File, fs::Metadata)> {
    let folder = directory_handle(directory)?;
    let entry = source_handle(&folder, name)?;
    if !unlocked(&folder, name) {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(entry)
}

pub(super) fn recording(
    directory: &Path,
    kind: &str,
) -> Option<(&'static str, fs::File, fs::Metadata)> {
    let names: &[&'static str] = match kind {
        "qcamera" => &RECORDED_VIDEO_NAMES,
        "road" | "fcamera" => &ROAD_NAMES,
        "wide" | "ecamera" => &WIDE_NAMES,
        // RecordFront is opt-in. Only serve the individual original, never a range archive.
        "driver" => &["dcamera.hevc"],
        "rlog" => &RLOG_NAMES,
        "qlog" => &QLOG_NAMES,
        _ => return None,
    };
    let folder = directory_handle(directory).ok()?;
    names.iter().find_map(|&name| {
        let (file, metadata) = source_handle(&folder, name).ok()?;
        unlocked(&folder, name).then_some((name, file, metadata))
    })
}

pub(super) fn source_time(directory: &Path) -> Option<(i64, bool)> {
    let folder = directory_handle(directory).ok()?;
    for name in RECORDED_VIDEO_NAMES
        .into_iter()
        .chain(RLOG_NAMES)
        .chain(ROAD_NAMES)
        .chain(WIDE_NAMES)
    {
        if let Ok((_, metadata)) = source_handle(&folder, name) {
            if metadata.mtime() > 0 {
                return Some((metadata.mtime(), unlocked(&folder, name)));
            }
        }
    }
    None
}

pub fn source_video_end_epoch(directory: &Path) -> i64 {
    source_time(directory).map_or(0, |(epoch, _)| epoch)
}
fn source(directory: &Path, names: &[&str], message: &str) -> Result<(PathBuf, String), Failure> {
    for name in names {
        let path = directory.join(name);
        if positive_file(&path) {
            return Ok((path, (*name).into()));
        }
    }
    Err(Failure::http(404, message))
}
pub fn source_video(directory: &Path) -> Result<(PathBuf, String), Failure> {
    source(directory, &VIDEO_NAMES, "qcamera video not found")
}
pub fn source_rlog(directory: &Path) -> Result<(PathBuf, String), Failure> {
    source(directory, &RLOG_NAMES, "rlog not found")
}
pub fn source_qlog(directory: &Path) -> Result<(PathBuf, String), Failure> {
    source(directory, &QLOG_NAMES, "qlog not found")
}
pub fn segment_file_summary(directory: &Path) -> Result<Vec<Value>, Failure> {
    let mut output = Vec::new();
    let mut has_rlog = false;
    for (kind, names) in [
        ("qcamera", RECORDED_VIDEO_NAMES.as_slice()),
        ("rlog", RLOG_NAMES.as_slice()),
    ] {
        for name in names {
            let Ok(metadata) = fs::metadata(directory.join(name)) else {
                continue;
            };
            if !metadata.is_file() || metadata.len() == 0 {
                continue;
            }
            output.push(Value::object([
                ("kind", Value::text(kind)),
                ("name", Value::text(name)),
                ("size", Value::integer(metadata.len())),
                (
                    "sizeLabel",
                    Value::text(&paths::file_size_label(&Value::integer(metadata.len()))?),
                ),
            ]));
            if kind == "rlog" {
                has_rlog = true;
            }
            break;
        }
    }
    if !has_rlog {
        return Err(Failure::http(404, "rlog not found"));
    }
    Ok(output)
}
pub(super) fn segment_is_complete(
    root: &Path,
    segment: &Value,
    names: &[&str],
) -> Result<bool, Failure> {
    let raw = Value::Text(paths::points(segment)?);
    let path = root.join(paths::value_path(&raw)?);
    let Ok(entries) = fs::read_dir(path) else {
        return Ok(false);
    };
    let mut has_log = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.as_encoded_bytes().ends_with(b".lock") {
            return Ok(false);
        }
        if !names.iter().any(|candidate| name == *candidate) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_file() {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        has_log |= metadata.len() > 0;
    }
    Ok(has_log)
}
