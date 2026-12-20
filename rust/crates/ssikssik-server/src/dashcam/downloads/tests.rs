use super::{plan, stream, MetadataFiles, Service};
use crate::dashcam::{metadata_handle, metadata_matches};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{header, HeaderMap, Request, StatusCode};
use serde_json::{json, Value as Json};
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

const START: u64 = 1_796_962_920; // 2026-12-11 13:22:00 KST
const RANGE: &str =
    "start=2026-12-11T13%3A22&end=2026-12-11T13:24:00&kind=wide&kind=road&kind=rlog";

fn recording(root: &Path, segment: &str, end: u64, name: &str, data: &[u8]) -> PathBuf {
    let directory = root.join(segment);
    fs::create_dir_all(&directory).unwrap();
    let file = directory.join(name);
    fs::write(&file, data).unwrap();
    File::open(&file)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(end))
        .unwrap();
    directory
}

fn service(root: &Path) -> Arc<Service> {
    Service::for_test(root.to_owned(), root.join("state"), None, None)
}

async fn send(
    service: &Arc<Service>,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Bytes) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/dashcam/{path}"));
    for &(name, value) in headers {
        request = request.header(name, value);
    }
    let request = request.body(()).unwrap();
    assert!(metadata_matches(request.uri().path()));
    let files = MetadataFiles::for_test(service.clone(), vec![]);
    let (parts, body) = metadata_handle(request, files).await.into_parts();
    (
        parts.status,
        parts.headers,
        body.collect().await.unwrap().to_bytes(),
    )
}

fn untar(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    tar::Archive::new(data)
        .entries()
        .unwrap()
        .map(|entry| {
            let mut entry = entry.unwrap();
            let mut payload = Vec::new();
            entry.read_to_end(&mut payload).unwrap();
            (entry.path().unwrap().to_str().unwrap().to_owned(), payload)
        })
        .collect()
}

#[tokio::test]
async fn whole_segments_across_boundaries_and_manifest_match_preview() {
    let root = tempfile::tempdir().unwrap();
    for index in 0..5 {
        recording(
            root.path(),
            &format!("run--{index}"),
            START - 47 + index * 60,
            "rlog.zst",
            &[index as u8],
        );
    }
    let svc = service(root.path());
    let (status, headers, body) =
        send(&svc, "GET", &format!("download-preview?{RANGE}"), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let mut plan: Json = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        plan["requested"],
        json!({"startEpoch": START, "endEpoch": START+120})
    );
    assert_eq!(
        plan["included"],
        json!([{"startEpoch": START-47, "endEpoch": START+133}])
    );
    assert_eq!(plan["kinds"], json!(["road", "wide", "rlog"]));
    assert_eq!(plan["gaps"], json!([]));
    assert_eq!(plan["missing"], json!({"road":3, "wide":3, "rlog":0}));
    assert_eq!(plan["fileCount"], 3);
    let (status, headers, body) = send(&svc, "GET", &format!("download-range?{RANGE}"), &[]).await;
    assert_eq!(status, 200);
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"ssikssik-20261211-132200_20261211-132400-KST.tar\""
    );
    let entries = untar(&body);
    assert_eq!(entries.len(), 4);
    for (index, entry) in entries[..3].iter().enumerate() {
        assert_eq!(
            entry,
            &(
                format!("run--{}/rlog.zst", index + 1),
                vec![(index + 1) as u8]
            )
        );
    }
    assert_eq!(entries[3].0, "manifest.json");
    plan["omittedWhileStreaming"] = json!([]);
    assert_eq!(serde_json::from_slice::<Json>(&entries[3].1).unwrap(), plan);
}

#[test]
fn mixed_sources_keep_gaps_and_ignore_zero_or_missing_timestamps() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    recording(root, "route--0", START, "qcamera.ts", b"");
    recording(root, "route--1", START + 10, "qcamera.ts", b"original");
    recording(root, "route--1", START + 800, "qcamera.mp4", b"later");
    recording(root, "route--1", START + 10, "rlog.bz2", b"log");
    recording(root, "route--2", 0, "qcamera.ts", b"bad timestamp");
    recording(root, "route--2", START + 10, "fcamera.ts", b"road");
    recording(root, "route--3", START + 100, "ecamera.mp4", b"wide");
    recording(root, "route--4", START + 140, "rlog", b"");
    let svc = service(root);
    let plan = plan::Plan::build(&svc, plan::parse(RANGE).unwrap())
        .unwrap()
        .summary();
    assert_eq!(plan["untimedCount"], 2);
    assert_eq!(plan["segments"][1]["startEpoch"], START - 50);
    assert_eq!(
        plan["gaps"],
        json!([
            {"startEpoch": START + 10,"endEpoch": START + 40},
            {"startEpoch": START + 100, "endEpoch": START + 120}
        ])
    );
    let routes = svc.cached_routes().unwrap();
    let segments = crate::dashcam::pages::segments(&routes[0]).unwrap();
    assert_eq!(
        svc.catalog.route_time_bounds(segments).unwrap(),
        (START as i64 - 50, START as i64 + 100)
    );
}

