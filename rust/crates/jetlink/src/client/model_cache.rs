//! Verified Jetlink model provisioning (N16/Cinque/ETCW/Behavior/HF/LFS); no graph execution occurs here.
use crate::{model_spec::ModelSpec, Error};
use openpilot_ssikssik::catalog::{ModelEntry, BEHAVIOR_OFFSET, BEHAVIOR_SHA, BEHAVIOR_SOURCE};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Cursor, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const MODEL_URL: &str =
    "https://upload.shind0.synology.me/models/comma4-big-nav-n16-96244b1f/big_driving_supercombo.onnx";
pub const LEGACY_MODEL_URL: &str =
    "https://upload.shind0.synology.me/models/carrot-jetlink-cinque-v2/big_driving_supercombo.onnx";
const LEGACY_CINQUE_V2_SHA: &str =
    "09d080f36965bb2a0790500452bd328aa03c484d0222aa79d1ad9f021a522aec";
const HF_EXPORT_BASE: &str = "https://huggingface.co/commaai/openpilot_driving_models/resolve/main";
const LFS_MEDIA_TYPE: &str = "application/vnd.git-lfs+json";
const LFS_ENDPOINTS: [&str; 4] = [
    "https://huggingface.co/buckets/commaai/openpilot-lfs",
    "https://gitlab.com/commaai/openpilot-lfs.git/info/lfs",
    "https://huggingface.co/commaai/openpilot-lfs.git/info/lfs",
    "https://huggingface.co/commaai/openpilot_driving_models.git/info/lfs",
];
const BEHAVIOR_HEADER: &[u8; 18] = b"Z\xd8\x01\n\rbehavior_cond";
const BEHAVIOR_INIT_PREFIX: &[u8; 33] =
    b"*\xd8\x01\x08\x01\x08\x01\x10\x01\"\x04\x00\x00\x80?B\rbehavior_condb\xba\x01";
const BEHAVIOR_DOC: &[u8] =
    b"ssikssik-pilot: behavior_cond fixed at the upstream default 1.0 for Jetlink.";
const BEHAVIOR_DOC_LEN: usize = 186;

fn behavior_initializer() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(BEHAVIOR_INIT_PREFIX.len() + BEHAVIOR_DOC_LEN);
    bytes.extend_from_slice(BEHAVIOR_INIT_PREFIX);
    bytes.extend_from_slice(BEHAVIOR_DOC);
    bytes.resize(BEHAVIOR_INIT_PREFIX.len() + BEHAVIOR_DOC_LEN, b' ');
    bytes
}

fn model_url_for_spec(spec: &ModelSpec, release: Option<&Value>) -> String {
    if let Some(model) = release.and_then(|value| value.get("model")) {
        if model.get("sha256").and_then(Value::as_str) == Some(spec.sha256.as_str())
            && model.get("size").and_then(Value::as_u64) == Some(spec.nbytes)
        {
            if let Some(url) = model
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| url.starts_with("https://"))
            {
                return url.to_owned();
            }
        }
    }
    if spec.sha256 == LEGACY_CINQUE_V2_SHA {
        LEGACY_MODEL_URL.to_owned()
    } else {
        MODEL_URL.to_owned()
    }
}

pub(super) fn agent() -> ureq::Agent {
    let certificates = rustls_native_certs::load_native_certs()
        .certs
        .iter()
        .map(|cert| ureq::tls::Certificate::from_der(cert.as_ref()).to_owned())
        .collect::<Vec<_>>();
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::Specific(certificates.into()))
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(None)
        .http_status_as_error(false)
        .accept_encoding(ureq::config::AutoHeaderValue::None)
        .max_redirects(0)
        .build();
    openpilot_http_transport::socket_timeout_agent(config, Duration::from_secs(10))
}

pub(super) fn model_file(
    cache: &Path,
    spec: &ModelSpec,
    check: impl FnMut() -> Result<(), Error>,
    progress: impl FnMut(&str, f64),
) -> Result<PathBuf, Error> {
    let release = crate::host_release::selected_value();
    let url = model_url_for_spec(spec, release.as_ref());
    model_file_from(cache, spec, &url, check, progress)
}

