//! Same-origin CSRF and cross-site WebSocket hijacking (CSWSH) checks.
//!
//! Native CLI tools, curl, and Android background probes omit `Origin` and
//! remain allowed. Browser requests carrying `Origin` must match `Host`
//! (ignoring default ports, with loopback aliases matched on the same port),
//! and `Sec-Fetch-Site: cross-site` is rejected.

use hyper::{header, HeaderMap, Method};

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

pub(crate) fn requires_check(method: &Method, path: &str, headers: &HeaderMap) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) || path.starts_with("/ws/")
        || headers.get(header::UPGRADE).is_some_and(|value| {
            value
                .to_str()
                .is_ok_and(|text| text.trim().eq_ignore_ascii_case("websocket"))
        })
}

pub(crate) fn check(headers: &HeaderMap) -> Result<(), &'static str> {
    if headers.get_all("sec-fetch-site").iter().any(|value| {
        value
            .to_str()
            .is_ok_and(|text| text.trim().eq_ignore_ascii_case("cross-site"))
    }) {
        return Err("cross-site request");
    }
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    for origin in headers.get_all(header::ORIGIN) {
        let (Ok(origin), Some(host)) = (origin.to_str(), host) else {
            return Err("origin mismatch");
        };
        if !origin_matches_host(origin, host) {
            return Err("origin mismatch");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                name.parse::<header::HeaderName>().unwrap(),
                value.parse::<header::HeaderValue>().unwrap(),
            );
        }
        map
    }

    #[test]
    fn allows_native_and_same_origin_lan_and_loopback_matching_port() {
        assert!(check(&headers(&[("host", "192.168.0.5:7000")])).is_ok());
        assert!(check(&headers(&[
            ("host", "192.168.0.5:7000"),
            ("origin", "http://192.168.0.5:7000"),
            ("sec-fetch-site", "same-origin"),
        ]))
        .is_ok());
        assert!(check(&headers(&[
            ("host", "192.168.0.5"),
            ("origin", "http://192.168.0.5:80"),
        ]))
        .is_ok());
        assert!(check(&headers(&[
            ("host", "demo.trycloudflare.com:443"),
            ("origin", "https://demo.trycloudflare.com"),
        ]))
        .is_ok());
        assert!(check(&headers(&[
            ("host", "127.0.0.1:7000"),
            ("origin", "http://localhost:7000"),
        ]))
        .is_ok());
    }

    #[test]
    fn rejects_cross_origin_null_port_mismatch_and_cross_site() {
        assert!(check(&headers(&[
            ("host", "192.168.0.5:7000"),
            ("origin", "https://evil.example"),
        ]))
        .is_err());
        assert!(check(&headers(&[
            ("host", "127.0.0.1:7000"),
            ("origin", "http://127.0.0.1:9999"),
        ]))
        .is_err());
        assert!(check(&headers(&[
            ("host", "127.0.0.1:7000"),
            ("origin", "null"),
        ]))
        .is_err());
        assert!(check(&headers(&[
            ("host", "127.0.0.1:7000"),
            ("origin", "http://127.0.0.1:7000"),
            ("sec-fetch-site", "cross-site"),
        ]))
        .is_err());
        assert!(check(&headers(&[("origin", "http://127.0.0.1:7000")])).is_err());
        assert!(check(&headers(&[
            ("host", "demo.trycloudflare.com"),
            ("origin", "https://evil.trycloudflare.com"),
        ]))
        .is_err());
    }

    #[test]
    fn selects_state_changing_and_websocket_requests() {
        let plain = HeaderMap::new();
        assert!(!requires_check(&Method::GET, "/api/settings", &plain));
        assert!(requires_check(&Method::POST, "/api/param_set", &plain));
        assert!(requires_check(&Method::GET, "/ws/terminal_pty", &plain));
        assert!(requires_check(
            &Method::GET,
            "/custom",
            &headers(&[("upgrade", "websocket")])
        ));
    }
}
