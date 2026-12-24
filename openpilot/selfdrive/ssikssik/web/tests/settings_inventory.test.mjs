import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { createSettingControl } from "../src/ui/components/setting_row/control.js";
import { settingUnits } from "../src/features/settings/units.js";
import { formatTsv, inventory } from "./settings_inventory.mjs";

const { params } = JSON.parse(readFileSync(new URL("../../../ssikssik_settings.json", import.meta.url), "utf8"));
const { rows, model, page, source } = inventory();
const catalog = rows.filter(row => row.scope === "catalog");
const devices = rows.filter(row => row.scope === "device");
const byName = new Map(catalog.map(row => [row.name, row]));
const names = entries => entries.map(({ item }) => item.name);

test("every public catalog definition has one menu path and one reachable web editor", () => {
  assert.equal(byName.size, catalog.length);
  assert.deepEqual(catalog.map(r => r.name).sort(), params.map(p => p.name).sort());
  for (const { group, count } of source.catalog.groups) {
    assert.equal(model.getItemEntriesForGroup(group).length, count, group);
  }
  for (const p of params) {
    const row = byName.get(p.name);
    const entry = model.findItemByName(p.name);
    assert.equal(entry.group, row.group, p.name);
    assert.equal(entry.item.__section.id, row.section, p.name);
    assert.equal(names(model.getItemEntriesForGroup(row.group)).includes(p.name), !p.search_only && !p.detail_parent, p.name);
    if (p.detail_parent) {
      assert.ok(names(model.getDetailEntries(row.group, p.detail_parent)).includes(p.name), p.name);
      assert.ok(row.visibility.includes(p.detail_parent));
    }
    if (p.search_only) {
      assert.ok(names(model.searchItemEntries(p.name).entries).includes(p.name), p.name);
      assert.match(row.visibility, /검색 전용/);
    }
    assert.equal(row.read_only, false);
    const options = row.allowed_values ? row.allowed_values.split("|") : [];
    const kind = row.control === "slider" ? "stepper" : row.control;
    const { toggleInput, segmentButtons, selectInput, plusButton } = createSettingControl({
      document: { createElement: () => ({ dataset: {}, appendChild() {}, setAttribute() {} }) },
      kind, label: row.title, optionValues: options, optionLabel: value => page.getSettingOptionLabel(p.name, value),
    });
    const editor = toggleInput || selectInput || plusButton || segmentButtons[0];
    assert.ok(editor && !editor.disabled, p.name);
    if (kind !== "stepper") assert.ok(options.includes(String(p.default)), p.name);
  }
});

test("web value labels, units and raw bounds stay distinct for all settings", () => {
  for (const p of params) {
    const row = byName.get(p.name);
    assert.deepEqual([row.default, row.min, row.max, row.unit], [p.default, p.min, p.max, p.unit], p.name);
    if (p.name === "SoundLanguageSetting") {
      assert.equal(row.allowed_values, "auto|en|ko|zh-CHS");
      assert.equal(row.metric_default, "자동");
      continue;
    }
    assert.equal(page.normalizeSettingNumericValue("not a number", p), null);
    assert.equal(page.normalizeSettingNumericValue(p.min - 1, p), p.min);
    assert.equal(page.normalizeSettingNumericValue(p.max + 1, p), p.max);
    const normalized = page.normalizeSettingNumericValue(p.default, p);
    if (normalized !== p.default) {
      assert.match(p.name, /^CruiseButtonTest[123]$/);
      assert.match(row.notes, /기본값이 입력 범위 밖/);
    }
    for (const metric of [true, false]) {
      const key = metric ? "metric" : "imperial";
      const units = settingUnits(p, metric, "ko");
      assert.equal(row[`${key}_unit`], units.unit);
      assert.doesNotMatch(row[`${key}_range`], /NaN|undefined/);
      for (const raw of [p.min, p.default, p.max, ...(p.unit_sentinels || [])]) {
        assert.equal(Math.round(units.toRaw(units.number(raw))), raw, p.name);
      }
    }
  }
  const atc = byName.get("AtcLaneChangeTime");
  assert.equal(atc.display_unit, "timeSec");
  for (const system of ["metric", "imperial"]) {
    assert.equal(atc[`${system}_default`], "8s");
    assert.equal(atc[`${system}_range`], "범위 3s~15s · 기본 8s");
  }
  assert.equal(byName.get("CenterToFrontRatio").nonzero_min, 31);
  assert.equal(byName.get("CenterToFrontRatio").metric_default, "0 · 차량 기본");
  assert.equal(byName.get("SteerActuatorDelay").metric_default, "자동 학습");
  assert.equal(byName.get("AutoTurnControlRightLaneChange").imperial_unit, "mi");
  assert.equal(byName.get("AutoRoadSpeedLimitOffset").unit_sentinels, "-1");
});

