//! Parked USB requests for the Jetson's own JetPack upgrade. The Jetson does
//! all the work. The comma asks for it once and then only reads its state.
use super::{update::trt11_peer, Client, Transport};
use crate::Error;
use openpilot_ssikssik::{
    jetpack::{self, Report},
    jetson_version,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

const CHECK_NS: u64 = 2_000_000_000;
const RECONNECT_NS: u64 = 30_000_000_000;
/// Enough for the reboot, when the Jetson cannot answer.
const AWAKE_NS: u64 = 900_000_000_000;
/// Both outlive a client: every step here ends in a new connection.
static CHECK_AT: AtomicU64 = AtomicU64::new(0);
static ACTIVE_AT: AtomicU64 = AtomicU64::new(0);

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Keep the USB owner awake for a pressed button and until the Jetson is back.
pub fn stay_awake() -> bool {
    let now = crate::now_ns();
    let active = ACTIVE_AT.load(Ordering::Acquire);
    (active != 0 && now.saturating_sub(active) < AWAKE_NS)
        || jetpack::requested(Path::new(jetpack::REQUEST_PATH), now)
}

impl<T: Transport> Client<T> {
    fn jetpack_record(&self) -> Option<(PathBuf, Value)> {
        let path = self.server_version_root()?.join(jetpack::RECORD);
        let record = super::read_server_version(&path);
        Some((path, record))
    }

    /// While its packages change, the old server may still answer. Drive on
    /// the internal model until the Jetson has restarted with the new one.
    pub(super) fn jetpack_in_the_way(&self, hello: &Value) -> bool {
        self.update_gate.is_some()
            && !trt11_peer(hello)
            && self
                .jetpack_record()
                .is_some_and(|(_, record)| jetpack::changing(&record, unix_now()))
    }

    /// The upgrade is served during HELLO, so it needs a new connection.
    pub(super) fn jetpack_due(&self) -> bool {
        let now = crate::now_ns();
        if !self.orin_peer
            || self.provisioning
            || now < CHECK_AT.load(Ordering::Acquire)
            || self.check_update_window().is_err()
        {
            return false;
        }
        let due = self.jetpack_record().is_some_and(|(path, record)| {
            let server = super::read_server_version(&path.with_file_name("server-version.json"));
            server["version"]
                .as_str()
                .is_some_and(jetson_version::jetpack)
                && (jetpack::active(&record)
                    || jetpack::requested(Path::new(jetpack::REQUEST_PATH), now))
        });
        let wait = if due { RECONNECT_NS } else { CHECK_NS };
        CHECK_AT.store(now.saturating_add(wait), Ordering::Release);
        due
    }

    pub(super) fn serve_jetpack(&mut self, version: &str, trt11: bool) -> Result<(), Error> {
        self.serve_jetpack_with(version, trt11, Path::new(jetpack::REQUEST_PATH))
    }

    /// Every packet requires the parked window, so polling is also what tells
    /// the Jetson that it may install and reboot now.
    pub(super) fn serve_jetpack_with(
        &mut self,
        version: &str,
        trt11: bool,
        request: &Path,
    ) -> Result<(), Error> {
        if !jetson_version::jetpack(version) {
            return Ok(());
        }
        let Some((path, mut record)) = self.jetpack_record() else {
            return Ok(());
        };
        if trt11 && jetpack::finished(&record) {
            jetpack::clear_request(request);
            return Ok(());
        }
        let mut line = jetpack::STATUS;
        loop {
            let reply = self.update_packet(line)?;
            let report = match Report::parse(&reply) {
                Some(report) => report,
                None if reply == "failed" => Report::failed(&record),
                // The Jetson builds an engine. Ask again on the next connection.
                None => return Ok(()),
            };
            let next = report.record(unix_now());
            // Do not write the flash for every poll of a long step.
            let changed = ["l4t", "phase", "percent", "error"]
                .iter()
                .any(|key| next[*key] != record[*key]);
            if changed || next["checked"].as_u64() >= record["checked"].as_u64().map(|v| v + 60) {
                super::write_server_version(&path, &next)?;
                record = next;
            }
            let active = report.active();
            ACTIVE_AT.store(if active { crate::now_ns() } else { 0 }, Ordering::Release);
            let requested = jetpack::requested(request, crate::now_ns());
            let next = jetpack::next(line, &report, trt11, requested);
            if next == Some(jetpack::START) {
                line = jetpack::START;
                continue;
            }
            jetpack::clear_request(request);
            let Some(next) = next else {
                return Ok(());
            };
            line = next;
            self.report("loading", "jetpack", None, None);
            if let Ok(mut status) = self.status.lock() {
                status["preparation"]["message"] = json!("JetPack 7.2.2 업데이트 중");
            }
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(100));
                self.check_update_window()?;
            }
        }
    }
}
