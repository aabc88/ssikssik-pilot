// Keep integer centiseconds in sync with t_follow.py and plannerd/following.rs.
export function gapPreview(item, preset, step) {
  const table = item.gap_times_cs[preset] ?? item.gap_times_cs[item.default];
  const manual = Number.isInteger(step) && step >= 1 && step <= 50;
  if (!manual) return table;
  return table.map((_, index) => Math.round(table[0] * (100 + index * step) / 100));
}

// WIP-FR setting sheet (leehyuk1108/carrotpilot 0cdb7c8aa3): one tick
// per 11px, preview under the fixed needle, commit on release without glide.
export function bindGapRuler(ruler, { spacing, read, preview, commit }) {
  let drag = null;
  function cancel() {
    if (!drag) return;
    const { start } = drag;
    drag = null;
    ruler.classList.remove("is-dragging");
    preview(start);
  }
  ruler.addEventListener("pointerdown", event => {
    const start = read();
    if (drag || start == null || event.button !== 0 || event.isPrimary === false) return;
    drag = { id: event.pointerId, x: event.clientX, start, value: start };
    ruler.setPointerCapture?.(event.pointerId);
    ruler.classList.add("is-dragging");
  });
  ruler.addEventListener("pointermove", event => {
    if (drag?.id !== event.pointerId) return;
    const ticks = Math.round((drag.x - event.clientX) / spacing);
    const next = Math.max(0, Math.min(50, drag.start + ticks));
    if (next === drag.value) return;
    drag.value = next;
    preview(next);
  });
  ruler.addEventListener("pointerup", event => {
    if (drag?.id !== event.pointerId) return;
    const { start, value } = drag;
    drag = null;
    ruler.classList.remove("is-dragging");
    if (value !== start) commit(value);
  });
  for (const type of ["pointercancel", "lostpointercapture"]) {
    ruler.addEventListener(type, event => {
      if (drag?.id === event.pointerId) cancel();
    });
  }
  ruler.addEventListener("keydown", event => {
    const current = read();
    if (drag || current == null) return;
    const next = { ArrowLeft: current - 1, ArrowRight: current + 1, ArrowUp: current + 1,
      ArrowDown: current - 1, Home: 0, End: 50 }[event.key];
    if (!Number.isInteger(next)) return;
    event.preventDefault();
    if (next >= 0 && next <= 50 && next !== current) commit(next);
  });
  return cancel;
}

export function createGapEditor({ preview, item, language, load, save, onError, ruler, spacing, draw, promptStep }) {
  const [heading, original, basis, seconds, loading, unavailable] = ({
    ko: ["단계별 증가폭", "기본 간격표", "기준", "초", "불러오는 중", "설정 확인 실패"],
    zh: ["每档增幅", "默认间隔", "基准", "秒", "加载中", "无法读取设置"],
  })[language] || ["Increase per level", "Default gaps", "Base", " s", "Loading", "Unavailable"];
  const panel = document.createElement("div");
  panel.className = "setting-sheet__gap-step setting-sheet__control--stepper";
  panel.innerHTML = '<div class="setting-sheet__gap-head"><span></span><button type="button"></button></div>';
  const reset = panel.querySelector("button");
  panel.querySelector("span").textContent = heading;
  reset.textContent = original;
  const { ctrl, value, minusButton, plusButton } = window.SsikssikUI.settingRow.createControl({
    document, kind: "stepper", previousLabel: heading + " −1%", nextLabel: heading + " +1%",
  });
  ruler.hidden = false;
  ruler.removeAttribute("aria-hidden");
  ruler.setAttribute("role", "slider");
  ruler.setAttribute("aria-label", heading);
  ruler.setAttribute("aria-valuemin", "0");
  ruler.setAttribute("aria-valuemax", "50");
  panel.append(ctrl, ruler);
  preview.before(panel);
  const cells = [...preview.querySelectorAll("dd")];
  const notes = cells.map(cell => {
    const note = document.createElement("small");
    cell.after(note);
    return note;
  });

  let preset = item.default;
  let stored = null;
  let step = 0;
  let failed = false;
  let busy = false;
  let closed = false;
  function render(next = step) {
    if (closed) return;
    step = next;
    const ready = stored !== null;
    const disabled = !ready || busy;
    value.disabled = disabled;
    minusButton.disabled = !ready || step === 0;
    plusButton.disabled = !ready || step === 50;
    reset.disabled = disabled || step === 0;
    ruler.tabIndex = disabled ? -1 : 0;
    ruler.setAttribute("aria-disabled", String(disabled));
    value.textContent = !ready ? (failed ? unavailable : loading) : step ? `+${step}%` : original;
    value.classList.toggle("is-numeric", ready && step > 0);
    ruler.setAttribute("aria-valuenow", String(step));
    ruler.setAttribute("aria-valuetext", value.textContent);
    draw(step);
    const times = gapPreview(item, preset, step);
    cells.forEach((cell, i) => {
      cell.textContent = ready ? (times[i] / 100).toFixed(2) + seconds : "—";
      notes[i].textContent = !ready || !step ? "" : !i ? basis : `+${i * step}%`;
    });
  }

  async function commit(next) {
    if (closed || busy || stored === null) return;
    cancelDrag();
    if (next === stored) return;
    busy = true;
    render(next);
    try {
      await save(next);
      stored = next;
    } catch (error) {
      onError(error);
    } finally {
      busy = false;
      render(stored);
    }
  }
  const cancelDrag = bindGapRuler(ruler, {
    spacing, read: () => closed || busy ? null : stored, preview: render, commit,
  });
  const stepper = window.SsikssikUI.numericStepper.create({
    minusButton, plusButton, getValue: () => stored, getRange: () => ({ min: 0, max: 50 }), commit,
  });
  value.onclick = async () => {
    const next = await promptStep(heading, stored);
    if (next !== null) await commit(next);
  };
  reset.onclick = () => commit(0);
  render();
  load().then(raw => {
    const loaded = typeof raw === "boolean" ? 0 : Number(raw);
    stored = Number.isInteger(loaded) && loaded >= 0 && loaded <= 50 ? loaded : 0;
    render(stored);
  }).catch(error => {
    if (closed) return;
    failed = true;
    render();
    onError(error);
  });
  return {
    sync(next) { preset = next; render(); },
    destroy() { closed = true; cancelDrag(); stepper.destroy(); },
  };
}
