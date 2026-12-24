import assert from "node:assert/strict";
import test from "node:test";

import {
  LEAD_IN_S,
  SPAN,
  buildDrive,
  countGroups,
  currentEvent,
  epochAt,
  eventGroup,
  formatElapsed,
  locate,
  momentAt,
  neighbourEvent,
  sceneAround,
  timeIn,
} from "../src/features/logs/drive_timeline.js";

const alert = (t, end, level = "critical", type = "steerSaturated") => ({ kind: "alert", t, end, level, type, text: "조향 제한" });
const segment = (index, extra = {}) => ({
  segment: `r--${index}`, index, duration: 60, startEpoch: 1000 + index * 60, spans: [[0, 60, 0]], events: [], ...extra,
});
const drive = (...segments) => buildDrive({ route: "r", pending: 0, segments });

test("segments become one clock, whatever order they come in and however long they are", () => {
  const built = drive(segment(1, { duration: 59.5 }), segment(0), segment(2, { duration: 24 }));
  assert.deepEqual(built.segments.map((item) => [item.segment, item.start, item.end]), [["r--0", 0, 60], ["r--1", 60, 119.5], ["r--2", 119.5, 143.5]]);
  assert.equal(built.duration, 143.5);
  assert.deepEqual(locate(built, 100), { item: built.segments[1], offset: 40 });
  assert.equal(locate(built, 60).item.segment, "r--1");
  assert.deepEqual([locate(built, -5).offset, locate(built, 999).offset], [0, 24]);
  assert.equal(epochAt(built, 100), 1000 + 60 + 40);
  assert.equal(locate(drive(), 3), null);
});

test("what runs over the end of a minute is one stretch and one alert", () => {
  const built = drive(
    segment(0, { spans: [[0, 20, 0], [20, 60, 2]], events: [alert(57, 60)] }),
    segment(1, { spans: [[0, 10, 2], [10, 60, 1]], events: [alert(0, 3), alert(30, 32)] }),
  );
  assert.deepEqual(built.spans.map((span) => [span.start, span.end, span.level]), [[0, 20, SPAN.manual], [20, 70, SPAN.engaged], [70, 120, SPAN.steering]]);
  assert.deepEqual(built.events.map((event) => [event.start, event.end]), [[57, 63], [90, 92]]);
  // With a minute deleted between them they are not the same alert.
  const gap = drive(segment(0, { events: [alert(57, 60)] }), segment(2, { events: [alert(0, 3)] }));
  assert.equal(gap.events.length, 2);
});

test("cruise that changes right between two minutes is still said", () => {
  const minute = (index, level, extra = {}) => ({ segment: `r--${index}`, index, duration: 60, spans: [[0, 60, level]], events: [], ...extra });
  const drive = buildDrive({ segments: [minute(0, 2), minute(1, 0), minute(2, 1), minute(3, 2), minute(5, 0)] });
  assert.deepEqual(drive.events.map((event) => [event.kind, event.start]), [["disengage", 60], ["engage", 180]]);
});

test("a video that runs past its log is still that minute", () => {
  const minute = (index) => ({ segment: `r--${index}`, index, duration: 60, spans: [], events: [] });
  const drive = buildDrive({ segments: [minute(0), minute(2), minute(3)] });
  const now = timeIn(drive, "r--0", 60.1);
  assert.deepEqual([now.item.segment, sceneAround(drive, now.time).segments], ["r--0", ["r--0"]]);
  assert.equal(timeIn(drive, "r--3", 60.2).time, 180);
  assert.equal(timeIn(drive, "r--9", 1), null);
});

test("a change that one of the two minutes has is not said twice", () => {
  const [one, two] = [[[0, 60, 2]], [[0, 60, 0]]];
  const drive = (first, second) => buildDrive({ segments: [
    { segment: "r--0", index: 0, duration: 60, spans: one, events: first }, { segment: "r--1", index: 1, duration: 60, spans: two, events: second },
  ] }).events.map((event) => [event.kind, event.start, event.cause]);
  assert.deepEqual(drive([], [{ t: 0, end: 0, kind: "disengage", cause: "brake" }]), [["disengage", 60, "brake"]]);
  assert.deepEqual(drive([{ t: 59.9, end: 59.9, kind: "disengage", cause: "gas" }], []), [["disengage", 59.9, "gas"]]);
  assert.deepEqual(drive([], []), [["disengage", 60, undefined]]);
});

test("a minute whose log does not read is not a quiet one", () => {
  const drive = buildDrive({ pending: 0, segments: [
    { segment: "r--0", index: 0, duration: 60, spans: [[0, 60, 0]], events: [] }, { segment: "r--1", index: 1, error: true },
  ] });
  assert.deepEqual([drive.failed, drive.segments[1].ready, drive.duration], [1, false, 120]);
});

test("a segment whose log is not read yet keeps its minute on the line", () => {
  const built = buildDrive({ route: "r", pending: 1, waiting: "driving", segments: [segment(0), { segment: "r--1", index: 1 }] });
  assert.deepEqual(built.segments.map((item) => item.ready), [true, false]);
  assert.deepEqual([built.duration, built.pending, built.waiting], [120, 1, "driving"]);
});

