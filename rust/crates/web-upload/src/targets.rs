use crate::{
    compatibility::{or_empty, strip, truncate},
    Error, Fields, Value,
};
use std::collections::BTreeMap;

/// ssikssik-pilot's receiver (tools/ssikssik_upload_server). Logs from devices
/// running this port must not land on legacy or original-project servers.
pub const DEFAULT_WEB_UPLOAD_URL: &str = "https://logs.ssikssik.synology.me";
#[derive(Debug, serde::Serialize)]
pub struct Target {
    pub url: String,
    pub headers: BTreeMap<String, String>,
}

pub fn normalize_base_url(value: &str, default: &str) -> Result<String, Error> {
    let mut value = strip(value).trim_end_matches('/');
    if value.is_empty() {
        value = strip(default).trim_end_matches('/');
    }
    if !value.is_empty() && !value.starts_with("http://") && !value.starts_with("https://") {
        return Err(Error::InvalidBaseUrl);
    }
    Ok(value.into())
}
pub fn api_url(base: &str, parts: &[&str]) -> Result<String, Error> {
    let base = normalize_base_url(base, "")?;
    if base.is_empty() {
        return Err(Error::MissingBaseUrl);
    }
    let mut quoted = Vec::with_capacity(parts.len());
    for part in parts {
        let mut output = String::new();
        for byte in part.bytes() {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                output.push(char::from(byte));
            } else {
                use std::fmt::Write;
                write!(output, "%{byte:02X}")?;
            }
        }
        quoted.push(output);
    }
    Ok(format!("{base}/api/v1/{}", quoted.join("/")))
}
pub fn tmux_target(session_token: &str) -> Result<Target, Error> {
    let token = strip(session_token);
    if token.is_empty() {
        return Err(Error::MissingToken);
    }
    Ok(Target {
        url: api_url(DEFAULT_WEB_UPLOAD_URL, &["tmux", "upload"])?,
        headers: BTreeMap::from([("Authorization".into(), format!("Bearer {token}"))]),
    })
}

pub fn device_id(metadata: &Fields) -> Result<String, Error> {
    for key in [
        "dongleId",
        "dongle_id",
        "deviceId",
        "device_id",
        "serial",
        "device_serial",
    ] {
        let value = or_empty(metadata.get(key))?;
        let value = strip(&value);
        if !value.is_empty() && !["unknown", "none"].contains(&value.to_lowercase().as_str()) {
            return Ok(value.into());
        }
    }
    Ok("unknown".into())
}
pub fn session_payload(metadata: &Fields, purpose: &str) -> Result<Fields, Error> {
    let mut output = metadata
        .iter()
        .filter(|(key, _)| key.as_str() != "archiveTag")
        .map(|(key, value)| {
            Ok((
                key.clone(),
                Value::Text(truncate(&or_empty(Some(value))?, 160)),
            ))
        })
        .collect::<Result<Fields, Error>>()?;
    output.insert("deviceId".into(), Value::Text(device_id(metadata)?));
    output.insert("purpose".into(), Value::Text(purpose.into()));
    Ok(output)
}

pub(crate) fn session_payload_with_tag(
    metadata: &Fields,
    purpose: &str,
    base_url: &str,
    tag_for: impl FnOnce(&str) -> Option<String>,
) -> Result<Fields, Error> {
    let mut output = session_payload(metadata, purpose)?;
    if base_url == DEFAULT_WEB_UPLOAD_URL {
        if let Some(tag) = tag_for(base_url).filter(|tag| !tag.is_empty()) {
            output.insert("archiveTag".into(), Value::Text(tag));
        }
    }
    Ok(output)
}

