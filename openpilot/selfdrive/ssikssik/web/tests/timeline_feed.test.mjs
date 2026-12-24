import assert from "node:assert/strict";
import test from "node:test";

import { createTimelineFeed } from "../src/features/logs/timeline_feed.js";

// The comma is stood in for: answers wait until the test gives them, and timers until it runs them.
function harness() {
  const asked = [];
  const timers = [];
  const feed = createTimelineFeed({
    load: (route, signal) => new Promise((resolve, reject) => asked.push({ route, signal, resolve, reject })),
    setTimer: (fn, ms) => timers.push({ fn, ms }),
    clearTimer: (id) => { if (id) timers[id - 1].fn = null; },
  });
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  const answer = async (index, pending = 0, extra = {}) => {
    const { route, resolve } = asked[index];
    resolve({ route, pending, segments: [{ segment: `${route}--0`, index: 0, duration: 60, spans: [], events: [] }], ...extra });
    await settle();
  };
  return { asked, timers, feed, answer, settle, live: () => timers.filter((timer) => timer.fn) };
}

test("one request at a time, and the open player comes before the cards", async () => {
  const { asked, feed, answer } = harness();
  feed.watch("a", () => {});
  feed.watch("b", () => {});
  feed.watch("c", () => {}, { first: true });
  assert.deepEqual(asked.map((item) => item.route), ["a"]);
  await answer(0);
  assert.deepEqual(asked.map((item) => item.route), ["a", "c"]);
  await answer(1);
  await answer(2);
  assert.deepEqual(asked.map((item) => item.route), ["a", "c", "b"]);
});

test("an unfinished drive is shown and asked for again; a finished one is not", async () => {
  const { asked, feed, answer, live } = harness();
  const got = [];
  feed.watch("a", (drive) => got.push(drive.pending));
  await answer(0, 3);
  assert.deepEqual(got, [3]);
  assert.equal(live().length, 1);
  assert.ok(live()[0].ms > 1000 && live()[0].ms <= 2000);
  feed.refresh("a");                                   // asks at once instead of waiting for the timer
  assert.equal(asked.length, 2);
  await answer(1, 0);
  assert.deepEqual(got, [3, 0]);
  assert.equal(live().length, 0);
});

test("while the car is driving it asks less often", async () => {
  const { feed, answer, live } = harness();
  feed.watch("a", () => {});
  await answer(0, 3, { waiting: "driving" });
  assert.ok(live()[0].ms > 10000);
});

test("a drive that grew keeps what is known on screen until the fuller answer is here", async () => {
  const { asked, feed, answer } = harness();
  const got = [];
  feed.watch("a", (drive) => got.push(drive.segments.length));
  await answer(0);
  feed.refresh("a");
  assert.equal(feed.get("a").segments.length, 1);
  assert.equal(asked.length, 2);
  await answer(1);
  assert.deepEqual(got, [1, 1]);
  feed.refresh("never asked for");
  assert.equal(asked.length, 2);
});

test("no more is asked for once nobody watches, and a known drive is there at once", async () => {
  const { asked, feed, answer, live } = harness();
  const stop = feed.watch("a", () => {});
  stop();
  await answer(0, 2);
  assert.equal(live().length, 0);
  assert.equal(asked.length, 1);
  const got = [];
  feed.watch("a", (drive) => got.push(drive.pending));
  assert.deepEqual(got, [2]);
});

test("a failed request is tried again later", async () => {
  const { asked, feed, settle, live } = harness();
  feed.watch("a", () => {});
  asked[0].reject(new Error("no connection"));
  await settle();
  assert.equal(asked.length, 1);
  assert.ok(live()[0].ms > 3000);
});

test("a drive with logs that did not read is asked for again when it is looked at much later", async (t) => {
  const { asked, feed, answer, live } = harness();
  const failed = { segments: [{ segment: "a--0", index: 0, error: true }] };
  let now = 1e6;
  t.mock.method(Date, "now", () => now);
  const stop = feed.watch("a", () => {});
  await answer(0, 0, failed);
  assert.equal(live().length, 0);
  stop();
  feed.watch("a", () => {})();
  assert.equal(asked.length, 1);
  now += 31 * 60000;
  feed.watch("a", () => {});
  assert.equal(asked.length, 2);
  await answer(1, 0, failed);
  assert.deepEqual([asked.length, live().length], [2, 0]);
});


test("one stalled route is aborted and a late reply cannot replace the newer route", async () => {
  const { asked, feed, answer, settle, live } = harness();
  const seen = [], errors = [];
  feed.watch("stalled", () => seen.push("stalled"), { onError: () => errors.push("stalled") });
  feed.watch("opened", () => seen.push("opened"), { first: true });
  const deadline = live()[0];
  assert.equal(deadline.ms, 8000);
  deadline.fn();
  await settle();
  assert.equal(asked[0].signal.aborted, true);
  assert.deepEqual(errors, ["stalled"]);
  assert.deepEqual(asked.map(item => item.route), ["stalled", "opened"]);
  await answer(1);
  await answer(0);
  assert.deepEqual(seen, ["opened"]);
});

test("the final recording segment is read again even without a new segment", async t => {
  let now = 100_000;
  t.mock.method(Date, "now", () => now);
  const { asked, feed, answer, live } = harness();
  const seen = [];
  feed.watch("a", drive => seen.push(drive.recording));
  await answer(0, 0, { recording: 1 });
  const retry = live()[0];
  assert.equal(retry.ms, 15000);
  now += retry.ms;
  retry.fn();
  assert.equal(asked.length, 2);
  await answer(1, 0);
  assert.deepEqual(seen, [1, 0]);
  assert.equal(live().length, 0);
});
