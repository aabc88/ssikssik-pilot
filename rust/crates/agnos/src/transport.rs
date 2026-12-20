use crate::Error;
use std::{cell::RefCell, io::Read, time::Duration};

pub struct Client {
    agent: ureq::Agent,
    cookies: RefCell<cookie_store::CookieStore>,
}

pub struct Response {
    pub status: u16,
    pub content_length: Option<String>,
    pub body: Box<dyn Read + Send>,
}
pub fn request_error(error: ureq::Error) -> Error {
    let (class, transient) = match &error {
        ureq::Error::StatusCode(code) => ("HTTPError", matches!(code, 408 | 429) || *code >= 500),
        ureq::Error::Timeout(_) => ("Timeout", true),
        ureq::Error::Io(error) if error.get_ref().is_some_and(|e| e.is::<rustls::Error>()) => {
            ("SSLError", false)
        }
        ureq::Error::Io(_) | ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => {
            ("ConnectionError", true)
        }
        ureq::Error::Protocol(_) => ("ChunkedEncodingError", true),
        ureq::Error::Rustls(_) | ureq::Error::Tls(_) => ("SSLError", false),
        _ => ("RequestException", false),
    };
    Error::Request {
        class,
        transient,
        message: error.to_string(),
    }
}
pub fn agent(connect_timeout: u64, timeout: u64) -> Client {
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(connect_timeout)))
        .timeout_global(None)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .accept_encoding(ureq::config::AutoHeaderValue::None)
        .build();
    Client {
        agent: openpilot_http_transport::socket_timeout_agent(config, Duration::from_secs(timeout)),
        cookies: RefCell::new(cookie_store::CookieStore::default()),
    }
}
pub fn check_status(status: u16) -> Result<(), Error> {
    if status >= 400 {
        return Err(request_error(ureq::Error::StatusCode(status)));
    }
    Ok(())
}
fn resolve_redirect(
    current: &url::Url,
    location: &str,
    require_https: bool,
) -> Result<url::Url, Error> {
    let next = current.join(location).map_err(|e| Error::Request {
        class: "InvalidURL",
        message: e.to_string(),
        transient: false,
    })?;
    if !matches!(next.scheme(), "http" | "https") {
        return Err(Error::Request {
            class: "InvalidSchema",
            message: format!("unsupported redirect URL scheme: {}", next.scheme()),
            transient: false,
        });
    }
    if require_https && next.scheme() != "https" {
        return Err(Error::Request {
            class: "InvalidSchema",
            message: format!(
                "refusing HTTPS redirect downgrade to scheme: {}",
                next.scheme()
            ),
            transient: false,
        });
    }
    Ok(next)
}

pub fn get_raw(client: &Client, url: &str, offset: u64) -> Result<Response, Error> {
    let parsed = url::Url::parse(url).map_err(|error| Error::Request {
        class: if matches!(error, url::ParseError::RelativeUrlWithoutBase) {
            "MissingSchema"
        } else {
            "InvalidURL"
        },
        message: error.to_string(),
        transient: false,
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Error::Request {
            class: "InvalidSchema",
            message: format!("unsupported URL scheme: {}", parsed.scheme()),
            transient: false,
        });
    }
    let require_https = parsed.scheme() == "https";
    let mut parsed = parsed;
    for redirects in 0..=30 {
        let mut request = client.agent.get(parsed.as_str());
        if offset != 0 {
            request = request.header("Range", format!("bytes={offset}-"));
        }
        let cookie_header = {
            let cookies = client.cookies.borrow();
            let mut matched = cookies.matches(&parsed);
            matched.retain(|cookie| cookie.secure() != Some(true) || parsed.scheme() == "https");
            matched.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.as_ref().len()));
            matched
                .into_iter()
                .map(|cookie| format!("{}={}", cookie.name(), cookie.value()))
                .collect::<Vec<_>>()
                .join("; ")
        };
        if !cookie_header.is_empty() {
            request = request.header("Cookie", cookie_header);
        }
        // ureq 3.4.2 otherwise serializes Set-Cookie attributes into outbound Cookie values.
        client.agent.cookie_jar_lock().clear();
        let response = request.call().map_err(request_error)?;
        for value in response.headers().get_all("set-cookie") {
            if let Ok(value) = value.to_str() {
                let _ = client.cookies.borrow_mut().parse(value, &parsed);
            }
        }
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        if let Some(location) = location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308)) {
            if redirects == 30 {
                return Err(Error::Request {
                    class: "TooManyRedirects",
                    message: "exceeded 30 redirects".into(),
                    transient: false,
                });
            }
            let mut body = response.into_body().into_reader();
            let mut buffer = vec![0; 1024 * 1024];
            while body_read(&mut body, &mut buffer)? != 0 {}
            parsed = resolve_redirect(&parsed, &location, require_https)?;
            continue;
        }
        let content_length = response
            .headers()
            .get("Content-Length")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        return Ok(Response {
            status,
            content_length,
            body: Box::new(response.into_body().into_reader()),
        });
    }
    Err(Error::Contract("redirect limit".into()))
}

