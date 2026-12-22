// Keep integer centiseconds in sync with t_follow.py and plannerd/following.rs.
export function gapPreview(item, preset, step) {
  const table = item.gap_times_cs[preset] ?? item.gap_times_cs[item.default];
  const manual = Number.isInteger(step) && step >= 1 && step <= 50;
  if (!manual) return table;
  return table.map((_, index) => Math.round(table[0] * (100 + index * step) / 100));
}

export function createGapEditor({ preview, item, language, load, save, onError }) {
  const [heading, original, basis, seconds, loading, unavailable] = ({
    ko: ["단계별 증가폭", "기본 간격표", "기준", "초", "불러오는 중", "설정 확인 실패"],
    zh: ["每档增幅", "默认间隔", "基准", "秒", "加载中", "无法读取设置"],
  })[language] || ["Increase per level", "Default gaps", "Base", " s", "Loading", "Unavailable"];
  const panel = document.createElement("div");
  panel.className = "setting-sheet__gap-step";
  panel.innerHTML = `
    <div><span></span><output></output><button type="button"></button></div>
    <input type="range" min="0" max="50" step="1" disabled>
  `;
  const input = panel.querySelector("input");
  const output = panel.querySelector("output");
  const reset = panel.querySelector("button");
  panel.querySelector("span").textContent = heading;
  input.setAttribute("aria-label", heading);
  reset.textContent = original;
  preview.before(panel);
  const cells = [...preview.querySelectorAll("dd")];
  const notes = cells.map(cell => {
    const note = document.createElement("small");
    cell.after(note);
    return note;
  });

  let preset = item.default;
  let stored = null;
  let failed = false;
  let busy = false;
  function render() {
    const step = Number(input.value);
    const ready = stored !== null;
    input.disabled = !ready || busy;
    reset.disabled = input.disabled || step === 0;
    output.textContent = !ready ? (failed ? unavailable : loading) : step ? `+${step}%` : original;
    input.setAttribute("aria-valuetext", output.textContent);
    const times = gapPreview(item, preset, step);
    cells.forEach((cell, i) => {
      cell.textContent = ready ? (times[i] / 100).toFixed(2) + seconds : "—";
      notes[i].textContent = !ready || !step ? "" : !i ? basis : `+${i * step}%`;
    });
  }

  async function commit(next) {
    if (busy || stored === null || next === stored) return;
    busy = true;
    input.value = String(next);
    render();
    try {
      await save(next);
      stored = next;
    } catch (error) {
      input.value = String(stored);
      onError(error);
    } finally {
      busy = false;
      render();
    }
  }
  input.oninput = render;
  input.onchange = () => commit(Number(input.value));
  input.addEventListener("pointercancel", () => {
    if (!busy && stored !== null) {
      input.value = String(stored);
      render();
    }
  });
  reset.onclick = () => commit(0);
  render();
  load().then(raw => {
    const value = typeof raw === "boolean" ? 0 : Number(raw);
    stored = Number.isInteger(value) && value >= 0 && value <= 50 ? value : 0;
    input.value = String(stored);
    render();
  }).catch(error => {
    failed = true;
    render();
    onError(error);
  });
  return value => {
    preset = value;
    render();
  };
}
