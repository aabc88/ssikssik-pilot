//! Explicit, offroad-only clip sharing. Raw logs and private deletion keys stay local.
mod bundle;
mod store;
mod telemetry;
#[cfg(test)]
mod tests;
mod timeline;
mod transfer;

use crate::{
    http::{Application, Body, RequestBody},
    http_response::{response, text},
    nas::{check_origin, Nas},
    Value,
};
use hyper::{header, Method, Request, Response, StatusCode};
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const START: &str = "/api/dashcam/share/start";
const DELETE: &str = "/api/dashcam/share/delete";
const JOB: &str = "/api/dashcam/share/job";
const LIST: &str = "/api/dashcam/share/list";
const DRIVE: &str = "/api/dashcam/upload/drive";
const STOPPED: &str = "주행이 시작돼서 공유를 멈췄어요.";
const CONNECTION: &str = "공유 서버에 연결하지 못했어요. 인터넷 연결을 확인해 주세요.";
const STALE: &str = "공유 작업이 너무 오래 걸려 멈췄어요.";

pub fn matches(path: &str) -> bool {
    matches!(path, START | DELETE | JOB | LIST | DRIVE)
}

fn reply(code: StatusCode, payload: Json, head: bool, no_store: bool) -> Response<Body> {
    let mut r = response(
        code,
        payload.to_string().into_bytes(),
        "application/json; charset=utf-8",
        head,
    );
    if no_store {
        r.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    r
}

fn reject(status: StatusCode, message: &str) -> Response<Body> {
    reply(status, json!({"ok":false, "error":message}), false, false)
}

pub async fn handle(request: Request<RequestBody>, app: Arc<Application>) -> Response<Body> {
    let head = request.method() == Method::HEAD;
    let path = request.uri().path();
    if !matches(path) {
        return text(StatusCode::NOT_FOUND, "404: Not Found", head);
    }
    let read = matches!(path, JOB | LIST | DRIVE);
    if !(if read {
        head || request.method() == Method::GET
    } else {
        request.method() == Method::POST
    }) {
        let mut r = text(
            StatusCode::METHOD_NOT_ALLOWED,
            "405: Method Not Allowed",
            head,
        );
        r.headers_mut().insert(
            header::ALLOW,
            header::HeaderValue::from_static(if read { "GET,HEAD" } else { "POST" }),
        );
        return r;
    }
    let shares = app.dashcam.shares.clone();
    match path {
        DRIVE => return reply(StatusCode::OK, json!({"configured":false}), head, false),
        JOB => {
            return reply(
                StatusCode::OK,
                json!({"ok":true,"job":shares.snapshot()}),
                head,
                true,
            )
        }
        LIST => {
            return reply(
                StatusCode::OK,
                json!({"ok":true,"shares":shares.store.public().await}),
                head,
                true,
            )
        }
        _ => {}
    }
    let delete = path == DELETE;
    if let Err(reason) = check_origin(request.headers()) {
        return text(StatusCode::FORBIDDEN, reason, false);
    }
    let body = match crate::http_request::read_json_detailed(request).await {
        Ok(body @ Value::Object(_)) => body,
        _ => return text(StatusCode::BAD_REQUEST, "bad json", false),
    };
    if delete {
        let id = body.get("id").string().unwrap_or_default();
        if !store::valid_id(&id) {
            return text(StatusCode::BAD_REQUEST, "bad id", false);
        }
        let Some(key) = shares.store.key(&id).await else {
            return reject(StatusCode::NOT_FOUND, "목록에 없는 공유예요.");
        };
        let Ok(nas) = Nas::new() else {
            return reject(StatusCode::BAD_GATEWAY, CONNECTION);
        };
        if let Err(problem) = transfer::delete(&nas, &shares.store, &id, &key).await {
            return reject(StatusCode::BAD_GATEWAY, &problem);
        }
        return reply(StatusCode::OK, json!({"ok":true}), false, false);
    }
    let clip = match Clip::parse(&body) {
        Ok(clip) => clip,
        Err(reason) => return text(StatusCode::BAD_REQUEST, reason, false),
    };
    let params = app
        .params
        .lock()
        .ok()
        .and_then(|p| p.native_params().map(|p| p.directory().to_path_buf()));
    let (job, snapshot) = match shares.start(clip, params) {
        Ok(started) => started,
        Err(r) => return r,
    };
    let root = app.dashcam.root.clone();
    let cached = app
        .dashcam_media
        .paths
        .cache_path("video", &Value::text(&job.clip.segment), ".mp4")
        .ok();
    tokio::spawn(async move {
        let result = match prepare(&job, root, cached).await {
            Ok(clip) => match Nas::new() {
                Ok(nas) => transfer::run(&nas, &shares.store, &job, clip).await,
                Err(_) => Err(CONNECTION.to_owned()),
            },
            Err(message) => Err(message.to_owned()),
        };
        if let Err(message) = result {
            job.fail(&message);
        }
    });
    reply(
        StatusCode::OK,
        json!({"ok":true,"job":snapshot}),
        false,
        false,
    )
}

// Lower only this dedicated worker's priority. A pooled blocking thread
// would keep its lower priority for unrelated requests.
async fn prepare(
    job: &Arc<Job>,
    root: PathBuf,
    cached: Option<PathBuf>,
) -> Result<bundle::Bundle, &'static str> {
    let worker = job.clone();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("clip-share-build".into())
        .spawn(move || {
            #[cfg(target_os = "linux")]
            let _ = rustix::process::setpriority_process(None, 15);
            let _ = tx.send(bundle::build(&worker, &root, cached));
        })
        .map_err(|_| "공유 작업을 시작하지 못했어요.")?;
    loop {
        tokio::select! {
            result = &mut rx => {
                job.check()?;
                return result.unwrap_or(Err("이 구간의 주행 기록을 읽지 못했어요."));
            },
            _ = tokio::time::sleep(Duration::from_millis(500)) => job.check()?,
        }
    }
}

