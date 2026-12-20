//! Original aiohttp request text decoding, before Python-compatible JSON parsing.
use super::http::{internal, reply, Reply};
use crate::Error;
use bytes::Bytes;
use charset_norm::codecs::{decode, Errors};
use http_body_util::BodyExt;
use hyper::{body::{Body, Incoming}, header, Request, StatusCode};

const MAX_BODY_BYTES: usize = 1_048_576;

fn charset(content_type: &str) -> &str {
    content_type
        .split(';')
        .skip(1)
        .find_map(|parameter| {
            let (key, value) = parameter.split_once('=').unwrap_or((parameter, ""));
            key.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| value.trim_matches([' ', '"']))
        })
        .filter(|value| !value.is_empty())
        .unwrap_or("utf-8")
}

pub(super) async fn read(request: Request<Incoming>) -> Result<String, Reply> {
    let (parts, body) = request.into_parts();
    read_body(&parts.headers, body).await
}

async fn read_body<B>(headers: &header::HeaderMap, mut body: B) -> Result<String, Reply>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: std::fmt::Display,
{
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .map_or(Ok(""), header::HeaderValue::to_str)
        .map_err(|_| internal(&Error::Contract("invalid request charset header")))?
        .to_owned();
    if let Some(length) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<usize>().ok())
    {
        if length >= MAX_BODY_BYTES {
            return Err(reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "Maximum request body size {MAX_BODY_BYTES} exceeded, actual body size {length}"
                ),
                false,
                false,
            ));
        }
    }
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame
            .map_err(|error| reply(StatusCode::BAD_REQUEST, error.to_string(), false, false))?;
        if let Ok(data) = frame.into_data() {
            let next_len = bytes.len().saturating_add(data.len());
            if next_len >= MAX_BODY_BYTES {
                return Err(reply(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!(
                        "Maximum request body size {MAX_BODY_BYTES} exceeded, actual body size {next_len}"
                    ),
                    false,
                    false,
                ));
            }
            bytes.extend_from_slice(&data);
        }
    }
    decode(&bytes, charset(&content_type), Errors::Strict)
        .map_err(|_| internal(&Error::Contract("request charset decoding failed")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;

    #[tokio::test]
    async fn rejects_oversized_chunk_and_content_length_before_buffering() {
        let headers = header::HeaderMap::new();
        let ok = read_body(&headers, Full::new(Bytes::from_static(b"hello"))).await;
        assert_eq!(ok.ok().as_deref(), Some("hello"));

        let huge = read_body(&headers, Full::new(Bytes::from(vec![b'x'; MAX_BODY_BYTES]))).await;
        assert_eq!(huge.err().map(|reply| reply.status()), Some(StatusCode::PAYLOAD_TOO_LARGE));

        let mut declared = header::HeaderMap::new();
        if let Ok(value) = header::HeaderValue::from_str(&MAX_BODY_BYTES.to_string()) {
            declared.insert(header::CONTENT_LENGTH, value);
        }
        let rejected = read_body(&declared, Full::new(Bytes::from_static(b"{}"))).await;
        assert_eq!(
            rejected.err().map(|reply| reply.status()),
            Some(StatusCode::PAYLOAD_TOO_LARGE)
        );
    }
}
