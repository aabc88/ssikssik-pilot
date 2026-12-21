use crate::{invalid, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

pub(crate) const MAX_JSON_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) const MAX_UNPACKED_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub(crate) const MAX_DELTA_FILE_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const MAX_DELTA_FILES: usize = 500;
pub(crate) const PANDA_FIRMWARE_ASSETS: [&str; 6] = [
    "panda/board/obj/bootstub.panda.bin",
    "panda/board/obj/bootstub.panda_h7.bin",
    "panda/board/obj/panda.bin.signed",
    "panda/board/obj/panda_h7.bin.signed",
    "panda/board/obj/panda_tesla_wake.bin.signed",
    "panda/board/obj/panda_h7_tesla_wake.bin.signed",
];
pub(crate) const SOURCE_ASSETS: [&str; 21] = [
    "openpilot/selfdrive/assets/fonts/KaiGenGothicKR-Bold.ttf",
    "openpilot/selfdrive/assets/fonts/Pretendard-SemiBold.ttf",
    "openpilot/selfdrive/assets/fonts/wanted/WantedSans-SemiBold.ttf",
    "openpilot/selfdrive/assets/icons_mici/ssikssik_cruse_gap_trimmed.png",
    "openpilot/selfdrive/assets/icons_mici/ssikssik_wheel_lane.png",
    "openpilot/selfdrive/assets/icons_mici/ssikssik_wheel_org.png",
    "openpilot/selfdrive/assets/icons_mici/settings/network/wifi_strength_full.png",
    "openpilot/selfdrive/assets/images/speed_bg.png",
    "openpilot/selfdrive/assets/images/traffic_green.png",
    "openpilot/selfdrive/assets/images/traffic_red.png",
    "openpilot/selfdrive/ssikssik/cluster/assets/images/tpms_toy_car.png",
    "openpilot/selfdrive/ssikssik/web/assets/alert_camera.svg",
    "openpilot/selfdrive/ssikssik/web/assets/alert_police.svg",
    "openpilot/selfdrive/ssikssik/xiaoge/assets/lane.onnx",
    "openpilot/selfdrive/ssikssik/xiaoge/assets/v_asm_model.onnx",
    PANDA_FIRMWARE_ASSETS[0],
    PANDA_FIRMWARE_ASSETS[1],
    PANDA_FIRMWARE_ASSETS[2],
    PANDA_FIRMWARE_ASSETS[3],
    PANDA_FIRMWARE_ASSETS[4],
    PANDA_FIRMWARE_ASSETS[5],
];
pub(crate) const REQUIRED: [&str; 16] = [
    "openpilot-launch",
    "openpilot-runtime-install",
    "openpilot-manager",
    "openpilot-process-child",
    "openpilot-reboot",
    "openpilot-startup-recovery",
    "openpilot-ssikssik-recovery",
    "openpilot-ssikssik-web-watchdog",
    "openpilot-ssikssik-server",
    "openpilot-agnos",
    "openpilot-agnos-updater",
    "openpilot-text-window",
    "openpilot-usbgpu-model",
    "openpilot-bootlog",
    "openpilot-usbgpu-worker",
    "openpilot-usbgpu-probe",
];

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub(crate) enum Descriptor {
    V1(DescriptorV1),
    V2(DescriptorV2),
    V3(DescriptorV3),
}

impl<'de> Deserialize<'de> for Descriptor {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let schema = value
            .get("schema")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| serde::de::Error::missing_field("schema"))?;
        match schema {
            1 => serde_json::from_value(value)
                .map(Self::V1)
                .map_err(serde::de::Error::custom),
            2 => serde_json::from_value(value)
                .map(Self::V2)
                .map_err(serde::de::Error::custom),
            3 => serde_json::from_value(value)
                .map(Self::V3)
                .map_err(serde::de::Error::custom),
            other => Err(serde::de::Error::custom(format!(
                "unsupported runtime release schema: {other}"
            ))),
        }
    }
}

impl Descriptor {
    pub fn source_commit(&self) -> &str {
        match self {
            Self::V1(v1) => &v1.source_commit,
            Self::V2(v2) => &v2.source_commit,
            Self::V3(v3) => &v3.source_commit,
        }
    }

    pub fn manifest_sha256(&self) -> &str {
        match self {
            Self::V1(v1) => &v1.manifest_sha256,
            Self::V2(v2) => &v2.manifest_sha256,
            Self::V3(v3) => &v3.manifest_sha256,
        }
    }

