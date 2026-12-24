//! Prebuilt GitHub Release readiness probes and commit-range resolution.
//!
//! `.github/workflows/rust-runtime-release.yaml` publishes `runtime-release.json`
//! last under tag `runtime-<40-hex-sha>`, so HTTP 200 on that descriptor proves
//! the prebuilt release for `<sha>` is complete.
use crate::{identity, invalid, Result};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const MAX_CANDIDATES: usize = 16;
const RELEASE_BASE: &str =
    "https://github.com/aabc88/ssikssik-pilot/releases/download/runtime-";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    Ready,
    NotFound,
    Error(String),
}

pub trait ProbeRelease {
    fn probe(&self, sha: &str) -> Probe;
}

#[derive(Debug, Default)]
pub struct CurlProbe;

impl ProbeRelease for CurlProbe {
    fn probe(&self, sha: &str) -> Probe {
        if !identity::hex(sha, 40) {
            return Probe::Error(format!("invalid commit SHA for prebuilt probe: {sha}"));
        }
        let url = format!("{RELEASE_BASE}{sha}/runtime-release.json");
        curl_probe_url(&url, true)
    }
}

fn curl_status(url: &str, head: bool, https_only: bool) -> std::result::Result<u16, String> {
    let protocol = if https_only { "=https" } else { "=http,https" };
    let mut cmd = Command::new("curl");
    if head {
        cmd.arg("--head");
    } else {
        cmd.args(["--range", "0-0", "--max-filesize", "65536"]);
    }
    let output = cmd
        .args([
            "--location",
            "--silent",
            "--show-error",
            "--proto",
            protocol,
            "--proto-redir",
            protocol,
            "--connect-timeout",
            "8",
            "--max-time",
            "12",
            "--output",
            "/dev/null",
            "--write-out",
            "%{http_code}",
            url,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("prebuilt probe failed to start curl: {error}"))?;
    let code = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u16>()
        .unwrap_or(0);
    if !output.status.success() && code == 0 {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("prebuilt probe curl failed: {}", output.status)
        } else {
            format!("prebuilt probe failed: {stderr}")
        });
    }
    if code == 0 {
        return Err("prebuilt probe returned no HTTP status".into());
    }
    Ok(code)
}

fn curl_probe_url(url: &str, https_only: bool) -> Probe {
    match curl_status(url, true, https_only) {
        Ok(200) => Probe::Ready,
        Ok(404) => Probe::NotFound,
        // Some CDN presigned URLs reject HEAD; confirm with a 1-byte ranged GET.
        Ok(403 | 405) => match curl_status(url, false, https_only) {
            Ok(200 | 206) => Probe::Ready,
            Ok(404) => Probe::NotFound,
            Ok(code) => Probe::Error(format!("prebuilt probe HTTP {code} for {url}")),
            Err(message) => Probe::Error(message),
        },
        Ok(code) => Probe::Error(format!("prebuilt probe HTTP {code} for {url}")),
        Err(message) => Probe::Error(message),
    }
}

/// Check whether a single exact commit has a published prebuilt release.
pub fn check_commit(sha: &str, probe: &impl ProbeRelease) -> Result<bool> {
    if !identity::hex(sha, 40) {
        return Err(invalid(format!("expected 40-hex commit SHA, got: {sha}")));
    }
    match probe.probe(sha) {
        Probe::Ready => Ok(true),
        Probe::NotFound => Ok(false),
        Probe::Error(message) => Err(invalid(message)),
    }
}

/// Return the newest candidate (ordered newest-first) with a published prebuilt release.
pub fn resolve_latest(candidates: &[String], probe: &impl ProbeRelease) -> Result<Option<String>> {
    for sha in candidates.iter().take(MAX_CANDIDATES) {
        match probe.probe(sha) {
            Probe::Ready => return Ok(Some(sha.clone())),
            Probe::NotFound => continue,
            Probe::Error(message) => return Err(invalid(message)),
        }
    }
    Ok(None)
}