/// The ONNX `spec` names, from `url` unless a verified copy is cached.
pub(super) fn model_file_from(
    cache: &Path,
    spec: &ModelSpec,
    url: &str,
    check: impl FnMut() -> Result<(), Error>,
    progress: impl FnMut(&str, f64),
) -> Result<PathBuf, Error> {
    ensure(cache, spec, check, progress, || {
        let response = agent()
            .get(url)
            .call()
            .map_err(|error| Error::Native(error.to_string()))?;
        if response.status() != 200 {
            return Err(Error::Contract(
                "Jetlink model download HTTP status/redirect",
            ));
        }
        Ok(response.into_parts().1.into_reader())
    })
}

fn ensure<R: Read>(
    cache: &Path,
    spec: &ModelSpec,
    mut check: impl FnMut() -> Result<(), Error>,
    mut progress: impl FnMut(&str, f64),
    open: impl FnOnce() -> Result<R, Error>,
) -> Result<PathBuf, Error> {
    check()?;
    let deadline = Instant::now() + Duration::from_secs(1800);
    fs::create_dir_all(cache)?;
    let target = cache.join(format!("{}.onnx", spec.sha256));
    if target.is_file() && target.metadata()?.len() == spec.nbytes {
        let mut input = File::open(&target)?;
        let mut hash = Sha256::new();
        let mut block = vec![0; 4 << 20];
        loop {
            let count = input.read(&mut block)?;
            if count == 0 {
                break;
            }
            check()?;
            hash.update(&block[..count]);
            progress("verify", 0.0);
        }
        if format!("{:x}", hash.finalize()) == spec.sha256 {
            return Ok(target);
        }
    }
    let space = rustix::fs::statvfs(cache).map_err(std::io::Error::from)?;
    if space.f_bavail.saturating_mul(space.f_frsize) < spec.nbytes.saturating_add(64 << 20) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            "not enough space for Jetlink model",
        )
        .into());
    }
    let mut temporary = tempfile::Builder::new()
        .prefix("download-")
        .suffix(".part")
        .tempfile_in(cache)?;
    progress("download", 0.0);
    let mut input = open()?;
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut block = vec![0; 1 << 20];
    loop {
        check()?;
        if Instant::now() >= deadline {
            return Err(Error::Deadline);
        }
        let mut count = 0;
        while count < block.len() {
            check()?;
            if Instant::now() >= deadline {
                return Err(Error::Deadline);
            }
            match input.read(&mut block[count..]) {
                Ok(0) => break,
                Ok(read) => count += read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
        if count == 0 {
            break;
        }
        total = total.saturating_add(count as u64);
        if total > spec.nbytes {
            return Err(Error::Contract("oversized Jetlink model download"));
        }
        temporary.write_all(&block[..count])?;
        hash.update(&block[..count]);
        progress("download", total as f64 / spec.nbytes as f64);
    }
    if total != spec.nbytes || format!("{:x}", hash.finalize()) != spec.sha256 {
        return Err(Error::Contract("Jetlink model checksum/size mismatch"));
    }
    check()?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(&target).map_err(|error| error.error)?;
    Ok(target)
}

fn lfs_agent() -> ureq::Agent {
    let certificates = rustls_native_certs::load_native_certs()
        .certs
        .iter()
        .map(|cert| ureq::tls::Certificate::from_der(cert.as_ref()).to_owned())
        .collect::<Vec<_>>();
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::Specific(certificates.into()))
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_global(None)
        .http_status_as_error(false)
        .accept_encoding(ureq::config::AutoHeaderValue::None)
        .max_redirects(0)
        .build();
    openpilot_http_transport::socket_timeout_agent(config, Duration::from_secs(30))
}

fn resolve_redirect(current: &str, location: &str, require_https: bool) -> Result<String, Error> {
    let next = if location.starts_with("https://") || location.starts_with("http://") {
        location.to_owned()
    } else if location.starts_with("//") {
        let scheme_end = current
            .find("://")
            .ok_or(Error::Contract("invalid redirect base URL"))?;
        format!("{}:{location}", &current[..scheme_end])
    } else if location.starts_with('/') {
        let scheme_end = current
            .find("://")
            .ok_or(Error::Contract("invalid redirect base URL"))?
            + 3;
        let origin_end = current[scheme_end..]
            .find('/')
            .map_or(current.len(), |i| scheme_end + i);
        format!("{}{location}", &current[..origin_end])
    } else {
        return Err(Error::Contract("unsupported relative redirect URL"));
    };
    if require_https && !next.starts_with("https://") {
        return Err(Error::Contract("Jetlink download redirect must use HTTPS"));
    }
    Ok(next)
}

