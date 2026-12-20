//! Pinned sunnypilot Chestnut plans. Never interpret the trailing pickle.
mod delivery;
mod runtime;
use crate::{
    model::Manifest,
    worker::{Info, Input, Metadata},
    Error,
};
pub use runtime::{Prepared, Runner};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::OnceLock,
};

#[derive(Deserialize)]
pub struct Pin {
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) sha256: String,
    pub(crate) size: u64,
    header: String,
    kernels: Vec<String>,
    #[serde(default)]
    reference_nan_prefix: usize,
}
pub(crate) fn pins() -> &'static [Pin] {
    static ALL: OnceLock<Vec<Pin>> = OnceLock::new();
    ALL.get_or_init(|| {
        serde_json::from_str(include_str!("models.json")).expect("embedded SPT pins")
    })
}
pub(crate) fn find(digest: &str) -> Option<&'static Pin> {
    pins().iter().find(|p| p.sha256 == digest)
}
pub fn identify(path: &Path) -> Option<&'static Pin> {
    if !path.ends_with("model.pkl") {
        return None;
    }
    find(path.parent()?.file_name()?.to_str()?)
}
impl Pin {
    pub(crate) fn manifest(&self) -> Manifest {
        Manifest {
            model_id: format!("spt-{}", &self.sha256[..12]),
            filename: "driving_tinygrad.pkl".into(),
            sha256: self.sha256.clone(),
            url: self.url.clone(),
            size: self.size,
        }
    }
}
type Span = [u64; 2];
#[derive(Deserialize)]
struct Plan {
    parts: Vec<Part>,
    extras: Span,
}
#[derive(Deserialize)]
struct Part {
    key: serde_json::Value,
    blob: Span,
    header: Header,
}
#[derive(Deserialize)]
struct Header {
    buffers: Vec<Storage>,
    inputs: Vec<Slot>,
    calls: Vec<Call>,
    returns: Returns,
    check: Check,
}
#[derive(Deserialize)]
struct Storage {
    nbytes: u64,
    init: Option<Span>,
}
#[derive(Deserialize)]
struct Slot {
    slot: usize,
    name: Option<String>,
    dtype: String,
    numel: u64,
}
impl Slot {
    fn bytes(&self) -> Result<u64, Error> {
        let width = match self.dtype.as_str() {
            "dtypes.f32" | "dtypes.float" => 4,
            "dtypes.uchar" | "dtypes.u8" => 1,
            _ => return Err(BAD),
        };
        self.numel
            .checked_mul(width)
            .filter(|n| (1..=16 << 20).contains(n))
            .ok_or(BAD)
    }
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Call {
    Program {
        target: Target,
        lib: Span,
        args: Vec<Arg>,
        global_size: [u32; 3],
        local_size: [u32; 3],
    },
    Copy {
        args: Vec<Arg>,
    },
}
#[derive(Deserialize)]
struct Target {
    arch: String,
    device: String,
    interface: String,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Arg {
    Slot {
        input: usize,
    },
    View {
        buffer: usize,
        offset: u64,
        nbytes: u64,
    },
}
#[derive(Deserialize)]
struct Returns {
    tensors: Vec<Arg>,
}
#[derive(Deserialize)]
struct Check {
    inputs: Vec<(Vec<String>, Tensor, String)>,
    outputs: Vec<Tensor>,
}
#[derive(Deserialize)]
struct Tensor {
    data: Span,
}
const BAD: Error = Error::Contract("invalid or unsupported Chestnut SPTGPLN1 plan");
fn header(reader: &mut impl Read, pin: &Pin) -> Result<(Plan, u64), Error> {
    let mut prefix = [0; 16];
    reader.read_exact(&mut prefix)?;
    let n = u64::from_le_bytes(prefix[8..].try_into().unwrap());
    if &prefix[..8] != b"SPTGPLN1" || n > 2 << 20 {
        return Err(BAD);
    }
    let mut bytes = vec![0; n as usize];
    reader.read_exact(&mut bytes)?;
    let mut sha = Sha256::new();
    sha.update(prefix);
    sha.update(&bytes);
    if format!("{:x}", sha.finalize()) != pin.header {
        return Err(BAD);
    }
    let plan: Plan = serde_json::from_slice(&bytes)?;
    let base = (16 + n).next_multiple_of(256);
    if plan.parts.len() != pin.kernels.len()
        || base + plan.extras[1] != pin.size
        || plan.parts.iter().any(|p| p.blob != [0, plan.extras[1]])
    {
        return Err(BAD);
    }
    Ok((plan, base))
}
impl Header {
    fn libraries(&self) -> BTreeSet<Span> {
        self.calls
            .iter()
            .filter_map(|c| match c {
                Call::Program { lib, .. } => Some(*lib),
                _ => None,
            })
            .collect()
    }
    fn verify_kernels(
        &self,
        expected: &str,
        mut read: impl FnMut(Span) -> Result<Vec<u8>, Error>,
    ) -> Result<BTreeMap<Span, Vec<u8>>, Error> {
        let mut hash = Sha256::new();
        let mut result = BTreeMap::new();
        for span in self.libraries() {
            let code = read(span)?;
            hash.update(&code);
            result.insert(span, code);
        }
        if format!("{:x}", hash.finalize()) != expected {
            return Err(BAD);
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires SPT_FIXTURES with source headers and kernel ranges"]
    fn all_plans() {
        let root = std::path::PathBuf::from(std::env::var_os("SPT_FIXTURES").unwrap());
        let catalog = crate::amd_metadata::Catalog::bundled().unwrap();
        let registers = catalog.queue_registers([12, 0, 0], [6, 3, 1]).unwrap();
        let mut calls = 0;
        for (i, pin) in pins().iter().enumerate() {
            let (plan, _) = header(
                &mut File::open(root.join(format!("{i:02}.raw"))).unwrap(),
                pin,
            )
            .unwrap();
            for (j, p) in plan.parts.iter().enumerate() {
                let h = &p.header;
                let start = h.libraries().first().unwrap()[0];
                let camera = if j == 0 { [1344, 760] } else { [1928, 1208] };
                h.info(pin, camera).unwrap();
                let names = h.names().unwrap();
                for (path, t, _) in &h.check.inputs {
                    let idx = names.iter().position(|n| Some(n) == path.last()).unwrap();
                    assert_eq!(h.inputs[idx].bytes().unwrap(), t.data[1] - t.data[0]);
                }
                let bytes = std::fs::read(root.join(format!("{i:02}.kern{j}"))).unwrap();
                let libs = h
                    .verify_kernels(&pin.kernels[j], |[a, b]| {
                        Ok(bytes[(a - start) as usize..(b - start) as usize].to_vec())
                    })
                    .unwrap();
                let kernels = libs
                    .iter()
                    .map(|(key, code)| {
                        (
                            *key,
                            crate::kernel::Kernel::load(&catalog, code, 12, 64)
                                .unwrap_or_else(|e| panic!("model {i}/{j} {key:?}: {e}")),
                        )
                    })
                    .collect::<BTreeMap<_, _>>();
                let expected = std::fs::read(root.join(format!("{i:02}.ref{j}"))).unwrap();
                assert!(runtime::compare(
                    &expected,
                    &expected,
                    false,
                    pin.reference_nan_prefix
                ));
                let mut packets = crate::packets::ComputePackets::new(&catalog, &registers, 12, 1);
                for c in &h.calls {
                    if let Call::Program {
                        lib,
                        args,
                        global_size,
                        local_size,
                        ..
                    } = c
                    {
                        let descriptor = &kernels[lib].descriptor;
                        packets
                            .dispatch(crate::packets::Dispatch {
                                descriptor,
                                program_base: 0x100000,
                                arguments: 0x200000,
                                global: *global_size,
                                local: *local_size,
                                scratch_address: 0x300000,
                                scratch_bytes: 1 << 20,
                                tmpring: 0,
                                waves_per_shader: 0,
                            })
                            .unwrap();
                        assert!(
                            args.len() * 8
                                <= kernels[lib].descriptor.kernargs_segment_size as usize,
                            "{i}/{j} {lib:?}"
                        );
                        calls += 1;
                    }
                }
                assert!(packets.words.len() < 1 << 20);
                assert_eq!(packets.indirect(0x400000).unwrap().len(), 4);
            }
        }
        println!("{calls} dispatches");
    }
}

#[cfg(test)]
mod integration {
    use super::*;
    #[test]
    fn catalog_pins_are_distinct_and_native() {
        let mut ids = BTreeSet::new();
        let mut hashes = BTreeSet::new();
        assert_eq!(pins().len(), 33);
        for pin in pins() {
            let manifest = pin.manifest();
            assert!(manifest.validate() && ids.insert(manifest.model_id));
            assert!(pin
                .url
                .starts_with("https://huggingface.co/datasets/sunnypilot/"));
            assert!(hashes.insert(&pin.sha256));
            assert!(crate::model_delivery::assets::native_model(&pin.sha256));
            assert!(!pin.kernels.is_empty() && pin.kernels.len() <= 2);
            for hash in pin.kernels.iter().chain([&pin.header]) {
                assert_eq!(hash.len(), 64);
                assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
            }
        }
    }
    #[test]
    fn reject_untrusted_headers() {
        let pin = &pins()[0];
        for bytes in [
            b"SPTGPLN1\x02\0\0\0\0\0\0\0{}".as_slice(),
            b"SPTGPLN1\xff\xff\xff\xff\xff\xff\xff\xff",
            b"SPTGPLN0",
            b"",
        ] {
            assert!(header(&mut &bytes[..], pin).is_err());
        }
    }
    #[test]
    #[ignore = "requires SPT_FIXTURES with full 00 and 31 downloads and SSIKSSIK_NATIVE_PROBE"]
    fn both_formats_install_and_prepare() {
        let fixtures = std::path::PathBuf::from(std::env::var_os("SPT_FIXTURES").unwrap());
        let assets = std::path::PathBuf::from(std::env::var_os("SSIKSSIK_NATIVE_PROBE").unwrap())
            .join("assets");
        let dir = tempfile::tempdir_in(&fixtures).unwrap();
        for i in [0, 31] {
            let pin = &pins()[i];
            let manifest = pin.manifest();
            std::fs::hard_link(
                fixtures.join(format!("{i:02}.full")),
                dir.path().join(manifest.cache_filename()),
            )
            .unwrap();
            let file = pin.install(dir.path(), &assets).unwrap().unwrap();
            assert_eq!(
                pin.installed(dir.path(), &assets).unwrap(),
                Some(file.clone())
            );
            let binding = crate::worker_artifact::bind(&file, &assets).unwrap();
            assert!(!binding.is_python_fallback());
            for camera in [[1344, 760], [1928, 1208]] {
                let model = pin
                    .prepare(&file, &assets, camera, Some(binding.manifest_sha256()))
                    .unwrap();
                assert_eq!(model.info.output_count, if i == 0 { 2580 } else { 18452 });
            }
        }
    }
}
