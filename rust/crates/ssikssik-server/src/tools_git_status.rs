//! Original Tools Git status GET route from features/tools/routes.py (#225).
use crate::{
    git_state::Store,
    git_status::{Commit, Service, State, Status},
    http::Body,
    http_response::{json_response, text},
    Value,
};
use hyper::{header, Method, Request, Response, StatusCode};
use num_bigint::BigInt;
use std::sync::Arc;

#[derive(Debug, PartialEq)]
enum Preview {
    Off,
    Invalid,
    Page(BigInt),
}

// aiohttp request.query.get returns the first value for a name.
fn first<T>(request: &Request<T>, name: &str) -> Option<String> {
    url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

fn preview<T>(request: &Request<T>) -> Preview {
    if first(request, "preview").as_deref() != Some("1") {
        return Preview::Off;
    }
    let offset = first(request, "offset").unwrap_or_else(|| "0".into());
    match Value::text(&offset).int() {
        Ok(offset) => Preview::Page(offset),
        Err(_) => Preview::Invalid,
    }
}

fn commit(commit: Commit) -> Value {
    Value::object([
        ("hash", Value::text(&commit.hash)),
        ("date", Value::text(&commit.date)),
        ("subject", Value::text(&commit.subject)),
        ("body", Value::text(&commit.body)),
    ])
}

fn force<T>(request: &Request<T>) -> bool {
    ["force", "refresh"].into_iter().any(|name| {
        url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
            .find(|(key, _)| key == name)
            .is_some_and(|(_, value)| {
                let points: Vec<_> = value.chars().map(u32::from).collect();
                let value: String = crate::state::trim(&points)
                    .iter()
                    .filter_map(|point| char::from_u32(*point))
                    .collect();
                matches!(value.to_lowercase().as_str(), "1" | "true" | "yes")
            })
    })
}

fn payload(
    status: Status,
    commits: Option<Vec<Commit>>,
    store: &Store,
    download_only: bool,
) -> Value {
    let state = match status.state {
        State::Error => "error",
        State::Busy => "busy",
        State::Onroad => "onroad",
        State::NoUpstream => "no_upstream",
        State::Ok => "ok",
        State::FetchError => "fetch_error",
    };
    let mut fields = vec![
        ("ok", Value::Bool(true)),
        ("available", Value::Bool(status.available)),
        ("state", Value::text(state)),
        ("counts_known", Value::Bool(status.counts_known)),
        (
            "reboot_pending",
            Value::Bool(status.staged_head.is_some() || store.reboot_pending()),
        ),
        ("behind", Value::integer(status.behind)),
        ("ahead", Value::integer(status.ahead)),
        ("branch", Value::text(&status.branch)),
    ];
    if state == "onroad" || state == "ok" {
        fields.push(("download_only", Value::Bool(download_only)));
    }
    // The web client uses head as its comparison base for missing Git objects.
    if let Some(head) = status.comparison_head() {
        fields.push(("head", Value::text(head)));
    }
    if status.download.is_some() || status.staged_head.is_some() {
        fields.push((
            "active_head",
            Value::text(status.head.as_deref().unwrap_or_default()),
        ));
    }
    if let Some(staged) = status.staged_head {
        fields.push(("staged_head", Value::text(&staged)));
    }
    if let Some((sha, true)) = status.download {
        fields.push(("downloaded_head", Value::text(&sha)));
    }
    if let Some(target) = status.target_head {
        fields.push(("target_head", Value::text(&target)));
    }
    fields.push(("upstream", Value::text(&status.upstream)));
    if let Some(remote) = status.remote {
        fields.push(("remote", Value::text(&remote)));
    }
    if let Some(branch) = status.remote_branch {
        fields.push(("remote_branch", Value::text(&branch)));
    }
    fields.push(("checked_at", Value::integer(status.checked_at)));
    fields.push(("error", Value::text(&status.error)));
    if let Some(retry_at) = status.retry_at {
        fields.push(("retry_at", Value::integer(retry_at)));
    }
    if let Some(error) = status.fetch_error {
        fields.push(("fetch_error", Value::text(&error)));
    }
    if let Some(commits) = commits {
        fields.push((
            "commits",
            Value::Array(commits.into_iter().map(commit).collect()),
        ));
    }
    fields.push(("auto_update", store.auto_update()));
    Value::Object(
        fields
            .into_iter()
            .map(|(name, value)| (name.chars().map(u32::from).collect(), value))
            .collect(),
    )
}

pub async fn handle<T>(
    request: &Request<T>,
    service: &Arc<Service>,
    store: &Store,
) -> Response<Body> {
    let head = request.method() == Method::HEAD;
    if request.method() != Method::GET && !head {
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
    if first(request, "preview").as_deref() == Some("downloaded") {
        return downloaded_preview(request, service, head).await;
    }
    let preview = preview(request);
    let result =
        if matches!(preview, Preview::Page(_)) && first(request, "retry").as_deref() == Some("1") {
            service.retry().await
        } else {
            service.get(force(request)).await
        };
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            eprintln!("Git status request: {error}");
            return unavailable(head);
        }
    };
    // The original reads status first, then validates the preview offset.
    let commits = match preview {
        Preview::Off => None,
        Preview::Invalid => {
            return json_response(StatusCode::BAD_REQUEST, invalid_offset(), head, "")
                .unwrap_or_else(|error| {
                    eprintln!("Git status response: {error}");
                    unavailable(head)
                });
        }
        Preview::Page(offset) => match service.pending_commits(&status, &offset).await {
            Ok(commits) => Some(commits),
            Err(error) => {
                eprintln!("Git status preview: {error}");
                return unavailable(head);
            }
        },
    };
    json_response(
        StatusCode::OK,
        payload(status, commits, store, service.download_only()),
        head,
        "",
    )
    .unwrap_or_else(|error| {
        eprintln!("Git status response: {error}");
        unavailable(head)
    })
}

