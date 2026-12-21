//! Moving Get writes only to a sibling bare repository. Applying that exact
//! download requires separate consent and fresh parked evidence through reboot.
use super::git_parked::{parked_sample, SERVICES};
use super::{
    context::{Context, Reply},
    runner::{Command, Completed, Failure},
};
use crate::{git_status, Error, Value};
use openpilot_messaging::runtime::SubMaster;
use std::time::{Duration, Instant};

const SCRIPT: &str = "scripts/ssikssik_git_download.sh";
const PARK: &str = "P단 정차 및 주행 보조 해제 상태를 확인할 수 없습니다.";

fn valid_target(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

async fn parked(context: &Context) -> bool {
    let Some(params) = &context.config.params else {
        return false;
    };
    if !git_status::onroad(params) {
        return false;
    }
    let sample = tokio::task::spawn_blocking(|| {
        let mut sm = SubMaster::for_runtime(&SERVICES, Default::default()).ok()?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(500) {
            sm.update(Duration::from_millis(50)).ok()?;
            if SERVICES
                .iter()
                .all(|name| sm.state.topic(name).is_ok_and(|s| s.seen))
            {
                let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
                let now = t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64;
                return parked_sample(&sm.state, now);
            }
        }
        None
    })
    .await;
    matches!(sample, Ok(Some(true))) && git_status::onroad(params)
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

// Cancel the installer's entire process group if parking evidence goes away.
async fn parked_command(
    context: &Context,
    args: &[&str],
    timeout: u64,
) -> Result<Completed, Failure> {
    let blocked = || Completed {
        code: 1,
        output: PARK.into(),
        streams: None,
    };
    if !parked(context).await {
        return Ok(blocked());
    }
    let argv = args.iter().copied().map(str::to_owned).collect::<Vec<_>>();
    let job = context.runner.job(
        Command {
            argv: &argv,
            cwd: Some(&context.config.paths.repository),
            timeout: Some(Duration::from_secs(timeout)),
        },
        None,
    );
    tokio::pin!(job);
    loop {
        tokio::select! {
            result = &mut job => return result,
            () = tokio::time::sleep(Duration::from_millis(250)) => {
                if !parked(context).await {
                    return Ok(blocked());
                }
            }
        }
    }
}

pub(super) async fn apply(context: &Context, body: &Value) -> Result<Reply, Failure> {
    let target = body.get("target").string().unwrap_or_default();
    let root = &context.config.paths.repository;
    if !valid_target(&target) || !git_status::is_prebuilt_runtime_repo(root) {
        return Ok(Reply::error(409, "Invalid download or runtime"));
    }
    let imported = parked_command(context, &["bash", SCRIPT, "import", &target], 60).await?;
    if imported.code != 0 {
        return Ok(Reply::error(409, &imported.output));
    }
    let installer = root.join("rust/bin/openpilot-runtime-install");
    let installer = installer.to_string_lossy();
    let root = root.to_string_lossy();
    let check = parked_command(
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
    let stage = parked_command(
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
    if !parked(context).await {
        return Ok(Reply::error(409, PARK));
    }
    let params = context
        .config
        .params
        .as_ref()
        .ok_or_else(|| Error::Source(PARK.into()))?;
    params
        .put_bool("DoReboot", true)
        .map_err(|e| Error::Source(e.to_string()))?;
    Ok(Reply::ok(Value::object([
        ("ok", Value::Bool(true)),
        ("out", Value::text("reboot requested")),
    ])))
}