#[test]
fn archive_rechecks_locks_and_symlinks_after_planning() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let dir = recording(root, "run--0", START + 60, "fcamera.hevc", b"road");
    recording(root, "run--0", START + 60, "ecamera.hevc", b"wide");
    recording(root, "run--1", START + 120, "rlog", b"legit");
    let svc = service(root);
    let plan = plan::Plan::build(&svc, plan::parse(RANGE).unwrap()).unwrap();
    assert_eq!(plan.summary()["fileCount"], 3);
    fs::write(dir.join("fcamera.lock"), []).unwrap();
    let wide = dir.join("ecamera.hevc");
    fs::remove_file(&wide).unwrap();
    symlink(root.join("run--1/rlog"), &wide).unwrap();
    let mut bytes = Vec::new();
    stream::archive(&mut bytes, root, plan).unwrap();
    let entries = untar(&bytes);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0], ("run--1/rlog".into(), b"legit".to_vec()));
    let plan: Json = serde_json::from_slice(&entries[1].1).unwrap();
    assert_eq!(plan["fileCount"], 1);
    assert_eq!(plan["bytes"], 5);
    assert_eq!(plan["missing"], json!({"road": 2, "wide": 2, "rlog": 1}));
    assert_eq!(plan["omittedWhileStreaming"].as_array().unwrap().len(), 2);
    assert_eq!(
        plan["gaps"],
        json!([{"startEpoch": START,"endEpoch": START+60}])
    );
}

#[test]
fn locked_camera_is_not_cached_as_complete() {
    let root = tempfile::tempdir().unwrap();
    let dir = recording(root.path(), "run--0", START, "fcamera.hevc", b"writing");
    fs::write(dir.join("fcamera.lock"), []).unwrap();
    let svc = service(root.path());
    let summary = || {
        plan::Plan::build(&svc, plan::parse(RANGE).unwrap())
            .unwrap()
            .summary()
    };
    assert_eq!(summary()["fileCount"], 0);
    recording(root.path(), "run--0", START + 60, "fcamera.hevc", b"ready");
    fs::remove_file(dir.join("fcamera.lock")).unwrap();
    assert_eq!(summary()["fileCount"], 1);
}

#[tokio::test]
async fn reject_ambiguous_dates_wrong_verbs_and_empty_selections() {
    let root = tempfile::tempdir().unwrap();
    let svc = service(root.path());
    for invalid in [
        format!("{RANGE}&start=invalid"),
        format!("{RANGE}&end=2026-12-11T13:25"),
        format!("{RANGE}&kind=qlog"),
        RANGE.replace("12-11", "02-29"),
        RANGE.replace("13:24:00", "13:24:60"),
        RANGE.replace("13:24:00", "13:22"),
        RANGE.replace("13:24:00", "13:20"),
        RANGE.split_once("&kind").unwrap().0.to_owned(),
    ] {
        for endpoint in ["download-range", "download-preview"] {
            assert_eq!(
                send(&svc, "GET", &format!("{endpoint}?{invalid}"), &[])
                    .await
                    .0,
                400
            );
        }
    }
    assert!(plan::parse(&RANGE.replace("2026-12-11T13%3A22", "0001-01-01T00:00")).is_ok());
    for method in ["HEAD", "POST"] {
        assert_eq!(send(&svc, method, "download-range", &[]).await.0, 405);
        assert_eq!(send(&svc, method, "download-preview", &[]).await.0, 405);
    }
    assert_eq!(
        send(&svc, "GET", &format!("download-range?{RANGE}"), &[])
            .await
            .0,
        404
    );
    assert_eq!(
        send(&svc, "GET", &format!("download-preview?{RANGE}"), &[])
            .await
            .0,
        200
    );
    assert_eq!(
        send(&svc, "GET", "download/bad%2Fname--1/road", &[])
            .await
            .0,
        400
    );
}

