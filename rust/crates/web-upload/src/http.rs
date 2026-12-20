use crate::{
    transport::{agent, Policy},
    Error, Response,
};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read, Seek},
    time::{Duration, Instant},
};
use ureq::RequestExt;

const MAX_RESPONSE_BODY_BYTES: usize = 4 * 1024 * 1024;

fn validate_redirect(current: &url::Url, next: &url::Url) -> Result<(), Error> {
    if !matches!(next.scheme(), "http" | "https") {
        return Err(Error::Source(format!(
            "unsupported upload redirect scheme: {}",
            next.scheme()
        )));
    }
    if current.scheme().eq_ignore_ascii_case("https") && !next.scheme().eq_ignore_ascii_case("https")
    {
        return Err(Error::Source(
            "refusing HTTPS to non-HTTPS redirect downgrade".into(),
        ));
    }
    Ok(())
}

pub(crate) enum Body<'a> {
    Empty,
    Bytes(Cursor<Vec<u8>>),
    Stream(&'a mut dyn Read),
}
impl Read for Body<'_> {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Empty => Ok(0),
            Self::Bytes(value) => value.read(output),
            Self::Stream(value) => value.read(output),
        }
    }
}
pub(crate) struct Client {
    agent: ureq::Agent,
    total: Option<Duration>,
    requests: bool,
    follow_redirects: bool,
}
impl Client {
    pub(crate) fn total() -> Self {
        Self {
            agent: agent(Policy::Total),
            total: Some(Duration::from_secs(12)),
            requests: false,
            follow_redirects: false,
        }
    }
    pub(crate) fn file() -> Self {
        Self {
            agent: agent(Policy::File),
            total: None,
            requests: false,
            follow_redirects: false,
        }
    }
    pub(crate) fn socket(seconds: u64) -> Self {
        Self {
            agent: agent(Policy::Socket(Duration::from_secs(seconds))),
            total: None,
            requests: true,
            follow_redirects: false,
        }
    }
    // Only non-NAS webhooks retain their original redirect semantics.
    pub(crate) fn for_webhook(mut self) -> Self {
        self.follow_redirects = true;
        self
    }
    pub(crate) fn request(
        &self,
        request: Request<'_>,
        mut body: Body<'_>,
    ) -> Result<Response, Error> {
        let mut url = url::Url::parse(request.url)?;
        let mut method = request.method;
        let mut headers = request.headers;
        let started = Instant::now();
        let limit = if self.requests { 30 } else { 10 };
        let mut count = 0;
        // FolderUpload owns retries for streams and reopens the file at offset zero.
        let mut retry_connection = !self.requests
            && !matches!(body, Body::Stream(_))
            && matches!(method, ureq::http::Method::GET | ureq::http::Method::PUT);
        loop {
            let mut builder = ureq::http::Request::builder()
                .method(method.clone())
                .uri(url.as_str());
            for (name, value) in &headers {
                builder = builder.header(name, value);
            }
            let length = match &body {
                Body::Empty => Some(0),
                Body::Bytes(cursor) => Some(cursor.get_ref().len()),
                Body::Stream(_) => None,
            };
            if let Some(length) = length {
                if method != ureq::http::Method::GET {
                    builder = builder.header("Content-Length", length);
                }
            }
            let total = self
                .total
                .map(|duration| duration.saturating_sub(started.elapsed()));
            let response = if matches!(body, Body::Empty) {
                builder
                    .body(())?
                    .with_agent(&self.agent)
                    .configure()
                    .timeout_global(total)
                    .build()
                    .run()
            } else {
                builder
                    .body(ureq::SendBody::from_reader(&mut body))?
                    .with_agent(&self.agent)
                    .configure()
                    .timeout_global(total)
                    .build()
                    .run()
            };
            let mut response = match response {
                Ok(response) => response,
                Err(ureq::Error::Io(error))
                    if retry_connection
                        && matches!(
                            error.kind(),
                            std::io::ErrorKind::UnexpectedEof
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::BrokenPipe
                        ) =>
                {
                    retry_connection = false;
                    if let Body::Bytes(cursor) = &mut body {
                        cursor.rewind()?;
                    }
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let status = response.status().as_u16();
            // Some multipart callers accept any status < 400. Reject redirects
            // here, before reading a body, following Location or replaying a file.
            if !self.follow_redirects && (300..400).contains(&status) {
                return Err(Error::Source(format!(
                    "upload redirect rejected (HTTP {status})"
                )));
            }
            let response_headers = response.headers().clone();
            let mut bytes = Vec::new();
            response
                .body_mut()
                .as_reader()
                .take((MAX_RESPONSE_BODY_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > MAX_RESPONSE_BODY_BYTES {
                return Err(Error::Source("upload response body too large".into()));
            }
            let location = response_headers
                .get("location")
                .and_then(|value| value.to_str().ok());
            if let Some(location) =
                location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308))
            {
                if count + 1 >= limit && !self.requests || count >= limit {
                    return Err(Error::Source(format!("exceeded {limit} redirects")));
                }
                let next = url.join(location)?;
                validate_redirect(&url, &next)?;
                if url.origin() != next.origin() {
                    headers.retain(|name, _| !name.eq_ignore_ascii_case("authorization"));
                }
                let switch = status == 303
                    || (matches!(status, 301 | 302) && method == ureq::http::Method::POST)
                    || (self.requests && status == 302);
                if switch {
                    method = ureq::http::Method::GET;
                    body = Body::Empty;
                    if self.requests {
                        headers.retain(|name, _| !name.eq_ignore_ascii_case("content-type"));
                    }
                } else if let Body::Bytes(cursor) = &mut body {
                    cursor.rewind()?;
                }
                count += 1;
                url = next;
            } else {
                return Ok(Response {
                    status,
                    headers: response_headers,
                    body: bytes,
                });
            }
        }
    }
}
pub(crate) struct Request<'a> {
    pub url: &'a str,
    pub method: ureq::http::Method,
    pub headers: BTreeMap<String, String>,
}
pub(crate) fn auth(token: &str) -> BTreeMap<String, String> {
    if token.is_empty() {
        BTreeMap::new()
    } else {
        BTreeMap::from([("Authorization".into(), format!("Bearer {token}"))])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, net::TcpListener, thread};

    #[test]
    fn redirect_validation_blocks_https_downgrade_and_non_http_schemes() {
        let https = url::Url::parse("https://example.com/a").unwrap();
        let http = url::Url::parse("http://example.com/a").unwrap();
        assert!(validate_redirect(&https, &url::Url::parse("https://other.example/b").unwrap()).is_ok());
        assert!(validate_redirect(&https, &url::Url::parse("http://example.com/b").unwrap()).is_err());
        assert!(validate_redirect(&https, &url::Url::parse("file:///etc/passwd").unwrap()).is_err());
        assert!(validate_redirect(&http, &url::Url::parse("http://other.example/b").unwrap()).is_ok());
        assert!(validate_redirect(&http, &url::Url::parse("https://other.example/b").unwrap()).is_ok());
        assert!(validate_redirect(&http, &url::Url::parse("ftp://example.com/b").unwrap()).is_err());
    }

    #[test]
    fn rejects_oversized_response_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let total = MAX_RESPONSE_BODY_BYTES + 1024;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            let chunk = vec![b'a'; 64 * 1024];
            let mut sent = 0;
            while sent < total {
                let n = chunk.len().min(total - sent);
                if stream.write_all(&chunk[..n]).is_err() {
                    break;
                }
                sent += n;
            }
        });
        let url = format!("http://{addr}/large");
        let err = Client::total()
            .request(
                Request {
                    url: &url,
                    method: ureq::http::Method::GET,
                    headers: BTreeMap::new(),
                },
                Body::Empty,
            )
            .unwrap_err();
        assert!(err.to_string().contains("too large"), "{err}");
        let _ = server.join();
    }
}
