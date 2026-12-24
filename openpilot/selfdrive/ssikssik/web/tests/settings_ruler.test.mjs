import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";
import { settingUnits } from "../src/features/settings/units.js";

const page = readFileSync(new URL("../js/pages/setting.js", import.meta.url), "utf8");
const catalog = JSON.parse(readFileSync(new URL("../../../ssikssik_settings.json", import.meta.url), "utf8"));
const functions = ["normalizeSettingNumericValue", "closeSettingSheet", "trimSettingRulerNumber", "renderSettingSheetRuler",
  "settingSheetRulerStep", "bindSettingSheetRuler", "normalizeSettingCompareValue", "settingValuesDiffer"];
const source = functions.map(name => {
  const start = page.indexOf(`function ${name}(`);
  assert.ok(start >= 0, name);
  return page.slice(start, page.indexOf("\n}", start) + 2);
}).join("\n");

function setup({ pointerType = "touch", name = "CustomSR", start = 137, metric = true, reduced = false, fail = false } = {}) {
  const item = catalog.params.find(p => p.name === name);
  const units = settingUnits(item, metric, "ko");
  const element = () => Object.assign(new EventTarget(), {
    classList: { add() {}, remove() {} }, style: {}, appendChild() {}, remove() {},
  });
  const ticks = Object.assign(element(), { replaceChildren() {} });
  const ruler = Object.assign(element(), { clientWidth: 390, querySelector: () => ticks, contains: node => node === ruler });
  const state = { item, ruler, sheet: element(), row: {}, backdrop: element(), restore() {}, onKey() {} };
  const value = { dataset: { rawValue: String(start), committedValue: String(start) } };
  let now = 0, id = 0;
  const frames = new Map(), timers = new Map(), writes = [];
  const context = vm.createContext({
    SETTING_RULER_PX: 11, settingSheetState: state, getSettingUnits: () => units,
    window: {
      matchMedia: () => ({ matches: reduced }),
      setTimeout(fn) { timers.set(++id, fn); return id; },
      clearTimeout(key) { timers.delete(key); },
    },
    document: Object.assign(element(), { createElement: element, createDocumentFragment: element }),
    performance: { now: () => now }, stopSettingSoundSample() {},
    requestAnimationFrame(fn) { frames.set(++id, fn); return id; },
    cancelAnimationFrame(key) { frames.delete(key); },
    syncSettingControlState(row, raw) {
      assert.equal(row, state.row);
      value.dataset.rawValue = String(raw);
      if (context.settingSheetState) context.renderSettingSheetRuler(state, raw);
    },
  });
  vm.runInContext(source, context);
  context.bindSettingSheetRuler(state, value, async raw => {
    writes.push(raw);
    if (!fail) value.dataset.committedValue = String(raw);
  });
  const pointer = (type, x, t, pointerId = 1) => {
    now = t;
    const event = Object.assign(new Event(type), { pointerId, pointerType, clientX: x, button: 0 });
    Object.defineProperty(event, "timeStamp", { value: now });
    ruler.dispatchEvent(event);
  };
  function frame(ms = 16) {
    now += ms;
    const callbacks = [...frames.values()];
    frames.clear();
    callbacks.forEach(fn => fn(now));
  }
  function settle(ms = 16) {
    for (let i = 0; frames.size && i < 160; i++) frame(ms);
    assert.equal(frames.size, 0, "motion must stop");
  }
  function flick(dx = 55) {
    pointer("pointerdown", 200, 0);
    pointer("pointermove", 200 - dx, 44);
    pointer("pointerup", 200 - dx, 48);
  }
  function wheel(deltaX, deltaY = 0, options = {}) {
    const event = Object.assign(new Event("wheel", { cancelable: true }), { deltaX, deltaY, deltaMode: 0, ...options });
    ruler.dispatchEvent(event);
    return event.defaultPrevented;
  }
  function settleWheel() {
    const callbacks = [...timers.values()];
    timers.clear();
    callbacks.forEach(fn => fn());
  }
  return { pointer, frame, settle, flick, wheel, settleWheel, writes, frames, state, ticks, raw: () => Number(value.dataset.rawValue),
    close: () => context.closeSettingSheet() };
}

test("a flick glides past release in either direction and saves only the settled tick at any refresh rate", () => {
  for (const direction of [-1, 1]) {
    const results = [8, 16, 33].map(ms => {
      const ui = setup();
      ui.flick(55 * direction);
      const released = ui.raw();
      assert.equal(released, 137 + 5 * direction);
      assert.deepEqual(ui.writes, []);
      ui.pointer("lostpointercapture", 200, 49);
      ui.frame(50);
      assert.ok((ui.raw() - 137) * direction > 5);
      assert.deepEqual(ui.writes, []);
      ui.settle(ms);
      assert.equal((ui.raw() - released) * direction, 20, "55 px in 48 ms coasts another 20 ticks");
      assert.deepEqual(ui.writes, [ui.raw()]);
      return ui.raw();
    });
    assert.equal(new Set(results).size, 1);
  }
});

test("slow drags, pausing before release and reduced motion all stop at the finger", () => {
  for (const [travel, release, reduced] of [[200, 205, false], [24, 155, false], [24, 26, true]]) {
    const ui = setup({ reduced });
    ui.pointer("pointerdown", 100, 0);
    ui.pointer("pointermove", 67, travel);
    ui.pointer("pointerup", 67, release);
    assert.equal(ui.frames.size, 0);
    assert.deepEqual(ui.writes, [140]);
  }
});

