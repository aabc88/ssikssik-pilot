//! Source: features/dashcam/timeline.py; GET /api/dashcam/timeline/{route}.
//! One low-priority thread reads the logs, a few segments at a time, only while the car is off.
//! What it made stays in the dashcam cache; an answer says how many segments are not ready yet.
use super::{
    drive_timeline, pages,
    paths::{self, Paths},
    share::offroad,
    Failure, Service,
};
use crate::{
    http::{Application, Body, RequestBody},
    http_response::{response, text},
    Value,
};
use hyper::{header, Method, Request, Response, StatusCode};
use num_traits::ToPrimitive;
use serde_json::{json, Value as Json};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

const KIND: &str = "timeline";
const RUN_SEGMENTS: usize = 20; // per run, so that a drive opened meanwhile gets its turn
const PRUNE_LOOK_FILES: usize = 16; // between two looks at whether the car is still off
const CHECK: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_secs(60); // after a run that failed
const READ_AGAIN: Duration = Duration::from_secs(6 * 3600); // a log that did not read
const PRUNE_EVERY: Duration = Duration::from_secs(6 * 3600);
const KEEP: Duration = Duration::from_secs(3600); // just made or used: it may be playing or shared
const VIDEO_CACHE_BYTES: u64 = 2 << 30; // the player's MP4 copies are made again when played
const CACHES: [(&str, &str); 5] = [
    (KIND, ".json"),
    ("thumb", ".jpg"),
    ("placeholder", ".svg"),
    ("preview", ".gif"),
    ("video", ".mp4"),
];

fn since(time: SystemTime) -> Duration {
    // A clock that was set back makes a file look new, never old.
    SystemTime::now().duration_since(time).unwrap_or_default()
}

fn read(path: &Path) -> Option<Json> {
    let data: Json = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    if data["v"] != drive_timeline::VERSION {
        return None;
    }
    if data["error"].is_string() && since(fs::metadata(path).ok()?.modified().ok()?) > READ_AGAIN {
        return None;
    }
    Some(data)
}

fn write(path: &Path, data: &Json) -> io::Result<()> {
    let temporary = path.with_extension(format!("json.tmp{}", std::process::id()));
    fs::write(&temporary, data.to_string())?;
    fs::rename(temporary, path)
}

enum Log {
    Ready,
    Recording,
    Missing, // the comma finished the segment without a qlog
}
fn log_state(directory: &Path) -> Log {
    let Ok(entries) = fs::read_dir(directory) else {
        return Log::Missing;
    };
    let mut state = Log::Missing;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.as_encoded_bytes().ends_with(b".lock") {
            return Log::Recording;
        }
        if drive_timeline::QLOG_NAMES.iter().any(|log| name == *log)
            && entry
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        {
            state = Log::Ready;
        }
    }
    state
}

fn lowest_priority() {
    // This thread only: a pooled one would keep it for unrelated requests.
    #[cfg(target_os = "linux")]
    let _ = rustix::process::setpriority_process(None, 19);
}

#[derive(Default)]
struct Running {
    worker: Option<JoinHandle<io::Result<()>>>,
    failed_at: Option<Instant>,
    pruned_at: Option<Instant>,
}
impl Running {
    fn prune_due(&self) -> bool {
        self.pruned_at.is_none_or(|at| at.elapsed() >= PRUNE_EVERY)
    }

    fn busy(&mut self) -> bool {
        match self.worker.take_if(|worker| worker.is_finished()) {
            Some(worker) => {
                let made = matches!(worker.join(), Ok(Ok(())));
                self.failed_at = (!made).then(Instant::now);
                false
            }
            None => self.worker.is_some(),
        }
    }
}

/// The one reading thread. A request for another drive while it runs is served by a later poll.
#[derive(Default)]
pub(super) struct Reader(Mutex<Running>);

impl Reader {
    /// Whether the logs are being read now or will be soon; false after a failure.
    fn start(&self, params: &Path, segments: Vec<(PathBuf, PathBuf)>) -> bool {
        let mut running = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if running.busy() {
            return true;
        }
        if running.failed_at.is_some_and(|at| at.elapsed() < RETRY) {
            return false;
        }
        // The run that has just ended may have made some of these after the caller looked.
        let segments: Vec<_> = segments
            .into_iter()
            .filter(|(_, output)| read(output).is_none())
            .take(RUN_SEGMENTS)
            .collect();
        if segments.is_empty() {
            return true;
        }
        let params = params.to_owned();
        let worker = std::thread::Builder::new()
            .name("drive-timeline".into())
            .spawn(move || {
                lowest_priority();
                read_segments(&params, &segments)
            });
        match worker {
            Ok(worker) => running.worker = Some(worker),
            Err(_) => running.failed_at = Some(Instant::now()),
        }
        running.worker.is_some()
    }

