"use strict";

// One drive on one clock (user request 2026-12-24: "a whole drive, not segments, and let me see what came up where").
// The comma records a drive in one-minute segments and answers what each of them shows (/api/dashcam/timeline); here
// they become one line of seconds from the start of the drive. Everything in this file is arithmetic.

export const SCENE_HALF_S = 30;
export const LEAD_IN_S = 2;            // a jump to an alert starts a little before it
// What marks are filed under, the gravest first.
export const GROUPS = Object.freeze(["critical", "warn", "brake", "cruise", "bookmark", "info"]);
export const SPAN = Object.freeze({ manual: 0, steering: 1, engaged: 2 });
const SEGMENT_S = 60;
const JOIN_S = 2;       // an alert that runs on into the next segment is one alert
const BRAKE_JOIN_S = 0.3;     // and so is hard braking, which is told from ten samples a second

function number(value, fallback = 0) {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : fallback;
}

// What a mark is filed under: the filter above the list, the colour and the shape on the line.
export function eventGroup(event) {
  if (event.kind === "alert") return event.level === "critical" ? "critical" : event.level === "warn" ? "warn" : "info";
  if (event.kind === "engage" || event.kind === "disengage") return "cruise";
  return event.kind === "brake" || event.kind === "bookmark" ? event.kind : "info";
}

export function buildDrive(payload) {
  const segments = [];
  const spans = [];
  const events = [];
  const list = (Array.isArray(payload?.segments) ? payload.segments : [])
    .filter((item) => item?.segment)
    .slice()
    .sort((a, b) => number(a.index) - number(b.index));
  let start = 0;
  list.forEach((item, position) => {
    const duration = number(item.duration) > 0 ? number(item.duration) : SEGMENT_S;
    const previous = segments[segments.length - 1];
    const joined = Boolean(previous) && previous.index + 1 === number(item.index);
    segments.push(Object.freeze({
      segment: item.segment,
      index: number(item.index),
      position,
      start,
      end: start + duration,
      duration,
      epoch: number(item.startEpoch),
      endEpoch: number(item.endEpoch),
      ready: Array.isArray(item.spans),
      failed: item.error === true,
    }));
    // The logs are read one by one, so a change right between two of them may be in neither.
    const [first, last] = [item.spans?.[0], spans[spans.length - 1]];
    if (first && last && joined && previous.ready) {
      const [was, is] = [last.level === SPAN.engaged, first[2] === SPAN.engaged];
      const kind = is ? "engage" : "disengage";
      const said = (event, at) => event.kind === kind && Math.abs(at - start) <= JOIN_S;
      if (was !== is && !events.some((event) => said(event, event.start))
        && !(item.events || []).some((event) => said(event, start + number(event.t)))) events.push({ kind, start, end: start, segment: item.segment });
    }
    (item.spans || []).forEach(([from, to, level]) => {
      const last = spans[spans.length - 1];
      if (last && last.level === level && start + from - last.end < 0.25) last.end = start + to;
      else spans.push({ start: start + from, end: start + to, level });
    });
    (item.events || []).forEach((raw) => {
      const event = { ...raw, start: start + number(raw.t), end: start + Math.max(number(raw.t), number(raw.end)), segment: item.segment };
      delete event.t;
      const before = joined && event.kind === "alert" && number(raw.t) < JOIN_S
        ? events.findLast((other) => other.kind === "alert" && other.type === event.type && other.text === event.text && other.level === event.level)
        : null;
      const braking = joined && event.kind === "brake" && number(raw.t) <= BRAKE_JOIN_S
        ? events.findLast((other) => other.kind === "brake") : null;
      if (braking && event.start - braking.end <= BRAKE_JOIN_S) {
        braking.end = Math.max(braking.end, event.end);
        braking.peak = Math.min(number(braking.peak), number(event.peak));
        braking.driver = braking.driver || event.driver;
      } else if (before && event.start - before.end <= JOIN_S) before.end = Math.max(before.end, event.end);
      else events.push(event);
    });
    start += duration;
  });
  events.sort((a, b) => a.start - b.start);
  events.forEach((event, id) => {
    event.id = id;
    event.group = eventGroup(event);
  });
  return Object.freeze({
    route: String(payload?.route || ""),
    segments,
    spans,
    events,
    duration: start,
    pending: number(payload?.pending),
    recording: number(payload?.recording),
    failed: segments.filter((item) => item.failed).length,
    waiting: String(payload?.waiting || ""),
  });
}

