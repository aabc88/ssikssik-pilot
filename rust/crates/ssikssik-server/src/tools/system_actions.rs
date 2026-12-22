use super::{
    context::{Context, Reply},
    policy::Action,
    runner::{Command, Failure},
};
use crate::{Error, Value};
use std::{fs, time::Duration};

pub(super) async fn run(context: &Context, action: Action) -> Result<Reply, Failure> {
    match action {
        Action::CaptureTmux | Action::SendTmux => {
            let send = action == Action::SendTmux;
            context.progress(if send { "send tmux" } else { "capture tmux" }, 0, 1)?;
            // Do not overwrite the onroad or exception log while a transfer is pending.
            let temp = if send {
                Some(tempfile::tempdir().map_err(Error::from)?)
            } else {
                None
            };
            let path = match &temp {
                Some(dir) => dir.path().join("tmux.log"),
                None => {
                    let path = context.config.paths.tmux_log.clone();
                    let target = path.clone();
                    let removed = tokio::task::spawn_blocking(move || fs::remove_file(target))
                        .await
                        .map_err(|error| Error::Source(error.to_string()))?;
                    match removed {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Ok(capture_failure(
                                crate::state::io_error(error, &path).to_string(),
                            ))
                        }
                    }
                    path
                }
            };
            let argv = [
                "tmux".into(),
                "capture-pane".into(),
                "-pq".into(),
                "-S-1000".into(),
            ];
            let output = context
                .runner
                .raw_capture(Command {
                    argv: &argv,
                    cwd: None,
                    timeout: Some(Duration::from_secs(5)),
                })
                .await?;
            if !output.status.success() || output.stdout.iter().all(u8::is_ascii_whitespace) {
                return Ok(capture_failure(
                    String::from_utf8_lossy(&output.stderr).trim().into(),
                ));
            }
            let stdout = output.stdout;
            let target = path.clone();
            let repo = context.config.paths.repository.clone();
            tokio::task::spawn_blocking(move || -> Result<(), Error> {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|error| crate::state::io_error(error, parent))?;
                }
                fs::write(&target, &stdout)
                    .map_err(|error| crate::state::io_error(error, &target))?;
                super::egpu_diagnostics::append_report(&target, &repo);
                Ok(())
            })
            .await
            .map_err(|error| Error::Source(error.to_string()))??;
            if let Some(directory) = temp {
                let params = context.config.params.clone();
                return tokio::task::spawn_blocking(move || {
                    let params = crate::system::fresh::reopen(params.as_ref())?
                        .ok_or_else(|| Error::Source("Params unavailable".into()))?;
                    let payload = openpilot_web_upload::tmux_payload("tmux_send", |key| {
                        params
                            .get(key)
                            .ok()
                            .flatten()
                            .map(|raw| String::from_utf8_lossy(&raw).into_owned())
                            .unwrap_or_default()
                    });
                    let uploaded = openpilot_web_upload::post_tmux_to_nas(
                        &payload,
                        &directory.path().join("tmux.log"),
                        None,
                    );
                    Ok(tmux_result(uploaded))
                })
                .await
                .map_err(|error| Error::Source(error.to_string()))?;
            }
            Ok(Reply::ok(Value::object([
                ("ok", Value::Bool(true)),
                ("out", Value::text("tmux log captured")),
                ("file", Value::text("/download/tmux.log")),
            ])))
        }
        Action::Calibration => {
            let result = super::files::calibration(context)?;
            if context.streaming() {
                if let Some(id) = &context.id {
                    context.jobs.finish(id, true, result.value.clone())?;
                }
                let mut stopped = context.runner.stopped.clone();
                tokio::select! {_=tokio::time::sleep(std::time::Duration::from_secs(1))=>{},_=stopped.changed()=>return Err(Failure::Cancelled)}
                crate::system::actions::spawn_reboot(0.0)?;
            } else {
                crate::system::actions::spawn_reboot(1.0)?;
            }
            Ok(result)
        }
        Action::Reboot => {
            context.progress("request reboot", 1, 1)?;
            crate::system::actions::spawn_reboot(0.0)?;
            Ok(Reply::ok(Value::object([
                ("ok", Value::Bool(true)),
                ("out", Value::text("reboot requested")),
            ])))
        }
        Action::Rebuild => {
            let result = context.stage_update("HEAD", None, false, false).await?;
            if result.code != 0 {
                return context.result(result, None);
            }
            // Package repair completed in staging; normal reboot activates it.
            crate::system::actions::spawn_reboot(0.0)?;
            Ok(Reply::ok(Value::object([
                ("ok", Value::Bool(true)),
                ("staged", Value::Bool(true)),
                ("rebooting", Value::Bool(true)),
                (
                    "out",
                    Value::text("Verified native package repair staged; reboot requested"),
                ),
            ])))
        }
        _ => Err(Error::Source("unexpected Tools system action".into()).into()),
    }
}
fn capture_failure(output: String) -> Reply {
    Reply::ok(Value::object([
        ("ok", Value::Bool(false)),
        ("error", Value::text("tmux capture failed")),
        ("error_code", Value::text("TMUX_CAPTURE_FAIL")),
        ("out", Value::text(&output)),
    ]))
}

fn tmux_result(result: Result<(), openpilot_web_upload::Error>) -> Reply {
    match result {
        Ok(()) => Reply::ok(Value::object([
            ("ok", Value::Bool(true)),
            ("out", Value::text("NAS에 tmux 로그를 전송했습니다.")),
        ])),
        Err(_) => Reply::ok(Value::object([
            ("ok", Value::Bool(false)),
            (
                "error",
                Value::text("NAS에서 tmux 로그 수신을 확인하지 못했습니다."),
            ),
            ("error_code", Value::text("TMUX_UPLOAD_FAILED")),
        ])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_tmux_requires_nas_acknowledgement() {
        let failed = tmux_result(Err(openpilot_web_upload::Error::MissingSession));
        assert_eq!(failed.value.get("ok"), &Value::Bool(false));
        assert!(failed.value.get("error_code").text_eq("TMUX_UPLOAD_FAILED"));
        assert_eq!(tmux_result(Ok(())).value.get("ok"), &Value::Bool(true));
    }
}
