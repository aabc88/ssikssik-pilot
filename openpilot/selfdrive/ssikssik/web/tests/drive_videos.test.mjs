import assert from "node:assert/strict";
import test from "node:test";

import { createDriveVideos } from "../src/features/logs/drive_videos.js";

// A stand-in for <video>: it loads when the test says so.
class FakeVideo extends EventTarget {
  constructor() {
    super();
    Object.assign(this, { readyState: 0, duration: NaN, paused: true, ended: false, seeking: false, playbackRate: 1, defaultPlaybackRate: 1, at: 0, shown: false, source: "" });
    this.classList = { add: () => { this.shown = true; }, toggle: (_, on) => { this.shown = on; } };
  }
  setAttribute() {}
  getAttribute() { return this.source; }
  removeAttribute() { this.source = ""; }
  set src(value) { this.source = value; }
  get src() { return this.source; }
  load() { this.readyState = 0; this.duration = NaN; this.at = 0; this.playbackRate = this.defaultPlaybackRate; }
  play() { this.paused = false; return Promise.resolve(); }
  pause() { this.paused = true; }
  set currentTime(value) { this.at = value; this.seeking = true; }
  get currentTime() { return this.at; }
  emit(name) { this.dispatchEvent(new Event(name)); }
  arrive(duration = 60) {
    this.duration = duration; this.readyState = 1; this.emit("loadedmetadata");
    this.readyState = 4; this.emit("loadeddata"); this.landed();
  }
  landed() { if (this.seeking) { this.seeking = false; this.emit("seeked"); } }
}

function harness({ onTime = () => {} } = {}) {
  const made = [];
  globalThis.document = { createElement: () => { const video = new FakeVideo(); made.push(video); return video; } };
  const log = { ended: [], states: [] };
  const videos = createDriveVideos({
    host: { append() {} }, videoUrl: (name) => `/video/${name}`, onTime, onEnd: (name) => log.ended.push(name), onState: (state) => log.states.push(state),
  });
  return { videos, made, log, shown: () => made.filter((video) => video.shown) };
}

test("the next minute loads behind the one that plays and takes over without loading again", () => {
  const { videos, made, shown } = harness();
  videos.show("r--0", 12, { play: true });
  made[0].arrive();
  assert.deepEqual([made[0].at, made[0].paused, made[0].src], [12, false, "/video/r--0"]);
  videos.preload("r--1");
  assert.deepEqual([made[1].src, made[1].paused], ["/video/r--1", true]);
  made[1].arrive();
  assert.deepEqual(shown(), [made[0]]);
  videos.show("r--1", 0, { play: true });
  made[1].landed();
  assert.deepEqual(shown(), [made[1]]);
  assert.deepEqual([made[0].paused, made[1].paused], [true, false]);
});

test("a jump into another minute keeps the old picture until the new one has the asked moment", () => {
  const { videos, made, shown } = harness();
  videos.show("r--0", 0, { play: true });
  made[0].arrive();
  videos.show("r--7", 41);
  assert.deepEqual(shown(), [made[0]]);
  assert.equal(videos.state().waiting, true);
  made[1].duration = 60; made[1].readyState = 1; made[1].emit("loadedmetadata");
  made[1].readyState = 4; made[1].emit("loadeddata");
  assert.deepEqual(shown(), [made[0]]);                  // the first frame is not the asked moment
  made[1].landed();
  assert.deepEqual(shown(), [made[1]]);
  assert.equal(made[1].at, 41);
  assert.equal(videos.at().segment, "r--7");
});

test("the end of a minute is not a pause, a pause from outside is", () => {
  const { videos, made, log } = harness();
  videos.show("r--0", 0, { play: true });
  made[0].arrive();
  made[0].at = 59.9;
  made[0].emit("pause");
  assert.equal(videos.state().playing, true);
  made[0].emit("ended");
  assert.deepEqual(log.ended, ["r--0"]);
  made[0].at = 20;
  made[0].emit("pause");
  assert.equal(videos.state().playing, false);
});

test("a minute whose video does not play is named, and another one still plays", () => {
  const { videos, made, shown } = harness();
  videos.show("r--0", 0, { play: true });
  made[0].arrive();
  videos.show("r--1", 5);
  made[1].emit("error");
  assert.deepEqual([videos.state().broken, videos.state().playing], ["r--1", false]);
  videos.show("r--2", 5, { play: true });
  assert.equal(videos.state().broken, "");
  made[1].arrive();
  assert.deepEqual(shown(), [made[1]]);
  assert.equal(videos.at().segment, "r--2");
});

test("a jump to a minute without video does not leave the old one playing, nor its clock", () => {
  const times = [];
  const { videos, made, log } = harness({ onTime: (segment, at) => times.push([segment, at]) });
  videos.show("r--0", 0, { play: true });
  made[0].arrive();
  videos.show("r--3", 5);
  made[1].emit("error");
  assert.deepEqual([made[0].paused, log.states.at(-1).broken, videos.at().live], [true, "r--3", false]);
  made[0].emit("timeupdate");
  assert.deepEqual(times, []);
});

test("what waits for the picture goes on when the asked moment is there, or when there is none", async () => {
  const { videos, made } = harness();
  videos.show("r--0", 10, { play: true });
  made[0].arrive();
  await videos.settled(1e6);
  videos.show("r--2", 40);
  let seen = "";
  const waiting = videos.settled(1e6).then(() => { seen = videos.at().segment; });
  await Promise.resolve();
  assert.equal(seen, "");
  made[1].arrive();
  await waiting;
  assert.equal(seen, "r--2");
  videos.show("r--9", 0);
  const none = videos.settled(1e6);
  made[0].emit("error");
  await none;
  assert.equal(videos.state().broken, "r--9");
});

test("the speed stays through the minutes", () => {
  const { videos, made } = harness();
  videos.show("r--0", 0, { play: true });
  made[0].arrive();
  videos.setRate(2);
  videos.preload("r--1");
  made[1].arrive();
  videos.show("r--1", 0, { play: true });
  assert.equal(made[1].playbackRate, 2);
});


test("canplay takes over a new minute when loadeddata did not fire", () => {
  const { videos, made, shown } = harness();
  videos.show("r--0", 0, { play: true });
  made[0].arrive();
  videos.show("r--1", 0);
  made[1].duration = 60;
  made[1].readyState = 1;
  made[1].emit("loadedmetadata");
  assert.equal(made[1].seeking, false);
  made[1].readyState = 4;
  made[1].emit("canplay");
  assert.deepEqual(shown(), [made[1]]);
  assert.equal(videos.state().waiting, false);
});
