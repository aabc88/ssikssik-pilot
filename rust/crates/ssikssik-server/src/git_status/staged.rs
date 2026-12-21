//! Compare against the published reboot candidate, never a partial download.
use super::{read::Context, Failure, GIT_TIMEOUT};
use serde::Deserialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Ready {
    schema: u32,
    previous_commit: String,
    target_commit: String,
    nonce: String,
}

fn candidate(root: &Path, head: &str, branch: &str) -> Option<(PathBuf, String)> {
    let staging = ["STAGING_ROOT", "UPDATER_STAGING_ROOT"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            root.parent()
                .unwrap_or(Path::new("/data"))
                .join("safe_staging")
        });
    let dir = staging.join("finalized");
    let marker = dir.join(".runtime-update-ready.json");
    let meta = marker.symlink_metadata().ok()?;
    if !meta.is_file()
        || meta.len() > 4096
        || !dir.join(".overlay_consistent").is_file()
        || !dir.join(".git").symlink_metadata().ok()?.is_dir()
        || fs::read_to_string(dir.join(".git/HEAD")).ok()?.trim()
            != format!("ref: refs/heads/{branch}")
    {
        return None;
    }
    let ready: Ready = serde_json::from_slice(&fs::read(marker).ok()?).ok()?;
    let sha = ready.target_commit;
    (ready.schema == 1
        && ready.previous_commit == head
        && sha != head
        && sha.len() == 40
        && sha.bytes().all(|b| b.is_ascii_hexdigit())
        && (1..=32).contains(&ready.nonce.len())
        && ready.nonce.bytes().all(|b| b.is_ascii_alphanumeric()))
    .then_some((dir, sha))
}

impl Context<'_> {
    pub(super) async fn staged_base(
        &self,
        head: &str,
        branch: &str,
        target: &str,
    ) -> Result<Option<String>, Failure> {
        let Some((dir, sha)) = candidate(&self.service.repository.directory, head, branch) else {
            return Ok(None);
        };
        let Some(path) = dir.to_str() else {
            return Ok(None);
        };
        if self
            .text(&["-C", path, "rev-parse", "--verify", "HEAD"])
            .await?
            != sha
        {
            return Ok(None);
        }
        // An unfetched tip is compared by the web client's public feed. For
        // known tips never hide updates across a rewrite or a rollback.
        if sha != target
            && !self
                .text(&["rev-parse", "--verify", &format!("{target}^{{commit}}")])
                .await?
                .is_empty()
            && self
                .git(&["merge-base", "--is-ancestor", &sha, target], GIT_TIMEOUT)
                .await?
                .0
                != 0
        {
            return Ok(None);
        }
        Ok(Some(sha))
    }
}
