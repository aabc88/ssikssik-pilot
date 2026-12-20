pub(crate) mod registry;
pub mod request;
pub mod response;
use crate::{config::Config, support::Support, terminal::Terminal, Error, Value};
use response::Response;
use std::{
    io::BufReader,
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

const MAX_CONNECTIONS: usize = 64;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

fn split_host_port(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let authority = authority.trim();
    if authority.is_empty() {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = if tail.is_empty() {
            default_port
        } else {
            tail.strip_prefix(':')?.parse::<u16>().ok()?
        };
        return Some((format!("[{}]", host.to_ascii_lowercase()), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            Some((host.to_ascii_lowercase(), port.parse::<u16>().ok()?))
        }
        _ => Some((authority.to_ascii_lowercase(), default_port)),
    }
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

fn origin_matches_host(origin: &str, host: &str) -> bool {
    let origin = origin.trim();
    let (default_port, rest) = if let Some(rest) = origin.strip_prefix("http://") {
        (80_u16, rest)
    } else if let Some(rest) = origin.strip_prefix("https://") {
        (443_u16, rest)
    } else {
        return false;
    };
    if rest.contains(['/', '?', '#', '@']) {
        return false;
    }
    let (Some((origin_host, origin_port)), Some((target_host, target_port))) = (
        split_host_port(rest, default_port),
        split_host_port(host, default_port),
    ) else {
        return false;
    };
    origin_port == target_port
        && (origin_host == target_host || (is_loopback(&origin_host) && is_loopback(&target_host)))
}

fn check_same_origin(request: &request::Request) -> Result<(), &'static str> {
    for (name, value) in &request.headers {
        if name.eq_ignore_ascii_case("sec-fetch-site")
            && value.trim().eq_ignore_ascii_case("cross-site")
        {
            return Err("cross-site request");
        }
    }
    let host = request.header("Host");
    for (name, value) in &request.headers {
        if name.eq_ignore_ascii_case("origin") {
            let Some(host) = host else {
                return Err("origin mismatch");
            };
            if !origin_matches_host(value, host) {
                return Err("origin mismatch");
            }
        }
    }
    Ok(())
}

fn mime(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "map" => "application/json; charset=utf-8",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

fn get(config: &Config, support: &Support, path: &str) -> Result<Response, Error> {
    let asset = match path {
        "/" | "/index.html" => Some((
            "text/html; charset=utf-8",
            include_str!(concat!(env!("OUT_DIR"), "/index.html")),
        )),
        "/recovery.js" => Some((
            "text/javascript; charset=utf-8",
            include_str!(concat!(env!("OUT_DIR"), "/recovery.js")),
        )),
        "/recovery-api.js" => Some((
            "text/javascript; charset=utf-8",
            include_str!(concat!(env!("OUT_DIR"), "/recovery-api.js")),
        )),
        _ => None,
    };
    if let Some((content_type, body)) = asset {
        return Ok(Response::bytes(200, content_type, body.as_bytes().into()));
    }
    if path == "/api/support_terminal/status" {
        return Response::json(200, support.snapshot()?);
    }
    if path == "/api/recovery/cwp" {
        let status = crate::cwp::status(config)?;
        return Response::json(if status.get("ok").truth() { 200 } else { 503 }, status);
    }
    if path == "/download/tmux.log" {
        if !config.tmux_log.is_file() {
            return Response::json(
                404,
                Value::object([
                    ("ok", Value::Bool(false)),
                    ("error", Value::text("file not found")),
                ]),
            );
        }
        let mut response = Response::bytes(
            200,
            "text/plain; charset=utf-8",
            std::fs::read(&config.tmux_log)?,
        );
        response.headers.push((
            "Content-Disposition".into(),
            "attachment; filename=tmux.log".into(),
        ));
        return Ok(response);
    }
    let relative = path.trim_start_matches('/');
    if relative.starts_with("css/") || relative.starts_with("js/") {
        if let (Ok(root), Ok(target)) = (
            config.web.canonicalize(),
            config.web.join(relative).canonicalize(),
        ) {
            if target.starts_with(root) && target.is_file() {
                if let Some(content_type) = target
                    .extension()
                    .and_then(|value| value.to_str())
                    .and_then(|value| mime(&value.to_lowercase()))
                {
                    let mut response = Response::bytes(200, content_type, std::fs::read(target)?);
                    response.cache = Some(true);
                    return Ok(response);
                }
            }
        }
    }
    Response::json(
        404,
        Value::object([
            ("ok", Value::Bool(false)),
            ("error", Value::text("not found")),
        ]),
    )
}

fn connection(
    socket: TcpStream,
    config: Arc<Config>,
    terminal: Arc<Terminal>,
    support: Arc<Support>,
) -> Result<(), Error> {
    let _ = socket.set_read_timeout(Some(HEADER_READ_TIMEOUT));
    let _ = socket.set_write_timeout(Some(WRITE_TIMEOUT));
    let mut output = socket.try_clone()?;
    let mut reader = BufReader::new(socket);
    loop {
        let request = match request::Request::read(&mut reader) {
            Ok(Some(request)) => request,
            Ok(None) => break,
            Err(request::ReadError::Io(error)) => return Err(error.into()),
            Err(request::ReadError::Framework(status, message)) => {
                Response::framework(status, &message).send(&mut output, false)?;
                break;
            }
        };
        if matches!(request.method.as_str(), "GET" | "HEAD")
            && matches!(
                request.path.as_str(),
                "/ws/terminal_pty" | "/ws/support_terminal/owner"
            )
        {
            if let Err(reason) = check_same_origin(&request) {
                Response::framework(403, reason).send(&mut output, request.method == "HEAD")?;
                break;
            }
            let error = if !request
                .header("Upgrade")
                .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
            {
                Some("expected websocket upgrade")
            } else if request
                .header("Sec-WebSocket-Key")
                .is_none_or(str::is_empty)
            {
                Some("missing websocket key")
            } else {
                None
            };
            if let Some(error) = error {
                Response::framework(400, error).send(&mut output, request.method == "HEAD")?;
                break;
            }
            let _ = reader.get_ref().set_read_timeout(None);
            let _ = reader.get_ref().set_write_timeout(None);
            let key = request.header("Sec-WebSocket-Key").unwrap_or_default();
            if request.path == "/ws/support_terminal/owner" {
                return support.owner_socket(reader, key);
            }
            let reset = request
                .query
                .get("reset")
                .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes"));
            return crate::websocket::serve(reader, key, terminal, reset);
        }
        let response = match request.method.as_str() {
            "GET" | "HEAD" => get(&config, &support, &request.path)?,
            "POST" => {
                if let Err(reason) = check_same_origin(&request) {
                    Response::json(
                        403,
                        Value::object([("ok", Value::Bool(false)), ("error", Value::text(reason))]),
                    )?
                } else {
                    match request.json(&mut reader) {
                Ok(payload) if request.path == "/api/support_terminal/start" => {
                    Response::json(200, support.start(&payload)?)?
                }
                Ok(_) if request.path == "/api/support_terminal/stop" => {
                    Response::json(200, support.stop("user")?)?
                }
                Ok(_) if request.path.starts_with("/api/support_terminal/commands/") => {
                    let parts: Vec<_> = request
                        .path
                        .trim_start_matches("/api/support_terminal/commands/")
                        .split('/')
                        .collect();
                    match parts.as_slice() {
                        [id, decision]
                            if !id.is_empty() && matches!(*decision, "approve" | "reject") =>
                        {
                            let result = support.decide(id, *decision == "approve")?;
                            Response::json(
                                if result.get("ok").truth() { 200 } else { 400 },
                                result,
                            )?
                        }
                        _ => Response::json(
                            404,
                            Value::object([
                                ("ok", Value::Bool(false)),
                                ("error", Value::text("not found")),
                            ]),
                        )?,
                    }
                }
                Ok(payload) if request.path == "/api/action" => {
                    let action = if payload.get("action").truth() {
                        payload.get("action").string()?
                    } else {
                        String::new()
                    };
                    Response::json(
                        200,
                        crate::actions::run(&config, &terminal, action.trim(), &payload)?,
                    )?
                }
                Ok(payload) if request.path == "/api/recovery/cwp" => {
                    match payload.get("enabled") {
                        Value::Bool(enabled) => {
                            let result = crate::cwp::set_enabled(&config, *enabled)?;
                            Response::json(
                                if result.get("ok").truth() { 200 } else { 409 },
                                result,
                            )?
                        }
                        _ => Response::json(
                            400,
                            Value::object([
                                ("ok", Value::Bool(false)),
                                ("error", Value::text("enabled must be boolean")),
                            ]),
                        )?,
                    }
                }
                Ok(payload) if request.path == "/api/terminal/input" => {
                    let result = if payload.get("data").truth() {
                        payload.get("data").string().map_err(Error::from)
                    } else {
                        Ok(String::new())
                    }
                    .and_then(|text| terminal.write_text(&format!("{text}\r")));
                    Response::json(
                        200,
                        match result {
                            Ok(()) => Value::object([("ok", Value::Bool(true))]),
                            Err(error) => Value::object([
                                ("ok", Value::Bool(false)),
                                ("error", Value::text(&error.to_string())),
                            ]),
                        },
                    )?
                }
                Ok(_) => Response::json(
                    404,
                    Value::object([
                        ("ok", Value::Bool(false)),
                        ("error", Value::text("not found")),
                    ]),
                )?,
                    Err(error) => Response::json(
                        400,
                        Value::object([
                            ("ok", Value::Bool(false)),
                            ("error", Value::text(&error.to_string())),
                        ]),
                    )?,
                    }
                }
            }
            _ => Response::framework(501, &format!("Unsupported method ('{}')", request.method)),
        };
        response.send(&mut output, request.method == "HEAD")?;
        if !request.persistent
            || response
                .headers
                .iter()
                .any(|(name, value)| name == "Connection" && value == "close")
        {
            break;
        }
    }
    Ok(())
}

pub fn serve(config: Config, listener: TcpListener, stop: Arc<AtomicBool>) -> Result<(), Error> {
    listener.set_nonblocking(true)?;
    let terminal = Terminal::new(config.clone())?;
    let support = Support::new(config.clone(), Arc::clone(&terminal))?;
    let config = Arc::new(config);
    let sockets = Arc::new(Mutex::new(std::collections::BTreeMap::new()));
    let mut workers = Vec::new();
    let mut next = 0_u64;
    while !stop.load(Ordering::SeqCst) {
        while let Some(index) = workers.iter().position(thread::JoinHandle::is_finished) {
            let worker = workers.swap_remove(index);
            if worker.join().is_err() {
                eprintln!("[recovery] completed request worker panicked");
            }
        }
        match listener.accept() {
            Ok((socket, _)) => {
                if workers.len() >= MAX_CONNECTIONS {
                    drop(socket);
                    continue;
                }
                next = next.wrapping_add(1);
                sockets
                    .lock()
                    .map_err(|_| Error::Source("socket registry poisoned".into()))?
                    .insert(next, socket.try_clone()?);
                let registration = registry::Registration {
                    id: next,
                    sockets: Arc::clone(&sockets),
                };
                let config = Arc::clone(&config);
                let terminal = Arc::clone(&terminal);
                let support = Arc::clone(&support);
                workers.push(thread::spawn(move || {
                    let _registration = registration;
                    if let Err(error) = connection(socket, config, terminal, support) {
                        eprintln!("[recovery] connection: {error}");
                    }
                }));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(error) => {
                eprintln!("[recovery] accept: {error}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    drop(listener);
    let mut cleanup = registry::close(&sockets);
    if let Err(error) = support.shutdown() {
        eprintln!("[recovery] support cleanup: {error}");
        cleanup = Err(error);
    }
    for worker in workers {
        if worker.join().is_err() {
            cleanup = Err(Error::Source("request worker panicked".into()));
        }
    }
    if let Err(error) = crate::actions::shutdown() {
        eprintln!("[recovery] action cleanup: {error}");
        cleanup = Err(error);
    }
    if let Err(error) = terminal.shutdown() {
        eprintln!("[recovery] terminal cleanup: {error}");
        cleanup = Err(error);
    }
    cleanup
}

#[cfg(test)]
mod asset_tests {
    #[test]
    fn embedded_recovery_assets_match_ssikssik_branding_and_native_repair_copy() {
        let html = include_str!(concat!(env!("OUT_DIR"), "/index.html"));
        let api = include_str!(concat!(env!("OUT_DIR"), "/recovery-api.js"));
        let js = include_str!(concat!(env!("OUT_DIR"), "/recovery.js"));

        assert!(html.contains("<title>ssikssik Recovery</title>"));
        assert!(!html.contains("<title>Carrot Recovery</title>"));

        assert!(api.contains("window.SsikssikRecoveryApi = api;"));
        assert!(api.contains("window.CarrotRecoveryApi = api;"));

        assert!(js.contains("SsikssikRecoveryApi.getJson"));
        assert!(js.contains("SsikssikRecoveryApi.postJson"));
        assert!(!js.contains("scons -c"));
        assert!(!js.contains("rm -rf prebuilt"));
        assert!(js.contains("native runtime repair and reboot"));
    }

    #[test]
    fn recovery_origin_guard_allows_same_origin_and_blocks_cross_site() {
        let make = |headers: &[(&str, &str)]| super::request::Request {
            method: "POST".into(),
            path: "/api/action".into(),
            query: std::collections::BTreeMap::new(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            persistent: false,
        };
        assert!(super::check_same_origin(&make(&[("Host", "192.168.0.5:6999")])).is_ok());
        assert!(super::check_same_origin(&make(&[
            ("Host", "192.168.0.5:6999"),
            ("Origin", "http://192.168.0.5:6999"),
        ]))
        .is_ok());
        assert!(super::check_same_origin(&make(&[
            ("Host", "127.0.0.1:6999"),
            ("Origin", "http://localhost:6999"),
        ]))
        .is_ok());
        assert!(super::check_same_origin(&make(&[
            ("Host", "192.168.0.5:6999"),
            ("Origin", "https://evil.example"),
        ]))
        .is_err());
        assert!(super::check_same_origin(&make(&[
            ("Host", "127.0.0.1:6999"),
            ("Origin", "http://127.0.0.1:6999"),
            ("Sec-Fetch-Site", "cross-site"),
        ]))
        .is_err());
    }
}
