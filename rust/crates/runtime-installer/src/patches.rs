//! Optional binary patches against executables that are already on the device.
//!
//! A release may carry `runtime-patches.json` next to its descriptor. Patches
//! only save download size: every result is checked against the manifest hash,
//! and anything that cannot be patched is fetched as a complete file instead.
use crate::{
    archive, identity, invalid, transport, Artifact, DeltaAssetV3, Download, Result,
    DELTA_CONCURRENCY,
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};

/// Below this, the additional index request is not worth its round trip.
const MIN_FULL_BYTES: u64 = 1024 * 1024;
const MAX_PART_BYTES: u64 = 256 * 1024 * 1024;
const MAX_BASE_BYTES: u64 = 256 * 1024 * 1024;
const WINDOW_LOG_MAX: u32 = 27;

#[derive(Debug, Deserialize)]
struct Index {
    schema: u32,
    source_commit: String,
    bases: Vec<Base>,
}

#[derive(Debug, Deserialize)]
struct Base {
    parts: Vec<Part>,
}

#[derive(Debug, Deserialize)]
struct Part {
    name: String,
    sha256: String,
    bytes: u64,
    patches: Vec<Patch>,
}

#[derive(Debug, Deserialize)]
struct Patch {
    base_sha256: String,
    sha256: String,
    offset: u64,
    bytes: u64,
}

#[derive(Debug)]
struct Job {
    target: PathBuf,
    local: PathBuf,
    offset: u64,
    bytes: u64,
}

#[derive(Debug)]
struct PartJob {
    name: String,
    sha256: String,
    bytes: u64,
    jobs: Vec<Job>,
}

#[derive(Debug, Default)]
pub(crate) struct Plan {
    parts: Vec<PartJob>,
}

impl Plan {
    pub fn bytes(&self) -> u64 {
        self.parts.iter().map(|p| p.bytes).sum()
    }
}

type Missing<'a> = (&'a Artifact, &'a DeltaAssetV3);

/// Choose the published base that needs the fewest downloaded bytes, if any.
pub(crate) fn plan(
    base_url: &str,
    sha: &str,
    staging: &Path,
    reuse_roots: &[PathBuf],
    missing: &[Missing<'_>],
    download: &impl Download,
) -> Plan {
    let full: u64 = missing.iter().map(|(_, d)| d.gz_bytes).sum();
    if full < MIN_FULL_BYTES {
        return Plan::default();
    }
    let local = local_files(reuse_roots, missing);
    if local.is_empty() {
        return Plan::default();
    }
    match read_index(base_url, sha, staging, download) {
        Ok(index) => select(&index, &local, missing, full),
        Err(error) => {
            println!("Runtime patches unavailable, using complete files: {error}");
            Plan::default()
        }
    }
}

fn read_index(
    base_url: &str,
    sha: &str,
    staging: &Path,
    download: &impl Download,
) -> Result<Index> {
    let dir = tempfile::Builder::new()
        .prefix(".pending-")
        .tempdir_in(staging)?;
    let path = dir.path().join("runtime-patches.json");
    download.download(
        &format!("{base_url}/runtime-patches.json"),
        &path,
        identity::MAX_JSON_BYTES,
    )?;
    let index: Index = identity::read_json(&path)?;
    if index.schema != 1 || index.source_commit != sha {
        return Err(invalid("patch index does not describe this release"));
    }
    for part in index.bases.iter().flat_map(|b| &b.parts) {
        if !identity::safe_token(&part.name, 160)
            || !identity::hex(&part.sha256, 64)
            || part.bytes == 0
            || part.bytes > MAX_PART_BYTES
            || part.patches.iter().any(|p| {
                p.bytes == 0
                    || p.offset
                        .checked_add(p.bytes)
                        .is_none_or(|end| end > part.bytes)
            })
        {
            return Err(invalid("invalid patch part descriptor"));
        }
    }
    Ok(index)
}

/// SHA-256 -> path of the executables this update is about to replace.
fn local_files(reuse_roots: &[PathBuf], missing: &[Missing<'_>]) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for root in reuse_roots.iter().filter_map(|r| r.canonicalize().ok()) {
        for (artifact, _) in missing {
            let Ok(path) = root.join(&artifact.path).canonicalize() else {
                continue;
            };
            if !path.starts_with(&root)
                || !path
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() <= MAX_BASE_BYTES)
                || !seen.insert(path.clone())
            {
                continue;
            }
            if let Ok(digest) = identity::digest(&path) {
                found.entry(digest).or_insert(path);
            }
        }
    }
    found
}

