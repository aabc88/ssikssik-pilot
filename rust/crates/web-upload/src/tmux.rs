//! A tmux snapshot is complete only after the configured NAS acknowledges it.
use crate::{
    create_session, tmux_target, Error, Fields, Response, SessionMode, Target, TmuxUpload, Value,
    DEFAULT_WEB_UPLOAD_URL,
};
use std::path::Path;

pub fn tmux_payload(why: &str, read: impl Fn(&str) -> String) -> Fields {
    let mut payload = Fields::new();
    payload.insert("tmux_why".into(), Value::Text(why.into()));
    for (field, key) in [
        ("car_name", "CarName"),
        ("git_branch", "GitBranch"),
        ("github_id", "GithubUsername"),
        ("git_remote", "GitRemote"),
        ("git_commit", "GitCommit"),
        ("git_commit_date", "GitCommitDate"),
        ("dongle_id", "DongleId"),
        ("device_serial", "HardwareSerial"),
    ] {
        payload.insert(field.into(), Value::Text(read(key)));
    }
    payload
}

fn nas_target(
    payload: &Fields,
    issue: impl FnOnce(&str, &Fields, SessionMode) -> Result<String, Error>,
) -> Result<Target, Error> {
    let token = issue(DEFAULT_WEB_UPLOAD_URL, payload, SessionMode::Sync)?;
    tmux_target(&token)
}

fn accepted(response: &Response) -> bool {
    (200..300).contains(&response.status)
        && serde_json::from_slice::<serde_json::Value>(&response.body)
            .is_ok_and(|body| body["ok"] == true)
}

pub fn post_tmux_to_nas(
    payload: &Fields,
    tmux_path: &Path,
    settings_path: Option<&Path>,
) -> Result<(), Error> {
    let target = nas_target(payload, create_session)?;
    let response = TmuxUpload {
        target: &target,
        payload,
        tmux_path,
        settings_path,
    }
    .post()?;
    if !accepted(&response) {
        return Err(Error::Source(format!(
            "invalid NAS tmux receipt (HTTP {})",
            response.status
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_diagnostics_get_a_new_session_and_post_to_the_same_nas() {
        for reason in [
            "onroad",
            "tmux_send",
            "exception",
            "spi_error",
            "can_error",
            "egpu_error",
            "log",
        ] {
            let payload = tmux_payload(reason, |key| key.to_owned());
            assert_eq!(payload["tmux_why"], Value::Text(reason.into()));
            assert_eq!(
                payload["device_serial"],
                Value::Text("HardwareSerial".into())
            );
            let target = nas_target(&payload, |base, metadata, mode| {
                assert_eq!(base, "https://logs.ssikssik.synology.me");
                assert!(matches!(mode, SessionMode::Sync));
                assert_eq!(metadata, &payload);
                Ok("temporary-session".into())
            })
            .unwrap();
            assert_eq!(
                target.url,
                "https://logs.ssikssik.synology.me/api/v1/tmux/upload"
            );
            assert_eq!(target.headers["Authorization"], "Bearer temporary-session");
        }
    }

    #[test]
    fn a_missing_session_cannot_fall_back_to_a_different_destination() {
        let payload = Fields::new();
        assert!(nas_target(&payload, |_, _, _| Ok(" ".into())).is_err());
        assert!(nas_target(&payload, |_, _, _| Err(Error::MissingSession)).is_err());
    }

    #[test]
    fn only_a_positive_nas_receipt_completes_the_request() {
        for (status, body, expected) in [
            (200, r#"{"ok":true,"files":2}"#, true),
            (200, r#"{"ok":false}"#, false),
            (200, "<html>login</html>", false),
            (200, r#"{"ok":1}"#, false),
            (302, r#"{"ok":true}"#, false),
            (503, r#"{"ok":true}"#, false),
        ] {
            assert_eq!(
                accepted(&Response {
                    status,
                    headers: Default::default(),
                    body: body.as_bytes().to_vec(),
                }),
                expected
            );
        }
    }
}
