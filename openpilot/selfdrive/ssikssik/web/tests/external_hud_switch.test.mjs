import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const read = (path) => readFileSync(new URL(`../js/${path}`, import.meta.url), "utf8");
const functionSource = (source, name) => {
  const start = source.indexOf(`function ${name}(`);
  assert.ok(start >= 0, name);
  return source.slice(start, source.indexOf("\n}", start) + 2);
};

function visibilityContext({ group, tabActive, remaining }) {
  const calls = [];
  const context = vm.createContext({
    SETTING_INLINE_SEARCH_GROUP: "__search__",
    settingEntryController: { prepare: async (options) => { calls.push(["prepare", options.force]); return { catalog: "catalog" }; } },
    getSettingDerivedModel: () => ({ getGroupMeta: (name) => (remaining.includes(name) ? {} : null) }),
    isSsikssikSettingTabActive: () => tabActive,
    presentSettingsEntry: async (catalog) => { calls.push(["present", catalog]); },
    renderGroups: () => calls.push(["groups"]),
  });
  vm.runInContext(`let CURRENT_GROUP = ${JSON.stringify(group)}, CURRENT_SETTING_DETAIL = "x";
    ${functionSource(read("pages/setting.js"), "refreshSettingCatalogVisibility")}`, context);
  return { calls, run: () => vm.runInContext("refreshSettingCatalogVisibility()", context), group: () => vm.runInContext("CURRENT_GROUP", context) };
}

test("turning the external HUD off forgets its open menu while the Device tab is shown", async () => {
  const removed = visibilityContext({ group: "DISP_HUD", tabActive: false, remaining: ["DISP_BRIGHT"] });
  await removed.run();
  assert.deepEqual(removed.calls, [["prepare", true]]);
  assert.equal(removed.group(), null);

  const kept = visibilityContext({ group: "DISP_BRIGHT", tabActive: false, remaining: ["DISP_BRIGHT"] });
  await kept.run();
  assert.equal(kept.group(), "DISP_BRIGHT");
});

test("a fast return to the settings tab still updates the visible menu", async () => {
  const removed = visibilityContext({ group: "DISP_HUD", tabActive: true, remaining: [] });
  await removed.run();
  assert.deepEqual(removed.calls, [["prepare", true], ["present", "catalog"]]);
  const kept = visibilityContext({ group: null, tabActive: true, remaining: [] });
  await kept.run();
  assert.deepEqual(kept.calls, [["prepare", true], ["groups"]]);
});

test("the Device tab switch saves the value and then refreshes the menus", async () => {
  const calls = [];
  let change;
  const input = { checked: false, addEventListener: (_type, handler) => { change = handler; } };
  const toggle = { dataset: { param: "ExternalHudEnabled" } };
  input.closest = () => toggle;
  const context = vm.createContext({
    setParam: async (...args) => { calls.push(args); },
    refreshSettingCatalogVisibility: () => calls.push(["refresh"]),
  });
  vm.runInContext(functionSource(read("pages/setting_device_actions.js"), "bindDeviceToggleRows"), context);
  context.bindDeviceToggleRows({ querySelectorAll: () => [input] });
  await change({ target: input });
  assert.deepEqual(calls, [["ExternalHudEnabled", 0], ["refresh"]]);
});

test("the switch has a title and description in every language", () => {
  assert.match(read("pages/setting_device_config.js"), /param: "ExternalHudEnabled"[^}]*descrKey: "external_hud_enabled_desc"/);
  for (const language of ["ko", "en", "zh"]) {
    const strings = read(`translations/${language}.js`);
    assert.match(strings, /external_hud_enabled: "[^"]+"/, language);
    assert.match(strings, /external_hud_enabled_desc: "[^"]+"/, language);
  }
});
