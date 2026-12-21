use crate::Error;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Unchanged,
    Activated,
}

fn newer(path: &Path, threshold: SystemTime) -> Result<bool, Error> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.modified()? > threshold {
        return Ok(true);
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            if newer(&entry?.path(), threshold)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub fn has_pending_update(repository: &Path, staging: &Path) -> bool {
    if staging
        .join("finalized/.runtime-update-ready.json")
        .is_file()
        || staging.join(".runtime-update-journal.json").is_file()
    {
        return true;
    }
    repository.join(".overlay_init").is_file()
        && staging.join("finalized/.overlay_consistent").is_file()
        && !staging.join("old_openpilot").exists()
}

pub fn activate(repository: &Path, staging: &Path) -> Result<Outcome, Error> {
    let outcome = activate_with_spinner(repository, staging, None)?;
    if outcome == Outcome::Activated {
        remove_pruned_backups(staging)?;
    }
    Ok(outcome)
}

/// Delete rollback checkouts renamed aside at activation. Returns how many.
pub fn remove_pruned_backups(staging: &Path) -> Result<usize, Error> {
    openpilot_runtime_installer::transaction::remove_pruned_backups(staging)
        .map_err(|error| Error::Configuration(error.to_string()))
}

/// Keep removal I/O clear of manager and service startup.
const BACKUP_REMOVAL_DELAY: Duration = Duration::from_secs(60);
/// How often to check again while driving.
const BACKUP_REMOVAL_POLL: Duration = Duration::from_secs(10);

/// Cancels the removal when dropped and waits for it to stop, so it cannot
/// overlap the package check of a launcher started after this one.
pub struct BackupRemoval {
    cancelled: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<usize>>,
}
impl Drop for BackupRemoval {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Delete rollback checkouts renamed aside by an earlier activation, or left
/// by a removal a reboot interrupted, off the boot path and only while parked,
/// as the updater stages only then. Removing hard links changes the link count
/// of files still shared with the active checkout, which package checks
/// (including services that verify later) treat as a change. Start it only
/// after this launcher's package check and keep the guard until its manager exits.
pub fn defer_pruned_backup_removal(staging: PathBuf, stopped: Arc<AtomicBool>) -> BackupRemoval {
    let cancelled = Arc::new(AtomicBool::new(false));
    let params = std::env::var_os("PARAMS_ROOT")
        .map_or_else(|| PathBuf::from("/data/params"), PathBuf::from)
        .join("d");
    let halted = {
        let cancelled = Arc::clone(&cancelled);
        move || stopped.load(Ordering::Relaxed) || cancelled.load(Ordering::Relaxed)
    };
    let worker = spawn_pruned_backup_removal(
        staging,
        move || parked(&params),
        halted,
        BACKUP_REMOVAL_DELAY,
        BACKUP_REMOVAL_POLL,
    )
    .map_err(|error| eprintln!("runtime update: rollback cleanup left for the next boot: {error}"))
    .ok();
    BackupRemoval { cancelled, worker }
}

/// The same condition the updater requires before staging.
fn parked(params: &Path) -> bool {
    fs::read(params.join("IsOffroad")).is_ok_and(|value| value == b"1")
        && fs::read(params.join("IsOnroad")).is_ok_and(|value| value == b"0")
}

/// The thread returns how many rollback checkouts it removed.
fn spawn_pruned_backup_removal(
    staging: PathBuf,
    parked: impl Fn() -> bool + Send + 'static,
    halted: impl Fn() -> bool + Send + 'static,
    delay: Duration,
    poll: Duration,
) -> std::io::Result<thread::JoinHandle<usize>> {
    thread::Builder::new()
        .name("backup-prune".into())
        .spawn(move || {
            // Linux applies nice per thread: keep deletion behind driving work.
            #[cfg(target_os = "linux")]
            let _ = rustix::process::setpriority_process(None, 19);
            let wait = |duration: Duration| {
                let until = Instant::now() + duration;
                loop {
                    if halted() {
                        return false;
                    }
                    let now = Instant::now();
                    if now >= until {
                        return true;
                    }
                    // Short naps keep cancellation (and launcher exit) prompt.
                    thread::sleep((until - now).min(Duration::from_millis(200)));
                }
            };
            let started = Instant::now();
            let mut removed = 0;
            if !wait(delay) {
                return removed;
            }
            loop {
                if !parked() {
                    if !wait(poll) {
                        return removed;
                    }
                    continue;
                }
                // Stop between entries on shutdown, cancellation or driving.
                let mut checked = Instant::now();
                let mut still_parked = true;
                let result = openpilot_runtime_installer::transaction::remove_pruned_backups_while(
                    &staging,
                    || {
                        if halted() {
                            return false;
                        }
                        if checked.elapsed() >= Duration::from_secs(1) {
                            checked = Instant::now();
                            still_parked = parked();
                        }
                        still_parked
                    },
                );
                match result {
                    Ok((count, complete)) => {
                        removed += count;
                        if complete {
                            if removed > 0 {
                                eprintln!(
                                    "runtime update: earlier rollback checkouts removed removed={removed} after_ms={}",
                                    started.elapsed().as_millis()
                                );
                            }
                            return removed;
                        }
                        if halted() {
                            return removed;
                        }
                    }
                    Err(error) => {
                        eprintln!("runtime update: rollback cleanup failed: {error}");
                        return removed;
                    }
                }
            }
        })
}

/// Earlier rollback checkouts are only renamed aside here; the launcher that
/// runs services removes them with [`defer_pruned_backup_removal`].
pub fn activate_with_spinner(
    repository: &Path,
    staging: &Path,
    spinner_pid: Option<u32>,
) -> Result<Outcome, Error> {
    let params = std::env::var_os("PARAMS_ROOT").map_or_else(
        || {
            repository
                .parent()
                .unwrap_or(Path::new("/data"))
                .join("params")
        },
        std::path::PathBuf::from,
    );
    if openpilot_runtime_installer::transaction::activate_deferring_prune(
        repository,
        staging,
        &params,
        spinner_pid,
    )
    .map_err(|error| Error::Configuration(error.to_string()))?
    {
        return Ok(Outcome::Activated);
    }
    // A changed active source can postpone activation. Never let
    // the legacy two-rename path bypass its source/package transaction gate.
    if staging
        .join("finalized/.runtime-update-ready.json")
        .try_exists()?
        || staging.join(".runtime-update-journal.json").try_exists()?
        || (repository.join("rust/runtime-manifest.json").is_file()
            && staging.join("finalized").try_exists()?)
    {
        return Ok(Outcome::Unchanged);
    }
    let marker = repository.join(".overlay_init");
    if !marker.is_file() {
        return Ok(Outcome::Unchanged);
    }
    if newer(&repository.join(".git"), fs::metadata(marker)?.modified()?)? {
        println!(
            "{} has been modified, skipping overlay update installation",
            repository.display()
        );
        return Ok(Outcome::Unchanged);
    }
    let finalized = staging.join("finalized");
    if !finalized.join(".overlay_consistent").is_file() {
        return Ok(Outcome::Unchanged);
    }
    let backup = staging.join("old_openpilot");
    if backup.exists() {
        println!("openpilot backup found, not updating");
        return Ok(Outcome::Unchanged);
    }
    fs::rename(repository, &backup)?;
    if let Err(error) = fs::rename(&finalized, repository) {
        if let Err(rollback) = fs::rename(&backup, repository) {
            return Err(Error::Configuration(format!("update activation failed: {error}; original checkout remains at {} because rollback failed: {rollback}", backup.display())));
        }
        return Err(error.into());
    }
    println!("Valid overlay update installed; restarting native launcher");
    Ok(Outcome::Activated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_backup_removal_waits_until_parked_and_stops_when_halted() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("safe_staging");
        let keep = staging.join("old_openpilot.keepA1");
        let aside = staging.join(".pruning-old_openpilot.olderB2");
        fs::create_dir_all(&keep).unwrap();
        fs::create_dir_all(aside.join("rust")).unwrap();
        let params = dir.path().join("params");
        fs::create_dir_all(&params).unwrap();
        let set = |offroad: &str, onroad: &str| {
            fs::write(params.join("IsOffroad"), offroad).unwrap();
            fs::write(params.join("IsOnroad"), onroad).unwrap();
        };
        let run = |staging: &Path, halted: Arc<AtomicBool>| {
            let params = params.clone();
            spawn_pruned_backup_removal(
                staging.to_path_buf(),
                move || parked(&params),
                move || halted.load(Ordering::Relaxed),
                Duration::ZERO,
                Duration::from_millis(5),
            )
            .unwrap()
        };

        // Shutdown or cancellation before the first attempt removes nothing.
        set("1", "0");
        assert_eq!(
            run(&staging, Arc::new(AtomicBool::new(true)))
                .join()
                .unwrap(),
            0
        );
        assert!(aside.is_dir());

        // While driving it waits; once parked it removes only the set-aside checkout.
        set("0", "1");
        let halted = Arc::new(AtomicBool::new(false));
        let handle = run(&staging, Arc::clone(&halted));
        thread::sleep(Duration::from_millis(50));
        assert!(aside.is_dir());
        set("1", "0");
        assert_eq!(handle.join().unwrap(), 1);
        assert!(!aside.exists());
        assert!(keep.is_dir());

        // Unknown onroad state counts as driving; a halt ends the wait.
        fs::create_dir_all(aside.join("rust")).unwrap();
        fs::remove_file(params.join("IsOnroad")).unwrap();
        let handle = run(&staging, Arc::clone(&halted));
        thread::sleep(Duration::from_millis(30));
        halted.store(true, Ordering::Relaxed);
        assert_eq!(handle.join().unwrap(), 0);
        assert!(aside.is_dir());

        // No staging directory at all: nothing to do.
        set("1", "0");
        let missing = dir.path().join("missing");
        assert_eq!(
            run(&missing, Arc::new(AtomicBool::new(false)))
                .join()
                .unwrap(),
            0
        );

        // Dropping the guard cancels a waiting removal and waits for it to stop.
        set("0", "1");
        let cancelled = Arc::new(AtomicBool::new(false));
        let guard = BackupRemoval {
            cancelled: Arc::clone(&cancelled),
            worker: Some(run(&staging, Arc::clone(&cancelled))),
        };
        let started = Instant::now();
        drop(guard);
        assert!(cancelled.load(Ordering::Relaxed));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(aside.is_dir());
    }

    #[test]
    fn has_pending_update_detects_staged_ready_journal_and_legacy_overlay() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("openpilot");
        let staging = dir.path().join("safe_staging");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(staging.join("finalized")).unwrap();

        assert!(!has_pending_update(&repo, &staging));

        // 1. Transactional ready marker
        let ready = staging.join("finalized/.runtime-update-ready.json");
        fs::write(&ready, "{}\n").unwrap();
        assert!(has_pending_update(&repo, &staging));
        fs::remove_file(&ready).unwrap();

        // 2. Transactional journal marker (interrupted activation recovery)
        let journal = staging.join(".runtime-update-journal.json");
        fs::write(&journal, "{}\n").unwrap();
        assert!(has_pending_update(&repo, &staging));
        fs::remove_file(&journal).unwrap();

        // 3. Legacy overlay markers (only when no old_openpilot backup blocks it)
        fs::write(repo.join(".overlay_init"), "").unwrap();
        fs::write(staging.join("finalized/.overlay_consistent"), "").unwrap();
        assert!(has_pending_update(&repo, &staging));
        fs::create_dir_all(staging.join("old_openpilot")).unwrap();
        assert!(!has_pending_update(&repo, &staging));
    }
}