    fn prune_due(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .prune_due()
    }

    fn prune(&self, params: &Path, cache: &Path, known: HashSet<String>) {
        // No segments at all: more likely a disk that is not there than a disk without drives.
        if known.is_empty() {
            return;
        }
        {
            // Two requests may both have found it due; only one of them does it.
            let mut running = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if !running.prune_due() {
                return;
            }
            running.pruned_at = Some(Instant::now());
        }
        let (params, cache) = (params.to_owned(), cache.to_owned());
        let _ = std::thread::Builder::new()
            .name("dashcam-prune".into())
            .spawn(move || {
                lowest_priority();
                prune_cache(&cache, &known, VIDEO_CACHE_BYTES, &|| offroad(&params));
            });
    }
}

fn read_segments(params: &Path, segments: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    let mut looked = None::<Instant>;
    let mut off = || {
        if looked.is_none_or(|at| at.elapsed() >= CHECK) {
            if !offroad(params) {
                return false;
            }
            looked = Some(Instant::now());
        }
        true
    };
    for (directory, output) in segments {
        let result = match drive_timeline::segment(directory, &mut off) {
            Ok(Some(result)) => result,
            Ok(None) => return Ok(()), // the car was turned on
            // One unreadable log must not hide the rest of the drive, nor be read every time.
            Err(error) => json!({"v":drive_timeline::VERSION, "duration":0, "spans":[],
                                 "events":[], "error":error.to_string()}),
        };
        write(output, &result)?;
    }
    Ok(())
}

/// Drop what was made from segments that are gone, and the oldest video copies above `limit`.
/// Everything here can be made again. The names are hashes, so only the whole list of segments
/// tells what is left.
fn prune_cache(cache: &Path, keep: &HashSet<String>, limit: u64, off: &dyn Fn() -> bool) {
    // Looks again right before it deletes: whoever takes a file marks it under the same lock.
    let drop_file = |path: &Path| {
        let _guard = paths::cache_lock();
        fs::symlink_metadata(path).is_ok_and(|meta| used(&meta).is_some_and(|at| since(at) >= KEEP))
            && fs::remove_file(path).is_ok()
    };
    let mut videos = Vec::new();
    for (kind, extension) in CACHES {
        let Ok(entries) = fs::read_dir(cache.join(kind)) else {
            continue;
        };
        for (count, entry) in entries.flatten().enumerate() {
            if count % PRUNE_LOOK_FILES == 0 && !off() {
                return;
            }
            let name = entry.file_name();
            let Some(token) = name.to_str().and_then(|name| name.strip_suffix(extension)) else {
                continue;
            };
            if !keep.contains(token) {
                if !off() {
                    return;
                }
                if drop_file(&entry.path()) {
                    continue;
                }
            }
            if kind == "video" {
                if let Ok(meta) = entry.metadata() {
                    videos.push((used(&meta), meta.len(), entry.path()));
                }
            }
        }
    }
    videos.sort();
    let mut total: u64 = videos.iter().map(|(_, size, _)| size).sum();
    for (_, size, path) in videos {
        if total <= limit || !off() {
            break;
        }
        if drop_file(&path) {
            total -= size;
        }
    }
}
fn used(meta: &fs::Metadata) -> Option<SystemTime> {
    meta.modified().ok().max(meta.accessed().ok())
}