    pub fn generation_hash(&self) -> &str {
        match self {
            Self::V1(v1) => &v1.archive.sha256,
            Self::V2(v2) => &v2.manifest_sha256,
            Self::V3(v3) => &v3.manifest_sha256,
        }
    }

    pub fn validate(&self, sha: &str) -> Result<()> {
        match self {
            Self::V1(v1) => v1.validate(sha),
            Self::V2(v2) => v2.validate(sha),
            Self::V3(v3) => v3.validate(sha),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DescriptorV1 {
    pub schema: u32,
    pub source_commit: String,
    pub architecture: String,
    pub agnos_version: String,
    pub manifest_sha256: String,
    pub archive: Archive,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Archive {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
    pub unpacked_bytes: u64,
}
impl DescriptorV1 {
    pub fn validate(&self, sha: &str) -> Result<()> {
        if self.schema != 1
            || self.source_commit != sha
            || !hex(sha, 40)
            || self.architecture != "aarch64"
            || self.agnos_version != "20.8"
            || !hex(&self.manifest_sha256, 64)
            || !hex(&self.archive.sha256, 64)
            || self.archive.name != format!("openpilot-rust-{sha}-aarch64.tar.gz")
            || self.archive.bytes == 0
            || self.archive.bytes > MAX_UNPACKED_BYTES
            || self.archive.unpacked_bytes == 0
            || self.archive.unpacked_bytes > MAX_UNPACKED_BYTES
        {
            return Err(invalid(
                "invalid runtime release identity, schema, archive name or size",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DescriptorV2 {
    pub schema: u32,
    pub source_commit: String,
    pub architecture: String,
    pub agnos_version: String,
    pub manifest_sha256: String,
    pub manifest_bytes: u64,
    pub unpacked_bytes: u64,
    pub bundles: Bundles,
    #[serde(default)]
    pub delta_files: BTreeMap<PathBuf, DeltaAsset>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bundles {
    pub companions: BundleArchive,
    pub binaries: BundleArchive,
    #[serde(default)]
    pub metadata: Option<BundleArchive>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BundleArchive {
    pub release_tag: String,
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
    pub unpacked_bytes: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeltaAsset {
    pub asset: String,
    pub sha256: String,
    pub gz_sha256: String,
    pub gz_bytes: u64,
    pub bytes: u64,
    pub executable: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DescriptorV3 {
    pub schema: u32,
    pub source_commit: String,
    pub architecture: String,
    pub agnos_version: String,
    pub manifest_sha256: String,
    pub manifest_bytes: u64,
    pub unpacked_bytes: u64,
    pub bundles: BundlesV3,
    #[serde(default)]
    pub delta_files: BTreeMap<PathBuf, DeltaAssetV3>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BundlesV3 {
    pub companions: BundleArchive,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binaries: Option<BundleArchive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BundleArchive>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeltaAssetV3 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    pub asset: String,
    pub sha256: String,
    pub gz_sha256: String,
    pub gz_bytes: u64,
    pub bytes: u64,
    pub executable: bool,
}

impl DeltaAssetV3 {
    pub fn url(&self, default_base: &str) -> String {
        match &self.release_tag {
            Some(tag) => format!(
                "https://github.com/ssikssik/ssikssik-pilot/releases/download/{tag}/{}",
                self.asset
            ),
            None => format!("{default_base}/{}", self.asset),
        }
    }
}

pub(crate) fn safe_token(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && !value.contains("..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn validate_delta_common(
    path: &Path,
    release_tag: Option<&str>,
    asset: &str,
    sha256: &str,
    gz_sha256: &str,
    gz_bytes: u64,
    bytes: u64,
) -> Result<()> {
    if let Some(tag) = release_tag {
        if !tag.starts_with("runtime-") || !safe_token(tag, 128) {
            return Err(invalid(format!(
                "invalid delta release tag for {}",
                path.display()
            )));
        }
    }
    if !allowed_artifact(path)
        || !path.starts_with("rust/bin")
        || is_metadata_artifact(path)
        || !safe_token(asset, 160)
        || !asset.ends_with(".gz")
        || !hex(sha256, 64)
        || !hex(gz_sha256, 64)
        || bytes == 0
        || bytes > MAX_DELTA_FILE_BYTES
        || gz_bytes == 0
        || gz_bytes > bytes.saturating_add(1024 * 1024)
    {
        return Err(invalid(format!(
            "invalid delta asset descriptor: {}",
            path.display()
        )));
    }
    Ok(())
}

impl BundleArchive {
    pub fn validate(&self) -> Result<()> {
        if !self.release_tag.starts_with("runtime-")
            || !safe_token(&self.release_tag, 128)
            || !safe_token(&self.name, 160)
            || !self.name.ends_with(".tar.gz")
            || !hex(&self.sha256, 64)
            || self.bytes == 0
            || self.bytes > MAX_UNPACKED_BYTES
            || self.unpacked_bytes == 0
            || self.unpacked_bytes > MAX_UNPACKED_BYTES
        {
            return Err(invalid("invalid runtime bundle archive descriptor"));
        }
        Ok(())
    }

    pub fn url(&self) -> String {
        format!(
            "https://github.com/ssikssik/ssikssik-pilot/releases/download/{}/{}",
            self.release_tag, self.name
        )
    }
}

impl DescriptorV2 {
    pub fn validate(&self, sha: &str) -> Result<()> {
        if self.schema != 2
            || self.source_commit != sha
            || !hex(sha, 40)
            || self.architecture != "aarch64"
            || self.agnos_version != "20.8"
            || !hex(&self.manifest_sha256, 64)
            || self.manifest_bytes == 0
            || self.manifest_bytes > MAX_JSON_BYTES
            || self.unpacked_bytes == 0
            || self.unpacked_bytes > MAX_UNPACKED_BYTES
            || self.delta_files.len() > MAX_DELTA_FILES
        {
            return Err(invalid(
                "invalid v2 runtime release identity, schema, manifest or size",
            ));
        }
        self.bundles.companions.validate()?;
        self.bundles.binaries.validate()?;
        if let Some(metadata) = &self.bundles.metadata {
            metadata.validate()?;
        }
        let expected_tag = format!("runtime-{sha}");
        if self.bundles.binaries.release_tag != expected_tag {
            return Err(invalid("binaries bundle tag must match source commit"));
        }
        if let Some(metadata) = &self.bundles.metadata {
            if metadata.release_tag != expected_tag {
                return Err(invalid("metadata bundle tag must match source commit"));
            }
        }
        for (path, asset) in &self.delta_files {
            validate_delta_common(
                path,
                None,
                &asset.asset,
                &asset.sha256,
                &asset.gz_sha256,
                asset.gz_bytes,
                asset.bytes,
            )?;
        }
        Ok(())
    }
}

impl DescriptorV3 {
    pub fn validate(&self, sha: &str) -> Result<()> {
        if self.schema != 3
            || self.source_commit != sha
            || !hex(sha, 40)
            || self.architecture != "aarch64"
            || self.agnos_version != "20.8"
            || !hex(&self.manifest_sha256, 64)
            || self.manifest_bytes == 0
            || self.manifest_bytes > MAX_JSON_BYTES
            || self.unpacked_bytes == 0
            || self.unpacked_bytes > MAX_UNPACKED_BYTES
            || self.delta_files.len() > MAX_DELTA_FILES
        {
            return Err(invalid(
                "invalid v3 runtime release identity, schema, manifest or size",
            ));
        }
        self.bundles.companions.validate()?;
        let expected_tag = format!("runtime-{sha}");
        if let Some(binaries) = &self.bundles.binaries {
            binaries.validate()?;
            if binaries.release_tag != expected_tag {
                return Err(invalid("binaries bundle tag must match source commit"));
            }
        } else if self.delta_files.is_empty() {
            return Err(invalid(
                "v3 runtime release without binaries bundle requires delta_files",
            ));
        }
        if let Some(metadata) = &self.bundles.metadata {
            metadata.validate()?;
        }
        for (path, asset) in &self.delta_files {
            validate_delta_common(
                path,
                asset.release_tag.as_deref(),
                &asset.asset,
                &asset.sha256,
                &asset.gz_sha256,
                asset.gz_bytes,
                asset.bytes,
            )?;
        }
        Ok(())
    }
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub schema: u32,
    pub source_commit: String,
    pub agnos_version: String,
    pub files: Vec<Artifact>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Artifact {
    pub path: PathBuf,
    pub sha256: String,
    pub executable: bool,
}
impl Manifest {
    pub fn validate(&self, sha: &str) -> Result<()> {
        if self.schema != 1
            || self.source_commit != sha
            || !hex(sha, 40)
            || self.agnos_version != "20.8"
            || self.files.len() > 10000
        {
            return Err(invalid("invalid runtime manifest identity or size"));
        }
        let mut paths = BTreeSet::new();
        for artifact in &self.files {
            if !allowed_artifact(&artifact.path)
                || !hex(&artifact.sha256, 64)
                || !paths.insert(&artifact.path)
                || (source_asset(&artifact.path) && artifact.executable)
            {
                return Err(invalid(format!(
                    "invalid or duplicate manifest artifact: {}",
                    artifact.path.display()
                )));
            }
        }
        for binary in REQUIRED {
            let path = PathBuf::from(format!("rust/bin/{binary}"));
            if !self
                .files
                .iter()
                .any(|file| file.path == path && file.executable)
            {
                return Err(invalid(format!(
                    "required executable absent from manifest: {binary}"
                )));
            }
        }
        if !self.files.iter().any(|file| {
            file.path.starts_with("rust/bin/usbgpu-assets")
                && file.path != Path::new("rust/bin/usbgpu-assets")
        }) {
            return Err(invalid(
                "required GPU bootstrap assets absent from manifest",
            ));
        }
        Ok(())
    }
}
pub(crate) fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
const SOURCE_ASSET_RULES: [(&str, &[&str]); 7] = [
    ("openpilot/selfdrive/assets/fonts", &["ttf", "otf", "ttc"]),
    ("openpilot/selfdrive/assets", &["png", "svg", "webp", "jpg", "jpeg"]),
    ("openpilot/selfdrive/ssikssik/cluster/assets", &["png", "svg", "webp"]),
    ("openpilot/selfdrive/ssikssik/web/assets", &["png", "svg", "webp"]),
    ("openpilot/selfdrive/ssikssik/xiaoge/assets", &["onnx", "json", "bin"]),
    ("openpilot/selfdrive/ssikssik/lane_type/assets", &["onnx", "json", "bin"]),
    ("panda/board/obj", &["bin", "signed"]),
];

pub(crate) fn source_asset(path: &Path) -> bool {
    if !clean_path(path) {
        return false;
    }
    if SOURCE_ASSETS.iter().any(|asset| Path::new(asset) == path) {
        return true;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SOURCE_ASSET_RULES.iter().any(|(prefix, exts)| {
        let prefix = Path::new(prefix);
        path.starts_with(prefix)
            && path != prefix
            && exts.iter().any(|allowed| ext.eq_ignore_ascii_case(allowed))
    })
}
pub(crate) fn is_metadata_artifact(path: &Path) -> bool {
    path.starts_with("rust/bin/radarcan-dbc") || source_asset(path)
}
pub(crate) fn clean_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.as_os_str().len() <= 4096
        && path.components().all(|p| matches!(p, Component::Normal(_)))
        && path.to_str().is_some_and(|s| {
            !s.contains('\0')
                && !s.contains('\\')
                && !s.contains("//")
                && !s.split('/').any(|p| p == "." || p == "..")
        })
}
pub(crate) fn allowed_artifact(path: &Path) -> bool {
    clean_path(path)
        && (path.starts_with("rust/bin") && path != Path::new("rust/bin") || source_asset(path))
}
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path)?;
    if file.metadata()?.len() > MAX_JSON_BYTES {
        return Err(invalid("JSON exceeds size limit"));
    }
    Ok(serde_json::from_reader(file.take(MAX_JSON_BYTES))?)
}
pub(crate) fn digest(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(format!("{:x}", digest.finalize()))
}
pub(crate) fn verify_generation(root: &Path, descriptor: &Descriptor) -> Result<Manifest> {
    verify_generation_with(root, descriptor, 1)
}
/// `readers` above one is reserved for the launcher's boot-time activation,
/// before any service starts. Staging and repair may run while driving and keep
/// the single serial reader.
pub(crate) fn verify_generation_with(
    root: &Path,
    descriptor: &Descriptor,
    readers: usize,
) -> Result<Manifest> {
    let path = root.join("rust/runtime-manifest.json");
    if !fs::symlink_metadata(&path)?.is_file()
        || !fs::symlink_metadata(root.join(".runtime-release.json"))?.is_file()
    {
        return Err(invalid(
            "generation manifest and descriptor must be regular files",
        ));
    }
    if digest(&path)? != descriptor.manifest_sha256() {
        return Err(invalid("sealed manifest digest mismatch"));
    }
    let manifest: Manifest = read_json(&path)?;
    manifest.validate(descriptor.source_commit())?;
    verify_files_with(root, &manifest, readers)?;
    let mut source_bytes = 0_u64;
    for artifact in manifest.files.iter().filter(|f| source_asset(&f.path)) {
        source_bytes = source_bytes
            .checked_add(fs::metadata(root.join(&artifact.path))?.len())
            .ok_or_else(|| invalid("source asset size overflow"))?;
    }
    if source_bytes > 128 * 1024 * 1024 {
        return Err(invalid("source assets exceed reserved activation growth"));
    }
    let mut expected: BTreeSet<_> = manifest
        .files
        .iter()
        .map(|f| f.path.clone())
        .chain([
            PathBuf::from("rust/runtime-manifest.json"),
            PathBuf::from(".runtime-release.json"),
        ])
        .collect();
    // Older generations need not have a repair cache. This non-executable
    // retained download is verified against the descriptor again before use.
    match fs::symlink_metadata(root.join(crate::CACHED_ARCHIVE)) {
        Ok(metadata) if metadata.is_file() => {
            expected.insert(PathBuf::from(crate::CACHED_ARCHIVE));
        }
        Ok(_) => return Err(invalid("repair archive is not a regular file")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    verify_tree(root, Path::new(""), &expected)?;
    Ok(manifest)
}
pub(crate) fn verify_files(root: &Path, manifest: &Manifest) -> Result<()> {
    verify_files_with(root, manifest, 1)
}
pub(crate) fn verify_files_with(root: &Path, manifest: &Manifest, readers: usize) -> Result<()> {
    let root = root.canonicalize()?;
    let expected: BTreeSet<_> = manifest.files.iter().map(|f| f.path.clone()).collect();
    let files: Vec<_> = manifest.files.iter().collect();
    verify_artifacts(&root, &files, readers)?;
    verify_tree(&root, Path::new("rust/bin"), &expected)
}
pub(crate) fn verify_source_assets(root: &Path, manifest: &Manifest) -> Result<()> {
    verify_source_assets_with(root, manifest, 1)
}
pub(crate) fn verify_source_assets_with(
    root: &Path,
    manifest: &Manifest,
    readers: usize,
) -> Result<()> {
    let root = root.canonicalize()?;
    let files: Vec<_> = manifest
        .files
        .iter()
        .filter(|f| source_asset(&f.path))
        .collect();
    verify_artifacts(&root, &files, readers)
}
/// Readers for the boot-time activation check, matching the launcher's own
/// boot verification. Never use this while services or driving may be running.
pub(crate) fn activation_readers() -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .clamp(1, 4)
}
const PARALLEL_READ_BYTES: usize = 256 * 1024;
/// `root` must already be canonical. One reader keeps the original serial check.
fn verify_artifacts(root: &Path, files: &[&Artifact], readers: usize) -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    if readers <= 1 {
        for artifact in files {
            verify_one_artifact(root, artifact)?;
        }
        return Ok(());
    }
    // Equal digests only schedule candidates together. They never establish
    // file identity. Bound each batch so independent copies can still fan out.
    let mut jobs: Vec<Vec<usize>> = Vec::new();
    let mut groups = BTreeMap::new();
    for (index, artifact) in files.iter().enumerate() {
        let job = *groups.entry(artifact.sha256.as_str()).or_insert(jobs.len());
        if job == jobs.len() {
            jobs.push(Vec::new());
        }
        jobs[job].push(index);
        if jobs[job].len() == 8 {
            groups.remove(artifact.sha256.as_str());
        }
    }
    // Claim files dynamically: small files and large models are interleaved.
    let next = AtomicUsize::new(0);
    let check = || {
        let mut buffer = vec![0; PARALLEL_READ_BYTES];
        loop {
            let job = jobs.get(next.fetch_add(1, Ordering::Relaxed))?;
            let mut previous = None;
            for &index in job {
                if let Err(error) =
                    verify_artifact_shared(root, files[index], &mut buffer, &mut previous)
                {
                    next.store(jobs.len(), Ordering::Relaxed);
                    return Some((index, error));
                }
            }
        }
    };
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 1..readers.min(jobs.len()) {
            // If threads are scarce the caller still drains the same queue.
            match std::thread::Builder::new().spawn_scoped(scope, check) {
                Ok(worker) => workers.push(worker),
                Err(_) => break,
            }
        }
        let mut failure = check();
        for worker in workers {
            let result = worker.join().unwrap_or_else(|_| {
                Some((usize::MAX, invalid("runtime verification worker panicked")))
            });
            if let Some((index, error)) = result {
                // Report the first failing manifest entry, independent of timing.
                if failure.as_ref().is_none_or(|(first, _)| index < *first) {
                    failure = Some((index, error));
                }
            }
        }
        failure.map_or(Ok(()), |(_, error)| Err(error))
    })
}
struct VerifiedLink {
    // Holding the file keeps its inode from being reused while it is compared.
    _pin: File,
    metadata: fs::Metadata,
    sha256: String,
}
fn same_version(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.len() == b.len()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.mode() == b.mode()
        && a.nlink() == b.nlink()
}
fn check_artifact_mode(metadata: &fs::Metadata, artifact: &Artifact) -> Result<()> {
    if !metadata.is_file()
        || metadata.permissions().mode() & 0o6000 != 0
        || (artifact.executable && metadata.permissions().mode() & 0o111 == 0)
    {
        return Err(invalid(format!(
            "artifact type or executable mode mismatch: {}",
            artifact.path.display()
        )));
    }
    Ok(())
}
/// Same rules as `verify_one_artifact`. A hard link to the object hashed just
/// before, with the same expected digest and unchanged inode version, is not
/// read twice; every path still gets its own type, mode and ELF checks.
fn verify_artifact_shared(
    root: &Path,
    artifact: &Artifact,
    buffer: &mut [u8],
    previous: &mut Option<VerifiedLink>,
) -> Result<()> {
    let path = root.join(&artifact.path).canonicalize()?;
    if !path.starts_with(root) {
        return Err(invalid("artifact escapes package root"));
    }
    let metadata = fs::metadata(&path)?;
    check_artifact_mode(&metadata, artifact)?;
    let mut file = File::open(&path)?;
    let opened = file.metadata()?;
    if !same_version(&metadata, &opened) {
        return Err(invalid(format!(
            "artifact changed while opening: {}",
            artifact.path.display()
        )));
    }
    let shared = opened.nlink() > 1
        && previous
            .as_ref()
            .is_some_and(|p| p.sha256 == artifact.sha256 && same_version(&p.metadata, &opened));
    if !shared {
        #[cfg(target_os = "linux")]
        if opened.len() >= 8 * 1024 * 1024 {
            // A hint only; a kernel declining it is harmless.
            let _ = rustix::fs::fadvise(&file, 0, None, rustix::fs::Advice::Sequential);
        }
        let mut digest = Sha256::new();
        loop {
            let n = file.read(buffer)?;
            if n == 0 {
                break;
            }
            digest.update(&buffer[..n]);
        }
        if format!("{:x}", digest.finalize()) != artifact.sha256 {
            return Err(invalid(format!(
                "artifact digest mismatch: {}",
                artifact.path.display()
            )));
        }
    }
    verify_elf(&path, artifact.executable)?;
    if !shared && opened.nlink() > 1 {
        if !same_version(&opened, &file.metadata()?) {
            return Err(invalid(format!(
                "artifact changed while hashing: {}",
                artifact.path.display()
            )));
        }
        *previous = Some(VerifiedLink {
            _pin: file,
            metadata: opened,
            sha256: artifact.sha256.clone(),
        });
    }
    Ok(())
}
fn verify_one_artifact(root: &Path, artifact: &Artifact) -> Result<()> {
    let path = root.join(&artifact.path).canonicalize()?;
    if !path.starts_with(root) {
        return Err(invalid("artifact escapes package root"));
    }
    let metadata = fs::metadata(&path)?;
    check_artifact_mode(&metadata, artifact)?;
    if digest(&path)? != artifact.sha256 {
        return Err(invalid(format!(
            "artifact digest mismatch: {}",
            artifact.path.display()
        )));
    }
    verify_elf(&path, artifact.executable)
}
pub(crate) fn verify_elf(path: &Path, executable: bool) -> Result<()> {
    let mut bytes = [0; 64];
    let n = File::open(path)?.read(&mut bytes)?;
    if (executable || bytes[..4] == *b"\x7fELF")
        && (n < 64
            || bytes[..7] != *b"\x7fELF\x02\x01\x01"
            || u16::from_le_bytes([bytes[18], bytes[19]]) != 183
            || u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) != 1
            || u16::from_le_bytes([bytes[52], bytes[53]]) != 64)
    {
        return Err(invalid(format!(
            "artifact is not a valid AArch64 ELF: {}",
            path.display()
        )));
    }
    Ok(())
}
fn verify_tree(root: &Path, relative: &Path, expected: &BTreeSet<PathBuf>) -> Result<()> {
    let mut directories = vec![relative.to_path_buf()];
    let mut count = 0_u32;
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(root.join(&directory))? {
            let entry = entry?;
            count = count
                .checked_add(1)
                .ok_or_else(|| invalid("member count overflow"))?;
            if count > 20000 {
                return Err(invalid("too many package members"));
            }
            let path = directory.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                if !expected.iter().any(|file| file.starts_with(&path)) {
                    return Err(invalid("unexpected package directory"));
                }
                directories.push(path);
            } else if !expected.contains(&path) {
                return Err(invalid(format!(
                    "unexpected package member: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_elf(tag: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0_u8; 128];
        bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        bytes[18..20].copy_from_slice(&183_u16.to_le_bytes());
        bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
        bytes[52..54].copy_from_slice(&64_u16.to_le_bytes());
        let len = tag.len().min(64);
        bytes[64..64 + len].copy_from_slice(&tag[..len]);
        bytes
    }

    fn write_valid_tree(root: &Path, sha: &str) -> Manifest {
        fs::create_dir_all(root.join("rust/bin/usbgpu-assets")).unwrap();
        let mut files = Vec::new();
        for name in REQUIRED {
            let rel = PathBuf::from(format!("rust/bin/{name}"));
            let data = valid_elf(name.as_bytes());
            let path = root.join(&rel);
            fs::write(&path, &data).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            files.push(Artifact {
                path: rel,
                sha256: format!("{:x}", Sha256::digest(&data)),
                executable: true,
            });
        }
        let asset_rel = PathBuf::from("rust/bin/usbgpu-assets/model.bin");
        let asset_data = b"gpu-asset";
        fs::write(root.join(&asset_rel), asset_data).unwrap();
        fs::set_permissions(root.join(&asset_rel), fs::Permissions::from_mode(0o644)).unwrap();
        files.push(Artifact {
            path: asset_rel,
            sha256: format!("{:x}", Sha256::digest(asset_data)),
            executable: false,
        });
        Manifest {
            schema: 1,
            source_commit: sha.to_owned(),
            agnos_version: "20.8".into(),
            files,
        }
    }

    #[test]
    fn verify_files_rejects_non_aarch64_elf_setuid_and_unexpected_member() {
        let sha = "a".repeat(40);
        let temp = tempfile::tempdir().unwrap();
        let mut manifest = write_valid_tree(temp.path(), &sha);
        manifest.validate(&sha).unwrap();
        verify_files(temp.path(), &manifest).unwrap();

        // Unexpected file in rust/bin is rejected.
        let extra = temp.path().join("rust/bin/rogue");
        fs::write(&extra, b"rogue").unwrap();
        assert!(verify_files(temp.path(), &manifest).is_err());
        fs::remove_file(&extra).unwrap();

        // Privileged setuid bit on executable is rejected.
        let launch = temp.path().join("rust/bin/openpilot-launch");
        fs::set_permissions(&launch, fs::Permissions::from_mode(0o4755)).unwrap();
        assert!(verify_files(temp.path(), &manifest).is_err());
        fs::set_permissions(&launch, fs::Permissions::from_mode(0o755)).unwrap();

        // Non-AArch64 ELF (e.g. x86_64 machine=62) is rejected even when SHA-256 matches manifest.
        let mut x86_elf = valid_elf(b"x86");
        x86_elf[18..20].copy_from_slice(&62_u16.to_le_bytes());
        fs::write(&launch, &x86_elf).unwrap();
        manifest.files[0].sha256 = format!("{:x}", Sha256::digest(&x86_elf));
        assert!(verify_files(temp.path(), &manifest).is_err());
    }

    /// Adds a large model, a hard link to it and an independent copy, all with
    /// the same expected digest, as the boot-time parallel check sees them.
    fn add_shared_models(root: &Path, manifest: &mut Manifest) -> Vec<u8> {
        let data: Vec<u8> = (0..(3 * PARALLEL_READ_BYTES + 17))
            .map(|i| (i * 31 % 251) as u8)
            .collect();
        let sha256 = format!("{:x}", Sha256::digest(&data));
        let models = root.join("rust/bin/usbgpu-assets");
        fs::write(models.join("weights.bin"), &data).unwrap();
        fs::hard_link(models.join("weights.bin"), models.join("weights-link.bin")).unwrap();
        fs::write(models.join("weights-copy.bin"), &data).unwrap();
        // Manifest order: the inode, its link, then the copy that follows them.
        for name in ["weights-copy.bin", "weights-link.bin", "weights.bin"] {
            manifest.files.insert(
                0,
                Artifact {
                    path: PathBuf::from(format!("rust/bin/usbgpu-assets/{name}")),
                    sha256: sha256.clone(),
                    executable: false,
                },
            );
        }
        data
    }

    #[test]
    fn parallel_boot_check_rejects_every_case_the_serial_check_rejects() {
        let sha = "a".repeat(40);
        let temp = tempfile::tempdir().unwrap();
        let mut manifest = write_valid_tree(temp.path(), &sha);
        let data = add_shared_models(temp.path(), &mut manifest);
        manifest.validate(&sha).unwrap();
        let models = temp.path().join("rust/bin/usbgpu-assets");
        let both = |manifest: &Manifest| {
            let serial = verify_files_with(temp.path(), manifest, 1);
            let parallel = verify_files_with(temp.path(), manifest, 4);
            assert_eq!(
                serial.is_ok(),
                parallel.is_ok(),
                "{serial:?} vs {parallel:?}"
            );
            parallel
        };
        both(&manifest).unwrap();

        // An independent copy sharing the expected digest is still read: a
        // corrupted copy is caught even though its twin was hashed first.
        let mut corrupt = data.clone();
        corrupt[PARALLEL_READ_BYTES + 5] ^= 1;
        fs::write(models.join("weights-copy.bin"), &corrupt).unwrap();
        let error = both(&manifest).unwrap_err().to_string();
        assert!(error.contains("weights-copy.bin"), "{error}");
        fs::write(models.join("weights-copy.bin"), &data).unwrap();
        both(&manifest).unwrap();

        // Corrupting the shared inode fails through either link.
        fs::write(models.join("weights.bin"), &corrupt).unwrap();
        assert!(both(&manifest).is_err());
        fs::write(models.join("weights.bin"), &data).unwrap();

        // A missing model, a setuid alias and an unexpected member still fail.
        fs::remove_file(models.join("weights-link.bin")).unwrap();
        assert!(both(&manifest).is_err());
        fs::hard_link(models.join("weights.bin"), models.join("weights-link.bin")).unwrap();
        both(&manifest).unwrap();
        let launch = temp.path().join("rust/bin/openpilot-launch");
        fs::set_permissions(&launch, fs::Permissions::from_mode(0o4755)).unwrap();
        assert!(both(&manifest).is_err());
        fs::set_permissions(&launch, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(temp.path().join("rust/bin/rogue"), b"rogue").unwrap();
        assert!(both(&manifest).is_err());
        fs::remove_file(temp.path().join("rust/bin/rogue")).unwrap();

        // Several failures report the first manifest entry, as the serial check does.
        fs::write(models.join("weights-copy.bin"), &corrupt).unwrap();
        fs::write(&launch, b"tampered").unwrap();
        let serial = verify_files_with(temp.path(), &manifest, 1)
            .unwrap_err()
            .to_string();
        let parallel = verify_files_with(temp.path(), &manifest, 4)
            .unwrap_err()
            .to_string();
        assert_eq!(serial, parallel);
    }

    #[test]
    fn source_asset_allows_safe_asset_prefixes_and_rejects_scripts_and_traversal() {
        // Existing pinned assets and new forward-compatible assets under safe prefixes.
        for path in [
            "openpilot/selfdrive/assets/fonts/Pretendard-SemiBold.ttf",
            "openpilot/selfdrive/assets/fonts/wanted/WantedSans-Bold.otf",
            "openpilot/selfdrive/assets/icons_mici/onroad/new_badge.png",
            "openpilot/selfdrive/ssikssik/web/assets/new_icon.svg",
            "openpilot/selfdrive/ssikssik/xiaoge/assets/future_model.onnx",
            "openpilot/selfdrive/ssikssik/lane_type/assets/lane_strip_v5.json",
            "panda/board/obj/panda_future.bin.signed",
        ] {
            assert!(source_asset(Path::new(path)), "expected allowed: {path}");
            assert!(allowed_artifact(Path::new(path)), "expected allowed_artifact: {path}");
        }
        // Scripts, source code, shared libs, arbitrary paths, and path traversal remain rejected.
        for bad in [
            "openpilot/selfdrive/assets/fonts/evil.py",
            "openpilot/selfdrive/assets/evil.sh",
            "openpilot/selfdrive/assets/evil.so",
            "openpilot/selfdrive/assets/fonts/../evil.png",
            "openpilot/selfdrive/manager/manager.py",
            "launch_openpilot.sh",
            "panda/board/obj/evil.py",
            "openpilot/selfdrive/assets/fonts",
        ] {
            assert!(!source_asset(Path::new(bad)), "expected rejected: {bad}");
        }
    }
}
