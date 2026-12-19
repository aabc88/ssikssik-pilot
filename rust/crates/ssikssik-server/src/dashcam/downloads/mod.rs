//! Serve original recordings from validated descriptors, never from a compressed sibling.
mod plan;
mod stream;

use super::{raw_files, Failure, MetadataFiles, Service};
use crate::{
    http::RoutedBody,
    http_response::{response, text},
    static_assets,
    static_web::request::{byte_range, condition, FileRequest},
    Error,
};
use http_body_util::{Either, Full};
use hyper::{
    header::{self, HeaderValue},
    Response, StatusCode,
};
use std::{
    io::{self, Read, Seek, SeekFrom},
    sync::Arc,
};

fn no_cache(mut reply: Response<RoutedBody>) -> Response<RoutedBody> {
    let headers = reply.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    reply
}

fn failure(error: Failure, head: bool) -> Response<RoutedBody> {
    let reply = match error {
        Failure::Http { status, message } => text(
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            &message,
            head,
        ),
        _ => text(
            StatusCode::INTERNAL_SERVER_ERROR,
            "download unavailable",
            head,
        ),
    };
    reply.map(Either::Left)
}

pub(super) async fn range(
    query: &str,
    service: Arc<Service>,
    preview: bool,
) -> Response<RoutedBody> {
    let selection = match plan::parse(query) {
        Ok(selection) => selection,
        Err(message) => return text(StatusCode::BAD_REQUEST, message, false).map(Either::Left),
    };
    let root = service.root.clone();
    let task = tokio::task::spawn_blocking(move || plan::Plan::build(&service, selection)).await;
    let plan = match task {
        Ok(Ok(plan)) => plan,
        Ok(Err(error)) => return failure(error, false),
        Err(_) => return failure(Failure::http(500, "download unavailable"), false),
    };
    if preview {
        return no_cache(
            response(
                StatusCode::OK,
                plan.summary().to_string().into_bytes(),
                "application/json; charset=utf-8",
                false,
            )
            .map(Either::Left),
        );
    }
    if plan.segments.iter().all(|seg| seg.files.is_empty()) {
        return text(
            StatusCode::NOT_FOUND,
            "no recordings available for this range",
            false,
        )
        .map(Either::Left);
    }
    let attachment = format!(r#"attachment; filename="{}""#, plan.selection.filename);
    let mut reply = Response::new(stream::body(move |out| stream::archive(out, &root, plan)));
    let headers = reply.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-tar"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&attachment).expect("formatted timestamp"),
    );
    no_cache(reply)
}

fn requested_range(
    request: &FileRequest,
    duplicate: bool,
    size: u64,
    modified: f64,
    etag: &str,
) -> (StatusCode, u64, u64) {
    if let Some(status) = condition(request, etag, modified) {
        return (status, 0, 0);
    }
    if request
        .header(header::IF_RANGE)
        .is_some_and(|raw| raw != etag && request.date(header::IF_RANGE).is_none())
    {
        return (StatusCode::OK, 0, size);
    }
    match byte_range(request, size, modified) {
        Ok(None) => (StatusCode::OK, 0, size),
        Ok(Some((start, count)))
            if !duplicate
                && !request.header(header::RANGE).is_some_and(|raw| {
                    raw.strip_prefix("bytes=-")
                        .is_some_and(|suffix| suffix.bytes().all(|b| b == b'0'))
                }) =>
        {
            (StatusCode::PARTIAL_CONTENT, start, count)
        }
        _ => (StatusCode::RANGE_NOT_SATISFIABLE, 0, 0),
    }
}

pub(super) async fn artifact(
    request: FileRequest,
    duplicate_range: bool,
    files: Arc<MetadataFiles>,
    segment: String,
    kind: String,
) -> Response<RoutedBody> {
    let head = request.head;
    let result = tokio::task::spawn_blocking(move || {
        raw_files::download(&files.service, &files.mime, &segment, &kind)
    })
    .await;
    let (mut file, metadata, mut headers) = match result {
        Ok(Ok(recording)) => recording,
        Ok(Err(error)) => return failure(error, head),
        Err(_) => return failure(Failure::http(500, "download unavailable"), head),
    };
    let (Ok(etag), Ok(modified), Ok(last_modified)) = (
        static_assets::etag(&metadata),
        static_assets::modified_seconds(&metadata),
        static_assets::last_modified(&metadata),
    ) else {
        return failure(Error::Source("recording timestamp".into()).into(), head);
    };
    let size = metadata.len();
    let (status, offset, count) = requested_range(&request, duplicate_range, size, modified, &etag);
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::ETAG, etag.parse().expect("formatted etag"));
    headers.insert(
        header::LAST_MODIFIED,
        last_modified.parse().expect("formatted HTTP date"),
    );
    if status != StatusCode::NOT_MODIFIED {
        headers.insert(header::CONTENT_LENGTH, count.into());
    }
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        headers.insert(
            header::CONTENT_RANGE,
            format!("bytes */{size}").parse().expect("formatted range"),
        );
    } else if status == StatusCode::PARTIAL_CONTENT {
        headers.insert(
            header::CONTENT_RANGE,
            format!("bytes {offset}-{}/{size}", offset + count - 1)
                .parse()
                .expect("formatted range"),
        );
    }
    let body = if head || count == 0 {
        Either::Left(Full::default())
    } else {
        stream::body(move |out| {
            file.seek(SeekFrom::Start(offset))?;
            if io::copy(&mut file.take(count), out)? != count {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(())
        })
    };
    let mut reply = Response::new(body);
    *reply.status_mut() = status;
    *reply.headers_mut() = headers;
    no_cache(reply)
}

#[cfg(test)]
mod tests;