#[derive(Debug)]
pub struct ResolveOptions {
    pub root: PathBuf,
    pub target: String,
    pub base: Option<String>,
}

impl ResolveOptions {
    pub fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Self> {
        let mut root = None;
        let mut target = None;
        let mut base = None;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--root") if root.is_none() => {
                    root = Some(PathBuf::from(
                        args.next()
                            .ok_or_else(|| invalid("--root requires a value"))?,
                    ));
                }
                Some("--target") if target.is_none() => {
                    target = Some(
                        args.next()
                            .ok_or_else(|| invalid("--target requires a value"))?
                            .to_str()
                            .ok_or_else(|| invalid("non-UTF8 --target"))?
                            .to_owned(),
                    );
                }
                Some("--base") if base.is_none() => {
                    base = Some(
                        args.next()
                            .ok_or_else(|| invalid("--base requires a value"))?
                            .to_str()
                            .ok_or_else(|| invalid("non-UTF8 --base"))?
                            .to_owned(),
                    );
                }
                _ => {
                    return Err(invalid(
                        "usage: openpilot-runtime-install --resolve-prebuilt --root ROOT --target REV [--base REV]",
                    ));
                }
            }
        }
        Ok(Self {
            root: root.ok_or_else(|| invalid("--root is required"))?,
            target: target.ok_or_else(|| invalid("--target is required"))?,
            base,
        })
    }
}

fn git_output(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(invalid(if stderr.is_empty() {
            format!("git {} failed: {}", args.join(" "), output.status)
        } else {
            stderr
        }));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Collect up to `MAX_CANDIDATES` first-parent commits (newest-first) reachable
/// from `target` (and strictly newer than `base` when given).
pub fn candidates(root: &Path, base: Option<&str>, target: &str) -> Result<Vec<String>> {
    let target_sha = git_output(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{target}^{{commit}}"),
        ],
    )?
    .trim()
    .to_owned();
    if !identity::hex(&target_sha, 40) {
        return Err(invalid("target is not an exact commit"));
    }
    let range = if let Some(base) = base {
        let base_sha = git_output(
            root,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{base}^{{commit}}"),
            ],
        )?
        .trim()
        .to_owned();
        if !identity::hex(&base_sha, 40) {
            return Err(invalid("base is not an exact commit"));
        }
        if base_sha == target_sha {
            return Ok(Vec::new());
        }
        format!("{base_sha}..{target_sha}")
    } else {
        target_sha
    };
    let max = format!("--max-count={MAX_CANDIDATES}");
    let out = git_output(root, &["rev-list", "--first-parent", &max, &range])?;
    let mut commits = Vec::new();
    for line in out.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if !identity::hex(line, 40) {
            return Err(invalid(format!("unexpected commit from git rev-list: {line}")));
        }
        commits.push(line.to_owned());
    }
    Ok(commits)
}

