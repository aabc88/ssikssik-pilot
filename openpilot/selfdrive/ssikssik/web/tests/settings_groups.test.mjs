import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { groupSettingRows } from "../src/features/settings/setting_groups.js";

const { menu, params: settings } = JSON.parse(readFileSync(new URL("../../../ssikssik_settings.json", import.meta.url)));

function renderGroup(id, member) {
  const group = menu.flatMap(category => category.groups).find(item => item.id === id);
  const rows = [];
  const bundles = [];
  const createElement = () => ({
    children: [],
    append(...items) { this.children.push(...items); },
    setAttribute(name, value) { this[name] = value; },
  });
  function render(section) {
    for (const settingName of section.params || []) {
      rows.push({
        dataset: { settingName },
        before: node => bundles.push(node),
        closest: () => null,
      });
    }
    section.groups?.forEach(render);
  }
  render(group);
  groupSettingRows({ ownerDocument: { createElement }, querySelectorAll: () => rows }, "ko");
  const selected = bundles.filter(bundle => bundle.children[1].children.some(row => row.dataset.settingName === member));
  assert.equal(selected.length, 1, member);
  const [button, body] = selected[0].children;
  return { button, names: body.children.map(row => row.dataset.settingName) };
}

test("master switches remain outside their disclosures, independent of current values", () => {
  for (const [group, master, child] of [
    ["STEER", "AutoOvertakeEnabled", "AutoOvertakeReturnEnabled"],
    ["DISP_HUD", "ClusterHud", "ClusterHudCameraViewMode"],
  ]) {
    const { button, names } = renderGroup(group, child);
    assert(!names.includes(master));
    assert(names.includes(child));
    assert(!names.includes("KeepRightLaneTime"));
    if (master === "ClusterHud") assert(names.includes("ShowCameraWithCluster"));
    assert.equal(button["aria-expanded"], "false");
    button.onclick();
    assert.equal(button["aria-expanded"], "true");
    assert.equal(renderGroup(group, child).button["aria-expanded"], "true");
    button.onclick();
  }
});

test("clock and volume pairs start expanded with their own original settings", () => {
  for (const [group, keys] of [
    ["SYS_PERF", ["CpuClockMode", "GpuClockMode"]],
    ["SYS_SOUND", ["SoundVolumeAdjust", "SoundVolumeAdjustEngage"]],
  ]) {
    const { button, names } = renderGroup(group, keys[0]);
    assert.deepEqual(names, keys);
    assert.equal(button["aria-expanded"], "true");
  }
});

test("auto cruise keeps the accelerator tap step without a start speed setting", () => {
  const start = menu.flatMap(category => category.groups).find(group => group.id === "START_AUTO");
  const { params } = start.groups.find(group => group.id === "BASIC_AUTOCRUISE");
  assert.ok(params.includes("CruiseSpeedUnit"));
  assert.ok(!params.includes("AutoGasTokSpeed"));
});

test("removed ej centering controls are absent from the entire menu and setting registry", () => {
  const retired = new Set(["LaneCenterEnable", "LaneCenterMinSpeed", "LaneCenterThreshold", "LaneCenterGain", "LaneAvoidanceMode"]);
  const visit = group => {
    assert.notEqual(group.id, "EJ_CENTER");
    for (const key of group.params || []) assert.ok(!retired.has(key), key);
    group.groups?.forEach(visit);
  };
  menu.forEach(visit);
  for (const { name } of settings) assert.ok(!retired.has(name), name);
  for (const key of ["ClampEnable", "CameraOffset", "LatEntryLead"]) assert.ok(settings.some(s => s.name === key), key);
});

test("collapsible sections start open and remember an independent collapse", () => {
  for (const [group, keys] of [
    ["STEER", ["ClampMinDistLane", "ClampMinDistEdge", "ClampSteerGain", "ClampSteerAlert"]],
    ["ATC_GENERAL", ["AtcPreLaneChangeDistance", "AtcCityPreLaneChangeDistance"]],
    ["ATC_GENERAL", ["VehicleNaviCurveControl", "VehicleNaviCurveMppControl", "VehicleNaviRampCurveControl",
      "VehicleNaviCurveSpeedFactor", "VehicleNaviCurveCtrlEnd"]],
    ["SPEED", ["AutoNaviSpeedBumpTime", "AutoNaviSpeedBumpSpeed", "AutoNaviSpeedBumpEndDistance"]],
  ]) {
    const { button, names } = renderGroup(group, keys[0]);
    assert.deepEqual(names, keys);
    assert.equal(button["aria-expanded"], "true");
    button.onclick();
    assert.equal(renderGroup(group, keys[0]).button["aria-expanded"], "false");
    if (group === "ATC_GENERAL") {
      const other = keys[0] === "AtcPreLaneChangeDistance" ? "VehicleNaviCurveControl" : "AtcPreLaneChangeDistance";
      assert.equal(renderGroup(group, other).button["aria-expanded"], "true");
    }
    if (group === "STEER") {
      assert.equal(renderGroup(group, "AutoOvertakeMinSpeed").button["aria-expanded"], "false");
    }
    button.onclick();
    assert.equal(renderGroup(group, keys[0]).button["aria-expanded"], "true");
  }
});
