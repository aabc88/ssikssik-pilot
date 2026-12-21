//! Moving Get writes only to a sibling bare repository. Applying that exact
//! download requires separate consent and atomic prebuilt staging before reboot.
use super::{
    context::{Context, Reply},
    runner::{Command, Completed, Failure},
};
use crate::{git_status, Error, Value};
use std::time::Duration;

const SCRIPT: &str = "scripts/ssikssik_git_download.sh";

fn valid_target(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn road_known(params: &openpilot_params::Params) -> bool {
    git_status::offroad(params) || git_status::onroad(params)
}

pub(super) async fn get(context: &Context) -> Result<Reply, Failure> {
    if !context
        .config
        .params
        .as_ref()
        .is_some_and(git_status::onroad)
    {
        return Ok(Reply::error(
            409,
            "시동 상태가 변경되었습니다. 새로고침 후 다시 시도하세요.",
        ));
    }
    let args = ["nice", "-n", "15", "bash", SCRIPT, "get"].map(str::to_owned);
    let result = context.bounded(&args, 180).await?;
    if result.code != 0 {
        return Ok(Reply::error(409, &result.output));
    }
    let receipt = result
        .output
        .trim()
        .split_once(' ')
        .and_then(|(sha, n)| Some((sha, n.parse::<u64>().ok()?)));
    let Some((sha, count)) = receipt.filter(|(sha, _)| valid_target(sha)) else {
        return Ok(Reply::error(409, "Invalid download result"));
    };
    context.clear_cache()?;
    Ok(Reply::ok(Value::object([
        ("ok", Value::Bool(true)),
        ("downloaded_head", Value::text(sha)),
        ("behind", Value::integer(count)),
        ("reboot_required", Value::Bool(false)),
    ])))
}

async fn run_command(
    context: &Context,
    args: &[&str],
    timeout: u64,
) -> Result<Completed, Failure> {
    let argv = args.iter().copied().map(str::to_owned).collect::<Vec<_>>();
    context
        .runner
        .job(
            Command {
                argv: &argv,
                cwd: Some(&context.config.paths.repository),
                timeout: Some(Duration::from_secs(timeout)),
            },
            None,
        )
        .await
}

pub(super) async fn apply(context: &Context, body: &Value) -> Result<Reply, Failure> {
    let Some(params) = context.config.params.as_ref().filter(|p| road_known(p)) else {
        return Ok(Reply::error(409, super::download::ROAD_STATE_REQUIRED));
    };
    let target = body.get("target").string().unwrap_or_default();
    let root = &context.config.paths.repository;
    if !valid_target(&target) || !git_status::is_prebuilt_runtime_repo(root) {
        return Ok(Reply::error(409, "Invalid download or runtime"));
    }
    let imported = run_command(context, &["bash", SCRIPT, "import", &target], 60).await?;
    if imported.code != 0 {
        return Ok(Reply::error(409, &imported.output));
    }
    let installer = root.join("rust/bin/openpilot-runtime-install");
    let installer = installer.to_string_lossy();
    let root = root.to_string_lossy();
    let check = run_command(
        context,
        &[
            &installer,
            "--resolve-prebuilt",
            "--root",
            &root,
            "--base",
            "HEAD",
            "--target",
            &target,
        ],
        30,
    )
    .await?;
    match git_status::parse_prebuilt_resolution(check.code, &check.output) {
        Ok(Some(ready)) if ready == target => (),
        Ok(_) => {
            return Ok(Reply::error(
                409,
                "이 버전의 사전빌드가 아직 준비되지 않았습니다.",
            ))
        }
        Err(error) => return Ok(Reply::error(409, &error)),
    }
    let stage = run_command(
        context,
        &[
            &installer,
            "--stage-update",
            "--root",
            &root,
            "--target",
            &target,
            "--ff-only",
        ],
        900,
    )
    .await?;
    if stage.code != 0 {
        return Ok(Reply::error(409, &stage.output));
    }
    context.clear_cache()?;
    context.record_staged_update()?;
    params
        .put_bool("DoReboot", true)
        .map_err(|e| Error::Source(e.to_string()))?;
    Ok(Reply::ok(Value::object([
        ("ok", Value::Bool(true)),
        ("out", Value::text("reboot requested")),
    ])))
}
