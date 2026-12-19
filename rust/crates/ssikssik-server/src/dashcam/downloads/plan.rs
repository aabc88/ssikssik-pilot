//! Select complete recording files that intersect a half-open KST interval.
use super::super::{pages, raw_files, selectors, Failure, Service};
use crate::{Error, Value};
use chrono::{Datelike, NaiveDateTime, Timelike};
use serde::Serialize;
use serde_json::{json, Value as Json};
use std::collections::BTreeMap;

const KINDS: [&str; 3] = ["road", "wide", "rlog"];

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct Span {
    start_epoch: i64,
    end_epoch: i64,
}

pub(super) struct Selection {
    requested: Span,
    kinds: Vec<&'static str>,
    pub filename: String,
}

fn local_time(value: &str) -> Option<NaiveDateTime> {
    let format = match value.len() {
        16 => "%Y-%m-%dT%H:%M",
        19 => "%Y-%m-%dT%H:%M:%S",
        _ => return None,
    };
    let date = NaiveDateTime::parse_from_str(value, format).ok()?;
    // chrono accepts leap seconds and unpadded fields. The web API accepts neither.
    (date.year() > 0 && date.nanosecond() == 0 && date.format(format).to_string() == value)
        .then_some(date)
}

pub(super) fn parse(query: &str) -> Result<Selection, &'static str> {
    let invalid = "invalid KST date or time";
    let bad_kind = "choose road, wide or rlog";
    let (mut start, mut end) = (None, None);
    let mut chosen = [false; KINDS.len()];
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "start" if start.is_none() => start = Some(local_time(&value).ok_or(invalid)?),
            "end" if end.is_none() => end = Some(local_time(&value).ok_or(invalid)?),
            "start" | "end" => return Err(invalid),
            "kind" => chosen[KINDS.iter().position(|&k| k == value).ok_or(bad_kind)?] = true,
            _ => {}
        }
    }
    let (start, end) = (start.ok_or(invalid)?, end.ok_or(invalid)?);
    if start >= end {
        return Err("end must be after start");
    }
    if !chosen.contains(&true) {
        return Err(bad_kind);
    }
    let epoch = |date: NaiveDateTime| date.and_utc().timestamp() - 9 * 3600;
    Ok(Selection {
        requested: Span {
            start_epoch: epoch(start),
            end_epoch: epoch(end),
        },
        kinds: KINDS
            .into_iter()
            .zip(chosen)
            .filter_map(|(k, pick)| pick.then_some(k))
            .collect(),
        filename: format!(
            "ssikssik-{}_{}-KST.tar",
            start.format("%Y%m%d-%H%M%S"),
            end.format("%Y%m%d-%H%M%S")
        ),
    })
}

pub(super) struct Member {
    pub kind: &'static str,
    pub name: &'static str,
    pub size: u64,
}
pub(super) struct Segment {
    pub name: String,
    bounds: Span,
    pub files: Vec<Member>,
}

pub(super) struct Plan {
    pub selection: Selection,
    pub segments: Vec<Segment>,
    untimed: usize,
}

impl Plan {
    pub fn build(service: &Service, selection: Selection) -> Result<Self, Failure> {
        let mut segments = Vec::new();
        let mut untimed = 0;
        let requested = selection.requested;
        for route in service.cached_routes()? {
            let names: Vec<_> = pages::segments(&route)?
                .iter()
                .filter(|name| name.string().is_ok_and(|s| raw_files::valid_segment(&s)))
                .cloned()
                .collect();
            let times = service.catalog.timed_segments(&names, &Value::Null)?;
            untimed += names.len() - times.len();
            for (segment, start_epoch, end_epoch) in times {
                if start_epoch >= requested.end_epoch || end_epoch <= requested.start_epoch {
                    continue;
                }
                let name = segment.string().map_err(Error::from)?;
                let directory = service.root.join(&name);
                let files = selection
                    .kinds
                    .iter()
                    .filter_map(|&kind| {
                        let (name, _, metadata) = selectors::recording(&directory, kind)?;
                        Some(Member {
                            kind,
                            name,
                            size: metadata.len(),
                        })
                    })
                    .collect();
                segments.push(Segment {
                    name,
                    bounds: Span {
                        start_epoch,
                        end_epoch,
                    },
                    files,
                });
            }
        }
        segments.sort_by(|a, b| {
            (a.bounds.start_epoch, a.bounds.end_epoch, &a.name).cmp(&(
                b.bounds.start_epoch,
                b.bounds.end_epoch,
                &b.name,
            ))
        });
        Ok(Self {
            selection,
            segments,
            untimed,
        })
    }

    // Recompute once when the tar closes, after retention or new lock files may
    // have removed members. The manifest describes only files actually sent.
    pub fn summary(&self) -> Json {
        let requested = self.selection.requested;
        let kinds = &self.selection.kinds;
        let mut included: Vec<Span> = Vec::new();
        let mut gaps = Vec::new();
        let mut cursor = requested.start_epoch;
        let mut missing: BTreeMap<_, usize> = kinds.iter().map(|&k| (k, 0)).collect();
        let mut segments = Vec::new();
        let mut bytes = 0u64;
        let mut count = 0usize;
        for segment in &self.segments {
            let bounds = segment.bounds;
            let files: BTreeMap<_, _> = segment
                .files
                .iter()
                .map(|file| (file.kind, file.name))
                .collect();
            let absent: Vec<_> = kinds
                .iter()
                .copied()
                .filter(|k| !files.contains_key(k))
                .collect();
            for &kind in &absent {
                *missing.entry(kind).or_default() += 1;
            }
            segments.push(json!({
                "segment": segment.name, "startEpoch": bounds.start_epoch, "endEpoch": bounds.end_epoch,
                "files": files, "missing": absent,
            }));
            if files.is_empty() {
                continue;
            }
            bytes += segment.files.iter().map(|f| f.size).sum::<u64>();
            count += files.len();
            if let Some(previous) = included
                .last_mut()
                .filter(|previous| bounds.start_epoch <= previous.end_epoch)
            {
                previous.end_epoch = previous.end_epoch.max(bounds.end_epoch);
            } else {
                included.push(bounds);
            }
            if bounds.start_epoch > cursor {
                gaps.push(Span {
                    start_epoch: cursor,
                    end_epoch: bounds.start_epoch,
                });
            }
            cursor = cursor.max(bounds.end_epoch);
        }
        if cursor < requested.end_epoch {
            gaps.push(Span {
                start_epoch: cursor,
                end_epoch: requested.end_epoch,
            });
        }
        json!({
            "requested": requested, "kinds": kinds, "segments": segments, "included": included,
            "gaps": gaps, "untimedCount": self.untimed, "missing": missing, "fileCount": count,
            "bytes": bytes,
        })
    }
}