pub(super) fn get_following_redirects(
    agent: &ureq::Agent,
    url: &str,
    range: Option<&str>,
    require_https: bool,
) -> Result<ureq::http::Response<ureq::Body>, Error> {
    if require_https && !url.starts_with("https://") {
        return Err(Error::Contract("Jetlink model download URL must use HTTPS"));
    }
    let mut current = url.to_owned();
    for _ in 0..=10 {
        let mut req = agent.get(&current);
        if let Some(range) = range {
            req = req.header("Range", range);
        }
        let response = req
            .call()
            .map_err(|error| Error::Native(error.to_string()))?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .ok_or(Error::Contract("redirect missing Location header"))?;
            current = resolve_redirect(&current, location, require_https)?;
            continue;
        }
        return Ok(response);
    }
    Err(Error::Contract("too many Jetlink model redirects"))
}

fn post_following_redirects(
    agent: &ureq::Agent,
    url: &str,
    media_type: &str,
    body: &[u8],
    require_https: bool,
) -> Result<ureq::http::Response<ureq::Body>, Error> {
    if require_https && !url.starts_with("https://") {
        return Err(Error::Contract("Jetlink model download URL must use HTTPS"));
    }
    let content_len = body.len().to_string();
    let mut current = url.to_owned();
    let mut post = true;
    for _ in 0..=10 {
        let response = if post {
            let mut cursor = Cursor::new(body);
            let request = ureq::http::Request::builder()
                .method(ureq::http::Method::POST)
                .uri(current.as_str())
                .header("Accept", media_type)
                .header("Content-Type", media_type)
                .header("Content-Length", content_len.as_str())
                .body(ureq::SendBody::from_reader(&mut cursor))
                .map_err(|error| Error::Native(error.to_string()))?;
            agent
                .run(request)
                .map_err(|error| Error::Native(error.to_string()))?
        } else {
            agent
                .get(&current)
                .header("Accept", media_type)
                .call()
                .map_err(|error| Error::Native(error.to_string()))?
        };
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .ok_or(Error::Contract("redirect missing Location header"))?;
            current = resolve_redirect(&current, location, require_https)?;
            if matches!(status, 301 | 302 | 303) {
                post = false;
            }
            continue;
        }
        return Ok(response);
    }
    Err(Error::Contract("too many Jetlink model redirects"))
}

fn lfs_resolve(
    agent: &ureq::Agent,
    endpoint: &str,
    oid: &str,
    size: u64,
    require_https: bool,
) -> Option<String> {
    if endpoint.contains("/buckets/") {
        let url = format!("{endpoint}/resolve/sha256/{oid}");
        let response =
            get_following_redirects(agent, &url, Some("bytes=0-0"), require_https).ok()?;
        let status = response.status().as_u16();
        if status != 200 && status != 206 {
            return None;
        }
        let mut byte = [0u8; 1];
        response.into_parts().1.into_reader().read(&mut byte).ok()?;
        return Some(url);
    }
    let body = serde_json::to_vec(&json!({
        "operation": "download",
        "transfers": ["basic"],
        "objects": [{"oid": oid, "size": size}],
    }))
    .ok()?;
    let url = format!("{endpoint}/objects/batch");
    let response =
        post_following_redirects(agent, &url, LFS_MEDIA_TYPE, &body, require_https).ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    let mut bytes = Vec::new();
    response
        .into_parts()
        .1
        .into_reader()
        .take(256 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    let payload: Value = serde_json::from_slice(&bytes).ok()?;
    for obj in payload.get("objects")?.as_array()? {
        if obj.get("oid").and_then(Value::as_str) != Some(oid) {
            continue;
        }
        if obj.get("error").is_some() {
            return None;
        }
        if let Some(href) = obj
            .get("actions")
            .and_then(|a| a.get("download"))
            .and_then(|d| d.get("href"))
            .and_then(Value::as_str)
        {
            if !require_https || href.starts_with("https://") {
                return Some(href.to_owned());
            }
        }
    }
    None
}

fn resume_part(part: &Path, expected_size: u64, digest: &mut Sha256) -> u64 {
    let Ok(meta) = part.metadata() else {
        return 0;
    };
    let have = meta.len();
    if !meta.is_file() || have > expected_size {
        let _ = fs::remove_file(part);
        return 0;
    }
    let Ok(mut file) = File::open(part) else {
        return 0;
    };
    let mut buf = vec![0u8; 4 << 20];
    let mut read_total = 0u64;
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                digest.update(&buf[..n]);
                read_total += n as u64;
            }
            Err(_) => {
                let _ = fs::remove_file(part);
                *digest = Sha256::new();
                return 0;
            }
        }
    }
    read_total
}

