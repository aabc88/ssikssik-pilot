import assert from "node:assert/strict";
import test from "node:test";

import {
  DASHCAM_SEGMENT_READ_STATE,
  createDashcamReadStateStore,
  dashcamSegmentReadState,
} from "../src/features/logs/dashcam_player_session.js";

test("read-state helper never labels the active segment as recent", () => {
  const state = { activeSegment: "route--1", previousSegment: "route--1" };
  assert.equal(dashcamSegmentReadState(state, "route--1"), DASHCAM_SEGMENT_READ_STATE.READING);
});

test("shared read-state store keeps one reading and one recent segment across routes", () => {
  const store = createDashcamReadStateStore();
  const changes = [];
  const unsubscribe = store.subscribe((state) => changes.push(state));

  store.select("route-a--1");
  store.select("route-b--2");

  assert.equal(store.statusFor("route-b--2"), DASHCAM_SEGMENT_READ_STATE.READING);
  assert.equal(store.statusFor("route-a--1"), DASHCAM_SEGMENT_READ_STATE.RECENT);
  assert.equal(store.statusFor("route-a--0"), "");
  assert.equal(changes.length, 2);
  assert.deepEqual(store.snapshot(), {
    activeSegment: "route-b--2",
    previousSegment: "route-a--1",
  });

  unsubscribe();
  store.select("route-b--3");
  assert.equal(changes.length, 2);
});

test("server-restored recent state remains until the first live transition", () => {
  const store = createDashcamReadStateStore();

  store.restoreRecent("route-a--1");
  store.select("route-b--2");
  assert.equal(store.statusFor("route-a--1"), DASHCAM_SEGMENT_READ_STATE.RECENT);
  assert.equal(store.statusFor("route-b--2"), DASHCAM_SEGMENT_READ_STATE.READING);

  store.select("route-b--3");
  assert.equal(store.statusFor("route-b--2"), DASHCAM_SEGMENT_READ_STATE.RECENT);
  assert.equal(store.statusFor("route-a--1"), "");
});

test("closing the player clears reading and promotes it to the only recent segment", () => {
  const store = createDashcamReadStateStore({
    activeSegment: "route-b--2",
    previousSegment: "route-a--1",
  });

  const closed = store.finish();
  assert.equal(closed.changed, true);
  assert.equal(store.statusFor("route-b--2"), DASHCAM_SEGMENT_READ_STATE.RECENT);
  assert.equal(store.statusFor("route-a--1"), "");
  assert.deepEqual(store.snapshot(), {
    activeSegment: "",
    previousSegment: "route-b--2",
  });
});