#[tokio::test]
async fn originals_support_ranges_conditionals_and_camera_aliases() {
    let root = tempfile::tempdir().unwrap();
    let dir = recording(root.path(), "run--0", START, "fcamera.hevc", b"12345678");
    fs::write(dir.join("fcamera.hevc.gz"), b"other").unwrap();
    fs::write(dir.join("fcamera.mp4"), b"copy").unwrap();
    fs::write(dir.join("upload.lock"), []).unwrap();
    let svc = service(root.path());
    let url = "download/run--0/road";
    let (_, headers, body) = send(&svc, "GET", url, &[("Accept-Encoding", "gzip")]).await;
    assert_eq!(body, "12345678");
    assert!(!headers.contains_key(header::CONTENT_ENCODING));
    let etag = headers[header::ETAG].to_str().unwrap();
    let (_, head, body) = send(&svc, "HEAD", "download/run--0/fcamera", &[]).await;
    assert_eq!(head[header::CONTENT_LENGTH], "8");
    assert!(body.is_empty());
    for raw in [
        "bytes=-0",
        "bytes=-00",
        "bytes=8-",
        "bytes=7-6",
        "bytes=0-1,2-3",
        "bytes=999999999999999999999999-",
    ] {
        let (status, h, body) = send(&svc, "GET", url, &[("Range", raw)]).await;
        assert_eq!(status, 416);
        assert_eq!(h[header::CONTENT_RANGE], "bytes */8");
        assert!(body.is_empty());
    }
    assert_eq!(
        send(
            &svc,
            "GET",
            url,
            &[("Range", "bytes=0-1"), ("Range", "bytes=2-3")]
        )
        .await
        .0,
        416
    );
    for raw in ["bytes=-2", "bytes=6-999", "bytes=6-"] {
        let (status, h, body) = send(&svc, "GET", url, &[("Range", raw), ("If-Range", etag)]).await;
        assert_eq!(status, 206);
        assert_eq!(h[header::CONTENT_RANGE], "bytes 6-7/8");
        assert_eq!(body, "78");
    }
    assert_eq!(
        send(
            &svc,
            "GET",
            url,
            &[("Range", "bytes=6-"), ("If-Range", "\"stale\"")]
        )
        .await
        .2,
        "12345678"
    );
    assert_eq!(
        send(&svc, "GET", url, &[("If-None-Match", etag)]).await.0,
        304
    );
    assert_eq!(
        send(&svc, "GET", url, &[("If-Match", "\"stale\"")]).await.0,
        412
    );
    assert_eq!(
        send(
            &svc,
            "GET",
            url,
            &[(
                "If-Modified-Since",
                headers[header::LAST_MODIFIED].to_str().unwrap()
            )]
        )
        .await
        .0,
        304
    );
    fs::write(dir.join("fcamera.hevc.lock"), []).unwrap();
    assert_eq!(send(&svc, "GET", url, &[]).await.2, "copy");
    symlink(&dir, root.path().join("link--0")).unwrap();
    assert_eq!(send(&svc, "GET", "download/link--0/road", &[]).await.0, 404);
    fs::write(dir.join("rlog.lock"), []).unwrap();
    assert_eq!(send(&svc, "GET", url, &[]).await.0, 404);
}

#[tokio::test]
async fn disconnect_stops_the_producer() {
    let (done, closed) = tokio::sync::oneshot::channel();
    let mut body = stream::body(move |out| {
        let result = out.write_all(&vec![1; 4 * 1024 * 1024]);
        done.send(result.unwrap_err().kind()).unwrap();
        Ok(())
    });
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert!(first.len() <= 256 * 1024);
    drop(body);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), closed)
            .await
            .unwrap()
            .unwrap(),
        std::io::ErrorKind::BrokenPipe
    );
}

#[tokio::test]
async fn driver_camera_is_single_segment_only_and_rejects_links_and_locks() {
    let root = tempfile::tempdir().unwrap();
    let dir = recording(root.path(), "run--0", START, "rlog.zst", b"log");
    let svc = service(root.path());
    let url = "download/run--0/driver";
    assert_eq!(send(&svc, "GET", url, &[]).await.0, 404);
    let camera = dir.join("dcamera.hevc");
    symlink("rlog.zst", &camera).unwrap();
    assert_eq!(send(&svc, "GET", url, &[]).await.0, 404);
    fs::remove_file(&camera).unwrap();
    fs::write(&camera, b"driver").unwrap();
    fs::write(dir.join("dcamera.lock"), []).unwrap();
    assert_eq!(send(&svc, "GET", url, &[]).await.0, 404);
    fs::remove_file(dir.join("dcamera.lock")).unwrap();
    let (status, headers, body) = send(&svc, "GET", url, &[]).await;
    assert_eq!(status, 200);
    assert_eq!(body, "driver");
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        r#"attachment; filename="run--0--dcamera.hevc""#
    );
    let range = format!("download-preview?{RANGE}&kind=driver");
    assert_eq!(send(&svc, "GET", &range, &[]).await.0, 400);
}