fn lfs_download_resumable(
    agent: &ureq::Agent,
    href: &str,
    oid: &str,
    expected_size: u64,
    dest: &Path,
    require_https: bool,
    check: &mut impl FnMut() -> Result<(), Error>,
    progress: &mut impl FnMut(&str, f64),
) -> Result<PathBuf, Error> {
    check()?;
    let parent = dest
        .parent()
        .ok_or(Error::Contract("Jetlink download target has no parent"))?;
    fs::create_dir_all(parent)?;
    let mut part_os = dest.as_os_str().to_os_string();
    part_os.push(".part");
    let part = PathBuf::from(part_os);

    let mut digest = Sha256::new();
    let mut written = resume_part(&part, expected_size, &mut digest);
    let space = rustix::fs::statvfs(parent).map_err(std::io::Error::from)?;
    let needed = expected_size
        .saturating_sub(written)
        .saturating_add(64 << 20);
    if space.f_bavail.saturating_mul(space.f_frsize) < needed {
        return Err(std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            "not enough space for Jetlink model",
        )
        .into());
    }

    let deadline = Instant::now() + Duration::from_secs(1800);
    let mut reported: i32 = -1;
    if written < expected_size {
        let range = (written > 0).then(|| format!("bytes={written}-"));
        let response = get_following_redirects(agent, href, range.as_deref(), require_https)?;
        let status = response.status().as_u16();
        if status != 200 && status != 206 {
            return Err(Error::Contract("Jetlink model download HTTP status"));
        }
        if written > 0 && status != 206 {
            digest = Sha256::new();
            written = 0;
        }
        let mut out = if written > 0 {
            OpenOptions::new().create(true).append(true).open(&part)?
        } else {
            File::create(&part)?
        };
        let mut reader = response.into_parts().1.into_reader();
        let mut block = vec![0u8; 1 << 20];
        loop {
            check()?;
            if Instant::now() >= deadline {
                return Err(Error::Deadline);
            }
            let count = match reader.read(&mut block) {
                Ok(0) => break,
                Ok(n) => n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            written = written.saturating_add(count as u64);
            if written > expected_size {
                let _ = fs::remove_file(&part);
                return Err(Error::Contract("oversized Jetlink model download"));
            }
            out.write_all(&block[..count])?;
            digest.update(&block[..count]);
            if expected_size > 0 {
                let frac = (written as f64 / expected_size as f64).min(1.0);
                let pct = (frac * 100.0) as i32;
                if pct != reported {
                    reported = pct;
                    progress("download", frac);
                }
            }
        }
        out.flush()?;
        out.sync_all()?;
    }

    if written != expected_size || format!("{:x}", digest.finalize()) != oid {
        let _ = fs::remove_file(&part);
        return Err(Error::Contract("Jetlink model checksum/size mismatch"));
    }
    check()?;
    fs::rename(&part, dest)?;
    progress("download", 1.0);
    Ok(dest.to_path_buf())
}