// Where a moment of the drive is: the segment that holds it and the seconds into that segment's video.
export function locate(drive, time) {
  const { segments } = drive;
  if (!segments.length) return null;
  const at = Math.max(0, Math.min(drive.duration, number(time)));
  const item = segments.find((candidate) => at < candidate.end) || segments[segments.length - 1];
  return { item, offset: Math.min(item.duration, at - item.start) };
}

// The moment of the drive that a playing video shows. A video runs a little longer or shorter than its log; past the log's
// end it is still that segment, not the next one.
export function timeIn(drive, segment, offset) {
  const item = drive.segments.find((candidate) => candidate.segment === segment);
  if (!item) return null;
  const last = item.position === drive.segments.length - 1;
  return { item, time: Math.min(item.start + number(offset), last ? item.end : item.end - 0.001) };
}

// The time of day at a moment, from the segment's own clock (a drive may have had pieces deleted between).
export function epochAt(drive, time) {
  const place = locate(drive, time);
  return place && place.item.epoch > 0 ? place.item.epoch + place.offset : 0;
}

/**
 * The scene around a moment: 30 s before it to 30 s after it, and the two one-minute segments whose logs hold it. At an
 * end of the drive, or where the next minute is no longer on the comma, the scene stops there; the second segment is
 * then the one on the other side. Only a minute with nothing beside it goes alone.
 */
export function sceneAround(drive, time, half = SCENE_HALF_S) {
  const place = locate(drive, time);
  if (!place) return null;
  const { item, offset } = place;
  const at = item.start + offset;
  const beside = (side) => {
    const other = drive.segments[item.position + side];
    return other?.index === item.index + side ? other : null;
  };
  const [before, after] = [beside(-1), beside(1)];
  const pair = before && (offset < item.duration / 2 || !after) ? [before, item] : after ? [item, after] : [item];
  return {
    at,
    start: Math.max(pair[0].start, at - half),
    end: Math.min(pair[pair.length - 1].end, at + half),
    item,
    offset,
    segments: pair.map((part) => part.segment),
  };
}

export function countGroups(events) {
  const counts = {};
  events.forEach((event) => { counts[event.group] = (counts[event.group] || 0) + 1; });
  return counts;
}

// The event under way at a moment, else the last one before it (for the list's highlight). -1: none yet.
export function currentEvent(events, time) {
  let found = -1;
  events.forEach((event, index) => { if (event.start <= time + 0.25) found = index; });
  return found;
}

// The next or previous event to jump to. Going back within two seconds of an event leaves it, like a music player.
export function neighbourEvent(events, time, direction) {
  return direction > 0
    ? events.find((event) => event.start > time + 0.5) || null
    : events.findLast((event) => event.start < time - 2) || null;
}

/**
 * The moment a tap on the line means, `share` being how far along the line it was (0 to 1): on a mark, a little before
 * what it stands for (the gravest of the marks within `reach` of the tap); elsewhere the moment itself.
 */
export function momentAt(drive, share, reach) {
  const at = Math.max(0, Math.min(1, number(share))) * drive.duration;
  const mark = drive.events
    .filter((event) => event.group !== "cruise" && Math.abs(event.start - at) <= reach * drive.duration)
    .sort((a, b) => GROUPS.indexOf(a.group) - GROUPS.indexOf(b.group) || Math.abs(a.start - at) - Math.abs(b.start - at))[0];
  return mark ? Math.max(0, mark.start - LEAD_IN_S) : at;
}

export function formatElapsed(seconds, total = seconds) {
  const value = Math.max(0, Math.floor(number(seconds) + 1e-6));
  const pad = (part) => String(part).padStart(2, "0");
  const hours = Math.floor(value / 3600);
  const minutes = Math.floor((value % 3600) / 60);
  return number(total) >= 3600 ? `${hours}:${pad(minutes)}:${pad(value % 60)}` : `${minutes}:${pad(value % 60)}`;
}
