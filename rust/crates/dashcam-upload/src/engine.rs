mod context;
mod upload;
use context::{Context, Transfer};

use crate::{
    catalog, metadata, report,
    state::{Finish, Progress},
    worker::{self, Event, Output, Settings},
    Error,
};
use openpilot_web_upload::SessionMode;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
};

fn lock<T>(value: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, Error> {
    value
        .lock()
        .map_err(|error| Error::Runtime(error.to_string()))
}
// Upstream error text can include an echoed token, filename or file
// contents. Only a numeric HTTP status is safe in the job and its log.
fn nas_failure(action: &str, error: &openpilot_web_upload::Error) -> String {
    use openpilot_web_upload::Error as UploadError;
    let source = match error {
        UploadError::File { source, .. } => source.as_ref(),
        other => other,
    };
    if let UploadError::Source(detail) = source {
        if let Some(status) = detail
            .split_once("HTTP ")
            .and_then(|(_, rest)| rest.get(..3))
            .and_then(|text| text.parse::<u16>().ok())
            .filter(|code| (100..=599).contains(code))
        {
            return format!("{action} failed (HTTP {status})");
        }
    }
    format!("{action} failed")
}
fn source_error(error: Error) -> String {
    match error {
        Error::Http { status: 400, .. } => "Bad Request".into(),
        Error::Http { status: 404, .. } => "Not Found".into(),
        Error::Http { status: 409, .. } => "Conflict".into(),
        error => error.to_string(),
    }
}
fn pool<T: Send + 'static>(
    total: usize,
    concurrency: usize,
    action: impl Fn(usize) -> T + Send + Sync + 'static,
) -> mpsc::Receiver<(usize, T)> {
    let (sender, receiver) = mpsc::channel();
    let next = Arc::new(AtomicUsize::new(0));
    let action = Arc::new(action);
    for _ in 0..concurrency.min(total) {
        let (next, action, sender) = (next.clone(), action.clone(), sender.clone());
        thread::spawn(move || loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= total {
                break;
            }
            if sender.send((index, action(index))).is_err() {
                break;
            }
        });
    }
    receiver
}
pub(crate) fn run(
    mut settings: Settings,
    segments: Vec<String>,
    include_all_files: bool,
    canceled: Arc<AtomicBool>,
    output: Output,
) -> Result<Finish, Error> {
    // Local options belong to completion, never session metadata. Only an
    // explicit JSON boolean from the upload dialog authorizes link creation.
    let metadata = settings
        .metadata
        .as_object_mut()
        .ok_or_else(|| Error::Runtime("metadata must be an object".into()))?;
    let note = metadata.remove("_dashcamNote").unwrap_or_else(|| json!(""));
    let share = metadata.remove("_dashcamShare") == Some(Value::Bool(true));
    let fields = metadata::fields(&settings.metadata)?;
    let device = openpilot_web_upload::device_id(&fields)?;
    let car = settings
        .metadata
        .get("carName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("none");

    settings.token =
        openpilot_web_upload::create_session(&settings.base_url, &fields, SessionMode::Async)
            .map_err(|error| Error::Runtime(nas_failure("upload session", &error)))?;
    let remote = report::storage_path(car, &device);
    let total = segments.len();
    let context = Arc::new(Context {
        settings,
        note,
        share,
        segments,
        include_all_files,
        canceled,
        output,
        transfer: Mutex::new(Transfer {
            results: vec![None; total],
            ..Transfer::default()
        }),
        remote,
        device,
    });
    context.output.emit(Event::Context {
        metadata: context.settings.metadata.clone(),
        remote_base_path: context.remote.clone(),
    })?;
    context.output.emit(Event::Partial {
        results: Vec::new(),
    })?;
    context.progress(Progress {
        message: Some("Preparing upload".into()),
        current: Some(0),
        total: Some(total as i64),
        percent: Some(0.0),
        phase: Some("preparing".into()),
        phase_current: Some(0),
        phase_total: Some(total as i64),
        ..Progress::default()
    })?;
    match execute(context.clone()) {
        Ok(result) => Ok(Finish {
            ok: result["ok"] == true,
            result: Some(result),
            error: None,
            status: None,
        }),
        Err(Error::Canceled) => context.cancel_result(),
        Err(error) => Err(error),
    }
}
fn execute(context: Arc<Context>) -> Result<Value, Error> {
    context.check()?;
    let total = context.segments.len();
    let concurrency = context.settings.concurrency.clamp(1, 6);
    let prepare = context.clone();
    let receiver = pool(total, concurrency, move |index| {
        catalog::segment_dir(&prepare.settings.root, &prepare.segments[index])
            .and_then(|path| catalog::file_summary_scoped(&path, prepare.include_all_files))
            .map_err(source_error)
    });
    let mut prepared = vec![Err("segment preparation did not complete".to_owned()); total];
    let mut count = 0;
    for (index, result) in receiver {
        prepared[index] = result;
        count += 1;
        context.check()?;
        context.progress(Progress {
            message: Some(format!("Prepared {count}/{total}")),
            current: Some(count as i64),
            total: Some(total as i64),
            percent: Some(if total > 0 {
                (count as f64 / total as f64 * 8.0).round_ties_even()
            } else {
                8.0
            }),
            phase: Some("preparing".into()),
            phase_current: Some(count as i64),
            phase_total: Some(total as i64),
            ..Progress::default()
        })?;
    }
    let bytes = prepared
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .flatten()
        .try_fold(0u64, |sum, file| sum.checked_add(file.size))
        .ok_or_else(|| Error::Runtime("upload size overflow".into()))?;
    context.progress(Progress {
        message: Some("Uploading files".into()),
        current: Some(0),
        total: Some(total as i64),
        percent: Some(8.0),
        phase: Some("uploading".into()),
        phase_current: Some(0),
        phase_total: Some(if bytes > 0 { bytes } else { total as u64 } as i64),
        bytes_current: Some(0),
        bytes_total: Some(bytes as i64),
        bytes_per_second: Some(0),
    })?;
    {
        let mut transfer = lock(&context.transfer)?;
        transfer.total_bytes = bytes;
        transfer.samples.push_back((worker::clock().monotonic, 0));
    }
    let upload = context.clone();
    let receiver = pool(total, concurrency, move |index| {
        upload::upload_one(&upload, index, &prepared[index])
    });
    for (_, result) in receiver {
        result?;
    }
    context.check()?;
    let results = lock(&context.transfer)?.results();
    let uploaded = results.iter().filter(|item| item["ok"] == true).count();
    let mut result = json!({"ok":uploaded==results.len(),"uploaded":uploaded,"total":results.len(),"uploadedAt":report::uploaded_at(),"target":"web","deviceId":context.device,"remoteBasePath":context.remote,"meta":context.settings.metadata,"results":results,"message":format!("{uploaded}/{} uploaded",results.len())});
    result["note"] = context.note.clone();
    result["share"] = json!(context.share);
    context.notified("Sending notification", 98.0, 0)?;
    context.check()?;
    let completion = openpilot_web_upload::send_complete(
        &context.settings.base_url,
        &context.settings.token,
        &metadata::fields(&result)?,
    );
    report::apply_completion(&mut result, completion);
    result["shareText"] = json!(report::share_text(&result));
    context.notified("Finalizing upload", 99.0, 2)?;
    Ok(result)
}