/// Exact port of `openpilot/jetlink_models.py:_bind_behavior`: patch the single
/// `behavior_cond` GraphProto.input into an equal-size GraphProto.initializer
/// (FLOAT[1,1] = 1.0), verify the final SHA-256, and atomically move into place.
pub(super) fn bind_behavior_at(
    source: &Path,
    dest: &Path,
    offset: u64,
    expected_sha: &str,
    check: &mut impl FnMut() -> Result<(), Error>,
) -> Result<PathBuf, Error> {
    let initializer = behavior_initializer();
    {
        let mut file = OpenOptions::new().read(true).write(true).open(source)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut header = [0u8; 18];
        file.read_exact(&mut header)?;
        if &header != BEHAVIOR_HEADER {
            return Err(Error::Contract("unexpected behavior_cond input"));
        }
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&initializer)?;
        file.flush()?;
        file.sync_all()?;
        file.seek(SeekFrom::Start(0))?;
        let mut digest = Sha256::new();
        let mut buf = vec![0u8; 4 << 20];
        loop {
            check()?;
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
        }
        if format!("{:x}", digest.finalize()) != expected_sha {
            return Err(Error::Contract("unexpected behavior model hash"));
        }
    }
    fs::rename(source, dest)?;
    Ok(dest.to_path_buf())
}

fn verified_cached(
    target: &Path,
    sha: &str,
    size: u64,
    check: &mut impl FnMut() -> Result<(), Error>,
    progress: &mut impl FnMut(&str, f64),
) -> Result<bool, Error> {
    if !target.is_file() || target.metadata()?.len() != size {
        return Ok(false);
    }
    let mut file = File::open(target)?;
    let mut hash = Sha256::new();
    let mut block = vec![0u8; 4 << 20];
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        check()?;
        hash.update(&block[..n]);
        progress("verify", 0.0);
    }
    Ok(format!("{:x}", hash.finalize()) == sha)
}

fn download_from_export_or_lfs(
    agent: &ureq::Agent,
    oid: &str,
    size: u64,
    export: Option<&str>,
    dest: &Path,
    endpoints: &[&str],
    require_https: bool,
    check: &mut impl FnMut() -> Result<(), Error>,
    progress: &mut impl FnMut(&str, f64),
) -> Result<PathBuf, Error> {
    if let Some(export) = export {
        if export.starts_with("https://") || (!require_https && export.starts_with("http://")) {
            return lfs_download_resumable(
                agent,
                export,
                oid,
                size,
                dest,
                require_https,
                check,
                progress,
            );
        }
        let hf_url = format!("{HF_EXPORT_BASE}/{export}/big_driving_supercombo.onnx");
        if let Ok(path) =
            lfs_download_resumable(agent, &hf_url, oid, size, dest, require_https, check, progress)
        {
            return Ok(path);
        }
        check()?;
        if oid == crate::jetson_pick::N16_SHA {
            return lfs_download_resumable(
                agent,
                MODEL_URL,
                oid,
                size,
                dest,
                require_https,
                check,
                progress,
            );
        }
    }
    for endpoint in endpoints {
        check()?;
        if let Some(href) = lfs_resolve(agent, endpoint, oid, size, require_https) {
            if let Ok(path) = lfs_download_resumable(
                agent,
                &href,
                oid,
                size,
                dest,
                require_https,
                check,
                progress,
            ) {
                return Ok(path);
            }
        }
    }
    Err(Error::Native(format!(
        "no download source available for Jetlink model {}",
        &oid[..16.min(oid.len())]
    )))
}