test("a scene is 30 s on both sides of the moment and always the two minutes that hold them", () => {
  const built = drive(segment(4), segment(5), segment(6));
  const scene = (at) => { const { start, end, segments } = sceneAround(built, at); return [start, end, segments]; };
  assert.deepEqual(scene(70), [40, 100, ["r--4", "r--5"]]);           // early in a minute: the one before it too
  assert.deepEqual(scene(110), [80, 140, ["r--5", "r--6"]]);          // late in a minute: the one after it too
  assert.deepEqual(scene(90), [60, 120, ["r--5", "r--6"]]);           // the very middle: still two
  for (let at = 30; at <= 150; at += 0.5) {
    const { start, end, segments } = sceneAround(built, at);
    assert.equal(end - start, 60);
    assert.equal(segments.length, 2);
    const [first, last] = [locate(built, start), locate(built, end - 0.01)].map((place) => place.item.segment);
    assert.ok(segments.includes(first) && segments.includes(last), `${at}`);
  }
});

test("a scene stops where the drive or its recordings do, and still sends two minutes where there are two", () => {
  const built = drive(segment(0), segment(1), segment(3));
  const scene = (at) => { const { start, end, segments } = sceneAround(built, at); return [start, end, segments]; };
  assert.deepEqual(scene(5), [0, 35, ["r--0", "r--1"]]);
  assert.deepEqual(scene(118), [88, 120, ["r--0", "r--1"]]);
  assert.deepEqual(scene(180), [150, 180, ["r--3"]]);                  // its neighbours are deleted
  assert.equal(sceneAround(drive(), 0), null);
});

test("marks are filed by how grave they are", () => {
  assert.equal(eventGroup({ kind: "alert", level: "critical" }), "critical");
  assert.equal(eventGroup({ kind: "alert", level: "warn" }), "warn");
  assert.equal(eventGroup({ kind: "alert", level: "info" }), "info");
  assert.equal(eventGroup({ kind: "disengage" }), "cruise");
  assert.equal(eventGroup({ kind: "brake" }), "brake");
  assert.equal(eventGroup({ kind: "somethingNew" }), "info");
  assert.deepEqual(countGroups([{ group: "warn" }, { group: "warn" }, { group: "brake" }]), { warn: 2, brake: 1 });
});

test("a tap on a mark starts a little before it, the gravest one within reach", () => {
  const built = drive(segment(0, { events: [
    { kind: "engage", t: 10 }, alert(29, 30, "warn", "a"), alert(31, 33, "critical", "b"), alert(1, 2, "critical", "c"),
  ] }), segment(1));
  assert.equal(momentAt(built, 30 / 120, 0.03), 31 - LEAD_IN_S);
  assert.equal(momentAt(built, 10 / 120, 0.03), 10);                   // cruise marks have no pin to aim at
  assert.equal(momentAt(built, 90 / 120, 0.03), 90);
  assert.equal(momentAt(built, 1 / 120, 0.03), 0);
  assert.equal(momentAt(built, 2, 0), 120);
});

test("next and previous go from mark to mark", () => {
  const events = [{ start: 10 }, { start: 40 }, { start: 41 }];
  assert.equal(neighbourEvent(events, 0, 1).start, 10);
  assert.equal(neighbourEvent(events, 10, 1).start, 40);
  assert.equal(neighbourEvent(events, 41, 1), null);
  assert.equal(neighbourEvent(events, 41.5, -1).start, 10);            // just past a mark: leave it
  assert.equal(neighbourEvent(events, 60, -1).start, 41);
  assert.equal(neighbourEvent(events, 5, -1), null);
  assert.deepEqual([0, 10, 40.5, 90].map((at) => currentEvent(events, at)), [-1, 0, 1, 2]);
});

test("elapsed time shows hours only on a drive that has them", () => {
  assert.equal(formatElapsed(65, 1500), "1:05");
  assert.equal(formatElapsed(65, 3700), "0:01:05");
  assert.equal(formatElapsed(3661), "1:01:01");
});

test("what runs over a minute's edge is one event, and a change right at it is not lost", () => {
  const drive = buildDrive({ segments: [
    { segment: "r--0", index: 0, duration: 60, spans: [[0, 59, 0], [59, 60, 2]], events: [
      { t: 59, end: 59, kind: "engage" }, { t: 59.5, end: 59.9, kind: "brake", peak: -3.5, driver: false },
    ] },
    { segment: "r--1", index: 1, duration: 60, spans: [[0, 60, 0]], events: [{ t: 0, end: 0.5, kind: "brake", peak: -4, driver: true }] },
  ] });
  assert.deepEqual(drive.events.map((event) => [event.kind, event.start]), [["engage", 59], ["brake", 59.5], ["disengage", 60]]);
  const brake = drive.events[1];
  assert.deepEqual([brake.end, brake.peak, brake.driver], [60.5, -4, true]);
});
