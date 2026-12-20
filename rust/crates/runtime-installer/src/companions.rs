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
    let mut seen_paths = BTreeSet::new();
    let mut seen_bundles = BTreeSet::new();
    let mut seen_shas = BTreeSet::new();
    let mut has_catchall = false;
    for part in parts {
        if has_catchall {
            return Err(invalid("companion catch-all part must be last"));
        }
        let bundle = part.bundle;
        bundle.validate()?;
        if bundle.release_tag != full.release_tag {
            return Err(invalid("wrong companion release"));
        }
        if !seen_bundles.insert(bundle.name.clone()) || !seen_shas.insert(bundle.sha256.clone()) {
            return Err(invalid("duplicate companion part bundle"));
        }
        total = total
            .checked_add(bundle.unpacked_bytes)
            .ok_or_else(|| invalid("parts overflow"))?;
        // The final group contains small files and symlinks.
        let required = match part.path {
            Some(path) => {
                if !identity::allowed_artifact(&path) {
                    return Err(invalid("invalid companion part path"));
                }
                if !seen_paths.insert(path.clone()) {
                    return Err(invalid("duplicate companion part path"));
                }
                missing_paths.remove(&path)
            }
            None => {
                has_catchall = true;
                !missing_paths.is_empty()
            }
        };
        if required {
            needed.push(bundle);
        }
    }
    if total != full.unpacked_bytes || needed.is_empty() {
        return Err(invalid("incomplete companion index"));
    }
    if !has_catchall && !missing_paths.is_empty() {
        return Err(invalid("companion index does not cover all missing files"));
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

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    struct IndexDownload(Vec<u8>);
    impl Download for IndexDownload {
        fn download(&self, _url: &str, destination: &Path, _max_bytes: u64) -> Result<()> {
            fs::write(destination, &self.0)?;
            Ok(())
        }
    }

    fn make_full(index: &[u8], unpacked_bytes: u64) -> BundleArchive {
        BundleArchive {
            release_tag: "runtime-companions-1111".into(),
            name: format!("openpilot-split-{:x}.tar.gz", Sha256::digest(index)),
            sha256: "a".repeat(64),
            bytes: 100,
            unpacked_bytes,
        }
    }

    fn part_json(path: Option<&str>, name: &str, sha_char: char, unpacked: u64) -> serde_json::Value {
        serde_json::json!({
            "path": path,
            "bundle": {
                "release_tag": "runtime-companions-1111",
                "name": name,
                "sha256": std::iter::repeat_n(sha_char, 64).collect::<String>(),
                "bytes": 10,
                "unpacked_bytes": unpacked,
            }
        })
    }

    fn artifact(path: &str) -> Artifact {
        Artifact {
            path: PathBuf::from(path),
            sha256: "b".repeat(64),
            executable: false,
        }
    }

    #[test]
    fn plan_rejects_traversal_duplicates_misplaced_catchall_and_gaps() {
        let staging = tempfile::tempdir().unwrap();
        let a = artifact("rust/bin/usbgpu-assets/a.bin");
        let b = artifact("rust/bin/usbgpu-assets/b.bin");

        let cases = [
            // Path traversal
            serde_json::json!([part_json(Some("../evil"), "part-0.tar.gz", '1', 10)]),
            // Duplicate path
            serde_json::json!([
                part_json(Some("rust/bin/usbgpu-assets/a.bin"), "part-0.tar.gz", '1', 5),
                part_json(Some("rust/bin/usbgpu-assets/a.bin"), "part-1.tar.gz", '2', 5),
            ]),
            // Duplicate bundle name
            serde_json::json!([
                part_json(Some("rust/bin/usbgpu-assets/a.bin"), "part-0.tar.gz", '1', 5),
                part_json(Some("rust/bin/usbgpu-assets/b.bin"), "part-0.tar.gz", '2', 5),
            ]),
            // Catch-all before explicit path
            serde_json::json!([
                part_json(None, "part-0.tar.gz", '1', 5),
                part_json(Some("rust/bin/usbgpu-assets/a.bin"), "part-1.tar.gz", '2', 5),
            ]),
            // Missing coverage without catch-all
            serde_json::json!([
                part_json(Some("rust/bin/usbgpu-assets/a.bin"), "part-0.tar.gz", '1', 10),
            ]),
        ];
        for case in cases {
            let bytes = serde_json::to_vec(&case).unwrap();
            let full = make_full(&bytes, 10);
            assert!(
                plan(&full, staging.path(), &[&a, &b], &IndexDownload(bytes)).is_err(),
                "expected rejection for {case}"
            );
        }

        // Valid explicit + final catch-all passes.
        let valid = serde_json::json!([
            part_json(Some("rust/bin/usbgpu-assets/a.bin"), "part-0.tar.gz", '1', 6),
            part_json(None, "part-1.tar.gz", '2', 4),
        ]);
        let bytes = serde_json::to_vec(&valid).unwrap();
        let full = make_full(&bytes, 10);
        let needed = plan(&full, staging.path(), &[&a, &b], &IndexDownload(bytes)).unwrap();
        assert_eq!(needed.len(), 2);
    }
}