/// Comma-side download for any Orin model in the built-in or dynamic `standard-v1`
/// catalog (`ETCW`, `BEHAVIOR`, HuggingFace exports like Springbok/Fairy Tale,
/// and comma LFS models), matching `openpilot/jetlink_models.py:DrivingModels`.
pub(super) fn download_orin_model(
    cache: &Path,
    entry: &ModelEntry,
    mut check: impl FnMut() -> Result<(), Error>,
    mut progress: impl FnMut(&str, f64),
) -> Result<PathBuf, Error> {
    if entry.sha.len() != 64 {
        return Err(Error::Contract("invalid Orin model sha"));
    }
    fs::create_dir_all(cache)?;
    let dest = cache.join(format!("{}.onnx", &entry.sha[..16]));
    if verified_cached(&dest, &entry.sha, entry.size, &mut check, &mut progress)? {
        return Ok(dest);
    }
    let agent = lfs_agent();
    if entry.sha == BEHAVIOR_SHA {
        let source = dest.with_extension("source");
        let res = (|| {
            download_from_export_or_lfs(
                &agent,
                BEHAVIOR_SOURCE,
                entry.size,
                entry.export.as_deref(),
                &source,
                &LFS_ENDPOINTS,
                true,
                &mut check,
                &mut progress,
            )?;
            bind_behavior_at(&source, &dest, BEHAVIOR_OFFSET, BEHAVIOR_SHA, &mut check)
        })();
        if res.is_err() {
            let _ = fs::remove_file(&source);
        }
        return res;
    }
    download_from_export_or_lfs(
        &agent,
        &entry.sha,
        entry.size,
        entry.export.as_deref(),
        &dest,
        &LFS_ENDPOINTS,
        true,
        &mut check,
        &mut progress,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn spec(data: &[u8]) -> ModelSpec {
        let mut spec = ModelSpec::parse(crate::model_spec::LEGACY_JSON.as_bytes()).unwrap();
        spec.sha256 = format!("{:x}", Sha256::digest(data));
        spec.nbytes = data.len() as u64;
        spec
    }
    #[test]
    fn verified_cache_skips_download_and_bad_content_is_replaced_atomically() {
        let root = tempfile::tempdir().unwrap();
        let data = b"owned-model-fixture";
        let spec = spec(data);
        let target = root.path().join(format!("{}.onnx", spec.sha256));
        fs::write(&target, data).unwrap();
        assert_eq!(
            ensure(
                root.path(),
                &spec,
                || Ok(()),
                |_, _| {},
                || -> Result<Cursor<Vec<u8>>, Error> { panic!("valid cache downloaded again") }
            )
            .unwrap(),
            target
        );
        fs::write(&target, vec![0; data.len()]).unwrap();
        ensure(
            root.path(),
            &spec,
            || Ok(()),
            |_, _| {},
            || Ok(Cursor::new(data)),
        )
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), data);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }
    #[test]
    fn failed_or_cancelled_download_never_replaces_existing_cache() {
        let root = tempfile::tempdir().unwrap();
        let data = b"owned-model-fixture";
        let spec = spec(data);
        let target = root.path().join(format!("{}.onnx", spec.sha256));
        let old = vec![0; data.len()];
        fs::write(&target, &old).unwrap();
        for wrong in [
            b"short".as_slice(),
            b"a much longer invalid model fixture".as_slice(),
        ] {
            assert!(ensure(
                root.path(),
                &spec,
                || Ok(()),
                |_, _| {},
                || Ok(Cursor::new(wrong))
            )
            .is_err());
            assert_eq!(fs::read(&target).unwrap(), old);
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        }
        let mut checks = 0;
        assert!(ensure(
            root.path(),
            &spec,
            || {
                checks += 1;
                if checks > 2 {
                    Err(Error::Closed)
                } else {
                    Ok(())
                }
            },
            |_, _| {},
            || Ok(Cursor::new(data))
        )
        .is_err());
        assert_eq!(fs::read(&target).unwrap(), old);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }
    #[test]
    fn download_identity_matches_signed_public_release_and_source_contract() {
        let release: serde_json::Value =
            serde_json::from_slice(include_bytes!("../../data/host_release.json")).unwrap();
        let spec = ModelSpec::parse(include_bytes!("../../data/n16.json")).unwrap();
        assert_eq!(release["model"]["url"], MODEL_URL);
        assert_eq!(release["model"]["sha256"], spec.sha256);
        assert_eq!(release["model"]["size"], spec.nbytes);

        // Dynamic URL resolution prefers matching selected release (e.g. Springbok) and preserves legacy Cinque v2.
        let sb_release: Value = serde_json::from_slice(
            &fs::read(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../../openpilot/selfdrive/modeld/model_catalog/springbock-release.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let mut sb_spec = spec.clone();
        sb_spec.sha256 = sb_release["model"]["sha256"].as_str().unwrap().into();
        sb_spec.nbytes = sb_release["model"]["size"].as_u64().unwrap();
        assert_eq!(
            model_url_for_spec(&sb_spec, Some(&sb_release)),
            sb_release["model"]["url"].as_str().unwrap()
        );
        let legacy = ModelSpec::parse(crate::model_spec::LEGACY_JSON.as_bytes()).unwrap();
        assert_eq!(model_url_for_spec(&legacy, Some(&release)), LEGACY_MODEL_URL);
    }

    #[test]
    fn bind_behavior_patches_exact_protobuf_initializer_and_verifies_hash() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("behavior.source");
        let dest = dir.path().join("behavior.onnx");
        let offset = 64u64;
        let mut raw = vec![0x11u8; 512];
        raw[offset as usize..offset as usize + 18].copy_from_slice(BEHAVIOR_HEADER);
        fs::write(&source, &raw).unwrap();

        let mut expected = raw.clone();
        let init = behavior_initializer();
        assert_eq!(init.len(), 219);
        expected[offset as usize..offset as usize + 219].copy_from_slice(&init);
        let expected_sha = format!("{:x}", Sha256::digest(&expected));

        let out = bind_behavior_at(&source, &dest, offset, &expected_sha, &mut || Ok(())).unwrap();
        assert_eq!(out, dest);
        assert!(!source.exists());
        assert_eq!(fs::read(&dest).unwrap(), expected);

        // Wrong header at offset fails closed without touching dest.
        let bad_source = dir.path().join("bad.source");
        let bad_dest = dir.path().join("bad.onnx");
        fs::write(&bad_source, vec![0x22u8; 512]).unwrap();
        assert!(bind_behavior_at(&bad_source, &bad_dest, offset, &expected_sha, &mut || Ok(())).is_err());
        assert!(!bad_dest.exists());
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;
    #[test]
    fn native_download_agent_never_follows_model_redirects() {
        use std::{net::TcpListener, thread};
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model.onnx", server.local_addr().unwrap());
        let reply = thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /redirected.onnx\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let response = agent().get(url).call().unwrap();
        reply.join().unwrap();
        assert_eq!(response.status(), 302);
    }

    #[test]
    fn lfs_batch_resolve_and_resumable_range_download_with_redirect() {
        use std::{net::TcpListener, thread};
        let payload = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let oid = format!("{:x}", Sha256::digest(payload));
        let size = payload.len() as u64;

        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let endpoint = format!("http://{addr}/info/lfs");
        let oid_clone = oid.clone();

        let worker = thread::spawn(move || {
            // 1. POST /info/lfs/objects/batch -> returns href to /redirect
            let (mut s1, _) = server.accept().unwrap();
            s1.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut req1 = Vec::new();
            let mut b = [0u8; 1];
            while !req1.ends_with(b"\r\n\r\n") {
                s1.read_exact(&mut b).unwrap();
                req1.push(b[0]);
            }
            let head1 = String::from_utf8_lossy(&req1);
            assert!(head1.starts_with("POST /info/lfs/objects/batch"));
            let cl: usize = head1
                .lines()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                .unwrap_or(0);
            let mut body1 = vec![0u8; cl];
            s1.read_exact(&mut body1).unwrap();
            let resp_body = serde_json::to_vec(&json!({
                "objects": [{
                    "oid": oid_clone,
                    "size": size,
                    "actions": {"download": {"href": format!("http://{addr}/redirect")}}
                }]
            }))
            .unwrap();
            s1.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                )
                .as_bytes(),
            )
            .unwrap();
            s1.write_all(&resp_body).unwrap();

            // 2. GET /redirect with Range: bytes=10- -> 302 Location: /object
            let (mut s2, _) = server.accept().unwrap();
            s2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut req2 = Vec::new();
            while !req2.ends_with(b"\r\n\r\n") {
                s2.read_exact(&mut b).unwrap();
                req2.push(b[0]);
            }
            let head2 = String::from_utf8_lossy(&req2);
            assert!(head2.starts_with("GET /redirect"));
            assert!(head2.to_ascii_lowercase().contains("range: bytes=10-"));
            s2.write_all(b"HTTP/1.1 302 Found\r\nLocation: /object\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();

            // 3. GET /object with Range: bytes=10- -> 206 Partial Content
            let (mut s3, _) = server.accept().unwrap();
            s3.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut req3 = Vec::new();
            while !req3.ends_with(b"\r\n\r\n") {
                s3.read_exact(&mut b).unwrap();
                req3.push(b[0]);
            }
            let head3 = String::from_utf8_lossy(&req3);
            assert!(head3.starts_with("GET /object"));
            let tail = &payload[10..];
            s3.write_all(
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    tail.len()
                )
                .as_bytes(),
            )
            .unwrap();
            s3.write_all(tail).unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("model.onnx");
        // Seed 10 bytes of .part to exercise resume.
        fs::write(dir.path().join("model.onnx.part"), &payload[..10]).unwrap();
        let http = lfs_agent();
        let out = download_from_export_or_lfs(
            &http,
            &oid,
            size,
            None,
            &dest,
            &[endpoint.as_str()],
            false,
            &mut || Ok(()),
            &mut |_, _| {},
        )
        .unwrap();
        worker.join().unwrap();
        assert_eq!(out, dest);
        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert!(!dir.path().join("model.onnx.part").exists());
    }

    #[test]
    fn lfs_resolve_follows_post_redirects_and_rejects_https_downgrade() {
        use std::{net::TcpListener, thread};
        // Non-HTTPS downgrade must always be rejected when require_https is enabled.
        assert!(resolve_redirect(
            "https://gitlab.com/commaai/openpilot-lfs.git/info/lfs/objects/batch",
            "http://gitlab.com/moved/objects/batch",
            true
        )
        .is_err());
        assert_eq!(
            resolve_redirect(
                "https://gitlab.com/commaai/openpilot-lfs.git/info/lfs/objects/batch",
                "//cdn.example.com/objects/batch",
                true
            )
            .unwrap(),
            "https://cdn.example.com/objects/batch"
        );

        let oid = "a".repeat(64);
        let size = 1234u64;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let endpoint = format!("http://{addr}/old/lfs");
        let oid_clone = oid.clone();

        let worker = thread::spawn(move || {
            let read_req = |stream: &mut std::net::TcpStream| -> (String, Vec<u8>) {
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut head = Vec::new();
                let mut b = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut b).unwrap();
                    head.push(b[0]);
                }
                let head_str = String::from_utf8_lossy(&head).into_owned();
                let cl: usize = head_str
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; cl];
                if cl > 0 {
                    stream.read_exact(&mut body).unwrap();
                }
                (head_str, body)
            };

            // 1. POST /old/lfs/objects/batch -> 307 to /new/lfs/objects/batch (preserves POST + body)
            let (mut s1, _) = server.accept().unwrap();
            let (h1, b1) = read_req(&mut s1);
            assert!(h1.starts_with("POST /old/lfs/objects/batch"));
            assert!(!b1.is_empty());
            s1.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /new/lfs/objects/batch\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();

            // 2. POST /new/lfs/objects/batch -> 302 to /final/batch (switches to GET per RFC 9110 / urllib)
            let (mut s2, _) = server.accept().unwrap();
            let (h2, b2) = read_req(&mut s2);
            assert!(h2.starts_with("POST /new/lfs/objects/batch"));
            assert_eq!(b2, b1);
            s2.write_all(b"HTTP/1.1 302 Found\r\nLocation: /final/batch\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();

            // 3. GET /final/batch -> 200 JSON with download href
            let (mut s3, _) = server.accept().unwrap();
            let (h3, b3) = read_req(&mut s3);
            assert!(h3.starts_with("GET /final/batch"));
            assert!(b3.is_empty());
            let resp = serde_json::to_vec(&json!({
                "objects": [{
                    "oid": oid_clone,
                    "size": size,
                    "actions": {"download": {"href": format!("http://{addr}/blob.onnx")}}
                }]
            }))
            .unwrap();
            s3.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.len()
                )
                .as_bytes(),
            )
            .unwrap();
            s3.write_all(&resp).unwrap();
        });

        let http = lfs_agent();
        assert_eq!(
            lfs_resolve(&http, &endpoint, &oid, size, false),
            Some(format!("http://{addr}/blob.onnx"))
        );
        // With require_https = true, an HTTP endpoint is rejected before connecting.
        assert_eq!(lfs_resolve(&http, &endpoint, &oid, size, true), None);
        worker.join().unwrap();
    }
}
