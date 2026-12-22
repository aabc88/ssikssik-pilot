// Keep the original rows (including their editors, permissions and live updates).
// A disclosure affects visibility only, independently of the master switch.
const expanded = new Map();

function disclosure(root, rows, label, initiallyOpen = false) {
  const doc = root.ownerDocument;
  const key = rows[0].dataset.settingName;
  const group = doc.createElement("div");
  group.className = "setting-bundle";
  const button = doc.createElement("button");
  button.className = "setting-bundle__button";
  button.type = "button";
  button.textContent = label;
  const count = doc.createElement("span");
  count.textContent = String(rows.length);
  button.append(count);
  const body = doc.createElement("div");
  body.className = "setting-bundle__body";
  group.append(button, body);
  rows[0].before(group);
  body.append(...rows);
  function setOpen(open) {
    button.setAttribute("aria-expanded", String(open));
    expanded.set(key, open);
  }
  button.onclick = () => setOpen(!expanded.get(key));
  setOpen(expanded.get(key) ?? initiallyOpen);
  return body;
}

export function groupSettingRows(root, language) {
  const label = (ko, en, zh) => language === "ko" ? ko : language === "zh" ? zh : en;
  const rows = [...root.querySelectorAll(".setting--row[data-setting-name]")];
  const matching = pattern => rows.filter(row => pattern.test(row.dataset.settingName));
  const overtake = matching(/^AutoOvertake(?!Enabled$)/);
  if (overtake.length && matching(/^AutoOvertakeEnabled$/).length) {
    disclosure(root, overtake, label("자동 추월 세부 설정", "Overtaking options", "自动超车详细设置"));
  }

  const hud = matching(/^(Cluster(Hud.+|NaviMap.+)|ShowCameraWithCluster)$/);
  if (hud.length && matching(/^ClusterHud$/).length) {
    // Keep the HUD subheadings when consolidating rows from several cards.
    const sections = new Map();
    for (const row of hud) {
      const section = row.closest(".setting-section-block");
      if (!sections.has(section)) sections.set(section, row);
    }
    const body = disclosure(root, hud, label("외부 HUD 세부 설정", "External HUD options", "外部 HUD 详细设置"));
    for (const [section, first] of sections) {
      if (!section || section.contains(body) || section.querySelector(".setting--row")) continue;
      const heading = section.querySelector(".setting-group-card__title");
      if (heading) first.before(heading);
      section.remove();
    }
  }

  const features = [
    ["ClampEnable", ["ClampMinDistLane", "ClampMinDistEdge", "ClampSteerGain", "ClampSteerAlert"],
      label("클램프 세부 설정", "Clamp options", "限位详细设置")],
    ["AtcPreLaneChange", ["AtcPreLaneChangeDistance", "AtcCityPreLaneChangeDistance"],
      label("사전 차로 이동 거리", "Lane preparation distances", "提前变道距离")],
    [null, ["VehicleNaviCurveControl", "VehicleNaviCurveMppControl", "VehicleNaviRampCurveControl", "VehicleNaviCurveSpeedFactor", "VehicleNaviCurveCtrlEnd"],
      label("감속 세부 설정", "Deceleration options", "减速详细设置")],
    [null, ["AutoNaviSpeedBumpTime", "AutoNaviSpeedBumpSpeed", "AutoNaviSpeedBumpEndDistance"],
      label("방지턱 감속", "Speed bumps", "减速带")],
  ];
  const byName = new Map(rows.map(row => [row.dataset.settingName, row]));
  for (const [master, children, title] of features) {
    if (master && !byName.has(master)) continue;
    const members = children.map(name => byName.get(name)).filter(Boolean);
    if (members.length > 1) disclosure(root, members, title, true);
  }

  const clocks = matching(/^(Cpu|Gpu)ClockMode$/);
  if (clocks.length === 2) disclosure(root, clocks, label("CPU·GPU 클럭", "CPU & GPU clocks", "CPU 与 GPU 频率"), true);
  const volumes = matching(/^SoundVolumeAdjust(Engage)?$/);
  if (volumes.length === 2) disclosure(root, volumes, label("일반·인게이지 볼륨", "General & engage volume", "常规与启用音量"), true);
}
