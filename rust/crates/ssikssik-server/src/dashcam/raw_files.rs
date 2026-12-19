use super::{catalog, metadata, mime::DownloadMime, selectors, Failure, Service};
use crate::{Error, Value};
use hyper::header::{self, HeaderMap, HeaderValue};
use std::{fs, path::PathBuf};

fn header(value: &str) -> Result<HeaderValue, Failure> {
    HeaderValue::from_str(value).map_err(|error| Error::Source(error.to_string()).into())
}
pub(super) fn replay(
    service: &Service,
    segment: &Value,
    kind: &str,
) -> Result<(PathBuf, HeaderMap), Failure> {
    let segment = super::paths::safe_segment(segment)?;
    let directory = metadata::directory(service, &segment)?;
    let (path, name) = match kind {
        "rlog" => catalog::source_rlog(&directory)?,
        "qlog" => catalog::source_qlog(&directory)?,
        "video" => catalog::source_video(&directory)?,
        _ => return Err(Failure::http(404, "replay source not found")),
    };
    let content_type = if kind == "video" {
        if name.ends_with(".mp4") {
            "video/mp4"
        } else {
            "video/mp2t"
        }
    } else if name.ends_with(".zst") {
        "application/zstd"
    } else if name.ends_with(".bz2") {
        "application/x-bzip2"
    } else {
        "application/octet-stream"
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok((path, headers))
}
pub(super) fn download(
    service: &Service,
    mime: &DownloadMime,
    segment: &str,
    kind: &str,
) -> Result<(fs::File, fs::Metadata, HeaderMap), Failure> {
    if !valid_segment(segment) {
        return Err(Failure::http(400, "bad segment name"));
    }
    let (name, file, metadata) = selectors::recording(&service.root.join(segment), kind)
        .ok_or_else(|| Failure::http(404, "artifact not found"))?;
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, header(&mime.content_type(name)?)?);
    headers.insert(
        header::CONTENT_DISPOSITION,
        header(&format!(r#"attachment; filename="{segment}--{name}""#))?,
    );
    Ok((file, metadata, headers))
}

pub(super) fn valid_segment(name: &str) -> bool {
    name.rsplit_once("--").is_some_and(|(route, index)| {
        !route.is_empty()
            && !index.is_empty()
            && route
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            && index.bytes().all(|b| b.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_recorded_road_cameras_by_kind_only() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("test--0");
        fs::create_dir(&dir).unwrap();
        let svc = Service::for_test(root.path().into(), root.path().join("state"), None, None);
        let types = root.path().join("mime.types");
        fs::write(&types, "video/h265 hevc\n").unwrap();
        let mime = DownloadMime::new(vec![types]);
        let segment = "test--0";
        for camera in ["fcamera", "ecamera"] {
            assert!(matches!(
                download(&svc, &mime, segment, camera),
                Err(Failure::Http { status: 404, .. })
            ));
            let name = format!("{camera}.hevc");
            fs::write(dir.join(&name), b"sample").unwrap();
            let (_, metadata, headers) = download(&svc, &mime, segment, camera).unwrap();
            assert_eq!(metadata.len(), 6);
            assert_eq!(headers[header::CONTENT_TYPE], "video/h265");
            assert_eq!(
                headers[header::CONTENT_DISPOSITION],
                format!("attachment; filename=\"test--0--{name}\"")
            );
        }
        fs::write(dir.join("dcamera.hevc"), b"private").unwrap();
        for kind in ["dcamera", "ecamera.hevc", "../fcamera"] {
            assert!(matches!(
                download(&svc, &mime, segment, kind),
                Err(Failure::Http { status: 404, .. })
            ));
        }
        assert!(matches!(
            download(&svc, &mime, "../test--0", "fcamera"),
            Err(Failure::Http { status: 400, .. })
        ));
    }
}
