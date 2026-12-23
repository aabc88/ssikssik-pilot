use super::{Failure, Service, State, Status, GIT_TIMEOUT, STATUS_TIMEOUT};
use std::{collections::HashSet, fs::File, sync::Arc, time::Duration};
use tokio::sync::watch;

pub(super) struct Context<'a> {
    pub service: &'a Service,
    // None only for read-only Git queries the original also ran outside the repository lock.
    pub lock: Option<Arc<File>>,
    pub stopped: watch::Receiver<bool>,
}

struct Tracking {
    remote: String,
    branch: String,
    upstream: String,
}

impl Context<'_> {
    pub(super) async fn git(
        &self,
        args: &[&str],
        timeout: Duration,
    ) -> Result<(i32, String), Failure> {
        match super::commands::run(self, args, timeout).await {
            Ok(output) => Ok(output),
            Err(Failure::Cancelled) => Err(Failure::Cancelled),
            Err(error) => Ok((1, error.to_string())),
        }
    }

    pub(super) async fn text(&self, args: &[&str]) -> Result<String, Failure> {
        let (code, output) = self.git(args, GIT_TIMEOUT).await?;
        Ok(if code == 0 { output } else { String::new() })
    }

    async fn tracking(&self, branch: &str) -> Result<Tracking, Failure> {
        let mut result = Tracking {
            remote: String::new(),
            branch: String::new(),
            upstream: String::new(),
        };
        if !branch.is_empty() {
            result.remote = self
                .text(&["config", "--get", &format!("branch.{branch}.remote")])
                .await?;
            let output = self
                .text(&["config", "--get-all", &format!("branch.{branch}.merge")])
                .await?;
            let refs: Vec<_> = output.lines().collect();
            let merge_ref = if refs.iter().collect::<HashSet<_>>().len() > 1 {
                format!("refs/heads/{branch}")
            } else {
                refs.first().copied().unwrap_or("").into()
            };
            if !result.remote.is_empty() {
                if let Some(remote_branch) = merge_ref.strip_prefix("refs/heads/") {
                    result.branch = remote_branch.into();
                    result.upstream = format!("{}/{}", result.remote, result.branch);
                }
            }
        }
        if result.upstream.is_empty() {
            result.upstream = self
                .text(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])
                .await?;
            if let Some((remote, branch)) = result.upstream.split_once('/') {
                result.remote = remote.into();
                result.branch = branch.into();
            }
        }
        if result.remote.is_empty() {
            let output = self.text(&["remote"]).await?;
            let remotes: Vec<_> = output.split_whitespace().collect();
            result.remote = if remotes.contains(&"origin") {
                "origin".into()
            } else {
                remotes.first().copied().unwrap_or("").into()
            };
        }
        if !result.remote.is_empty() && result.branch.is_empty() && !branch.is_empty() {
            result.branch = branch.into();
            if result.upstream.is_empty() {
                result.upstream = format!("{}/{}", result.remote, result.branch);
            }
        }
        Ok(result)
    }

    pub async fn read(&self) -> Result<Status, Failure> {
        let (code, inside) = self
            .git(&["rev-parse", "--is-inside-work-tree"], GIT_TIMEOUT)
            .await?;
        if code != 0 || inside.to_lowercase() != "true" {
            return Status::error("not a git repository", (self.service.now)());
        }
        let head = self.text(&["rev-parse", "HEAD"]).await?;
        let mut branch = self.text(&["branch", "--show-current"]).await?;
        if branch.is_empty() {
            branch = self.text(&["rev-parse", "--short", "HEAD"]).await?;
        }
        let tracking = self.tracking(&branch).await?;
        let mut status = Status::error("", (self.service.now)())?;
        status.branch = branch;
        status.head = Some(head.clone());
        status.upstream = tracking.upstream;
        status.remote = Some(tracking.remote.clone());
        status.remote_branch = Some(tracking.branch.clone());
        if status.upstream.is_empty() || tracking.remote.is_empty() || tracking.branch.is_empty() {
            status.state = State::NoUpstream;
            status.error = "no upstream branch".into();
            return Ok(status);
        }
        if head.is_empty() {
            status.error = "failed to read git HEAD".into();
            return Ok(status);
        }
        let reference = format!("refs/heads/{}", tracking.branch);
        let (code, output) = self
            .git(
                &[
                    "ls-remote",
                    "--exit-code",
                    "--heads",
                    "--",
                    &tracking.remote,
                    &reference,
                ],
                STATUS_TIMEOUT,
            )
            .await?;
        if code == 125 {
            status.state = State::Onroad;
            status.error = output;
            return Ok(status);
        }
        // Git can also emit warnings on the merged stderr pipe. Accept only an
        // exact ref and a full object id. Never fall back to stale tracking refs.
        let mut tips = output.lines().filter_map(|line| {
            let (sha, name) = line.split_once('\t')?;
            (name == reference
                && sha.len() == head.len()
                && matches!(sha.len(), 40 | 64)
                && sha.bytes().all(|c| c.is_ascii_hexdigit()))
            .then_some(sha)
        });
        let (0, Some(target), None) = (code, tips.next(), tips.next()) else {
            status.state = State::FetchError;
            status.error = if code == 124
                && self
                    .text(&["remote", "get-url", "--", &tracking.remote])
                    .await?
                    .to_ascii_lowercase()
                    .starts_with("https://github.com/")
            {
                // The transfer watchdog drops the host from its timeout message.
                "Connection to github.com timed out".into()
            } else if code != 0 && !output.is_empty() {
                output
            } else {
                format!("Remote branch {} not found", status.upstream)
            };
            return Ok(status);
        };
        status.state = State::Ok;
        status.available = true;
        status.target_head = Some(target.into());
        if head != target {
            status.staged_head = self.staged_base(&head, &status.branch, target).await?;
        }
        let base = status.staged_head.as_deref().unwrap_or(&head);
        if base != target && head != target {
            status.download = super::commands::downloaded_base(self, target, base).await?;
        }
        let head = status.comparison_head().unwrap_or(&head);
        if head == target {
            status.counts_known = true;
            return Ok(status);
        }
        // Missing objects and disconnected shallow histories cannot yield
        // meaningful counts. The local-only Git environment forbids lazy fetch.
        if self.text(&["merge-base", head, target]).await?.is_empty() {
            return Ok(status);
        }
        let range = format!("{head}...{target}");
        let (code, counts) = self
            .git(
                &["rev-list", "--left-right", "--count", &range],
                GIT_TIMEOUT,
            )
            .await?;
        let mut counts = counts.split_whitespace().map(str::parse::<u64>);
        if let (0, Some(Ok(ahead)), Some(Ok(behind))) = (code, counts.next(), counts.next()) {
            status.counts_known = true;
            status.ahead = ahead;
            status.behind = behind;
        }
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Repository, Service, State};
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        process::Command,
    };

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn launcher_path() -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap();
        let candidate = dir.join("openpilot-process-child");
        if candidate.is_file() {
            return candidate;
        }
        dir.parent().unwrap().join("openpilot-process-child")
    }

    fn write_stub_installer(repo: &Path, body: &str) {
        let bin = repo.join("rust/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(repo.join("rust/runtime-manifest.json"), b"{}\n").unwrap();
        let path = bin.join("openpilot-runtime-install");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn metadata_checks_do_not_fetch_or_resolve_prebuilt() {
        let launcher = launcher_path();
        assert!(
            launcher.is_file(),
            "build openpilot-process-child before running git_status tests"
        );
        let temp = tempfile::tempdir().unwrap();
        let remote = temp.path().join("remote.git");
        let work = temp.path().join("work");
        let device = temp.path().join("device");

        fs::create_dir_all(&remote).unwrap();
        run_git(&remote, &["init", "--bare", "-b", "ssikssik-rust"]);

        run_git(
            temp.path(),
            &["clone", remote.to_str().unwrap(), work.to_str().unwrap()],
        );
        run_git(&work, &["checkout", "-B", "ssikssik-rust"]);
        run_git(&work, &["config", "user.name", "Test"]);
        run_git(&work, &["config", "user.email", "test@example.com"]);
        run_git(&work, &["config", "commit.gpgsign", "false"]);
        fs::write(work.join("file.txt"), "v1\n").unwrap();
        run_git(&work, &["add", "file.txt"]);
        run_git(&work, &["commit", "-m", "v1"]);
        run_git(&work, &["push", "-u", "origin", "ssikssik-rust"]);
        let c1 = run_git(&work, &["rev-parse", "HEAD"]);

        run_git(
            temp.path(),
            &[
                "clone",
                "-b",
                "ssikssik-rust",
                remote.to_str().unwrap(),
                device.to_str().unwrap(),
            ],
        );

        // Push c2 (prebuilt ready) and c3 (still building).
        fs::write(work.join("file.txt"), "v2\n").unwrap();
        run_git(&work, &["add", "file.txt"]);
        run_git(&work, &["commit", "-m", "v2"]);
        let c2 = run_git(&work, &["rev-parse", "HEAD"]);

        fs::write(work.join("file.txt"), "v3\n").unwrap();
        run_git(&work, &["add", "file.txt"]);
        run_git(&work, &["commit", "-m", "v3"]);
        run_git(&work, &["push", "origin", "ssikssik-rust"]);
        let c3 = run_git(&work, &["rev-parse", "HEAD"]);

        let service = Service::with_clock(
            Repository {
                directory: device.clone(),
                lock: temp.path().join("repo.lock"),
                launcher,
            },
            || 1_700_000_000.0,
        );

        let marker = device.join("installer-called");
        write_stub_installer(&device, &format!("touch '{}'; exit 1", marker.display()));
        let fetch_head = device.join(".git/FETCH_HEAD");
        fs::write(&fetch_head, b"unchanged").unwrap();
        for force in [false, true] {
            let status = service.get(force).await.unwrap();
            assert!(matches!(status.state, State::Ok));
            assert!(status.available);
            assert!(!status.counts_known);
            assert_eq!((status.ahead, status.behind), (0, 0));
            assert_eq!(status.target_head.as_deref(), Some(c3.as_str()));
            assert!(service
                .pending_commits(&status, &0.into())
                .await
                .unwrap()
                .is_empty());
            assert_eq!(run_git(&device, &["rev-parse", "@{u}"]), c1);
            assert_eq!(fs::read(&fetch_head).unwrap(), b"unchanged");
            assert!(!marker.exists());
        }

        // Git Pull publishes an independent checkout before reboot. Its tip
        // may not exist in the running checkout yet.
        let finalized = temp.path().join("safe_staging/finalized");
        fs::create_dir_all(&finalized).unwrap();
        run_git(
            temp.path(),
            &[
                "clone",
                remote.to_str().unwrap(),
                finalized.to_str().unwrap(),
            ],
        );
        let ready = finalized.join(".runtime-update-ready.json");
        let publish =
            |previous: &str, target: &str| {
                fs::write(&ready, serde_json::json!({
                "schema":1, "previous_commit":previous, "target_commit":target, "nonce":"abc123"
            }).to_string()).unwrap();
            };
        publish(&c1, &c3);
        assert!(service.get(true).await.unwrap().staged_head.is_none());
        fs::write(finalized.join(".overlay_consistent"), b"").unwrap();
        let staged = service.get(true).await.unwrap();
        assert_eq!(staged.head.as_ref(), Some(&c1));
        assert_eq!(staged.staged_head.as_ref(), Some(&c3));
        assert!(staged.counts_known);
        assert_eq!(staged.behind, 0);
        assert!(service
            .pending_commits(&staged, &0.into())
            .await
            .unwrap()
            .is_empty());
        assert_eq!(fs::read(&fetch_head).unwrap(), b"unchanged");
        run_git(&finalized, &["checkout", "-B", "ssikssik-rust", &c2]);
        publish(&c1, &c2);
        let unknown = service.get(true).await.unwrap();
        assert!(!unknown.counts_known);
        assert_eq!(unknown.staged_head.as_ref(), Some(&c2));
        assert_eq!(unknown.target_head.as_ref(), Some(&c3));
        run_git(&finalized, &["checkout", "-B", "ssikssik-rust", &c3]);
        fs::remove_file(&ready).unwrap();

        // Once a manual fetch has supplied the objects the preview is local.
        run_git(&device, &["fetch", "origin"]);
        let status = service.get(true).await.unwrap();
        assert!(status.counts_known);
        assert_eq!(status.behind, 2);
        let commits = service.pending_commits(&status, &0.into()).await.unwrap();
        assert_eq!(commits.len(), 2);
        assert!(c2.starts_with(&commits[1].hash));
        assert!(!marker.exists());

        fs::write(&ready, b"{").unwrap();
        assert_eq!(service.get(true).await.unwrap().behind, 2);
        publish(&c2, &c3);
        assert_eq!(service.get(true).await.unwrap().behind, 2);
        publish(&c1, &c3);
        run_git(&finalized, &["checkout", "-b", "other"]);
        assert_eq!(service.get(true).await.unwrap().behind, 2);
        run_git(&finalized, &["checkout", "-B", "ssikssik-rust", &c2]);
        assert_eq!(service.get(true).await.unwrap().behind, 2);
        publish(&c1, &c2);
        let newer = service.get(true).await.unwrap();
        assert_eq!(newer.behind, 1);
        let commits = service.pending_commits(&newer, &0.into()).await.unwrap();
        assert_eq!(commits.len(), 1);
        assert!(c3.starts_with(&commits[0].hash));
        fs::remove_file(&ready).unwrap();

        // A shallow boundary makes even locally present tips incomparable.
        fs::write(device.join(".git/shallow"), format!("{c3}\n")).unwrap();
        assert!(!service.get(true).await.unwrap().counts_known);
        run_git(
            &device,
            &["remote", "set-url", "origin", "/missing-local-remote"],
        );
        let status = service.get(true).await.unwrap();
        assert!(matches!(status.state, State::FetchError));
        assert!(!status.available);
        assert!(status.target_head.is_none());
        run_git(
            &device,
            &["remote", "set-url", "origin", remote.to_str().unwrap()],
        );
        assert!(matches!(
            service.get(true).await.unwrap().state,
            State::FetchError
        ));

        // Retry goes back to the restored remote immediately, without fetching objects.
        let store = crate::git_state::Store::new(temp.path().to_path_buf());
        let request = hyper::Request::get("/api/tools/git_status?preview=1&offset=0&retry=1")
            .body(())
            .unwrap();
        let response = crate::tools_git_status::handle(&request, &service, &store).await;
        assert_eq!(response.status(), hyper::StatusCode::OK);
        let recovered = service.get(false).await.unwrap();
        assert!(matches!(recovered.state, State::Ok));
        assert_eq!(recovered.target_head.as_deref(), Some(c3.as_str()));
        assert_eq!(recovered.retry_at, None);

        // A network transition must also bypass a cached failure without a browser.
        fs::write(&fetch_head, b"unchanged").unwrap();
        run_git(
            &device,
            &["remote", "set-url", "origin", "/missing-local-remote"],
        );
        assert!(matches!(
            service.get(true).await.unwrap().state,
            State::FetchError
        ));
        run_git(
            &device,
            &["remote", "set-url", "origin", remote.to_str().unwrap()],
        );
        let now = std::time::Instant::now();
        let mut schedule =
            super::super::reconnect::Schedule::new(now, std::time::Duration::from_secs(60), None);
        let check = schedule
            .check(now, Some("192.0.2.2".parse().unwrap()), false)
            .unwrap();
        let recovered = service.get_with_completion(check, None).await.unwrap();
        assert!(matches!(recovered.state, State::Ok));
        assert_eq!(recovered.target_head.as_deref(), Some(c3.as_str()));
        assert_eq!(recovered.retry_at, None);
        assert_eq!(fs::read(&fetch_head).unwrap(), b"unchanged");
        assert!(!marker.exists());
    }
}