struct Clip {
    segment: String,
    start: f64,
    end: f64,
    length: Option<f64>,
    original: bool,
    title: String,
    note: String,
}

fn one_line(text: &str, limit: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

impl Clip {
    fn parse(body: &Value) -> Result<Self, &'static str> {
        let segment = super::paths::safe_segment(body.get("segment"))
            .map_err(|_| "bad segment")?
            .string()
            .map_err(|_| "bad segment")?;
        let number = |name: &str| body.get(name).float().ok().filter(|x| x.is_finite());
        let title = |key: &str, max| one_line(&body.get(key).string().unwrap_or_default(), max);
        Ok(Self {
            segment,
            start: number("start").ok_or("bad range")?,
            end: number("end").ok_or("bad range")?,
            length: number("segmentLength").filter(|v| {
                !matches!(body.get("segmentLength"), Value::Bool(_)) && *v > 0. && *v <= 180.
            }),
            original: !matches!(body.get("original"), Value::Bool(false)),
            title: title("title", 80),
            note: title("note", 200),
        })
    }
}

pub(super) struct Shares {
    store: store::Store,
    current: Mutex<Option<Arc<Job>>>,
}

impl Shares {
    pub(super) fn new(path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            store: store::Store::new(path),
            current: Mutex::new(None),
        })
    }
    fn snapshot(&self) -> Json {
        self.current
            .lock()
            .unwrap()
            .as_ref()
            .map(|j| j.snapshot())
            .unwrap_or_default()
    }
    fn start(
        &self,
        clip: Clip,
        params: Option<PathBuf>,
    ) -> Result<(Arc<Job>, Json), Response<Body>> {
        let mut current = self.current.lock().unwrap();
        if let Some(job) = current.as_ref() {
            let snapshot = job.snapshot();
            if !matches!(snapshot["phase"].as_str(), Some("ready" | "failed")) {
                return Err(reply(
                    StatusCode::CONFLICT,
                    json!({"ok":false,"error":"이미 공유를 만드는 중이에요.","job":snapshot}),
                    false,
                    false,
                ));
            }
        }
        let Some(params) = params.filter(|path| offroad(path)) else {
            return Err(reject(
                StatusCode::CONFLICT,
                "차가 켜져 있을 때는 공유할 수 없어요. 시동을 끈 뒤 해 주세요.",
            ));
        };
        let id = uuid::Uuid::new_v4().simple().to_string();
        let now = monotonic();
        let snapshot = json!({"id":&id[..12],"phase":"building","message":"준비 중","percent":0,"url":"","error":"",
            "segment":clip.segment,"start":clip.start,"end":clip.end,"title":clip.title,"started":now,"updated":now,
            "original":clip.original,"video":""});
        let job = Arc::new(Job {
            params,
            clip,
            progress: Mutex::new((Instant::now(), snapshot.clone())),
        });
        *current = Some(job.clone());
        Ok((job, snapshot))
    }
}

fn monotonic() -> f64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

/// Only when the comma says for sure that the car is off; anything unreadable counts as on.
pub(super) fn offroad(params: &Path) -> bool {
    let flag = |name: &str, expected: u8| {
        let mut bytes = Vec::with_capacity(4);
        fs::File::open(params.join(name))
            .and_then(|file| file.take(4).read_to_end(&mut bytes))
            .is_ok()
            && bytes == [expected]
    };
    flag("IsOffroad", b'1') && flag("IsOnroad", b'0')
}

struct Job {
    clip: Clip,
    params: PathBuf,
    progress: Mutex<(Instant, Json)>,
}

impl Job {
    fn device(&self) -> String {
        let dongle = fs::read_to_string(self.params.join("DongleId"))
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "unknown".into());
        format!(
            "{:x}",
            Sha256::digest(format!("carrot-clip-share:{dongle}"))
        )[..20]
            .to_string()
    }
    fn check(&self) -> Result<(), &'static str> {
        if !offroad(&self.params) {
            return Err(STOPPED);
        }
        let state = self.progress.lock().unwrap();
        if state.1["phase"] == "failed" || state.0.elapsed() > Duration::from_secs(900) {
            return Err(STALE);
        }
        Ok(())
    }
    fn snapshot(&self) -> Json {
        let mut state = self.progress.lock().unwrap();
        if state.0.elapsed() > Duration::from_secs(900)
            && !matches!(state.1["phase"].as_str(), Some("ready" | "failed"))
        {
            state.1["phase"] = json!("failed");
            state.1["error"] = json!(STALE);
            state.1["updated"] = json!(monotonic());
        }
        state.1.clone()
    }
    fn update(&self, fields: Json) {
        let mut state = self.progress.lock().unwrap();
        if state.1["phase"] == "failed" {
            return;
        }
        state.0 = Instant::now();
        if let (Some(old), Json::Object(new)) = (state.1.as_object_mut(), fields) {
            old.extend(new);
        }
        state.1["updated"] = json!(monotonic());
    }
    fn fail(&self, reason: &str) {
        self.update(json!({"phase":"failed","error":reason,"message":reason,"url":""}));
    }
}
