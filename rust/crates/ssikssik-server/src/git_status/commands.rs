use super::{read::Context, Failure};
use openpilot_process_supervision::{CapturedChild, CapturedCommand};
use std::{
    io::Read,
    os::{fd::AsFd, unix::process::ExitStatusExt},
    process::ExitStatus,
    time::Duration,
};
use tokio::{
    io::unix::AsyncFd,
    signal::unix::{signal, Signal, SignalKind},
};

struct Group {
    child: CapturedChild,
    pid: rustix::process::Pid,
    completed: bool,
    leader_observed: bool,
}

impl Group {
    fn send(&self, signal: rustix::process::Signal) -> Result<(), Failure> {
        match rustix::process::kill_process_group(self.pid, signal) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
            Err(error) => Err(std::io::Error::from(error).into()),
        }
    }

    async fn wait(&mut self, changed: &mut Signal) -> Result<ExitStatus, Failure> {
        loop {
            if let Some(status) = self.child.process.try_wait()? {
                self.leader_observed = true;
                return Ok(status);
            }
            changed.recv().await;
        }
    }

    async fn stop(
        &mut self,
        changed: &mut Signal,
        pipe: &AsyncFd<std::io::PipeReader>,
        bytes: &mut Vec<u8>,
    ) -> Result<(), Failure> {
        let leader_observed = self.leader_observed;
        self.send(rustix::process::Signal::TERM)?;
        let grace = async {
            if leader_observed {
                self.wait(changed).await?;
            } else {
                tokio::try_join!(self.wait(changed), read(pipe, bytes))?;
            }
            Ok::<_, Failure>(())
        };
        if let Ok(result) = tokio::time::timeout(Duration::from_secs(1), grace).await {
            result?;
        }
        self.send(rustix::process::Signal::KILL)?;
        self.wait(changed).await?;
        self.completed = true;
        Ok(())
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if !self.completed {
            if let Err(error) = self.send(rustix::process::Signal::KILL) {
                eprintln!("Git status command cleanup: {error}");
            }
            if let Err(error) = self.child.process.wait() {
                eprintln!("Git status command reap: {error}");
            }
        }
    }
}

async fn read(pipe: &AsyncFd<std::io::PipeReader>, bytes: &mut Vec<u8>) -> Result<(), Failure> {
    let mut buffer = [0; 16384];
    loop {
        let mut ready = pipe.readable().await?;
        match ready.try_io(|inner| {
            let mut pipe = inner.get_ref();
            pipe.read(&mut buffer)
        }) {
            Ok(Ok(0)) => return Ok(()),
            Ok(Ok(count)) => bytes.extend_from_slice(&buffer[..count]),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => {}
        }
    }
}

pub(super) async fn run(
    context: &Context<'_>,
    args: &[&str],
    timeout: Duration,
) -> Result<(i32, String), Failure> {
    let argv = std::iter::once("git")
        .chain(args.iter().copied())
        .map(Into::into)
        .collect();
    run_program(context, argv, timeout).await
}

