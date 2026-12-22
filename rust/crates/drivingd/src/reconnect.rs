// Bind only while modeld can accept a single manual recovery. Closing the
// socket discards duplicate clicks and prevents requests surviving a restart.
use std::{fs, os::unix::net::UnixDatagram, path::PathBuf};

pub(crate) struct Reconnect {
    path: PathBuf,
    listener: Option<UnixDatagram>,
}
impl Reconnect {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            listener: None,
        }
    }
    fn close(&mut self) {
        if self.listener.take().is_some() {
            let _ = fs::remove_file(&self.path);
        }
    }
    pub fn requested(&mut self, eligible: bool) -> bool {
        if !eligible {
            self.close();
            return false;
        }
        if self.listener.is_none() {
            let _ = fs::remove_file(&self.path);
            self.listener = UnixDatagram::bind(&self.path)
                .and_then(|sock| {
                    sock.set_nonblocking(true)?;
                    Ok(sock)
                })
                .ok();
        }
        let mut buf = [0; 2];
        let requested = self
            .listener
            .as_ref()
            .is_some_and(|sock| matches!(sock.recv(&mut buf), Ok(1)) && buf[0] == b'1');
        if requested {
            self.close();
        }
        requested
    }
}
impl Drop for Reconnect {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_click_only_while_eligible() {
        let path = std::env::temp_dir().join(format!("egpu-{}.sock", std::process::id()));
        let mut gate = Reconnect::new(path.clone());
        let tx = UnixDatagram::unbound().unwrap();
        assert!(!gate.requested(true));
        tx.send_to(b"1", &path).unwrap();
        assert!(!gate.requested(false));
        assert!(tx.send_to(b"1", &path).is_err());
        assert!(!gate.requested(true));
        tx.send_to(b"1", &path).unwrap();
        tx.send_to(b"1", &path).unwrap();
        assert!(gate.requested(true));
        assert!(!gate.requested(true));
    }
}
