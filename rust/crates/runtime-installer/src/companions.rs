use super::*;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    path: Option<PathBuf>,
    bundle: BundleArchive,
}

pub(super) fn plan(
    full: &BundleArchive,
    staging: &Path,
    missing: &[&Artifact],
    download: &impl Download,
) -> Result<Vec<BundleArchive>> {
    if missing.is_empty() {
        return Ok(vec![]);
    }
    let Some(digest) = full
        .name
        .strip_prefix("openpilot-split-")
        .and_then(|s| s.strip_suffix(".tar.gz"))
    else {
        return Ok(vec![full.clone()]);
    };
    let index = staging.join(".parts.json");
    let url = format!("{}/parts.json", full.url().rsplit_once('/').unwrap().0);
    download.download(&url, &index, MAX_JSON_BYTES)?;
    if identity::digest(&index)? != digest {
        return Err(invalid("companion index SHA-256 mismatch"));
    }
    let parts: Vec<Part> = identity::read_json(&index)?;
    fs::remove_file(index)?;
    let mut total = 0u64;
    let mut needed = Vec::new();
    let mut missing_paths: BTreeSet<_> = missing.iter().map(|a| &a.path).collect();
    for part in parts {
        let bundle = part.bundle;
        bundle.validate()?;
        if bundle.release_tag != full.release_tag {
            return Err(invalid("wrong companion release"));
        }
        total = total
            .checked_add(bundle.unpacked_bytes)
            .ok_or_else(|| invalid("parts overflow"))?;
        // The final group contains small files and symlinks.
        let required = match part.path {
            Some(path) => missing_paths.remove(&path),
            None => !missing_paths.is_empty(),
        };
        if required {
            needed.push(bundle);
        }
    }
    if total != full.unpacked_bytes || needed.is_empty() {
        return Err(invalid("incomplete companion index"));
    }
    Ok(needed)
}

fn partial(cache: &Path, bundle: &BundleArchive) -> PathBuf {
    cache.join(format!("{}.part", bundle.sha256))
}

pub(super) fn cached_bytes(cache: &Path, bundle: &BundleArchive) -> u64 {
    partial(cache, bundle).metadata().map_or(0, |m| m.len())
}

// The installation or staging lock serializes access. Keep only the current plan across boots.
pub(super) fn prepare(cache: &Path, plan: &[BundleArchive]) -> Result<u64> {
    use std::os::unix::fs::MetadataExt;
    let mut growth = 0u64;
    for part in plan {
        growth = growth
            .checked_add(part.bytes)
            .ok_or_else(|| invalid("parts download overflow"))?;
    }
    for entry in fs::read_dir(cache)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(invalid("unsafe partial file"));
        }
        if let Some(part) = plan.iter().find(|p| partial(cache, p) == path) {
            if meta.len() < part.bytes
                || (meta.len() == part.bytes && identity::digest(&path)? == part.sha256)
            {
                growth -= meta.len();
                continue;
            }
        }
        fs::remove_file(path)?;
    }
    Ok(growth)
}

pub(super) fn fetch(
    cache: &Path,
    bundle: &BundleArchive,
    download: &impl Download,
) -> Result<PathBuf> {
    let file = partial(cache, bundle);
    let before = file.metadata().map_or(0, |m| m.len());
    if before == bundle.bytes {
        return Ok(file);
    } // verified by prepare
    for attempt in 0..2 {
        download.download(&bundle.url(), &file, bundle.bytes)?;
        if file.metadata()?.len() == bundle.bytes && identity::digest(&file)? == bundle.sha256 {
            return Ok(file);
        }
        fs::remove_file(&file)?;
        if before == 0 || attempt > 0 {
            break;
        }
    }
    Err(invalid("companion bytes or SHA-256 mismatch"))
}
