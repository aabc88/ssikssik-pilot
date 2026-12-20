use super::Application;
use crate::{schema, Error};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{body::Incoming, header, Method, Request, Response, StatusCode};
use openpilot_logmessaged::JsonValue;
use std::{convert::Infallible, net::SocketAddr};

pub(super) type Reply = Response<Full<Bytes>>;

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

fn is_cross_site(headers: &header::HeaderMap) -> bool {
    headers.get_all("sec-fetch-site").iter().any(|value| {
        value
            .to_str()
            .is_ok_and(|text| text.trim().eq_ignore_ascii_case("cross-site"))
    })
}

fn allowed_cors_origin(headers: &header::HeaderMap) -> Option<header::HeaderValue> {
    if is_cross_site(headers) {
        return None;
    }
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let first = origins.next()?;
    if origins.next().is_some() {
        return None;
    }
    origin_matches_host(first.to_str().ok()?, host).then(|| first.clone())
}

fn reject_cross_origin(headers: &header::HeaderMap) -> bool {
    if is_cross_site(headers) {
        return true;
    }
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    headers.get_all(header::ORIGIN).iter().any(|origin| {
        let (Ok(origin), Some(host)) = (origin.to_str(), host) else {
            return true;
        };
        !origin_matches_host(origin, host)
    })
}

fn attach_cors_origin(response: &mut Reply, origin: Option<&header::HeaderValue>) {
    let Some(origin) = origin else {
        return;
    };
    response
        .headers_mut()
        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
    response
        .headers_mut()
        .insert(header::VARY, header::HeaderValue::from_static("Origin"));
    for (name, value) in [
        ("Access-Control-Allow-Methods", "GET, POST, PUT, DELETE, OPTIONS"),
        ("Access-Control-Allow-Headers", "Content-Type, Authorization"),
    ] {
        response
            .headers_mut()
            .insert(name, header::HeaderValue::from_static(value));
    }
}

pub(super) fn reply(status: StatusCode, text: String, json: bool, _cors: bool) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from(text)));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static(if json {
            "application/json; charset=utf-8"
        } else {
            "text/plain; charset=utf-8"
        }),
    );
    response
}

pub(super) fn internal(error: &Error) -> Reply {
    eprintln!("WebRTC HTTP request failed: {error}");
    reply(
        StatusCode::INTERNAL_SERVER_ERROR,
        "500 Internal Server Error\n\nServer got itself in trouble".to_owned(),
        false,
        false,
    )
}

