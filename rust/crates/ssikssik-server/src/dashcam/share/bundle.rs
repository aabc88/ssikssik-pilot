//! Select frames on the player clock, and retain only the video byte ranges
//! and the gzipped, allowlisted overlay. Never pass log paths to the uploader.
use super::{json, telemetry, timeline, Job, Json};
use flate2::{write::GzEncoder, Compression};
use openpilot_cereal::log_capnp::event;
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io::{BufReader, Read, Seek, SeekFrom, Write},
    ops::Range,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, &'static str>;
const MISSING: &str = "구간을 찾지 못했어요.";
const NO_LOG: &str = "이 구간의 주행 기록(rlog)이 기기에 없어요.";
const NO_VIDEO: &str = "이 구간의 영상(qcamera)이 기기에 없어요.";
const BAD_LOG: &str = "이 구간의 주행 기록을 읽지 못했어요.";
const COVERAGE: &str = "주행 기록에 이 구간의 일부 프레임이 없어요. 범위를 조금 옮겨 보세요.";
const BAD_PLAYER: &str =
    "재생 중인 영상과 주행 기록을 맞추지 못했어요. 영상을 다시 열고 공유해 보세요.";
const RESTARTED: &str =
    "이 구간은 녹화가 중간에 다시 시작돼서 영상과 기록을 맞출 수 없어요. 다른 구간을 골라 주세요.";
const GAP: &str = "다음 구간이 기기에 없어서 그만큼 공유할 수 없어요.";
const FPS: f64 = 20.;
const MAX_FRAMES: usize = 1200;
const HALF_FRAME: f64 = 0.5 / FPS;
const CHUNK: usize = 1024 * 1024;

pub(super) struct Bundle {
    pub data: Vec<u8>,
    pub meta: Json,
    pub low: Vec<Piece>,
    pub originals: Option<Vec<Piece>>,
}

#[derive(Clone)]
pub(super) struct Piece {
    pub path: PathBuf,
    pub ranges: Vec<Range<u64>>,
    pub frames: Json,
    id: (u64, u64, u64, i64, i64),
}
fn identity(m: &Metadata) -> (u64, u64, u64, i64, i64) {
    (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec())
}
fn regular(path: &Path) -> Option<Metadata> {
    fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file() && m.len() > 0)
}
impl Piece {
    pub fn size(&self) -> u64 {
        self.ranges.iter().map(|r| r.end - r.start).sum()
    }
    pub fn matches(&self, m: &Metadata) -> bool {
        identity(m) == self.id
    }
}

#[derive(PartialEq, Eq)]
struct Packet {
    frame: u32,
    eof: u64,
    len: u64,
    key: bool,
}
type Message = capnp::message::Reader<capnp::serialize::OwnedSegments>;
fn events(folder: &Path, job: &Job) -> Result<Vec<Message>> {
    let path = ["rlog.zst", "rlog", "rlog.bz2"]
        .into_iter()
        .map(|name| folder.join(name))
        .find(|p| regular(p).is_some())
        .ok_or(NO_LOG)?;
    let mut file = File::open(path).map_err(|_| NO_LOG)?;
    let mut head = [0; 4];
    file.read_exact(&mut head).map_err(|_| BAD_LOG)?;
    file.rewind().map_err(|_| BAD_LOG)?;
    let reader: Box<dyn Read> = if head.starts_with(b"BZh") {
        Box::new(bzip2::read::MultiBzDecoder::new(file))
    } else if head == [0x28, 0xb5, 0x2f, 0xfd] {
        Box::new(zstd::stream::read::Decoder::new(file).map_err(|_| BAD_LOG)?)
    } else {
        Box::new(file)
    };
    let mut stream = BufReader::with_capacity(CHUNK, reader);
    let mut keep = Vec::new();
    // Read one message at a time. A damaged tail must not discard prior frames.
    for n in 0.. {
        if n % 2000 == 0 {
            job.check()?;
        }
        let Ok(Some(message)) = capnp::serialize::try_read_message(&mut stream, Default::default())
        else {
            break;
        };
        let Ok(ev) = message.get_root::<event::Reader<'_>>() else {
            continue;
        };
        if matches!(
            ev.which(),
            Ok(event::QRoadEncodeIdx(_)
                | event::RoadEncodeIdx(_)
                | event::InitData(_)
                | event::CarParams(_)
                | event::RoadCameraState(_)
                | event::CarState(_)
                | event::ControlsState(_)
                | event::CarControl(_)
                | event::SelfdriveState(_)
                | event::ModelV2(_)
                | event::RadarState(_)
                | event::LiveParameters(_)
                | event::LiveCalibration(_)
                | event::LongitudinalPlan(_)
                | event::CarrotMan(_))
        ) {
            keep.push(message);
        }
    }
    Ok(keep)
}