fn select(
    index: &Index,
    local: &BTreeMap<String, PathBuf>,
    missing: &[Missing<'_>],
    full: u64,
) -> Plan {
    let mut best = Plan::default();
    let mut best_cost = full;
    for base in &index.bases {
        let mut covered = BTreeSet::new();
        let mut parts = Vec::new();
        for part in &base.parts {
            let mut jobs = Vec::new();
            for patch in &part.patches {
                let Some(source) = local.get(&patch.base_sha256) else {
                    continue;
                };
                for (artifact, _) in missing.iter().filter(|(a, _)| a.sha256 == patch.sha256) {
                    if covered.insert(&artifact.path) {
                        jobs.push(Job {
                            target: artifact.path.clone(),
                            local: source.clone(),
                            offset: patch.offset,
                            bytes: patch.bytes,
                        });
                    }
                }
            }
            if !jobs.is_empty() {
                parts.push(PartJob {
                    name: part.name.clone(),
                    sha256: part.sha256.clone(),
                    bytes: part.bytes,
                    jobs,
                });
            }
        }
        let plan = Plan { parts };
        let rest: u64 = missing
            .iter()
            .filter(|(a, _)| !covered.contains(&a.path))
            .map(|(_, d)| d.gz_bytes)
            .sum();
        let cost = plan.bytes().saturating_add(rest);
        if cost < best_cost {
            best_cost = cost;
            best = plan;
        }
    }
    best
}

/// Apply the plan and return the paths that were produced and verified.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply(
    plan: &Plan,
    base_url: &str,
    dl_dir: &Path,
    staging: &Path,
    missing: &[Missing<'_>],
    download: &impl Download,
    downloaded_bytes: &mut u64,
    downloaded_assets: &mut usize,
) -> Result<BTreeSet<PathBuf>> {
    let assets: BTreeMap<&Path, &DeltaAssetV3> = missing
        .iter()
        .map(|(a, d)| (a.path.as_path(), *d))
        .collect();
    for job in plan.parts.iter().flat_map(|p| &p.jobs) {
        let parent = job
            .target
            .parent()
            .ok_or_else(|| invalid("patched artifact has no parent"))?;
        archive::real_directory(staging, parent)?;
    }
    let next = AtomicUsize::new(0);
    // (finished parts, downloaded bytes, produced files); one patch is applied
    // at a time so that only one executable is held in memory.
    let state = Mutex::new((0_usize, 0_u64, BTreeSet::new()));
    std::thread::scope(|scope| {
        for _ in 0..DELTA_CONCURRENCY.min(plan.parts.len()) {
            scope.spawn(|| {
                while let Some(part) = plan.parts.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let file = dl_dir.join(format!("{}.part", part.name));
                    let fetched = fetch(part, base_url, &file, download);
                    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                    match fetched {
                        Ok(()) => {
                            state.1 += part.bytes;
                            for job in &part.jobs {
                                let target = staging.join(&job.target);
                                match patch_file(&file, job, &target, assets[job.target.as_path()])
                                {
                                    Ok(()) => {
                                        state.2.insert(job.target.clone());
                                    }
                                    Err(error) => {
                                        println!(
                                            "Runtime patch rejected for {}: {error}",
                                            job.target.display()
                                        );
                                        let _ = fs::remove_file(&target);
                                    }
                                }
                            }
                        }
                        Err(error) => println!("Runtime patch part {} failed: {error}", part.name),
                    }
                    let _ = fs::remove_file(&file);
                    state.0 += 1;
                    transport::report(&format!("Changes {}/{}", state.0, plan.parts.len()));
                }
            });
        }
    });
    let (_, bytes, done) = state.into_inner().unwrap_or_else(|e| e.into_inner());
    *downloaded_bytes = downloaded_bytes.saturating_add(bytes);
    *downloaded_assets += plan.parts.len();
    Ok(done)
}

fn fetch(part: &PartJob, base_url: &str, file: &Path, download: &impl Download) -> Result<()> {
    download.download(&format!("{base_url}/{}", part.name), file, part.bytes)?;
    if fs::metadata(file)?.len() != part.bytes || identity::digest(file)? != part.sha256 {
        return Err(invalid("patch part bytes or SHA-256 mismatch"));
    }
    Ok(())
}

fn patch_file(part: &Path, job: &Job, target: &Path, asset: &DeltaAssetV3) -> Result<()> {
    let base = fs::read(&job.local)?;
    let mut file = File::open(part)?;
    file.seek(SeekFrom::Start(job.offset))?;
    let input = BufReader::new(file.take(job.bytes));
    let mut decoder = zstd::stream::read::Decoder::with_ref_prefix(input, &base)?;
    decoder.window_log_max(WINDOW_LOG_MAX)?;
    archive::write_verified(
        &mut decoder,
        target,
        asset.bytes,
        &asset.sha256,
        asset.executable,
    )
}
