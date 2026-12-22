import assert from "node:assert/strict";
import test from "node:test";
import { gapPreview } from "../src/features/settings/gap_step.js";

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