fn packets(events: &[event::Reader<'_>], original: bool) -> Result<Vec<Packet>> {
    let mut index = BTreeMap::new();
    for ev in events {
        let p = match ev.which() {
            Ok(event::QRoadEncodeIdx(Ok(p))) if !original => p,
            Ok(event::RoadEncodeIdx(Ok(p))) if original => p,
            _ => continue,
        };
        let eof = p.get_timestamp_eof();
        let packet = Packet {
            frame: p.get_frame_id(),
            eof: if eof == 0 {
                ev.get_log_mono_time()
            } else {
                eof
            },
            len: u64::from(p.get_len()),
            key: p.get_flags() & 8 != 0,
        };
        let id = p.get_segment_id();
        if index.get(&id).is_some_and(|old| old != &packet) {
            return Err(RESTARTED);
        }
        index.insert(id, packet);
    }
    let packets: Vec<_> = index.into_values().collect();
    if packets
        .windows(2)
        .any(|w| w[1].frame <= w[0].frame || w[1].eof <= w[0].eof)
    {
        return Err(RESTARTED);
    }
    Ok(packets)
}

// Include decoder parameter sets and the closest preceding keyframe. If any
// camera frame is missing or the file is still open, use the low stream for all segments.
fn hevc(folder: &Path, events: &[event::Reader<'_>], wanted: &[Packet]) -> Option<Piece> {
    let path = folder.join("fcamera.hevc");
    if folder.join("fcamera.hevc.lock").try_exists().ok()? {
        return None;
    }
    let meta = regular(&path)?;
    let all = packets(events, true).ok()?;
    let first = all.iter().position(|p| p.frame == wanted[0].frame)?;
    let end = first + wanted.len();
    if !all
        .get(first..end)?
        .iter()
        .zip(wanted)
        .all(|(a, b)| a.frame == b.frame)
    {
        return None;
    }
    let key = all[..=first].iter().rposition(|p| p.key)?;
    let header = meta.len().checked_sub(all.iter().map(|p| p.len).sum())?;
    if !(1..=65536).contains(&header) {
        return None;
    }
    let offset = |n| header + all[..n].iter().map(|p| p.len).sum::<u64>();
    let range = offset(key)..offset(end);
    if range.end - range.start + header > 150 * 1024 * 1024 {
        return None;
    }
    let mut f = File::open(&path).ok()?;
    for pos in [0, header, range.start] {
        let mut code = [0; 4];
        f.seek(SeekFrom::Start(pos)).ok()?;
        f.read_exact(&mut code).ok()?;
        if code != [0, 0, 0, 1] {
            return None;
        }
    }
    Some(Piece {
        path,
        id: identity(&meta),
        ranges: vec![0..header, range],
        frames: json!({"first":first-key,"last":end-key-1,"total":end-key}),
    })
}

fn segment_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

pub(super) fn build(job: &Job, root: &Path, cached: Option<PathBuf>) -> Result<Bundle> {
    job.check()?;
    job.update(json!({"message":"주행 기록을 읽는 중","percent":3}));
    let clip = &job.clip;
    let (route, number) = clip.segment.rsplit_once("--").ok_or(MISSING)?;
    let mut number = number.parse::<u64>().map_err(|_| MISSING)?;
    let mut name = clip.segment.clone();
    if !segment_dir(&root.join(&name)) {
        return Err(MISSING);
    }
    let count = (clip.end * FPS).ceil() - (clip.start * FPS).floor().max(0.);
    if count < FPS {
        return Err("1초보다 길게 골라 주세요.");
    }
    // In seconds: a whole minute that starts between two frames touches one more, cut off below.
    if clip.end - clip.start > MAX_FRAMES as f64 / FPS + 1e-3 {
        return Err("최대 60초까지 공유할 수 있어요.");
    }

    let mut clock = 0.;
    let mut segments = Vec::new();
    let mut low = Vec::new();
    let mut originals = clip.original.then(Vec::new);
    let mut builder = telemetry::Builder::default();
    let mut frames = 0;
    for step in 0.. {
        if step >= 3 {
            return Err(COVERAGE);
        }
        job.check()?;
        let folder = root.join(&name);
        let path = folder.join("qcamera.ts");
        let meta = regular(&path).ok_or(NO_VIDEO)?;
        let raw = events(&folder, job)?;
        let mut events: Vec<_> = raw
            .iter()
            .filter_map(|m| m.get_root::<event::Reader<'_>>().ok())
            .collect();
        events.sort_by_key(|ev| ev.get_log_mono_time());
        let packets = packets(&events, false)?;
        let base = packets.first().ok_or(COVERAGE)?.eof;
        let times = if step == 0 {
            let own = folder.join("qcamera.mp4");
            let player = if regular(&own).is_some() {
                &own
            } else {
                cached
                    .as_ref()
                    .filter(|copy| super::super::paths::take_from_cache(copy))
                    .ok_or(BAD_PLAYER)?
            };
            timeline::read(player, packets.len()).ok_or(BAD_PLAYER)?
        } else {
            packets
                .iter()
                .map(|p| clock + (p.eof - base) as f64 / 1e9)
                .collect()
        };
        let video_end = times.last().ok_or(COVERAGE)? + 1. / FPS;
        clock = if step == 0 {
            clip.length.unwrap_or(video_end)
        } else {
            video_end
        };
        if step == 0 && clip.start >= clock - HALF_FRAME {
            return Err("시작 위치가 구간 밖이에요.");
        }
        let first = times.partition_point(|t| *t < clip.start - HALF_FRAME);
        let end = times
            .partition_point(|t| *t < clip.end - HALF_FRAME && *t < clock)
            .min(first + MAX_FRAMES - frames);
        if first < end {
            let wanted = &packets[first..end];
            let eofs: Vec<_> = wanted.iter().map(|p| p.eof).collect();
            builder.add(&events, first, &eofs, job)?;
            frames += wanted.len();
            segments.push(json!({"name":name,"first":first,"last":end-1}));
            low.push(Piece {
                path,
                id: identity(&meta),
                ranges: std::iter::once(0..meta.len()).collect(),
                frames: json!({"first":first,"last":end-1,"total":packets.len()}),
            });
            if let Some(all) = &mut originals {
                if let Some(piece) = hevc(&folder, &events, wanted) {
                    all.push(piece);
                } else {
                    originals = None;
                }
            }
        }
        if clip.end - HALF_FRAME <= clock {
            break;
        }
        number = number.checked_add(1).ok_or(GAP)?;
        name = format!("{route}--{number}");
        if !segment_dir(&root.join(&name)) {
            if clip.end - video_end <= 1. {
                break;
            }
            return Err(GAP);
        }
        if clip.length.is_none() {
            return Err("영상 길이를 확인하기 전이라 다음 구간까지 이어서 공유할 수 없어요. 영상 재생 후 다시 시도하세요.");
        }
    }
    if frames < 20 {
        return Err(COVERAGE);
    }
    job.check()?;
    let overlay = builder.finish(segments, route);
    let mut meta = overlay["meta"].clone();
    meta["frames"] = json!(frames);
    let raw = serde_json::to_vec(&overlay).map_err(|_| BAD_LOG)?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::new(6));
    for chunk in raw.chunks(CHUNK / 4) {
        job.check()?;
        encoder.write_all(chunk).map_err(|_| BAD_LOG)?;
    }
    let data = encoder.finish().map_err(|_| BAD_LOG)?;
    Ok(Bundle {
        data,
        meta,
        low,
        originals,
    })
}
