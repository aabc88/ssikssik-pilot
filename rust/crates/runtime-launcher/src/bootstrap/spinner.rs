//! Best-effort boot/update loading spinner shared across launcher startup phases.
//!
//! Never fails or blocks boot if `openpilot-spinner` is unavailable or headless.
//! Always stops and reaps the spinner before handing DRM/EGL to another UI process.
use super::Paths;
use crate::watchdog::Server;
use rustix::process::{kill_process, Pid, Signal};
use std::{
    env,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(1500);
const MAX_START_ATTEMPTS: u8 = 2;

pub(super) struct BootSpinner {
    binary: PathBuf,
    root: PathBuf,
    child: Option<Server>,
    attempts: u8,
    enabled: bool,
    shutdown_timeout: Duration,
}

impl BootSpinner {
    pub(super) fn new(paths: &Paths) -> Self {
        let disabled = env::var("SSIKSSIK_NO_BOOT_SPINNER").as_deref() == Ok("1");
        Self::with_binary(
            paths.binary("openpilot-spinner"),
            paths.repository.clone(),
            !disabled,
            DEFAULT_SHUTDOWN_TIMEOUT,
        )
    }

    pub(super) fn start(paths: &Paths, initial: &str) -> Self {
        let mut spinner = Self::new(paths);
        spinner.update(initial);
        spinner
    }

    pub(super) fn with_binary(
        binary: PathBuf,
        root: PathBuf,
        enabled: bool,
        shutdown_timeout: Duration,
    ) -> Self {
        Self {
            binary,
            root,
            child: None,
            attempts: 0,
            enabled,
            shutdown_timeout,
        }
    }

    fn spawn(&mut self) -> std::io::Result<()> {
        if !self.enabled || !self.binary.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "boot spinner disabled or unavailable",
            ));
        }
        if self.attempts >= MAX_START_ATTEMPTS {
            return Err(std::io::Error::other("spinner restart limit"));
        }
        self.attempts += 1;
        let child = Command::new(&self.binary)
            .arg("--source-root")
            .arg(&self.root)
            .arg("--build")
            .stdin(Stdio::piped())
            .spawn()?;
        let child = Server(child);
        let pipe = child
            .0
            .stdin
            .as_ref()
            .ok_or_else(|| std::io::Error::other("spinner stdin missing"))?;
        let flags = rustix::fs::fcntl_getfl(pipe)?;
        rustix::fs::fcntl_setfl(pipe, flags | rustix::fs::OFlags::NONBLOCK)?;
        self.child = Some(child);
        Ok(())
    }

    pub(super) fn update(&mut self, text: &str) {
        if !self.enabled {
            return;
        }
        // Keep each write within Linux PIPE_BUF, including the delimiter.
        let mut payload = text.chars().take(1000).collect::<String>();
        payload.push('\n');
        for _ in 0..2 {
            let alive = self
                .child
                .as_mut()
                .is_some_and(|child| matches!(child.0.try_wait(), Ok(None)));
            if !alive {
                self.child = None;
                if self.spawn().is_err() {
                    return;
                }
            }
            let result = self
                .child
                .as_mut()
                .and_then(|c| c.0.stdin.as_mut())
                .map(|p| p.write_all(payload.as_bytes()));
            match result {
                Some(Ok(())) => return,
                Some(Err(error)) if error.kind() == std::io::ErrorKind::WouldBlock => return,
                _ => self.child = None,
            }
        }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Give the next boot phase the full restart budget. A running spinner
    /// counts as that phase's first start.
    pub(super) fn rearm(&mut self) {
        self.attempts = u8::from(self.is_running());
    }

    pub(super) fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(|child| child.0.id())
    }

    pub(super) fn close(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        drop(child.0.stdin.take());
        if matches!(child.0.try_wait(), Ok(Some(_))) {
            return;
        }
        // openpilot-spinner traps SIGTERM/SIGINT to exit its render loop and release EGL/DRM cleanly.
        if let Some(pid) = i32::try_from(child.0.id()).ok().and_then(Pid::from_raw) {
            let _ = kill_process(pid, Signal::TERM);
        }
        let started = Instant::now();
        let deadline = started + self.shutdown_timeout;
        while Instant::now() < deadline {
            if matches!(child.0.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(crate::watchdog::boot_poll_delay(
                started.elapsed(),
                Duration::from_millis(20),
            ));
        }
        let _ = child.0.kill();
        let _ = child.0.wait();
    }

    fn is_running(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|child| matches!(child.0.try_wait(), Ok(None)))
    }
}

