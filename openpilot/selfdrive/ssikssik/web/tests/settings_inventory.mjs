// node tests/settings_inventory.mjs > settings.tsv
// A row is one (scope, name) pair. read_only means no direct editor on that tab,
// not a statement about API permissions. unit is the catalog's raw increment.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import { normalizeSettingsCatalog } from "../src/features/settings/catalog.js";
import { createSettingsDerivedModel } from "../src/features/settings/derived_model.js";
import { groupSettingRows } from "../src/features/settings/setting_groups.js";
import { settingUnits } from "../src/features/settings/units.js";

const read = file => readFileSync(new URL(file, import.meta.url), "utf8");

function pageFunctions(model) {
  const source = read("../js/pages/setting.js");
  const languages = JSON.parse(read("../../../ui/translations/languages.json"));
  const deviceLanguages = Object.entries(languages).map(([name, code]) => ({ name, code }));
  const context = vm.createContext({
    LANG: "ko", escapeHtml: String, renderSettingFormControl: () => "",
    window: {
      SsikssikTranslations: { register: (_, pack) => { context.labels = pack.strings; } },
      SsikssikDeviceLanguageOptions: deviceLanguages,
    },
    getUIText: (key, fallback) => context.labels[key] ?? fallback,
    findSettingItemByName: name => model.findItemByName(name),
    getSettingUnits: p => settingUnits(model.findItemByName(p.name)?.item ?? p, context.metric, context.LANG),
  });
  vm.runInContext(read("../js/translations/ko.js"), context);
  // Run the page's own formatting and editor rules, without starting a browser
  // lifecycle or any fetches. Only top-level function declarations are loaded.
  const names = [
    "getSettingControlConfig", "getSoundLanguageSettingOptions", "getSoundLanguageSettingOptionLabel",
    "getSettingOptionLabel", "getSettingOptionValues", "getDeclaredSettingOptionLabel",
    "normalizeSettingCompareValue", "normalizeSettingNumericValue", "formatSettingDisplayValue",
    "formatSettingRowValue", "formatSettingRangeMin", "formatSettingRangeMeta",
  ];
  vm.runInContext(source.match(/^const SETTING_CONTROL_KINDS = .*;$/m)[0], context);
  for (const name of names) {
    const start = source.indexOf(`\nfunction ${name}(`);
    if (start < 0) throw new Error(`Missing setting page function ${name}`);
    vm.runInContext(source.slice(start, source.indexOf("\n}", start) + 2), context);
  }
  for (const name of ["setting_device_config", "setting_device_render", "setting_device"]) {
    vm.runInContext(read(`../js/pages/${name}.js`).split("\nif (settingTabDevice)")[0], context);
  }
  return context;
}

// Capture the initial disclosure state directly from the production DOM grouper.
function disclosures(model) {
  const result = new Map();
  const createElement = () => ({
    children: [],
    append(...items) { this.children.push(...items); },
    setAttribute(key, value) { this[key] = value; },
  });
  for (const { group } of model.getGroupsForDisplay().filter(entry => !entry.virtual)) {
    const bundles = [];
    const rows = model.getItemEntriesForGroup(group).map(({ item }) => ({
      dataset: { settingName: item.name }, before: node => bundles.push(node), closest: () => null,
    }));
    groupSettingRows({ ownerDocument: { createElement }, querySelectorAll: () => rows }, "ko");
    for (const { children: [button, body] } of bundles) {
      const state = button["aria-expanded"] === "true" ? "펼침" : "접힘";
      for (const row of body.children) result.set(row.dataset.settingName, `${button.textContent} (${state})`);
    }
  }
  return result;
}

const vehicleConditions = {
  DisableMinSteerSpeed: "현대차 최소 조향 속도 조건",
  IsLdwsCar: "현대차 CAN FD 여부",
  MaxAngleFrames: "현대차 조향 방식",
  CommaPedalEnabled: "현대차 페달 지원 차종·구성",
  Ioniq9ClusterTest: "현대차 CCNC 출력·차종 조건",
  PalisadeBlinkerTest: "현대차 CGW 시험 지원 구성",
};

function visibility(p, { hidden, vehicleKeys }, bundles) {
  const rules = [p.search_only ? "검색 전용" : p.detail_parent ? `${p.detail_parent} 상세` : "목록"];
  const omitted = scenario => hidden[scenario].includes(p.name);
  if (bundles.has(p.name)) rules.push(bundles.get(p.name));
  if (p.hidden_brands) rules.push(`${p.hidden_brands.join("·")} 숨김`);
  if (omitted("hyundai") && !omitted("ray")) rules.push("Ray 페달 예외");
  if (p.hidden_devices) rules.push(`${p.hidden_devices.join("·")} 숨김`);
  if (omitted("unknown") && !omitted("hda1")) rules.push("HDA1 CCNC만");
  if (omitted("known") && !omitted("unknown")) rules.push(omitted("tesla") ? "차종 식별 시 KIA_EV4만" : "차종 식별 시 Tesla만");
  if (omitted("angle") && !omitted("known")) rules.push("차종 식별 시 각도 조향 숨김");
  if (omitted("noTorque") && !omitted("known")) rules.push("토크 제어 불가 시 숨김");
  if (omitted("usb2canOff") && !omitted("unknown")) rules.push("개발자 USB2CAN 표시 켬 시만");
  if (vehicleKeys.includes(p.name)) rules.push(vehicleConditions[p.name] || "차종별 제한");
  return rules.join(" / ");
}