pub fn get(url: &str, offset: u64, connect_timeout: u64, timeout: u64) -> Result<Response, Error> {
    let response = get_raw(&agent(connect_timeout, timeout), url, offset)?;
    check_status(response.status)?;
    Ok(response)
}
pub fn all(agent: &Client, url: &str) -> Result<(u16, Vec<u8>), Error> {
    let mut response = get_raw(agent, url, 0)?;
    let mut output = Vec::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let n = body_read(&mut response.body, &mut buffer)?;
        if n == 0 {
            break;
        }
        output.extend_from_slice(&buffer[..n]);
    }
    Ok((response.status, output))
}
pub fn all_bounded(agent: &Client, url: &str, max_bytes: u64) -> Result<(u16, Vec<u8>), Error> {
    let mut response = get_raw(agent, url, 0)?;
    let mut output = Vec::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let remaining = max_bytes.saturating_sub(output.len() as u64);
        let desired = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
        let n = body_read(&mut response.body, &mut buffer[..desired])?;
        if n == 0 {
            break;
        }
        let next = (output.len() as u64)
            .checked_add(n as u64)
            .ok_or_else(|| Error::Contract("response size overflow".into()))?;
        if next > max_bytes {
            return Err(Error::Contract("response exceeds maximum size".into()));
        }
        output.extend_from_slice(&buffer[..n]);
    }
    Ok((response.status, output))
}
pub fn body_read(body: &mut dyn Read, buffer: &mut [u8]) -> Result<usize, Error> {
    let mut used = 0;
    while used < buffer.len() {
        let count = body
            .read(&mut buffer[used..])
            .map_err(|error| {
                let error=ureq::Error::from(error);
                if matches!(&error,ureq::Error::Protocol(_))||matches!(&error,ureq::Error::Io(e) if e.kind()==std::io::ErrorKind::UnexpectedEof){
                    Error::Request{class:"ChunkedEncodingError",message:error.to_string(),transient:true}
                }else if matches!(&error,ureq::Error::Timeout(_)){Error::connection(error.to_string())}else{request_error(error)}
            })?;
        if count == 0 {
            break;
        }
        used += count;
    }
    Ok(used)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, net::TcpListener, thread};

    #[test]
    fn resolve_redirect_blocks_https_downgrade_and_non_http_schemes() {
        let https = url::Url::parse("https://example.com/a/image.xz").unwrap();
        let http = url::Url::parse("http://example.com/a/image.xz").unwrap();

        assert_eq!(
            resolve_redirect(&https, "https://cdn.example.com/b.xz", true)
                .unwrap()
                .as_str(),
            "https://cdn.example.com/b.xz"
        );
        assert_eq!(
            resolve_redirect(&https, "../b.xz", true).unwrap().as_str(),
            "https://example.com/b.xz"
        );
        assert_eq!(
            resolve_redirect(&http, "https://cdn.example.com/b.xz", false)
                .unwrap()
                .as_str(),
            "https://cdn.example.com/b.xz"
        );
        assert_eq!(
            resolve_redirect(&http, "/b.xz", false).unwrap().as_str(),
            "http://example.com/b.xz"
        );

        for target in ["http://example.com/b.xz", "file:///etc/passwd", "ftp://example.com/b"] {
            let err = resolve_redirect(&https, target, true).err().unwrap();
            assert!(
                matches!(
                    err,
                    Error::Request {
                        class: "InvalidSchema",
                        transient: false,
                        ..
                    }
                ),
                "expected InvalidSchema for {target}, got {err:?}"
            );
        }

        let err = resolve_redirect(&http, "file:///etc/passwd", false)
            .err()
            .unwrap();
        assert!(matches!(
            err,
            Error::Request {
                class: "InvalidSchema",
                transient: false,
                ..
            }
        ));
    }

    #[test]
    fn get_raw_rejects_redirect_to_non_http_scheme() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/start", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf);
            stream
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: file:///etc/passwd\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        });
        let err = get_raw(&agent(5, 5), &url, 0).err().unwrap();
        server.join().unwrap();
        assert!(matches!(
            err,
            Error::Request {
                class: "InvalidSchema",
                transient: false,
                ..
            }
        ));
    }

    #[test]
    fn all_bounded_accepts_exact_limit_and_rejects_overrun() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/asset", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for body in [&b"12345678"[..], &b"123456789"[..]] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            }
        });
        let client = agent(5, 5);
        let (status, bytes) = all_bounded(&client, &url, 8).unwrap();
        assert_eq!(status, 200);
        assert_eq!(bytes, b"12345678");
        assert!(all_bounded(&client, &url, 8).is_err());
        server.join().unwrap();
    }
}