pub fn resolve(options: &ResolveOptions, probe: &impl ProbeRelease) -> Result<Option<String>> {
    let commits = candidates(&options.root, options.base.as_deref(), &options.target)?;
    resolve_latest(&commits, probe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashMap,
        io::{Read, Write},
        net::TcpListener,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
        thread,
    };

    struct MapProbe {
        responses: HashMap<String, Probe>,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl MapProbe {
        fn new(items: impl IntoIterator<Item = (String, Probe)>) -> Self {
            Self {
                responses: items.into_iter().collect(),
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl ProbeRelease for MapProbe {
        fn probe(&self, sha: &str) -> Probe {
            self.calls.lock().unwrap().push(sha.to_owned());
            self.responses
                .get(sha)
                .cloned()
                .unwrap_or(Probe::NotFound)
        }
    }

    fn sha(ch: char) -> String {
        std::iter::repeat_n(ch, 40).collect()
    }

    #[test]
    fn resolve_latest_picks_newest_ready_and_propagates_errors() {
        let c1 = sha('1');
        let c2 = sha('2');
        let c3 = sha('3');

        // Tip building (404), previous commit ready -> selects c2 and stops before c1.
        let probe = MapProbe::new([(c3.clone(), Probe::NotFound), (c2.clone(), Probe::Ready)]);
        assert_eq!(
            resolve_latest(&[c3.clone(), c2.clone(), c1.clone()], &probe).unwrap(),
            Some(c2.clone())
        );
        assert_eq!(*probe.calls.lock().unwrap(), vec![c3.clone(), c2.clone()]);

        // All candidates building -> None.
        let probe = MapProbe::new([]);
        assert_eq!(
            resolve_latest(&[c3.clone(), c2.clone()], &probe).unwrap(),
            None
        );

        // Network/HTTP error on tip -> fails immediately without skipping to older commit.
        let probe = MapProbe::new([
            (c3.clone(), Probe::Error("timeout".into())),
            (c2.clone(), Probe::Ready),
        ]);
        let err = resolve_latest(&[c3.clone(), c2.clone()], &probe).unwrap_err();
        assert!(err.to_string().contains("timeout"), "{err}");
        assert_eq!(*probe.calls.lock().unwrap(), vec![c3]);
    }

    #[test]
    fn candidates_walks_first_parent_between_base_and_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "ssikssik-rust"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "commit.gpgsign", "false"]);

        std::fs::write(root.join("f.txt"), "1\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-m", "c1"]);
        let c1 = git_output(root, &["rev-parse", "HEAD"]).unwrap().trim().to_owned();

        std::fs::write(root.join("f.txt"), "2\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-m", "c2"]);
        let c2 = git_output(root, &["rev-parse", "HEAD"]).unwrap().trim().to_owned();

        std::fs::write(root.join("f.txt"), "3\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-m", "c3"]);
        let c3 = git_output(root, &["rev-parse", "HEAD"]).unwrap().trim().to_owned();

        assert_eq!(candidates(root, Some(&c1), &c3).unwrap(), vec![c3.clone(), c2.clone()]);
        assert_eq!(candidates(root, Some(&c3), &c3).unwrap(), Vec::<String>::new());
        assert_eq!(candidates(root, None, &c3).unwrap(), vec![c3, c2, c1]);
    }

    struct TestServer {
        address: String,
        requests: Arc<AtomicUsize>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl TestServer {
        fn new(responses: Vec<Vec<u8>>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(AtomicUsize::new(0));
            let count = Arc::clone(&requests);
            let handle = thread::spawn(move || {
                for response in responses {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut buf = [0_u8; 2048];
                    let _ = stream.read(&mut buf);
                    count.fetch_add(1, Ordering::SeqCst);
                    stream.write_all(&response).unwrap();
                    stream.flush().unwrap();
                }
            });
            Self {
                address,
                requests,
                handle: Some(handle),
            }
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[test]
    fn curl_probe_handles_200_404_head_405_fallback_and_503() {
        let ok = TestServer::new(vec![
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n".to_vec(),
        ]);
        assert_eq!(curl_probe_url(&ok.address, false), Probe::Ready);
        assert_eq!(ok.requests.load(Ordering::SeqCst), 1);

        let missing = TestServer::new(vec![
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        ]);
        assert_eq!(curl_probe_url(&missing.address, false), Probe::NotFound);
        assert_eq!(missing.requests.load(Ordering::SeqCst), 1);

        let head_denied = TestServer::new(vec![
            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
            b"HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nConnection: close\r\n\r\n{"
                .to_vec(),
        ]);
        assert_eq!(curl_probe_url(&head_denied.address, false), Probe::Ready);
        assert_eq!(head_denied.requests.load(Ordering::SeqCst), 2);

        let unavailable = TestServer::new(vec![
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        ]);
        assert!(matches!(
            curl_probe_url(&unavailable.address, false),
            Probe::Error(_)
        ));
    }
}
