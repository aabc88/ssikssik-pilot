//! Optional telemetry for the web job that launched this installer.
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

static ACTIVE: Mutex<()> = Mutex::new(());

fn status_path() -> Option<PathBuf> {
    std::env::var_os("SSIKSSIK_WEB_UPDATE_STATUS").map(PathBuf::from)
}

fn publish(path: &Path, status: &str) {
    // The parent owns the private directory. Atomic replacement lets the web
    // server read a complete record without affecting the update on I/O errors.
    let Ok(mut file) = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))
    else {
        return;
    };
    if file.write_all(status.as_bytes()).is_ok() {
        let _ = file.persist(path);
    }
}

pub(super) struct Transfer {
    path: PathBuf,
    _slot: std::sync::MutexGuard<'static, ()>,
}

impl Transfer {
    pub(super) fn start(total: u64) -> Option<Self> {
        // JSON requests may only specify a byte limit, not an exact size.
        if total == 0 || total == crate::MAX_JSON_BYTES {
            return None;
        }
        let path = status_path()?;
        // Parallel deltas may download concurrently. Report one file until it
        // finishes so the visible byte count does not jump between files.
        let slot = ACTIVE.try_lock().ok()?;
        Some(Self { path, _slot: slot })
    }

    pub(super) fn bytes(&self, received: u64, total: u64, complete: bool) {
        let received = received.min(if complete { total } else { total - 1 });
        publish(&self.path, &format!("download {received} {total}\n"));
    }
}

pub(super) fn applying() {
    if let Some(path) = status_path() {
        publish(&path, "applying\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_progress_requires_a_completed_transfer() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("transfer");
        let transfer = Transfer {
            path: path.clone(),
            _slot: ACTIVE.lock().unwrap(),
        };
        for (received, complete, expected) in [(50, false, 50), (100, false, 99), (100, true, 100)]
        {
            transfer.bytes(received, 100, complete);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                format!("download {expected} 100\n")
            );
        }
    }
}