impl Drop for BootSpinner {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};

    fn write_script(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn delivers_status_updates_and_closes_cleanly_on_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("spinner.log");
        let ready = dir.path().join("ready");
        let exited = dir.path().join("sigterm_exit");
        let bin = dir.path().join("fake-spinner");
        write_script(
            &bin,
            &format!(
                "#!/usr/bin/env bash\n\
                 trap 'touch {}; exit 0' TERM\n\
                 printf '%s\\n' \"$*\" > {}\n\
                 touch {}\n\
                 while IFS= read -r line; do\n\
                   printf '%s\\n' \"$line\" >> {}\n\
                 done\n\
                 while true; do sleep 0.05; done\n",
                exited.display(),
                log.display(),
                ready.display(),
                log.display(),
            ),
        );

        let mut spinner = BootSpinner::with_binary(
            bin,
            dir.path().to_path_buf(),
            true,
            Duration::from_secs(2),
        );
        spinner.update("Applying update...");
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while !ready.is_file() && Instant::now() < wait_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(ready.is_file(), "fake spinner did not start");
        assert!(spinner.pid().is_some(), "running spinner must expose pid");
        spinner.update("Verifying runtime...");
        spinner.update("Starting openpilot...");
        thread::sleep(Duration::from_millis(80));
        spinner.close();
        assert!(spinner.pid().is_none());
        assert!(!spinner.is_running());
        assert!(exited.is_file(), "spinner should exit cleanly on SIGTERM");

        let lines: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert!(lines[0].contains("--source-root"), "{lines:?}");
        assert!(lines[0].contains("--build"), "{lines:?}");
        assert!(lines.iter().any(|l| l == "Applying update..."), "{lines:?}");
        assert!(lines.iter().any(|l| l == "Verifying runtime..."), "{lines:?}");
        assert!(lines.iter().any(|l| l == "Starting openpilot..."), "{lines:?}");
    }

    #[test]
    fn forces_kill_when_spinner_ignores_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("stubborn-spinner");
        write_script(
            &bin,
            "#!/usr/bin/env bash\ntrap '' TERM\nwhile true; do sleep 1; done\n",
        );

        let mut spinner = BootSpinner::with_binary(
            bin,
            dir.path().to_path_buf(),
            true,
            Duration::from_millis(120),
        );
        spinner.update("Verifying runtime...");
        assert!(spinner.is_running());
        let started = Instant::now();
        spinner.close();
        assert!(!spinner.is_running());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn rearm_restores_the_restart_budget_for_the_next_phase() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("exiting spinner");
        let starts = dir.path().join("exiting spinner.starts");
        write_script(&bin, "#!/usr/bin/env bash\necho start >> \"$0.starts\"\n");
        let mut spinner = BootSpinner::with_binary(
            bin,
            dir.path().to_path_buf(),
            true,
            Duration::from_millis(100),
        );
        let show = |spinner: &mut BootSpinner| {
            spinner.update("Verifying runtime...");
            let deadline = Instant::now() + Duration::from_secs(2);
            while spinner.is_running() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(!spinner.is_running());
            fs::read_to_string(&starts).map_or(0, |text| text.lines().count())
        };
        for _ in 0..3 {
            show(&mut spinner);
        }
        assert_eq!(show(&mut spinner), MAX_START_ATTEMPTS as usize);
        spinner.rearm();
        for _ in 0..3 {
            show(&mut spinner);
        }
        assert_eq!(show(&mut spinner), 2 * MAX_START_ATTEMPTS as usize);
    }

    #[test]
    fn rearm_counts_a_running_spinner_as_the_first_start() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("reading spinner");
        write_script(
            &bin,
            "#!/usr/bin/env bash\nwhile IFS= read -r line; do :; done\n",
        );
        let mut spinner = BootSpinner::with_binary(
            bin,
            dir.path().to_path_buf(),
            true,
            Duration::from_millis(100),
        );
        let kill = |spinner: &mut BootSpinner| {
            let pid = spinner
                .pid()
                .and_then(|pid| i32::try_from(pid).ok())
                .and_then(Pid::from_raw)
                .unwrap();
            kill_process(pid, Signal::KILL).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while spinner.is_running() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(!spinner.is_running());
        };
        spinner.update("Verifying runtime...");
        assert!(spinner.is_running());
        // An earlier phase already used the whole budget.
        spinner.attempts = MAX_START_ATTEMPTS;
        spinner.rearm();
        kill(&mut spinner);
        spinner.update("USB eGPU model");
        assert!(spinner.is_running(), "one restart must remain");
        kill(&mut spinner);
        spinner.update("USB eGPU model");
        assert!(!spinner.is_running(), "the running start counts");
    }

    #[test]
    fn missing_binary_or_disabled_is_a_safe_noop() {
        let dir = tempfile::tempdir().unwrap();
        let mut missing = BootSpinner::with_binary(
            dir.path().join("nonexistent-spinner"),
            dir.path().to_path_buf(),
            true,
            Duration::from_millis(100),
        );
        missing.update("Verifying runtime...");
        assert!(!missing.is_running());
        missing.close();

        let mut disabled = BootSpinner::with_binary(
            dir.path().join("nonexistent-spinner"),
            dir.path().to_path_buf(),
            false,
            Duration::from_millis(100),
        );
        disabled.update("Applying update...");
        assert!(!disabled.is_running());
    }
}
