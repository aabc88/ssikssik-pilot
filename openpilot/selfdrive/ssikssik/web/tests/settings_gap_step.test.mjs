import assert from "node:assert/strict";
import test from "node:test";
import { bindGapRuler, gapPreview } from "../src/features/settings/gap_step.js";

const plain = { default: 0, gap_times_cs: {
  "-2": [55, 60, 70, 80], "-1": [77, 84, 98, 112], 0: [110, 120, 140, 160], 1: [132, 144, 168, 192],
} };

test("gap step zero preserves all original tables and bad values cannot shorten them", () => {
  for (const [preset, table] of Object.entries(plain.gap_times_cs)) {
    for (const step of [0, null, undefined, NaN, -1, 51, 2.5]) assert.deepEqual(gapPreview(plain, preset, step), table);
  }
});

test("one gap step uses the first gap for all three increases and rounds only once", () => {
  assert.deepEqual(gapPreview(plain, "0", 10), [110, 121, 132, 143]);
  assert.deepEqual(gapPreview(plain, 1, 15), [132, 152, 172, 191]);
  assert.deepEqual(gapPreview(plain, -2, 10), [55, 61, 66, 72]);
  assert.deepEqual(gapPreview(plain, -2, 50), [55, 83, 110, 138]);
  for (const preset of Object.keys(plain.gap_times_cs)) {
    for (let step = 1; step <= 50; step++) {
      const gaps = gapPreview(plain, preset, step);
      assert.equal(gaps[0], plain.gap_times_cs[preset][0]);
      assert.ok(gaps.every((gap, i) => !i || gap >= gaps[i - 1]));
    }
  }
});

function rulerFixture(initial = 10) {
  const ruler = Object.assign(new EventTarget(), { classList: { add() {}, remove() {} } });
  const writes = [];
  let current = initial;
  const cancel = bindGapRuler(ruler, {
    spacing: 11,
    read: () => current,
    preview: next => { current = next; },
    commit: next => { current = next; writes.push(next); },
  });
  const pointer = (type, x, pointerId = 1) => {
    ruler.dispatchEvent(Object.assign(new Event(type), { pointerId, button: 0, clientX: x }));
  };
  return { pointer, cancel, writes, read: () => current };
}

test("gap ruler snaps at 11px per percent and commits only on release", () => {
  const { pointer, writes, read } = rulerFixture();
  pointer("pointerdown", 200);
  pointer("pointermove", 195);
  assert.equal(read(), 10);
  pointer("pointermove", 189);
  assert.equal(read(), 11);
  pointer("pointermove", 145);
  pointer("pointerup", 145, 2);
  assert.equal(read(), 15);
  assert.deepEqual(writes, []);
  pointer("pointerup", 145);
  pointer("lostpointercapture", 145);
  assert.deepEqual(writes, [15]);
});

test("cancel, capture loss, closing and returning to the starting tick discard a gap preview", () => {
  for (const reason of ["pointercancel", "lostpointercapture", "close", "return"]) {
    const { pointer, cancel, writes, read } = rulerFixture();
    pointer("pointerdown", 140);
    pointer("pointermove", 173);
    assert.equal(read(), 7);
    if (reason === "close") cancel();
    else if (reason === "return") pointer("pointermove", 140);
    else pointer(reason, 173);
    pointer("pointerup", 140);
    assert.equal(read(), 10);
    assert.deepEqual(writes, []);
  }
});

test("dragging past either end stops at the default table or the maximum step", () => {
  const { pointer, writes } = rulerFixture();
  pointer("pointerdown", 10);
  pointer("pointermove", 300);
  pointer("pointerup", 300);
  pointer("pointerdown", 620);
  pointer("pointermove", 15);
  pointer("pointerup", 15);
  assert.deepEqual(writes, [0, 50]);
});
