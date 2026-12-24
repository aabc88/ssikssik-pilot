import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";

const root = path.resolve(import.meta.dirname, "..");
const read = (relativePath) => fs.readFileSync(path.join(root, relativePath), "utf8");

test("screen recordings keep the plain player; a drive has a player of its own", () => {
  const runtime = read("src/features/logs/runtime.js");
  const dashcam = read("src/features/logs/dashcam.js");
  const screenrecord = read("src/features/logs/screenrecord.js");
  const components = read("src/features/logs/player/components.js");
  const entry = read("src/entries/logs.css");

  assert.match(runtime, /createLogsPlayerDialog\(\)/);
  assert.match(screenrecord, /openLogsVideoPlayer\(/);
  assert.doesNotMatch(dashcam, /openLogsVideoPlayer/);
  assert.match(dashcam, /from "\.\/drive_player\.js"/);
  assert.doesNotMatch(components, /innerHTML/);
  assert.match(components, /textContent/);
  assert.match(entry, /features\/logs\/player\/tokens\.css/);
  assert.match(entry, /features\/logs\/player\/style\.css/);
  assert.match(entry, /features\/logs\/drive\.css/);
});

test("the segment being watched is remembered while the drive plays", () => {
  const dashcam = read("src/features/logs/dashcam.js");
  const runtime = read("src/features/logs/runtime.js");

  assert.match(dashcam, /selectDashcamReadSegment\(/);
  assert.match(dashcam, /finishDashcamReadSegment\(\)/);
  assert.match(dashcam, /postJson\("\/api\/dashcam\/read-state"/);
  assert.match(dashcam, /getJson\("\/api\/dashcam\/read-state"\)/);
  assert.match(runtime, /loadDashcamReadState\(\)/);
  assert.match(dashcam, /dashcam-segment-read-status/);
  assert.match(dashcam, /createLogsSegmentStatusTag/);
});

test("reading and recently viewed use one localized status-tag component with state variants", () => {
  const components = read("src/features/logs/player/components.js");
  const style = read("src/features/logs/player/style.css");
  const tokens = read("src/features/logs/player/tokens.css");

  assert.match(components, /createLogsSegmentStatusTag/);
  assert.match(components, /"dashcam-player-status-tag"/);
  assert.match(components, /tag\.dataset\.state\s*=\s*normalizedState/);
  assert.match(style, /\.dashcam-player-status-tag\[data-state="reading"\]/);
  assert.match(style, /\.dashcam-player-status-tag\[data-state="recent"\]/);
  assert.match(tokens, /\.dashcam-segment-read-status/);

  for (const locale of ["ko", "en", "zh"]) {
    const translation = read(`js/translations/${locale}.js`);
    assert.match(translation, /segment_reading:/);
    assert.match(translation, /segment_recently_read:/);
  }
});