pub fn session_payload_for(
    metadata: &Fields,
    purpose: &str,
    base_url: &str,
) -> Result<Fields, Error> {
    session_payload_with_tag(metadata, purpose, base_url, crate::archive::tag_for)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;

    fn fields(pairs: &[(&str, &str)]) -> Fields {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::Text((*v).to_owned())))
            .collect()
    }

    #[test]
    fn normalize_base_url_trims_slashes_applies_default_and_validates_scheme() {
        assert_eq!(
            normalize_base_url("  https://upload.example///  ", "").unwrap(),
            "https://upload.example"
        );
        assert_eq!(
            normalize_base_url("   ", "https://logs.ssikssik.synology.me/").unwrap(),
            DEFAULT_WEB_UPLOAD_URL
        );
        assert_eq!(normalize_base_url("", "").unwrap(), "");
        assert!(matches!(
            normalize_base_url("ftp://upload.example", ""),
            Err(Error::InvalidBaseUrl)
        ));
        assert!(matches!(
            normalize_base_url("upload.example", ""),
            Err(Error::InvalidBaseUrl)
        ));
    }

    #[test]
    fn tmux_only_uses_a_session_for_the_fixed_nas() {
        assert!(tmux_target("  ").is_err());
        let target = tmux_target("session-token").unwrap();
        assert_eq!(
            target.url,
            "https://logs.ssikssik.synology.me/api/v1/tmux/upload"
        );
        assert_eq!(
            target.headers.get("Authorization").map(String::as_str),
            Some("Bearer session-token")
        );
    }

    #[test]
    fn api_url_quotes_every_path_component_and_rejects_empty_base() {
        assert_eq!(
            api_url(
                "https://upload.example/",
                &["upload", "car name/id", "route|0", "qlog.zst"],
            )
            .unwrap(),
            "https://upload.example/api/v1/upload/car%20name%2Fid/route%7C0/qlog.zst"
        );
        assert!(matches!(
            api_url("", &["session"]),
            Err(Error::MissingBaseUrl)
        ));
    }

    #[test]
    fn archive_tag_is_local_and_only_for_default_nas() {
        let long_note = "a".repeat(200);
        let metadata = fields(&[
            ("archiveTag", "supplied-by-caller"),
            ("dongleId", "fixture-test"),
            ("note", &long_note),
        ]);

        let base_payload = session_payload(&metadata, "dashcam").unwrap();
        assert!(!base_payload.contains_key("archiveTag"));
        assert_eq!(
            base_payload.get("deviceId"),
            Some(&Value::Text("fixture-test".to_owned()))
        );
        assert_eq!(
            base_payload.get("purpose"),
            Some(&Value::Text("dashcam".to_owned()))
        );
        assert_eq!(
            base_payload.get("note"),
            Some(&Value::Text("a".repeat(160)))
        );

        let for_custom =
            session_payload_for(&metadata, "dashcam", "https://other.invalid").unwrap();
        assert!(!for_custom.contains_key("archiveTag"));
        let for_default =
            session_payload_for(&metadata, "dashcam", DEFAULT_WEB_UPLOAD_URL).unwrap();
        assert_ne!(
            for_default.get("archiveTag"),
            Some(&Value::Text("supplied-by-caller".to_owned()))
        );

        let untagged =
            session_payload_with_tag(&metadata, "dashcam", DEFAULT_WEB_UPLOAD_URL, |_| None)
                .unwrap();
        assert!(!untagged.contains_key("archiveTag"));

        let empty_tag =
            session_payload_with_tag(&metadata, "dashcam", DEFAULT_WEB_UPLOAD_URL, |_| {
                Some(String::new())
            })
            .unwrap();
        assert!(!empty_tag.contains_key("archiveTag"));

        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path();
        let boot = config.join("cmdline");
        let marker = config.join("owner.sha256");
        fs::write(&boot, "test androidboot.serialno=test-only debug").unwrap();
        fs::write(&marker, format!("{:x}\n", Sha256::digest(b"test-only"))).unwrap();

        for purpose in ["tmux", "dashcam", "test"] {
            let nas_payload =
                session_payload_with_tag(&metadata, purpose, DEFAULT_WEB_UPLOAD_URL, |base| {
                    crate::archive::session_tag(base, config, &boot)
                })
                .unwrap();
            assert_eq!(
                nas_payload.get("archiveTag"),
                Some(&Value::Text("private-79ea8a91af2613d20cf393dd".to_owned()))
            );
            assert_eq!(
                nas_payload.get("purpose"),
                Some(&Value::Text(purpose.to_owned()))
            );

            for custom_url in [
                "https://other.invalid",
                "https://lunabox.myqnapcloud.com:18443",
                "https://logs.ssikssik.synology.me/",
                "http://127.0.0.1:8080",
            ] {
                let custom_payload =
                    session_payload_with_tag(&metadata, purpose, custom_url, |base| {
                        crate::archive::session_tag(base, config, &boot)
                    })
                    .unwrap();
                assert!(
                    !custom_payload.contains_key("archiveTag"),
                    "custom_url={custom_url} purpose={purpose}"
                );
            }
        }

        fs::write(&boot, "androidboot.serialno=other").unwrap();
        let mismatched =
            session_payload_with_tag(&metadata, "dashcam", DEFAULT_WEB_UPLOAD_URL, |base| {
                crate::archive::session_tag(base, config, &boot)
            })
            .unwrap();
        assert!(!mismatched.contains_key("archiveTag"));

        // Caller metadata is never mutated.
        assert_eq!(
            metadata.get("archiveTag"),
            Some(&Value::Text("supplied-by-caller".to_owned()))
        );
    }
}