test("visibility covers vehicle filters, search-only rows, details and independent disclosures", () => {
  const { hidden } = source;
  for (const p of params) {
    const omitted = key => hidden[key].includes(p.name);
    assert.equal(omitted("unknown"), !!p.visible_hda1, p.name);
    assert.equal(omitted("hda1"), false, p.name);
    assert.equal(omitted("mici"), !!p.visible_hda1 || !!p.hidden_devices?.includes("mici"), p.name);
    for (const brand of ["hyundai", "toyota"]) {
      assert.equal(omitted(brand), !!p.visible_hda1 || !!p.hidden_brands?.includes(brand), p.name);
    }
    assert.equal(omitted("angle") && !omitted("known"), p.group === "조향토크", p.name);
    assert.equal(omitted("noTorque") && !omitted("known"), p.name.startsWith("LateralTorque"), p.name);
    assert.equal(omitted("known") && !omitted("tesla"), p.name.startsWith("Tesla"), p.name);
    assert.equal(omitted("usb2canOff"), !!p.visible_hda1 || !!p.usb2can_only, p.name);
  }
  assert.match(byName.get("ManualTurnIndicator").visibility, /개발자 USB2CAN 표시 켬 시만/);
  assert.doesNotMatch(byName.get("AutoBlinkerControl").visibility, /USB2CAN/);
  assert.match(byName.get("LongTuningKpV").visibility, /Ray 페달 예외/);
  assert.match(byName.get("ClusterHudCameraViewMode").visibility, /접힘/);
  assert.match(byName.get("SoundVolumeAdjust").visibility, /펼침/);
  assert.match(byName.get("CcncLaneTypeDetection").visibility, /HDA1 CCNC만/);
  assert.match(byName.get("EV4ShudderDamping").visibility, /KIA_EV4만/);
});

test("device rows match snapshot groups and actual direct controls, excluding action-only panels", () => {
  for (const [group, entries] of source.devices) {
    assert.deepEqual(Array.from(page.getLocalDeviceGroupParamNames(group)).sort(), entries.map(([k]) => k).sort());
    const html = page.renderDeviceGroupItems(group, Object.fromEntries(entries));
    const editors = Array.from(html.matchAll(/data-param="([^"]+)"/g), match => match[1]);
    if (html.includes('id="deviceLanguageSelect"')) editors.push("LanguageSetting");
    if (html.includes('id="btnDevicePersonality"')) editors.push("LongitudinalPersonality");
    assert.deepEqual(devices.filter(r => r.group === group && !r.read_only).map(r => r.name).sort(), editors.sort());
  }
  for (const flag of [0, 1]) {
    page.mergeDeviceParamValues({ SoftwareMenu: flag });
    assert.equal(page.getVisibleDeviceGroups().some(g => g.id === "Software"), !!flag);
    const usb = page.renderDeviceGroupItems("Jetson", { library: { orin_editable: !!flag } });
    assert.equal(usb.includes("disabled"), !flag);
  }
  const network = page.renderDeviceGroupItems("Network", {});
  assert.deepEqual(Array.from(network.matchAll(/data-param="([^"]+)"/g), match => match[1]), ["GsmRoaming", "GsmMetered"]);
  assert.doesNotMatch(network, /data-device-disabled/);
  assert.equal(devices.some(r => ["Jetson", "Network"].includes(r.group)), false);
  assert.equal(devices.find(r => r.name === "SoftwareMenu").read_only, true);
  assert.equal(byName.get("SoftwareMenu").read_only, false);
});

test("TSV is deterministic with one stable scope/name key per row", () => {
  const tsv = formatTsv(rows);
  const [header, ...lines] = tsv.trimEnd().split("\n");
  const columns = header.split("\t");
  assert.equal(lines.length, rows.length);
  assert.equal(new Set(lines.map(line => line.split("\t").slice(0, 2).join("/"))).size, rows.length);
  for (const line of tsv.slice(0, -1).split("\n")) assert.equal(line.split("\t").length, columns.length);
  assert.equal(formatTsv(inventory().rows), tsv);
});
