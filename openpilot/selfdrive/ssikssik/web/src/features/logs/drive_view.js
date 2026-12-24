"use strict";

import { countGroups, GROUPS, SPAN } from "./drive_timeline.js";

// The words, the marks and the line that the drive cards and the whole-drive player share.

const SPAN_CLASS = Object.freeze({ [SPAN.manual]: "manual", [SPAN.steering]: "steering", [SPAN.engaged]: "engaged" });
const CAUSES = Object.freeze({
  brake: ["drive_end_brake", "Brake pressed"],
  gas: ["drive_end_gas", "Accelerator pressed"],
  button: ["drive_end_button", "Cancel button"],
  gear: ["drive_end_gear", "Gear moved out of D"],
  alert: ["drive_end_alert", "Ended with an alert"],
});
const GROUP_TEXT = Object.freeze({
  critical: ["drive_group_critical", "Critical"],
  warn: ["drive_group_warn", "Warnings"],
  brake: ["drive_group_brake", "Hard braking"],
  cruise: ["drive_group_cruise", "Cruise"],
  bookmark: ["drive_group_bookmark", "Bookmarks"],
  info: ["drive_group_info", "Notices"],
});

export function groupLabel(group) {
  const [key, fallback] = GROUP_TEXT[group] || GROUP_TEXT.info;
  return getUIText(key, fallback);
}

export function eventTitle(event) {
  switch (event.kind) {
    case "engage": return getUIText("drive_event_engage", "Cruise on");
    case "disengage": return getUIText("drive_event_disengage", "Cruise off");
    case "brake": return getUIText("drive_event_brake", "Hard braking");
    case "bookmark": return getUIText("drive_event_bookmark", "Bookmark");
    default: return String(event.text || "");
  }
}

export function eventNote(event) {
  if (event.kind === "disengage") return CAUSES[event.cause] ? getUIText(...CAUSES[event.cause]) : "";
  if (event.kind === "brake") {
    const strength = getUIText("drive_event_brake_peak", "Up to {value} m/s²", { value: Math.abs(Number(event.peak) || 0).toFixed(1) });
    return event.driver ? `${strength} · ${getUIText("drive_end_brake", "Brake pressed")}` : strength;
  }
  return String(event.text2 || "");
}

const pad = (value) => String(value).padStart(2, "0");

export function clockLabel(epoch, { seconds = true } = {}) {
  if (!(epoch > 0)) return "";
  const date = new Date(epoch * 1000);
  return `${pad(date.getHours())}:${pad(date.getMinutes())}${seconds ? `:${pad(date.getSeconds())}` : ""}`;
}

export function dayLabel(epoch, now = Date.now()) {
  if (!(epoch > 0)) return "";
  const date = new Date(epoch * 1000);
  const today = new Date(now);
  const days = Math.round((new Date(today.getFullYear(), today.getMonth(), today.getDate())
    - new Date(date.getFullYear(), date.getMonth(), date.getDate())) / 86400000);
  if (days === 0) return getUIText("drive_today", "Today");
  if (days === 1) return getUIText("drive_yesterday", "Yesterday");
  const locale = { ko: "ko-KR", zh: "zh-CN" }[typeof LANG === "undefined" ? "en" : LANG] || "en-US";
  return date.toLocaleDateString(locale, {
    ...(date.getFullYear() === today.getFullYear() ? {} : { year: "numeric" }), month: "long", day: "numeric", weekday: "short",
  });
}

export function lengthLabel(seconds) {
  const minutes = Math.max(1, Math.round((Number(seconds) || 0) / 60));
  return minutes < 60
    ? getUIText("drive_minutes", "{minutes} min", { minutes })
    : getUIText("drive_hours", "{hours} hr {minutes} min", { hours: Math.floor(minutes / 60), minutes: minutes % 60 });
}

const percent = (value, whole) => `${(100 * value / Math.max(1, whole)).toFixed(3)}%`;

// The drive as one line: who was driving as colour, what came up as marks on top of it.
export function driveLineHtml(drive) {
  const spans = drive.spans
    .filter((span) => span.level !== SPAN.manual)
    .map((span) => `<i class="drive-line__span drive-line__span--${SPAN_CLASS[span.level]}" style="left:${percent(span.start, drive.duration)};width:${percent(span.end - span.start, drive.duration)}"></i>`)
    .join("");
  const unread = drive.segments
    .filter((item) => !item.ready)
    .map((item) => `<i class="drive-line__unread" style="left:${percent(item.start, drive.duration)};width:${percent(item.duration, drive.duration)}"></i>`)
    .join("");
  // The gravest last, so that it lies on top where marks crowd together.
  const marks = drive.events
    .filter((event) => event.group !== "cruise")
    .sort((a, b) => GROUPS.indexOf(b.group) - GROUPS.indexOf(a.group))
    .map((event) => `<b class="drive-mark drive-mark--${event.group}" style="left:${percent(event.start, drive.duration)}"></b>`)
    .join("");
  return `<span class="drive-line__track">${spans}${unread}</span>${marks}`;
}

// "Warnings 5 · Hard braking 1": what is worth opening the drive for. Cruise and plain notices are not counted here.
export function driveCountsHtml(drive) {
  const counts = countGroups(drive.events);
  const shown = GROUPS.filter((group) => group !== "info" && group !== "cruise" && counts[group]);
  const parts = shown.map((group) => `<span class="drive-count"><b class="drive-mark drive-mark--${group}"></b>${escapeHtml(groupLabel(group))} ${counts[group]}</span>`);
  if (!parts.length && drive.pending === 0 && !drive.recording && !drive.failed) return `<span class="drive-count drive-count--none">${escapeHtml(getUIText("drive_no_warnings", "No warnings"))}</span>`;
  return parts.join("");
}

export function pendingText(drive) {
  if (!drive) return "";
  if (!drive.pending) {
    if (drive.recording) return getUIText("drive_recording", "The current segment will appear after recording ends.");
    return drive.failed ? getUIText("drive_unreadable", "{minutes} min of the logs could not be read", { minutes: drive.failed }) : "";
  }
  if (drive.waiting === "driving") return getUIText("drive_wait_off", "The rest shows up once the car is off");
  if (drive.waiting) return getUIText("drive_read_failed", "The logs could not be read. Trying again soon.");
  return getUIText("drive_reading", "Reading the logs… {done}/{total}", {
    done: drive.segments.length - drive.pending, total: drive.segments.length,
  });
}
