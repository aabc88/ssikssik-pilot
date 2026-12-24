import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const dashcam = await readFile(new URL("../src/features/logs/dashcam.js", import.meta.url), "utf8");
const runtime = await readFile(new URL("../src/features/logs/runtime.js", import.meta.url), "utf8");
const ko = await readFile(new URL("../js/translations/ko.js", import.meta.url), "utf8");
const en = await readFile(new URL("../js/translations/en.js", import.meta.url), "utf8");

test("route summary is exposed only through the route overflow menu", () => {
  assert.doesNotMatch(dashcam, /dashcam-report-btn|data-action="route-report"/);
  assert.doesNotMatch(runtime, /showDashcamRouteReport|action === "route-report"/);
  assert.match(dashcam, /import \{ openRouteSummary \} from "\.\/route_summary\/index\.js"/);
  assert.match(dashcam, /getUIText\("route_summary", "주행요약"\), value: "summary"/);
  assert.match(dashcam, /selected === "summary"\) \{\s*closePlayer\?\.\(\);\s*await openRouteSummary\(route\);/);
});

test("a drive has one menu, on its card and in its player", () => {
  assert.equal([...dashcam.matchAll(/data-action="route-menu"/g)].length, 1);
  assert.match(dashcam, /onMenu:[\s\S]{0,120}?showDashcamRouteMenu\(/);
});

test("route summary labels contain no report icon or legacy title", () => {
  assert.match(ko, /route_summary:\s*"주행요약"/);
  assert.match(en, /route_summary:\s*"Drive summary"/);
  assert.doesNotMatch(`${dashcam}\n${ko}\n${en}`, /route_report|주행 리포트|Drive report/);
});
