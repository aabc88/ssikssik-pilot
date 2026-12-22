use crate::worker::NAS;
use chrono::{DateTime, FixedOffset, Utc};
use percent_encoding::percent_decode_str;
use serde_json::Value;

fn text<'a>(value: &'a Value, key: &str, default: &'a str) -> &'a str {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
}
pub fn public_url(value: &str) -> String {
    let value = value.trim();
    let Some((scheme, rest)) = value.split_once("://") else {
        return value.into();
    };
    let scheme = scheme.to_ascii_lowercase();
    if !["http", "https"].contains(&scheme.as_str()) {
        return value.into();
    }
    let boundary = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..boundary];
    if authority.is_empty() || (authority.contains('[') != authority.contains(']')) {
        return value.into();
    }
    let tail = &rest[boundary..];
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    let decoded = percent_decode_str(&tail[..path_end]).decode_utf8_lossy();
    let mut quoted = String::new();
    for byte in decoded.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:@-._~|".contains(&byte) {
            quoted.push(char::from(byte));
        } else {
            quoted.push('%');
            quoted.push(char::from(b"0123456789ABCDEF"[usize::from(byte >> 4)]));
            quoted.push(char::from(b"0123456789ABCDEF"[usize::from(byte & 15)]));
        }
    }
    let suffix = &tail[path_end..];
    let (query_part, fragment) = suffix.split_once('#').unwrap_or((suffix, ""));
    let query = query_part.strip_prefix('?').unwrap_or("");
    let mut output = format!("{scheme}://{authority}{quoted}");
    if !query.is_empty() {
        output.push('?');
        output.push_str(query);
    }
    if !fragment.is_empty() {
        output.push('#');
        output.push_str(fragment);
    }
    output
}
fn kst(time: DateTime<Utc>) -> String {
    let zone = FixedOffset::east_opt(9 * 3600).expect("valid KST offset");
    time.with_timezone(&zone)
        .format("%Y-%m-%d %H:%M:%S KST")
        .to_string()
}
pub(crate) fn uploaded_at() -> String {
    kst(Utc::now())
}
pub(crate) fn storage_path(car: &str, device: &str) -> String {
    let invalid = regex::Regex::new(r"[^A-Za-z0-9_. -]+").expect("literal folder pattern");
    let folder = invalid.replace_all(car, "_");
    let folder = folder.trim_matches([' ', '.']);
    let name = if folder.is_empty() {
        "none"
    } else {
        &folder[..folder.len().min(96)]
    };
    format!("logs/routes/{name} {device}/")
}
fn valid_key(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
fn share_url(url: &str) -> bool {
    url.strip_prefix(NAS)
        .and_then(|s| s.strip_prefix("/s/"))
        .is_some_and(valid_key)
}

// A receipt can contain keys for other segments. Discard the raw map even
// if the reply is incomplete, the user did not opt in or a file failed.
pub(crate) fn apply_completion(result: &mut Value, mut completion: Value) {
    let shares = completion
        .as_object_mut()
        .and_then(|body| body.remove("shares"));
    let expires = completion
        .as_object_mut()
        .and_then(|body| body.remove("expiresAt"));
    result["webComplete"] = completion;
    if result["share"] != true || result["webComplete"]["ok"] != true {
        return;
    }
    let Some(Value::Object(shares)) = shares else {
        return;
    };
    let Some(expiry) = expires
        .as_ref()
        .and_then(Value::as_i64)
        // Stay within Python datetime's four-digit years in KST.
        .filter(|&epoch| epoch > Utc::now().timestamp() && epoch < 253_402_268_400)
        .and_then(|epoch| DateTime::from_timestamp(epoch, 0))
    else {
        return;
    };
    let mut linked = false;
    if let Some(items) = result["results"].as_array_mut() {
        for item in items.iter_mut().filter(|item| success(item)) {
            let Some(key) = item["segment"]
                .as_str()
                .and_then(|name| shares.get(name))
                .and_then(Value::as_str)
                .filter(|key| valid_key(key))
            else {
                continue;
            };
            item["shareUrl"] = format!("{NAS}/s/{key}").into();
            linked = true;
        }
    }
    if linked {
        result["shareExpiresAt"] = kst(expiry).into();
    }
}
// Finished jobs can outlive their NAS links. Regenerate the copyable
// report for the returned snapshot without altering the stored job.
pub(crate) fn hide_expired_links(result: &mut Value) {
    let Some(expires) = result.get("shareExpiresAt") else {
        return;
    };
    let current = expires
        .as_str()
        .and_then(|s| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S KST").ok())
        .is_some_and(|date| date.and_utc().timestamp() - 9 * 3600 > Utc::now().timestamp());
    if current && result["share"] == true {
        return;
    }
    if let Some(fields) = result.as_object_mut() {
        fields.remove("shareExpiresAt");
    }
    if let Some(items) = result["results"].as_array_mut() {
        for item in items.iter_mut().filter_map(Value::as_object_mut) {
            item.remove("shareUrl");
        }
    }
    result["shareText"] = share_text(result).into();
}

fn reason_lines(payload: &Value) -> Vec<String> {
    let meta = &payload["meta"];
    let labels = text(meta, "reasonTags", "")
        .split(',')
        .filter_map(|tag| {
            Some(match tag {
                "steer" => "조향",
                "brake" => "감속·제동",
                "accel" => "가속",
                "disengage" => "해제·경고",
                "navdy" => "나브디",
                "screen" => "화면",
                "other" => "기타",
                _ => return None,
            })
        })
        .collect::<Vec<_>>()
        .join(" · ");
    let mut lines = Vec::new();
    if !labels.is_empty() {
        lines.push(labels);
    }
    let note = text(payload, "note", "").trim();
    if !note.is_empty() {
        lines.extend([note.into(), String::new()]);
    }
    let segment = text(meta, "reasonSegment", "");
    if !segment.is_empty() {
        if let Ok(offset) = text(meta, "reasonOffset", "").parse::<u32>() {
            let mut moment = format!("문제 시각 {segment} +{}:{:02}", offset / 60, offset % 60);
            if let Some(time) = text(meta, "reasonEpoch", "")
                .parse::<i64>()
                .ok()
                .and_then(|n| DateTime::from_timestamp(n, 0))
            {
                moment.push_str(&format!(" ({})", kst(time)));
            }
            lines.extend([moment, String::new()]);
        }
    }
    if lines.last().is_some_and(|line| !line.is_empty()) {
        lines.push(String::new());
    }
    lines
}
fn success(item: &Value) -> bool {
    item.get("ok").and_then(Value::as_bool) == Some(true)
}
pub fn message_lines(payload: &Value, maximum: Option<usize>) -> Vec<String> {
    let meta = &payload["meta"];
    let commit = text(meta, "commit", "").trim();
    let commit_text =
        if !(7..=40).contains(&commit.len()) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            "unknown".into()
        } else {
            format!("[{commit}](https://github.com/ssikssik/ssikssik-pilot/commit/{commit})")
        };
    let all = payload
        .get("results")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut sorted: Vec<_> = all.iter().filter(|item| success(item)).collect();
    sorted.extend(all.iter().filter(|item| !success(item)));
    let visible = &sorted[..maximum.unwrap_or(sorted.len()).min(sorted.len())];
    let mut lines = reason_lines(payload);
    lines.extend([
        "# ssikssik pilot Dashcam Upload".into(),
        "### Upload".into(),
        format!("- Time: {}", text(payload, "uploadedAt", "")),
        format!(
            "- Path: `{}`",
            text(payload, "remoteBasePath", "logs/routes/")
        ),
    ]);
    let expires = text(payload, "shareExpiresAt", "");
    if !expires.is_empty() {
        lines.push(format!("- Expires: {expires} (7일)"));
    }
    lines.extend([
        "### Device".into(),
        format!("- Car name: {}", text(meta, "carName", "none")),
        format!("- DongleId: {}", text(meta, "dongleId", "unknown")),
        format!("- Serial: {}", text(meta, "serial", "unknown")),
        format!("- Branch: {}", text(meta, "branch", "unknown")),
        format!(
            "- Commit: {commit_text} ({})",
            text(meta, "commitDate", "unknown")
        ),
    ]);
    lines.push("### Result".into());
    for item in visible {
        let segment = text(item, "segment", "unknown");
        if success(item) {
            let url = text(item, "shareUrl", "");
            let shared = payload["share"] == true;
            lines.push(if shared && share_url(url) {
                format!("- [{segment} OK · Open]({url})")
            } else if shared {
                format!("- {segment} OK · 공유 링크 미발급")
            } else {
                format!("- {segment} OK")
            });
        } else {
            let error = text(item, "error", "").trim();
            lines.push(if error.is_empty() {
                format!("- {segment} FAILED")
            } else {
                format!("- {segment} FAILED: {error}")
            });
        }
    }
    if sorted.len() > visible.len() {
        lines.push(format!("- ... +{} more", sorted.len() - visible.len()));
    }
    if sorted.is_empty() {
        lines.push("- none".into());
    }
    lines
}
pub fn share_text(payload: &Value) -> String {
    message_lines(payload, None).join("\n").trim().into()
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn private_uploads_do_not_turn_storage_paths_into_links() {
        let mut payload = json!({"meta":{"reasonTags":"steer,other","reasonSegment":"test--0","reasonOffset":"65","reasonEpoch":"1700011111"},
            "note":"test note","share":false,"results":[{"ok":true,"segment":"test--0","remotePath":"https://invalid.test/log","shareUrl":"https://invalid.test/s/abc"}]});
        let private = share_text(&payload);
        assert!(private.starts_with("조향 · 기타\ntest note\n\n문제 시각 test--0 +1:05 ("));
        assert!(private.ends_with("- test--0 OK"));
        assert!(!private.contains("https://"));
        payload["share"] = json!(true);
        assert!(share_text(&payload).ends_with("공유 링크 미발급"));
        payload["results"][0]["shareUrl"] = json!(format!("{NAS}/s/{}", "x".repeat(43)));
        assert!(share_text(&payload).contains(" · Open]"));
        payload["share"] = json!(false);
        assert!(!share_text(&payload).contains(" · Open]"));
    }
    #[test]
    fn storage_path_uses_the_nas_folder_name_not_an_access_url() {
        assert_eq!(
            storage_path(" ..Car/한글! ..", "fixture"),
            "logs/routes/Car_ fixture/"
        );
        assert_eq!(storage_path("...", "fixture"), "logs/routes/none fixture/");
    }
}