function catalogRows(source, model, page) {
  const bundles = disclosures(model);
  return source.catalog.groups.flatMap(({ group, category }) =>
    source.catalog.items_by_group[group].map(p => {
      const control = page.getSettingControlConfig(p);
      const options = control.kind === "slider" ? [] : page.getSettingOptionValues(p.name, control);
      const notes = [];
      if (p.default < p.min || p.default > p.max) notes.push("기본값이 입력 범위 밖");
      if (p.displayUnit && !p.display_unit) notes.push("displayUnit 별칭 사용");
      const row = {
        scope: "catalog", name: p.name, category, group, section: p.__section.id, title: p.title,
        default: p.default, min: p.min, max: p.max, unit: p.unit, nonzero_min: p.nonzero_min,
        allowed_values: options.join("|"), control: control.kind, read_only: false,
        visibility: visibility(p, source, bundles), display_unit: p.display_unit || p.displayUnit || "",
        unit_sentinels: p.unit_sentinels?.join("|"), notes: notes.join(" / "),
      };
      for (const metric of [true, false]) {
        page.metric = metric;
        const units = page.getSettingUnits(p);
        const system = metric ? "metric" : "imperial";
        row[`${system}_unit`] = units.unit;
        row[`${system}_step`] = control.kind === "slider" ? units.step : "";
        row[`${system}_default`] = page.formatSettingRowValue(p, p.default);
        row[`${system}_range`] = page.formatSettingRangeMeta(p);
      }
      return row;
    }));
}

function deviceRows(devices, page) {
  const { toggles, personality, languages } = vm.runInContext(`({
    toggles: [...DEVICE_TOGGLES, ...DEVICE_DEVELOPER_TOGGLES],
    personality: PERSONALITY_OPTIONS, languages: DEVICE_LANGUAGES
  })`, page);
  return devices.flatMap(([group, entries]) => entries.map(([name, value]) => {
    const toggle = toggles.find(item => item.param === name);
    const row = {
      scope: "device", name, category: "DEVICE", group, title: name, default: value,
      control: "info", read_only: true, visibility: group === "Software" ? "SoftwareMenu 켜짐" : "기기 탭",
    };
    if (toggle) {
      Object.assign(row, {
        title: page.getUIText(toggle.labelKey, toggle.defaultLabel), control: "toggle", read_only: !!toggle.disabled,
        min: 0, max: 1, unit: 1, allowed_values: "0|1", notes: toggle.confirmKey ? "활성화 확인" : "",
      });
    } else if (name === "LongitudinalPersonality") {
      const values = personality.map(p => p.value);
      Object.assign(row, { control: "cycle", read_only: false, min: Math.min(...values), max: Math.max(...values),
        unit: 1, allowed_values: values.join("|") });
    } else if (name === "LanguageSetting") {
      const codes = languages.map(p => p.code);
      Object.assign(row, { control: "select", read_only: false, allowed_values: codes.join("|"),
        notes: codes.includes(value) ? "" : "기본 코드가 기기 언어 선택지에 없음" });
    } else if (name === "ExperimentalModeConfirmed") {
      row.notes = "ExperimentalMode 확인 시 간접 저장";
    } else if (name === "SoftwareMenu") {
      row.notes = "기기에서는 그룹 노출 조건으로만 사용. 기본 카탈로그에서 편집";
    } else if (name.startsWith("Github")) {
      row.notes = "SSH 전용 화면에서 관리. 키 본문은 표시하지 않음";
    }
    return row;
  }));
}

export function inventory() {
  const metadata = fileURLToPath(new URL("settings_inventory_source.py", import.meta.url));
  const source = JSON.parse(execFileSync(process.env.PYTHON || "python3", ["-IB", metadata], { encoding: "utf8" }));
  normalizeSettingsCatalog(source.catalog);
  const model = createSettingsDerivedModel({ catalog: source.catalog, language: "ko" });
  const page = pageFunctions(model);
  const rows = [...catalogRows(source, model, page), ...deviceRows(source.devices, page)];
  return { rows, source, model, page };
}

export function formatTsv(rows) {
  const columns = Object.keys(rows[0]);
  const field = value => String(value ?? "").replace(/[\t\r\n]+/g, " ");
  return [columns.join("\t"), ...rows.map(row => columns.map(key => field(row[key])).join("\t"))].join("\n") + "\n";
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.stdout.write(formatTsv(inventory().rows));