test("small moves translate the ticks smoothly and one quick tick stays precise", () => {
  const ui = setup();
  ui.pointer("pointerdown", 200, 0);
  ui.pointer("pointermove", 198, 3);
  const offset = ui.ticks.style.transform;
  ui.pointer("pointermove", 196, 6);
  assert.equal(ui.raw(), 137);
  assert.notEqual(ui.ticks.style.transform, offset);
  ui.pointer("pointerup", 189, 12);
  assert.equal(ui.frames.size, 0);
  assert.deepEqual(ui.writes, [138]);
});

test("release speed controls travel and reversing the swipe clears earlier momentum", () => {
  function travel(ms) {
    const ui = setup();
    ui.pointer("pointerdown", 200, 0);
    ui.pointer("pointermove", 145, ms);
    ui.pointer("pointerup", 145, ms + 1);
    ui.settle();
    return ui.raw();
  }
  assert.ok(travel(70) < travel(35));
  assert.equal(travel(2), travel(15), "extreme flicks cap out");
  const ui = setup();
  ui.pointer("pointerdown", 200, 0);
  ui.pointer("pointermove", 90, 40);
  ui.pointer("pointermove", 123, 65);
  ui.pointer("pointerup", 123, 66);
  assert.equal(ui.raw(), 144);
  ui.settle();
  assert.ok(ui.raw() < 144);
  assert.deepEqual(ui.writes, [ui.raw()]);
});

test("the ruler uses the parameter's own tick and converts displayed mph back to stored km/h", () => {
  for (const [metric, expected] of [[true, 40], [false, 43]]) {
    const ui = setup({ name: "AutoNaviSpeedBumpSpeed", start: 35, metric });
    ui.flick(11);
    assert.deepEqual(ui.writes, [expected]);
  }
});

test("grabbing a moving ruler stops it immediately and a follow-up drag saves only once", () => {
  for (const shift of [0, 22]) {
    const ui = setup();
    ui.flick();
    ui.frame(48);
    const held = ui.raw();
    ui.pointer("pointerdown", 100, 100);
    ui.frame(100);
    assert.equal(ui.raw(), held);
    assert.deepEqual(ui.writes, []);
    ui.pointer("pointermove", 100 + shift, 300);
    ui.pointer("pointerup", 100 + shift, 360);
    ui.settle();
    assert.deepEqual(ui.writes, [held - shift / 11]);
  }
});

test("cancel, capture loss, other controls and sheet close discard pending previews", () => {
  for (const reason of ["pointercancel", "lostpointercapture", "button", "close"]) {
    const ui = setup();
    ui.flick();
    ui.frame(32);
    if (reason === "close") ui.close();
    else if (reason === "button") ui.state.sheet.dispatchEvent(new Event("pointerdown"));
    else {
      ui.pointer("pointerdown", 100, 90);
      ui.pointer(reason, 100, 95);
    }
    ui.settle();
    assert.deepEqual(ui.writes, [], reason);
    assert.equal(ui.raw(), 137);
  }
});

test("limits, nonzero minimum and failed saves use the original raw-value rules", async () => {
  for (const [start, dx, expected] of [[293, 55, 300], [7, -55, 0], [300, 55, null]]) {
    const ui = setup({ start });
    ui.flick(dx);
    ui.settle();
    assert.deepEqual(ui.writes, expected === null ? [] : [expected]);
  }
  const special = setup({ name: "CenterToFrontRatio", start: 35 });
  special.flick(-55);
  special.settle();
  assert.deepEqual(special.writes, [0]);
  const failed = setup({ fail: true });
  failed.flick();
  failed.settle();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(failed.raw(), 137);
});

test("a fast desktop mouse drag starts the same 20-tick glide", () => {
  const ui = setup({ pointerType: "mouse" });
  ui.flick();
  const released = ui.raw();
  assert.equal(ui.writes.length, 0);
  ui.settle();
  assert.equal(ui.raw() - released, 20);
  assert.deepEqual(ui.writes, [ui.raw()]);
});

test("desktop horizontal wheel momentum and Shift+wheel save once, ignoring vertical scroll and zoom", () => {
  const ui = setup();
  assert.equal(ui.wheel(1, 90), false);
  assert.equal(ui.wheel(55, 0, { ctrlKey: true }), false);
  assert.equal(ui.raw(), 137);
  assert.equal(ui.wheel(22), true);
  assert.equal(ui.wheel(11), true);
  assert.equal(ui.wheel(0, 1, { shiftKey: true, deltaMode: 1 }), true);
  assert.equal(ui.raw(), 141);
  assert.deepEqual(ui.writes, []);
  ui.settleWheel();
  assert.deepEqual(ui.writes, [141]);
});

test("desktop wheel can reverse away from a limit and closing cancels its pending save", () => {
  const ui = setup({ start: 298 });
  ui.wheel(330);
  assert.equal(ui.raw(), 300);
  ui.wheel(-11);
  assert.equal(ui.raw(), 299);
  ui.close();
  ui.settleWheel();
  assert.deepEqual(ui.writes, []);
  assert.equal(ui.raw(), 298);
});