pub(super) async fn downloaded_base(
    context: &Context<'_>,
    target: &str,
    base: &str,
) -> Result<Option<(String, bool)>, Failure> {
    let root = &context.service.repository.directory;
    if !root
        .parent()
        .is_some_and(|dir| dir.join(".ssikssik-git-download/ready").is_file())
    {
        return Ok(None);
    }
    let argv = [
        "bash",
        "scripts/ssikssik_git_download.sh",
        "status",
        target,
        base,
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    let output = match run_program(context, argv, super::GIT_TIMEOUT).await {
        Ok((0, output)) => output,
        Err(Failure::Cancelled) => return Err(Failure::Cancelled),
        _ => return Ok(None),
    };
    let Some((selected, tip)) = output.trim().split_once(' ') else {
        return Ok(None);
    };
    let valid = |sha: &str| sha.len() == 40 && sha.bytes().all(|c| c.is_ascii_hexdigit());
    Ok((valid(selected) && valid(tip)).then(|| (selected.to_owned(), tip == target)))
}

pub(super) async fn stage_update(
    context: &Context<'_>,
    target: &str,
    timeout: Duration,
) -> Result<(i32, String), Failure> {
    let root = &context.service.repository.directory;
    let argv = vec![
        root.join("rust/bin/openpilot-runtime-install")
            .into_os_string(),
        "--stage-update".into(),
        "--root".into(),
        root.clone().into_os_string(),
        "--target".into(),
        target.into(),
        "--ff-only".into(),
    ];
    run_program(context, argv, timeout).await
}

pub(super) async fn resolve_prebuilt(
    context: &Context<'_>,
    base: &str,
    target: &str,
    timeout: Duration,
) -> Result<(i32, String), Failure> {
    let root = &context.service.repository.directory;
    let argv = vec![
        root.join("rust/bin/openpilot-runtime-install")
            .into_os_string(),
        "--resolve-prebuilt".into(),
        "--root".into(),
        root.clone().into_os_string(),
        "--base".into(),
        base.into(),
        "--target".into(),
        target.into(),
    ];
    run_program(context, argv, timeout).await
}

pub(super) async fn run_program(
    context: &Context<'_>,
    argv: Vec<std::ffi::OsString>,
    timeout: Duration,
) -> Result<(i32, String), Failure> {
    let mut stopped = context.stopped.clone();
    if *stopped.borrow() {
        return Err(Failure::Cancelled);
    }
    let mut changed = signal(SignalKind::child())?;
    let request = CapturedCommand {
        launcher: context.service.repository.launcher.clone(),
        cwd: context.service.repository.directory.clone(),
        argv,
    };
    let lock = context.lock.clone();
    let mut env = vec![
        ("GIT_NO_LAZY_FETCH".into(), "1".into()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
    ];
    let remote = request
        .argv
        .get(1)
        .is_some_and(|subcommand| subcommand == "ls-remote");
    let road_unknown = || {
        remote
            && context
                .service
                .params
                .as_ref()
                .is_some_and(|params| !super::road_known(params))
    };
    if road_unknown() {
        return Ok((125, "Git checks require offroad".into()));
    }
    if request.argv.first().is_some_and(|program| program == "git") && !remote {
        // This works for Git versions older than GIT_NO_LAZY_FETCH as well.
        env.push(("GIT_ALLOW_PROTOCOL".into(), "".into()));
        // Read a completed manual Get for counts and previews. The active
        // checkout never records this alternate, even on a shallow clone.
        if matches!(
            request.argv.get(1).and_then(|arg| arg.to_str()),
            Some("merge-base" | "rev-list" | "log")
        ) {
            if let Some(parent) = request.cwd.parent() {
                let cache = parent.join(".ssikssik-git-download");
                if cache.join("ready").is_file() {
                    env.push((
                        "GIT_ALTERNATE_OBJECT_DIRECTORIES".into(),
                        cache.join("objects.git/objects").into_os_string(),
                    ));
                }
            }
        }
    }
    let (child, pipe) = tokio::task::spawn_blocking(move || match &lock {
        Some(lock) => request.spawn_session_merged_with_lock(&env, lock.as_fd()),
        None => request.spawn_session_merged_with_env(&env),
    })
    .await??;
    let pid = i32::try_from(child.process.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(|| std::io::Error::other("Git process ID out of range"))?;
    let mut group = Group {
        child,
        pid,
        completed: false,
        leader_observed: false,
    };
    let flags = rustix::fs::fcntl_getfl(&pipe).map_err(std::io::Error::from)?;
    rustix::fs::fcntl_setfl(&pipe, flags | rustix::fs::OFlags::NONBLOCK)
        .map_err(std::io::Error::from)?;
    let pipe = AsyncFd::new(pipe)?;
    let mut bytes = Vec::new();
    let completed = tokio::select! {
        result = tokio::time::timeout(timeout, async {
            let ((), status) = tokio::try_join!(read(&pipe, &mut bytes), group.wait(&mut changed))?;
            Ok::<_, Failure>(status)
        }) => Some(result),
        _ = stopped.changed() => None,
        () = async {
            while !road_unknown() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }, if remote && context.service.params.is_some() => {
            return Ok((125, "Git checks require offroad".into()));
        }
    };
    match completed {
        None => {
            group.stop(&mut changed, &pipe, &mut bytes).await?;
            read(&pipe, &mut bytes).await?;
            Err(Failure::Cancelled)
        }
        Some(Err(_)) => {
            group.stop(&mut changed, &pipe, &mut bytes).await?;
            read(&pipe, &mut bytes).await?;
            Ok((124, "timeout".into()))
        }
        Some(Ok(result)) => {
            let status = result?;
            group.completed = true;
            let code = status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(1));
            let output = String::from_utf8_lossy(&bytes)
                .trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
                .to_owned();
            Ok((code, output))
        }
    }
}