async fn downloaded_preview<T>(
    request: &Request<T>,
    service: &Arc<Service>,
    head: bool,
) -> Response<Body> {
    let offset = first(request, "offset").unwrap_or_else(|| "0".into());
    let Ok(offset) = Value::text(&offset).int() else {
        return json_response(StatusCode::BAD_REQUEST, invalid_offset(), head, "")
            .unwrap_or_else(|_| unavailable(head));
    };
    let target = first(request, "target").unwrap_or_default();
    let page = match u64::try_from(offset) {
        Ok(offset) => match service.downloaded_commits(&target, offset).await {
            Ok(page) => page,
            Err(error) => {
                eprintln!("Downloaded Git preview: {error}");
                return unavailable(head);
            }
        },
        Err(_) => None,
    };
    let (code, body) = match page {
        Some((count, commits)) => (
            StatusCode::OK,
            Value::object([
                ("ok", Value::Bool(true)),
                ("downloaded_head", Value::text(&target)),
                ("behind", Value::integer(count)),
                (
                    "commits",
                    Value::Array(commits.into_iter().map(commit).collect()),
                ),
            ]),
        ),
        None => (
            StatusCode::NOT_FOUND,
            Value::object([
                ("ok", Value::Bool(false)),
                ("error", Value::text("Downloaded commits unavailable")),
            ]),
        ),
    };
    let mut response = json_response(code, body, head, "").unwrap_or_else(|_| unavailable(head));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

fn invalid_offset() -> Value {
    Value::object([
        ("ok", Value::Bool(false)),
        ("error", Value::text("Invalid offset")),
    ])
}

pub(crate) fn unavailable(head: bool) -> Response<Body> {
    let mut response = text(
        StatusCode::INTERNAL_SERVER_ERROR,
        "500 Internal Server Error\n\nServer got itself in trouble",
        head,
    );
    response.headers_mut().insert(
        header::CONNECTION,
        header::HeaderValue::from_static("close"),
    );
    response
        .extensions_mut()
        .insert(hyper::ext::CloseAfterResponse);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(query: &str) -> Request<()> {
        Request::get(format!("/api/tools/git_status{query}"))
            .body(())
            .unwrap()
    }

    #[test]
    fn preview_query_follows_original() {
        assert_eq!(preview(&request("")), Preview::Off);
        assert_eq!(preview(&request("?offset=5")), Preview::Off);
        assert_eq!(preview(&request("?preview=true")), Preview::Off);
        assert_eq!(preview(&request("?preview=%201")), Preview::Off);
        assert_eq!(preview(&request("?preview=1")), Preview::Page(0.into()));
        assert_eq!(
            preview(&request("?preview=0&preview=1")),
            Preview::Off,
            "first value wins"
        );
        assert_eq!(
            preview(&request("?pre%76iew=1&offset=%2B3_0")),
            Preview::Page(30.into())
        );
        assert_eq!(
            preview(&request("?preview=1&offset=+7+")),
            Preview::Page(7.into())
        );
        assert_eq!(
            preview(&request("?preview=1&offset=-2")),
            Preview::Page((-2).into())
        );
        assert_eq!(
            preview(&request("?preview=1&offset=%EF%BC%91")),
            Preview::Page(1.into())
        );
        assert_eq!(
            preview(&request("?preview=1&offset=4&offset=x")),
            Preview::Page(4.into())
        );
        for bad in ["", "x", "1.0", "1e3", "_1", "1__0", "0x10", "%FF"] {
            assert_eq!(
                preview(&request(&format!("?preview=1&offset={bad}"))),
                Preview::Invalid,
                "{bad}"
            );
        }
    }

    #[test]
    fn invalid_offset_body_matches_aiohttp() {
        assert_eq!(
            invalid_offset().encode().unwrap(),
            r#"{"ok": false, "error": "Invalid offset"}"#
        );
    }

    #[test]
    fn ok_status_payload_includes_live_download_only_flag() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().into());
        let status = Status {
            available: true,
            state: State::Ok,
            behind: 80,
            ahead: 0,
            branch: "ssikssik-rust".into(),
            upstream: "origin/ssikssik-rust".into(),
            checked_at: 100,
            error: String::new(),
            head: Some("running".into()),
            staged_head: Some("ready".into()),
            download: None,
            target_head: None,
            remote: None,
            remote_branch: None,
            fetch_error: None,
            counts_known: true,
            retry_at: None,
        };
        let onroad = payload(status.clone(), None, &store, true);
        assert_eq!(onroad.get("state").string().ok().as_deref(), Some("ok"));
        assert_eq!(onroad.get("download_only"), &Value::Bool(true));
        // A verified staged checkout is sufficient even if git.json went missing.
        assert_eq!(onroad.get("reboot_pending"), &Value::Bool(true));
        let mut downloaded = status.clone();
        downloaded.staged_head = None;
        downloaded.download = Some(("cache".into(), true));
        let result = payload(downloaded.clone(), None, &store, true);
        assert_eq!(result.get("reboot_pending"), &Value::Bool(false));
        assert_eq!(result.get("head"), &Value::text("cache"));
        assert_eq!(result.get("downloaded_head"), &Value::text("cache"));
        assert_eq!(result.get("active_head"), &Value::text("running"));
        downloaded.download = Some(("cache".into(), false));
        let result = payload(downloaded.clone(), None, &store, true);
        assert_eq!(result.get("downloaded_head"), &Value::Null);
        assert_eq!(result.get("head"), &Value::text("cache"));
        store
            .write_pull_time(
                &Value::Null,
                &crate::git_state::Time {
                    seconds: Value::integer(100),
                    nanoseconds: Value::integer(0),
                },
            )
            .unwrap();
        assert_eq!(
            payload(downloaded, None, &store, false).get("reboot_pending"),
            &Value::Bool(true)
        );
        let offroad = payload(status, None, &store, false);
        assert_eq!(offroad.get("reboot_pending"), &Value::Bool(true));
        assert!(store.write(&Value::object([(
            "git_pull_boot_id",
            Value::text("previous-boot")
        )])));
        assert!(!store.reboot_pending());
        assert_eq!(offroad.get("head"), &Value::text("ready"));
        assert_eq!(offroad.get("active_head"), &Value::text("running"));
        assert_eq!(offroad.get("staged_head"), &Value::text("ready"));
        assert_eq!(offroad.get("download_only"), &Value::Bool(false));
    }
}