fn build(
    service: &Service,
    files: &Paths,
    params: Option<&Path>,
    route: &str,
) -> Result<Option<Json>, Failure> {
    let routes = service.visible_routes()?;
    let Some(entry) = routes
        .iter()
        .find(|entry| entry.get("route").text_eq(route))
    else {
        return Ok(None);
    };
    let params = params.filter(|params| offroad(params));
    if let Some(params) = params.filter(|_| service.timeline.prune_due()) {
        let mut known = HashSet::new();
        for route in service.cached_routes()? {
            for segment in pages::segments(&route)? {
                known.insert(crate::screenrecord::catalog::token(segment));
            }
        }
        service.timeline.prune(params, &files.cache, known);
    }

    let segments = pages::segments(entry)?;
    let times = service.catalog.timed_segments(segments, &Value::Null)?;
    let mut times = times.into_iter().peekable();
    let mut previous_end = 0;
    let mut missing = Vec::new();
    let mut out = Vec::new();
    let mut recording = 0;
    for segment in segments {
        let (start, end) = times
            .next_if(|(name, _, _)| *name == segment)
            .map_or((0, 0), |(_, start, end)| (start, end));
        let mut start_epoch = start as f64;
        let name = segment.string().map_err(crate::Error::from)?;
        let mut item = json!({"segment":name, "index":paths::segment_index(segment).to_u64()});
        let output = files.cache_path(KIND, segment, ".json")?;
        let mut known_length = false;
        match read(&output) {
            Some(data) if data["error"].is_string() => item["error"] = json!(true),
            Some(mut data) => {
                known_length = true;
                let duration = data["duration"].as_f64().unwrap_or_default();
                for field in ["duration", "spans", "events"] {
                    item[field] = data[field].take();
                }
                // Nothing before it to start from: it was taken as a minute before its end.
                if start > 0 && start != previous_end && duration > 0. {
                    start_epoch = end as f64 - duration;
                }
            }
            None => {
                let directory = service.root.join(paths::value_path(segment)?);
                match log_state(&directory) {
                    Log::Ready => {
                        missing.push((directory, output));
                        item["pending"] = json!(true);
                    }
                    Log::Missing => item["error"] = json!(true),
                    Log::Recording => recording += 1
                }
            }
        }
        if start_epoch > 0. {
            item["startEpoch"] = json!(drive_timeline::tenth(start_epoch));
        }
        if end > 0 && !known_length {
            item["endEpoch"] = json!(end);
        }
        previous_end = end;
        out.push(item);
    }
    let mut payload = json!({"ok":true, "route":route, "segments":out, "pending":missing.len()});
    if recording > 0 {
        payload["recording"] = json!(recording);
    }
    if !missing.is_empty() {
        match params {
            None => payload["waiting"] = json!("driving"),
            Some(params) => {
                if !service.timeline.start(params, missing) {
                    payload["waiting"] = json!("failed");
                }
            }
        }
    }
    Ok(Some(payload))
}

fn route(path: &str) -> Option<String> {
    let mut parts = path.strip_prefix('/')?.split('/').map(|part| {
        percent_encoding::percent_decode_str(part)
            .decode_utf8_lossy()
            .into_owned()
    });
    if ["api", "dashcam", KIND]
        .iter()
        .any(|name| parts.next().is_none_or(|part| part != *name))
    {
        return None;
    }
    let name = parts.next().filter(|name| !name.is_empty())?;
    parts.next().is_none().then_some(name)
}
pub fn matches(path: &str) -> bool {
    route(path).is_some()
}

pub async fn handle(request: Request<RequestBody>, app: Arc<Application>) -> Response<Body> {
    let head = request.method() == Method::HEAD;
    let Some(route) = route(request.uri().path()) else {
        return text(StatusCode::NOT_FOUND, "404: Not Found", head);
    };
    if !matches!(request.method(), &Method::GET | &Method::HEAD) {
        let mut response = text(
            StatusCode::METHOD_NOT_ALLOWED,
            "405: Method Not Allowed",
            head,
        );
        response
            .headers_mut()
            .insert(header::ALLOW, header::HeaderValue::from_static("GET,HEAD"));
        return response;
    }
    let params = app
        .params
        .lock()
        .ok()
        .and_then(|params| Some(params.native_params()?.directory().to_path_buf()));
    let result = tokio::task::spawn_blocking(move || {
        build(
            &app.dashcam,
            &app.dashcam_media.paths,
            params.as_deref(),
            &route,
        )
    })
    .await;
    let (status, payload) = match result {
        Ok(Ok(Some(payload))) => (StatusCode::OK, payload),
        Ok(Ok(None)) => (
            StatusCode::NOT_FOUND,
            json!({"ok":false, "error":"route not found"}),
        ),
        Ok(Err(_)) | Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"ok":false, "error":"could not read the drive"}),
        ),
    };
    let mut response = response(
        status,
        payload.to_string().into_bytes(),
        "application/json; charset=utf-8",
        head,
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

#[cfg(test)]
#[path = "timeline_tests.rs"]
mod tests;
