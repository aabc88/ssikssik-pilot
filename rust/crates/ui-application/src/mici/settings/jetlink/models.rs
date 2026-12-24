//! Jetlink model catalog, local additions, selection and detail formatting
//! (`openpilot/jetlink_models.py`, `openpilot/jetlink_catalog.py`, `openpilot/common/model_policy.py`).
use super::adapter::{MODEL_KEY, NEXT_MODEL_KEY, USB_KEY};
use crate::{
    params::{store::Store, Read},
    Error,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    env,
    fs::{self, File},
    io::Read as _,
    path::{Path, PathBuf},
};

pub const FAIRY: &str = "be6030a8b0c6a5a0d8b77675c6f1bd652ccfc32c818fbb914b2bc4a8799345b7";
pub const SPRINGBOCK: &str = "833d8f965c5db6dcfdf4ef6a5ac29e1470283b3e10bb6c0fd9094c3cca5b6432";
pub const PARALLAX_SHA: &str = openpilot_jetlink::parallax::PARALLAX_SHA;
pub const PARALLAX_NAME: &str = openpilot_jetlink::parallax::PARALLAX_NAME;
pub const PARALLAX_BYTES: u64 = openpilot_jetlink::parallax::PARALLAX_NBYTES;
pub const ETCW: &str = "613f7910e59f3053c98a8656da8fe65b0a82d203f744e9926f2033b31c662d4a";
pub const BEHAVIOR_SOURCE: &str =
    "ef60867c007aae2da342f84fb5689e2801a1ff9affacecb32acd9f0a89614332";
pub const BEHAVIOR: &str = "8850f52401a6a70d0e4666dc0f2040d25fb1c331c87971bd7d659569406b9061";

pub const N16_SHA: &str = openpilot_jetlink::jetson_pick::N16_SHA;
pub const N16_KR5_SHA: &str = openpilot_jetlink::jetson_pick::KR_V5_SHA;
pub const N16_KR8_SHA: &str = openpilot_jetlink::jetson_pick::KR_V8_SHA;
pub const N16_T6W5_SHA: &str = openpilot_jetlink::jetson_pick::T6W5_SHA;
pub const N16_BYTES: u64 = 814_591_107;
pub const N16_T6W5_BYTES: u64 = 817_151_022;

pub use openpilot_jetlink::jetson_pick::N16_SHAS;
pub const LS2_A0_SHA: &str = openpilot_jetlink::jetson_pick::LS2_A0_SHA;
pub const LS2_L10B_SHA: &str = openpilot_jetlink::jetson_pick::LS2_L10B_SHA;
pub const LS2_BYTES: u64 = openpilot_jetlink::jetson_pick::LS2_BYTES;