impl Application {
    pub(super) async fn handle(
        &self,
        request: Request<Incoming>,
        remote: SocketAddr,
    ) -> Result<Reply, Infallible> {
        let method = request.method().clone();
        let path = request.uri().path().to_owned();
        let cors_origin = allowed_cors_origin(request.headers());
        let cross_origin = reject_cross_origin(request.headers());
        if method == Method::OPTIONS {
            if cross_origin {
                return Ok(reply(
                    StatusCode::FORBIDDEN,
                    "403: Forbidden".to_owned(),
                    false,
                    false,
                ));
            }
            let mut response = reply(StatusCode::OK, String::new(), false, false);
            attach_cors_origin(&mut response, cors_origin.as_ref());
            response.headers_mut().insert(
                "Access-Control-Max-Age",
                header::HeaderValue::from_static("86400"),
            );
            return Ok(response);
        }
        let response = match (method, path.as_str()) {
            (Method::POST, "/stream") => {
                if cross_origin {
                    reply(
                        StatusCode::FORBIDDEN,
                        "403: Forbidden".to_owned(),
                        false,
                        false,
                    )
                } else {
                    match super::body::read(request).await {
                        Ok(body) => {
                            let mut response = self.stream(&body, remote).await;
                            if response.status() == StatusCode::OK {
                                attach_cors_origin(&mut response, cors_origin.as_ref());
                            }
                            response
                        }
                        Err(response) => response,
                    }
                }
            }
            (Method::POST, "/notify") => {
                if cross_origin {
                    reply(
                        StatusCode::FORBIDDEN,
                        "403: Forbidden".to_owned(),
                        false,
                        false,
                    )
                } else {
                    match super::body::read(request).await {
                        Ok(text) => match JsonValue::parse(&text).and_then(|value| {
                            value
                                .to_json()
                                .map_err(|_| openpilot_logmessaged::JsonError::Message)
                        }) {
                            Ok(text) => {
                                for session in self.streams.borrow().iter() {
                                    if let Ok(mut session) = session.value.try_lock() {
                                        session.notify(&text);
                                    }
                                }
                                let mut response =
                                    reply(StatusCode::OK, "OK".to_owned(), false, false);
                                attach_cors_origin(&mut response, cors_origin.as_ref());
                                response
                            }
                            Err(_) => reply(
                                StatusCode::BAD_REQUEST,
                                "Invalid JSON".to_owned(),
                                false,
                                false,
                            ),
                        },
                        Err(_) => reply(
                            StatusCode::BAD_REQUEST,
                            "Invalid JSON".to_owned(),
                            false,
                            false,
                        ),
                    }
                }
            }
            (Method::GET | Method::HEAD, "/schema") => {
                let value = request.uri().query().and_then(|query| {
                    query
                        .split('&')
                        .find_map(|part| part.strip_prefix("services="))
                });
                match value {
                    Some(value) => {
                        let value = value.replace('+', " ");
                        let value =
                            percent_encoding::percent_decode_str(&value).decode_utf8_lossy();
                        match schema::services(&value.split(',').collect::<Vec<_>>()) {
                            Ok(value) => {
                                let mut response =
                                    reply(StatusCode::OK, value.to_string(), true, false);
                                attach_cors_origin(&mut response, cors_origin.as_ref());
                                response
                            }
                            Err(error) => internal(&error),
                        }
                    }
                    None => internal(&Error::Contract("missing services query")),
                }
            }
            (_, "/schema" | "/stream" | "/notify") => {
                let mut response = reply(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "405: Method Not Allowed".to_owned(),
                    false,
                    false,
                );
                response.headers_mut().insert(
                    header::ALLOW,
                    header::HeaderValue::from_static(if path == "/schema" {
                        "GET,HEAD,OPTIONS"
                    } else {
                        "OPTIONS,POST"
                    }),
                );
                response
            }
            _ => reply(
                StatusCode::NOT_FOUND,
                "404: Not Found".to_owned(),
                false,
                false,
            ),
        };
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cors_reflects_only_same_origin_and_never_wildcard() -> Result<(), Box<dyn std::error::Error>> {
        let mut headers = header::HeaderMap::new();
        headers.insert(header::HOST, "127.0.0.1:5001".parse()?);
        headers.insert(header::ORIGIN, "http://127.0.0.1:5001".parse()?);
        let origin = allowed_cors_origin(&headers);
        assert!(origin.is_some());
        let mut response = reply(StatusCode::OK, "OK".to_owned(), false, true);
        assert!(response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
        attach_cors_origin(&mut response, origin.as_ref());
        assert_eq!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|value| value.to_str().ok()),
            Some("http://127.0.0.1:5001")
        );
        assert!(!reject_cross_origin(&headers));

        headers.insert(header::ORIGIN, "https://evil.example".parse()?);
        assert!(allowed_cors_origin(&headers).is_none());
        assert!(reject_cross_origin(&headers));

        headers.insert(header::ORIGIN, "http://localhost:5001".parse()?);
        headers.insert("sec-fetch-site", "cross-site".parse()?);
        assert!(allowed_cors_origin(&headers).is_none());
        assert!(reject_cross_origin(&headers));

        let mut no_origin = header::HeaderMap::new();
        no_origin.insert(header::HOST, "127.0.0.1:5001".parse()?);
        assert!(!reject_cross_origin(&no_origin));
        assert!(allowed_cors_origin(&no_origin).is_none());
        Ok(())
    }
}