pub const CATALOG_LIMIT: usize = 256 * 1024;
const MAX_CATALOG_ROWS: usize = 512;
const MAX_MODEL_BYTES: u64 = 4 << 30;
pub const ADDITIONS_GROUP: &str = "신규 모델";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEntry {
    pub sha: String,
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelGroup {
    pub title: String,
    pub models: Vec<ModelEntry>,
}

type BuiltinRow = (&'static str, &'static str, u64);

const BUILTIN_GROUPS: &[(&str, &[BuiltinRow])] = &[
    (
        "Nov - Dec",
        &[
            (FAIRY, "Fairy Tale v1.1", 766_137_036),
            (
                "d2523a08c8228028358d260368f28c69afbf2b9210a32df4e9afcacb9b528737",
                "Fairy Tale 2 (PR)",
                749_774_001,
            ),
            (
                "bc125a9af33033ded89ac1886e27dbbe296da285275b2eb8fc0b5edb35b56c41",
                "Fairy Tale",
                766_137_036,
            ),
            (
                "4372a461bf5f28e4b85d9e9c9606f7c4d20430e195e4bba87b3db7d76c1f776d",
                "Impala",
                766_137_036,
            ),
            (SPRINGBOCK, "Springbok", 766_137_036),
            (
                "4eca9a8288968bf0a7d2e0d783b2d4cf02438ed189b06d25380872f06ec7c772",
                "Warthog",
                766_224_136,
            ),
            (ETCW, "ETCW Driving", 768_748_828),
            (BEHAVIOR, "Behavior Conditioning", 767_337_190),
            (
                "909a140019050a9d7f00db22dd4f4085928d2af9474a82244672ddab964f95a8",
                "Light Speed 2",
                768_749_892,
            ),
        ],
    ),
    (
        "N16",
        &[
            (N16_SHA, "N16 Nav", N16_BYTES),
            (N16_KR5_SHA, "N16 KR v5", N16_BYTES),
            (N16_KR8_SHA, "N16 KR v8", N16_BYTES),
            (N16_T6W5_SHA, "N16 KR T6w5 (v9)", N16_T6W5_BYTES),
        ],
    ),
    (
        "LS2 Nav",
        &[
            (LS2_A0_SHA, "LS2 Nav v2 A0", LS2_BYTES),
            (LS2_L10B_SHA, "LS2 Nav L10B", LS2_BYTES),
        ],
    ),
    (
        "Sep - Oct",
        &[
            (
                "6274eb4a3f3eb7ad1ab341d222bbba2ba709b06645dbbd15ac4971d6cb22ab21",
                "Light Speed v1.1",
                792_305_602,
            ),
            (
                "35976b11be3904eb78e32f7dc55a6abf8e9433ac5aa391a1998f1e9ce001b199",
                "Flip Flop",
                768_750_198,
            ),
            (
                "ceb38c593005b3338aee4ca057d5ad9ee64c58f8fdba0b41641a9d4cc6c36e36",
                "Train Track",
                792_467_570,
            ),
            (
                "87fe86ca0813c099efddf9173ba503be2e40ea4c5362c36812a44141f4cb07d4",
                "Mountain Dew",
                792_430_559,
            ),
            (
                "404a18cfd86d29637d20c697dfde245bb47c666ae016730ab674c65f4d1e1aa4",
                "Cinque Terre v3",
                766_354_845,
            ),
            (
                "09d080f36965bb2a0790500452bd328aa03c484d0222aa79d1ad9f021a522aec",
                "Cinque Terre v2",
                766_040_736,
            ),
            (
                "e8d821733be15ebe9e27498bc27ad8bbbd741980ece37d77f377294010b8ff28",
                "Cinque Terre",
                765_950_064,
            ),
        ],
    ),
    (
        "BMRLNAP",
        &[
            (
                "f3669cb7c8a9a8a13fcd6a8575958dd09a9ec76d9c9072ccdc76fad7cfa3a28d",
                "BMRLNAP v6",
                765_955_335,
            ),
            (
                "a086d5249fc308bb73993d1e64630c669d4c7df5bde85f42ad61902543648525",
                "BMRLNAP v4",
                765_953_504,
            ),
            (
                "9ef28165590af9be949230a36336e6d578bc656798e3d17c86656a2105460bea",
                "BMRLNAP v3",
                1_757_861_459,
            ),
            (
                "6afb28d58bfa7d7639832db8a61ff9209ef704ce1a9de2cdc20dd9004ec42bec",
                "BMRLNAP v2",
                1_757_861_459,
            ),
            (
                "57a3bf0c312dbf14c054b8f7f9282d1bc9216b44476f2c842c18bb9bca0a41f8",
                "BMRLNAP",
                1_764_417_969,
            ),
        ],
    ),
    (
        "Jul - Aug",
        &[
            (
                "3913109713cc782bdb001550a519f1fc6b36dbc7ade1cf6126622f044ff6adfb",
                "Sad",
                766_082_665,
            ),
            (
                "ae90227c1ba51d325a006e95c7c231c988198864a7b59fd1b62b2cc485d176f3",
                "Happy Birthday",
                1_757_855_836,
            ),
            (
                "dcd96339cae7ca50a04377be1edd9574d9cba1cbec5ab91b142d77bd5248d6b9",
                "I Desire",
                1_757_087_312,
            ),
            (
                "1c90cac0bb2b8f25940b3cca3be41704b90a42857fc9e735b7df1d6983ae2554",
                "TTTTFBRLM",
                1_757_101_084,
            ),
            (
                "62345fa8406e318599cb62a8dccc3eb4f7e4cd6750638f2dcf7075c42798cf34",
                "Tee Time",
                1_757_103_461,
            ),
            (
                "a501760a9d1d5fef0eab2b8c5d122d06124fc26dc8e0782e0aa94b82a208f0ff",
                "Lebowski",
                1_757_355_221,
            ),
        ],
    ),
    (
        "Archive",
        &[
            (
                "1563b85f6bd00d9e2edf50bdb69646f0d95d5ac0f218d5abe3fe54a13427d71b",
                "ResAction",
                792_485_215,
            ),
            (
                "1791d5940b2c048d0639813426dd2cf1d6f2a6727ed51e17c8bcea8bbe754123",
                "TGC",
                765_950_064,
            ),
            (
                "10926f2c0911821ca0e72439c1c3bf3ec11f0a08789aa14b7ee8f25379b2afa4",
                "Be Right Here",
                1_753_235_978,
            ),
            (
                "6fee5937923c74848df4a63f6239eb6331c6274dd4bdb7a5d6ec0388a8b543d5",
                "Queue 6fee5937",
                766_018_462,
            ),
            (
                "471f372751d5931e939320c211e35b7255f8fa8015125b3b3fd48ef43020257e",
                "Combined 471f3727",
                195_490_097,
            ),
        ],
    ),
    (
        "Exports",
        &[
            (
                "1855f69bc25badbae458dc557b1887bb14499eb04bfd1f2d8636a48af7cb3ed0",
                "Export 1855f69b",
                749_637_338,
            ),
            (
                "1cfd2c45353d876b5b257b24d77537de58ab90a44ae595f15b1f64b6ea3fd770",
                "Export 1cfd2c45",
                792_542_056,
            ),
            (
                "c392ba1aa1b4b89e850366024fa6c1beac1f1fdc3a7182e3c3b0234c55e08eeb",
                "Export c392ba1a",
                792_487_890,
            ),
            (
                "c7b300083b8dd6ce17545ef52edb6b577e3a805e6372f9f9343090604690242f",
                "Export c7b30008",
                766_320_181,
            ),
            (
                "350a47ea36e554fb71634c7361b2c2a2a3da07ecb211a4c6cff3d2c3013d1d82",
                "Export 350a47ea",
                69_671_018,
            ),
        ],
    ),
];

pub fn is_n16(sha: &str) -> bool {
    N16_SHAS.contains(&sha)
}

/// Graphs that take the route map and so need the ssikssik N16 Jetson server.
pub fn needs_n16_server(sha: &str) -> bool {
    is_n16(sha) || openpilot_jetlink::jetson_pick::LS2_SHAS.contains(&sha)
}

pub fn is_valid_sha256(sha: &str) -> bool {
    sha.len() == 64
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_valid_export(export: &str) -> bool {
    let Some((left, right)) = export.split_once('/') else {
        return false;
    };
    left.len() == 36
        && left
            .bytes()
            .all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && (1..=10).contains(&right.len())
        && right.bytes().all(|b| b.is_ascii_digit())
}

/// Exact character printability matching Python 3.12's `str.isprintable()`
/// across all Unicode code points (`0x0..=0x10FFFF`): allows ASCII space (`' '`)
/// and printable Unicode characters while rejecting all `C` (`Cc`/`Cf`/`Cs`/`Co`/`Cn`,
/// including unassigned code points such as `U+0378`) and `Z` (`Zl`/`Zp`/`Zs`
/// except `' '`) code points via binary search over the sorted non-printable table.
pub(crate) fn is_printable(c: char) -> bool {
    let cp = u32::from(c);
    if cp < 0x80 {
        return (0x20..=0x7e).contains(&cp);
    }
    super::printable_ranges::NON_PRINTABLE_RANGES
        .binary_search_by(|&(start, end)| {
            if end < cp {
                std::cmp::Ordering::Less
            } else if start > cp {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_err()
}

pub fn builtin_models() -> impl Iterator<Item = BuiltinRow> {
    BUILTIN_GROUPS
        .iter()
        .flat_map(|(_, models)| models.iter().copied())
}

fn lookup_builtin(sha: &str) -> Option<ModelEntry> {
    builtin_models()
        .find(|row| row.0 == sha)
        .map(|(sha, name, size)| ModelEntry {
            sha: sha.to_owned(),
            name: name.to_owned(),
            size,
        })
}

pub fn catalog_cache_path() -> Option<PathBuf> {
    let dir = if let Some(path) = env::var_os("CARROT_BIG_MODEL_DIR").filter(|p| !p.is_empty()) {
        PathBuf::from(path)
    } else if Path::new("/TICI").is_file() {
        PathBuf::from("/data/media/0/carrot/models")
    } else {
        PathBuf::from(env::var_os("HOME")?).join(".comma/models")
    };
    Some(dir.join("ssikssik-jetlink-v1.json"))
}

/// Validates and parses the offroad additions snapshot (`openpilot/jetlink_catalog.py:parse`).
pub fn parse_catalog(data: &[u8]) -> Result<Vec<ModelEntry>, &'static str> {
    if data.len() > CATALOG_LIMIT {
        return Err("oversized Jetlink catalog");
    }
    let Value::Array(rows) =
        serde_json::from_slice::<Value>(data).map_err(|_| "invalid Jetlink catalog")?
    else {
        return Err("invalid Jetlink catalog");
    };
    if rows.is_empty() || rows.len() > MAX_CATALOG_ROWS {
        return Err("invalid Jetlink catalog");
    }
    let mut prefixes: HashSet<String> =
        builtin_models().map(|row| row.0[..16].to_owned()).collect();
    prefixes.insert(BEHAVIOR_SOURCE[..16].to_owned());
    prefixes.insert(PARALLAX_SHA[..16].to_owned());
    let mut names: HashSet<String> = builtin_models().map(|row| row.1.to_lowercase()).collect();
    names.insert(PARALLAX_NAME.to_lowercase());
    let mut seen: HashSet<String> = HashSet::new();
    let mut extra: Vec<ModelEntry> = Vec::new();

    for row in &rows {
        let Some(map) = row.as_object() else {
            return Err("invalid Jetlink model");
        };
        let Some(sha) = map.get("sha").and_then(Value::as_str) else {
            return Err("invalid or duplicate Jetlink hash");
        };
        if !is_valid_sha256(sha) || !seen.insert(sha.to_owned()) {
            return Err("invalid or duplicate Jetlink hash");
        }
        let size_val = map.get("size");
        if let Some(builtin) = lookup_builtin(sha) {
            if size_val.and_then(Value::as_u64) != Some(builtin.size) {
                return Err("built-in model size changed");
            }
            continue;
        }
        if sha == PARALLAX_SHA {
            if size_val.and_then(Value::as_u64) != Some(PARALLAX_BYTES) {
                return Err("built-in model size changed");
            }
            continue;
        }
        if map.get("jetlink").and_then(Value::as_str) != Some("standard-v1") {
            continue;
        }
        let Some(name) = map.get("name").and_then(Value::as_str) else {
            return Err("invalid Jetlink entry");
        };
        let Some(size) = size_val.and_then(Value::as_u64) else {
            return Err("invalid Jetlink entry");
        };
        let name_len = name.chars().count();
        let name_lower = name.to_lowercase();
        if !(1..=64).contains(&name_len)
            || !name.chars().all(is_printable)
            || name.trim() != name
            || names.contains(&name_lower)
            || name.to_uppercase().starts_with("N16")
            || name
                .chars()
                .any(|c| matches!(c, '<' | '>' | '&' | '"' | '/' | '\\'))
            || prefixes.contains(&sha[..16])
            || size == 0
            || size > MAX_MODEL_BYTES
            || map.contains_key("url")
        {
            return Err("invalid Jetlink entry");
        }
        if let Some(export_val) = map.get("export") {
            if !export_val.is_null() {
                let Some(export) = export_val.as_str() else {
                    return Err("invalid export path");
                };
                if !is_valid_export(export) {
                    return Err("invalid export path");
                }
            }
        }
        prefixes.insert(sha[..16].to_owned());
        names.insert(name_lower);
        extra.push(ModelEntry {
            sha: sha.to_owned(),
            name: name.to_owned(),
            size,
        });
    }

    if !builtin_models().all(|row| seen.contains(row.0)) {
        return Err("incomplete Jetlink catalog");
    }
    Ok(extra)
}

pub fn additions_from(path: &Path) -> Vec<ModelEntry> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut data = Vec::new();
    if file
        .take((CATALOG_LIMIT + 1) as u64)
        .read_to_end(&mut data)
        .is_err()
    {
        return Vec::new();
    }
    parse_catalog(&data).unwrap_or_default()
}

pub fn additions() -> Vec<ModelEntry> {
    catalog_cache_path()
        .map(|path| additions_from(&path))
        .unwrap_or_default()
}

pub fn model_groups_with(extra: &[ModelEntry]) -> Vec<ModelGroup> {
    let mut groups = Vec::with_capacity(BUILTIN_GROUPS.len() + usize::from(!extra.is_empty()));
    if !extra.is_empty() {
        groups.push(ModelGroup {
            title: ADDITIONS_GROUP.to_owned(),
            models: extra.to_vec(),
        });
    }
    for (title, rows) in BUILTIN_GROUPS {
        groups.push(ModelGroup {
            title: (*title).to_owned(),
            models: rows
                .iter()
                .map(|(sha, name, size)| ModelEntry {
                    sha: (*sha).to_owned(),
                    name: (*name).to_owned(),
                    size: *size,
                })
                .collect(),
        });
    }
    groups
}

pub fn model_groups() -> Vec<ModelGroup> {
    model_groups_with(&additions())
}

pub fn parallax_entry() -> ModelEntry {
    ModelEntry {
        sha: PARALLAX_SHA.to_owned(),
        name: PARALLAX_NAME.to_owned(),
        size: PARALLAX_BYTES,
    }
}

pub fn parallax_requested(params: &impl Read) -> bool {
    let Ok(Some(bytes)) = params.bytes("SsikssikCruiseMode") else {
        return false;
    };
    std::str::from_utf8(bytes.trim_ascii())
        .ok()
        .and_then(|text| text.parse::<i32>().ok())
        .is_some_and(|mode| matches!(mode, 1..=3))
}

pub fn base_sha(sha: &str) -> &str {
    if sha == PARALLAX_SHA {
        SPRINGBOCK
    } else {
        sha
    }
}

pub fn effective_sha<'a>(params: &impl Read, sha: &'a str) -> &'a str {
    let base = base_sha(sha);
    if base == SPRINGBOCK
        && (parallax_requested(params)
            || params
                .bytes("JetlinkOrinNooV8")
                .is_ok_and(|v| v.as_deref() == Some(b"1")))
    {
        PARALLAX_SHA
    } else {
        base
    }
}

pub fn lookup_with(sha: &str, extra: &[ModelEntry]) -> Option<ModelEntry> {
    if sha == PARALLAX_SHA {
        return Some(parallax_entry());
    }
    lookup_builtin(sha).or_else(|| extra.iter().find(|entry| entry.sha == sha).cloned())
}

pub fn lookup(sha: &str) -> Option<ModelEntry> {
    if sha == PARALLAX_SHA {
        return Some(parallax_entry());
    }
    lookup_builtin(sha).or_else(|| additions().into_iter().find(|entry| entry.sha == sha))
}

pub fn selected_sha_with(params: &impl Read, extra: &[ModelEntry]) -> String {
    let sha = params
        .bytes(MODEL_KEY)
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| {
            value
                .as_object()
                .and_then(|map| map.get("sha256"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    match sha {
        Some(sha) if lookup_with(&sha, extra).is_some() => sha,
        _ => FAIRY.to_owned(),
    }
}

pub fn selected_sha(params: &impl Read) -> String {
    let sha = params
        .bytes(MODEL_KEY)
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| {
            value
                .as_object()
                .and_then(|map| map.get("sha256"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    match sha {
        Some(sha) if lookup(&sha).is_some() => sha,
        _ => FAIRY.to_owned(),
    }
}

pub fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|text| text.trim().to_owned())
        .unwrap_or_else(|_| "desktop".to_owned())
}

/// Schedules a model pick into `NEXT_MODEL_KEY`, matching `openpilot/jetlink_models.py:choose_model`.
pub fn choose_model_with(
    params: &Store,
    sha: &str,
    extra: &[ModelEntry],
    boot: &str,
    mut on_park_request: impl FnMut(),
) -> Result<bool, Error> {
    let known = lookup_with(sha, extra).is_some();
    let usb = known && params.boolean(USB_KEY)?;
    let offroad = usb && params.boolean("IsOffroad")?;
    let onroad = usb && !offroad && params.boolean("IsOnroad")?;
    if !(known && usb && (offroad || onroad)) {
        return Ok(false);
    }
    let current = selected_sha_with(params, extra);
    let payload = serde_json::to_vec(&json!({ "sha256": sha, "boot": boot }))
        .map_err(|error| Error::Io(std::io::Error::other(error)))?;
    params.put(NEXT_MODEL_KEY, &payload)?;
    if effective_sha(params, sha) == current {
        on_park_request();
    }
    Ok(true)
}

pub fn choose_model(params: &Store, sha: &str) -> Result<bool, Error> {
    let extra = additions();
    let boot = boot_id();
    choose_model_with(params, sha, &extra, &boot, || {
        super::park::request();
    })
}

/// Group overview button subtitle (`jetlink.py:25-26`).
pub fn group_detail(group: &ModelGroup, current_sha: &str) -> String {
    let base_current = base_sha(current_sha);
    if let Some(model) = group.models.iter().find(|model| model.sha == base_current) {
        if current_sha == PARALLAX_SHA {
            PARALLAX_NAME.to_owned()
        } else {
            model.name.clone()
        }
    } else {
        format!("{} models", group.models.len())
    }
}

/// Group detail model button subtitle (`jetlink.py:31-36`).
pub fn model_detail(sha: &str, size: u64, current_sha: &str, group: &str) -> String {
    let detail = if sha == base_sha(current_sha) {
        "선택됨".to_owned()
    } else {
        format!("{} MB", size / 1_000_000)
    };
    if needs_n16_server(sha) {
        format!("NOO 지원\n{detail} · N16 서버")
    } else if base_sha(sha) == SPRINGBOCK {
        format!("NOO v8 선택 가능\n{detail} · 호환 V3 서버 필요")
    } else if matches!(group, "Archive" | "Exports") {
        format!("NOO 미지원\n{detail} · 시험")
    } else {
        format!("NOO 미지원\n{detail}")
    }
}
