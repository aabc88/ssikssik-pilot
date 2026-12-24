"use strict";

// Share a stretch of a dashcam segment as a public link (구간 공유). The comma reads the rlog for the range,
// sends it with the qcamera files to the ssikssik NAS, and the link opens a page with the video, the model's
// path drawn over it, and the steering wheel angle, the model's and the controller's intended angle, speed and
// torque for every frame. Everything the server or the list returns is put on the page with textContent.

const LENGTHS = Object.freeze([10, 20, 30, 60]);
const DEFAULT_LENGTH = 20;
const SHIFT_S = 5;
const SEGMENT_S = 60;
const MAX_PLAYER_S = 180;
const POLL_MS = 1000;
const TERMINAL = new Set(["ready", "failed"]);

function tx(key, fallback) {
  return typeof getUIText === "function" ? getUIText(`clip_share_${key}`, fallback) : fallback;
}

function clamp(value, lo, hi) {
  return Math.max(lo, Math.min(hi, value));
}

function el(tag, className = "", text = "") {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text) node.textContent = text;
  return node;
}

function formatClock(seconds) {
  const s = Math.max(0, Math.round(seconds));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

function safeLink(url) {
  const text = String(url || "");
  return /^https:\/\/logs\.ssikssik\.synology\.me\/clip\/v\/[A-Za-z0-9_-]{43}$/.test(text) ? text : "";
}

async function api(path, options = {}) {
  const response = await fetch(path, {
    cache: "no-store",
    ...options,
    headers: { "Content-Type": "application/json", ...(options.headers || {}) },
  });
  let body = {};
  try {
    body = await response.json();
  } catch {
    body = {};
  }
  if (!response.ok || body.ok === false) {
    const error = new Error(body.error || `${response.status}`);
    error.body = body;
    throw error;
  }
  return body;
}

function copyText(text) {
  if (typeof globalThis.copyToClipboard === "function") {
    globalThis.copyToClipboard(text);
    return Promise.resolve(true);
  }
  if (navigator.clipboard?.writeText) return navigator.clipboard.writeText(text).then(() => true, () => false);
  return Promise.resolve(false);
}

const ORIGINAL_KEY = "ssikssik.clipShare.original";

function readOriginalChoice() {
  try {
    return window.localStorage.getItem(ORIGINAL_KEY) !== "0";
  } catch {
    return true;
  }
}

function saveOriginalChoice(on) {
  try {
    window.localStorage.setItem(ORIGINAL_KEY, on ? "1" : "0");
  } catch {
    // a private window: the choice lasts until the sheet closes
  }
}

function toast(message, tone = "") {
  if (typeof showAppToast === "function") showAppToast(message, tone ? { tone } : undefined);
}

// Only a sheet that knows where this segment ends offers to run on into the next one (the comma ends it exactly
// there); while the player's length is not known yet, or is past what a share supports, the share stays in this segment.
export function sheetRunsOn({ nextSegment, duration }) {
  return Boolean(nextSegment) && Number.isFinite(duration) && duration > 0 && duration <= MAX_PLAYER_S;
}

// Pure window math, exported for tests: the range [start, end) in seconds from the segment's start.
export function clipShareWindow({ center, length, segmentLength, hasNext, nextLength }) {
  // The player's length, which can run past a minute (video that starts late, a copy played slower); a clip is still at most a minute.
  const given = Number.isFinite(segmentLength) && segmentLength > 0;
  const segLen = given ? Math.min(segmentLength, MAX_PLAYER_S) : SEGMENT_S;
  // known: the player's own length, which the comma can end the segment at (a longer one is drawn cut at MAX_PLAYER_S)
  const known = given && segmentLength <= MAX_PLAYER_S;
  const nextKnown = hasNext && known && nextLength > 0 && nextLength <= MAX_PLAYER_S;
  const maxEnd = segLen + (nextKnown ? nextLength : hasNext ? SEGMENT_S : 0);
  const len = Math.min(length, maxEnd);
  // Only a next segment whose own length is known can be shared from: see sharedRange.
  const latestStart = nextKnown ? maxEnd - len : Math.min(segLen - 1, maxEnd - len);
  const whole = clamp(Math.round(center - len / 2), 0, Math.max(0, Math.floor(latestStart)));
  // In whole seconds, except where that would leave out the last fraction of a second and the viewer stopped in it.
  const start = center > whole + len - 0.1 ? Math.max(whole, latestStart) : whole;
  // lengthKnown: segmentLength is the player's, not a minute drawn while it was not known yet or a cut-off length
  return { start, end: Math.min(maxEnd, start + len), maxEnd, segmentLength: segLen, lengthKnown: known };
}

// Which of a scene's minutes a share is cut from, and where the viewer stopped in it, both on the videos' own clock.
// The one on screen must play; the other is left out when it does not, or is longer than a share supports.
export function scenePlace(segments, lengths, current, playedAt = 0) {
  const at = segments.indexOf(current);
  if (!(lengths[at] > 0)) return null;
  const usable = (index) => lengths[index] > 0 && lengths[index] <= MAX_PLAYER_S;
  const from = at > 0 && usable(at - 1) && usable(at) ? at - 1 : at;
  const next = usable(from) && usable(from + 1) ? from + 1 : -1;
  return {
    segment: segments[from], duration: lengths[from], nextSegment: segments[next] || "", nextDuration: lengths[next] || 0,
    currentTime: (from < at ? lengths[from] : 0) + playedAt,
  };
}

// What the comma is asked for: the range in the segment it starts in. The sheet counts from the first of its segments.
export function sharedRange({ range, segment, nextSegment, nextLength }) {
  if (nextSegment && nextLength > 0 && range.start >= range.segmentLength - 0.05) {
    return {
      segment: nextSegment,
      start: Math.max(0, range.start - range.segmentLength),
      end: range.end - range.segmentLength,
      segmentLength: nextLength,
    };
  }
  // segmentLength: where this sheet drew the segment's end: the comma starts the next segment exactly there. Without it
  // (length not known yet, or past what a share supports) the comma keeps the share inside this segment.
  return { segment, start: range.start, end: range.end, segmentLength: range.lengthKnown ? range.segmentLength : null };
}

export function openClipShareSheet(options = {}) {
  const segment = String(options.segment || "");
  const segmentLength = Number(options.duration);
  const hasNext = sheetRunsOn({ nextSegment: options.nextSegment, duration: segmentLength });
  const nextLength = hasNext ? Number(options.nextDuration) || 0 : 0;
  let length = LENGTHS.includes(options.length) ? options.length : DEFAULT_LENGTH;
  let center = Number.isFinite(Number(options.currentTime)) ? Number(options.currentTime) : 0;
  const windowAt = (middle) => clipShareWindow({ center: middle, length, segmentLength, hasNext, nextLength });
  let range = windowAt(center);
  let pollTimer = 0;
  let closed = false;
  let resolveClosed;
  const closedPromise = new Promise((resolve) => { resolveClosed = resolve; });

  const scrim = el("div", "clip-share");
  const sheet = el("section", "clip-share__sheet");
  sheet.setAttribute("role", "dialog");
  sheet.setAttribute("aria-modal", "true");
  sheet.setAttribute("aria-labelledby", "clipShareTitle");
  scrim.appendChild(sheet);

  const head = el("header", "clip-share__head");
  const heading = el("h2", "clip-share__title", tx("title", "Share this stretch"));
  heading.id = "clipShareTitle";
  const closeBtn = el("button", "clip-share__close c-close");
  closeBtn.type = "button";
  closeBtn.setAttribute("aria-label", tx("close", "Close"));
  closeBtn.innerHTML = '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7 7l10 10M17 7L7 17"/></svg>';
  head.append(heading, closeBtn);
  const lead = el("p", "clip-share__lead", tx(
    "lead",
    "Anyone with the link can watch this stretch with the steering wheel angle, the model's intent, speed and torque. No GPS position is included.",
  ));

  // --- range
  const form = el("div", "clip-share__form");
  const lengthRow = el("div", "clip-share__row");
  lengthRow.appendChild(el("span", "clip-share__label", tx("length", "Length")));
  const lengthGroup = el("div", "clip-share__chips");
  lengthGroup.setAttribute("role", "group");
  lengthGroup.setAttribute("aria-label", tx("length", "Length"));
  const lengthButtons = LENGTHS.map((seconds) => {
    const button = el("button", "clip-share__chip", `${seconds}${tx("seconds_short", "s")}`);
    button.type = "button";
    button.dataset.seconds = String(seconds);
    button.addEventListener("click", () => {
      length = seconds;
      update();
    });
    lengthGroup.appendChild(button);
    return button;
  });
  lengthRow.appendChild(lengthGroup);

  const bar = el("div", "clip-share__bar");
  bar.setAttribute("role", "slider");
  bar.setAttribute("tabindex", "0");
  bar.setAttribute("aria-label", tx("range", "Range"));
  const barTrack = el("div", "clip-share__track");
  const barBoundary = el("div", "clip-share__boundary");
  const barWindow = el("div", "clip-share__window");
  const barNow = el("div", "clip-share__now");
  barTrack.append(barBoundary, barWindow, barNow);
  bar.appendChild(barTrack);
  const rangeRow = el("div", "clip-share__rangeRow");
  const shiftBack = el("button", "btn clip-share__shift", `◀ ${SHIFT_S}${tx("seconds_short", "s")}`);
  shiftBack.type = "button";
  shiftBack.setAttribute("aria-label", tx("earlier", "Earlier"));
  const rangeLabel = el("output", "clip-share__range");
  const shiftFwd = el("button", "btn clip-share__shift", `${SHIFT_S}${tx("seconds_short", "s")} ▶`);
  shiftFwd.type = "button";
  shiftFwd.setAttribute("aria-label", tx("later", "Later"));
  rangeRow.append(shiftBack, rangeLabel, shiftFwd);

  const titleInput = el("input", "clip-share__input");
  titleInput.type = "text";
  titleInput.maxLength = 80;
  // The title follows the chosen range (the clip's own clock time) until the driver types one.
  const titleFor = typeof options.titleFor === "function" ? options.titleFor : () => String(options.title || "");
  let titleEdited = false;
  titleInput.addEventListener("input", () => { titleEdited = true; });
  titleInput.placeholder = tx("title_placeholder", "Title (optional)");
  titleInput.setAttribute("aria-label", tx("title_label", "Title"));
  const noteInput = el("textarea", "clip-share__input clip-share__note");
  noteInput.maxLength = 200;
  noteInput.rows = 2;
  noteInput.placeholder = tx("note_placeholder", "What happens here? (optional)");
  noteInput.setAttribute("aria-label", tx("note_label", "Note"));
  // Original quality: fcamera.hevc when the device recorded it (RecordRoadCam), else the qcamera goes anyway.
  const originalRow = el("label", "clip-share__check");
  const originalBox = el("input");
  originalBox.type = "checkbox";
  originalBox.checked = readOriginalChoice();
  originalBox.addEventListener("change", () => saveOriginalChoice(originalBox.checked));
  const originalText = el("span", "clip-share__checkText");
  originalText.append(
    el("span", "", tx("original", "Original quality when the device has it")),
    el("small", "clip-share__hint", tx("original_hint", "Uploads more: about 6–13 MB per 10 s.")),
  );
  originalRow.append(originalBox, originalText);
  form.append(lengthRow, bar, rangeRow, titleInput, noteInput, originalRow);

  // --- progress and result
  const status = el("div", "clip-share__status");
  status.hidden = true;
  status.setAttribute("aria-live", "polite");
  const statusText = el("p", "clip-share__statusText");
  const progress = el("div", "clip-share__progress");
  const progressFill = el("div", "clip-share__progressFill");
  progress.appendChild(progressFill);
  const linkRow = el("div", "clip-share__linkRow");
  linkRow.hidden = true;
  const linkInput = el("input", "clip-share__input clip-share__link");
  linkInput.readOnly = true;
  linkInput.setAttribute("aria-label", tx("link", "Link"));
  const copyBtn = el("button", "btn btn--filled", tx("copy", "Copy"));
  copyBtn.type = "button";
  const openLink = el("a", "btn", tx("open", "Open"));
  openLink.target = "_blank";
  openLink.rel = "noopener noreferrer";
  linkRow.append(linkInput, copyBtn, openLink);
  status.append(statusText, progress, linkRow);

  const actions = el("div", "clip-share__actions");
  const startBtn = el("button", "btn btn--filled clip-share__start", tx("make_link", "Make link"));
  startBtn.type = "button";
  const againBtn = el("button", "btn", tx("again", "Share another"));
  againBtn.type = "button";
  againBtn.hidden = true;
  actions.append(againBtn, startBtn);

  // --- my shares
  const mine = el("details", "clip-share__mine");
  const mineSummary = el("summary", "", tx("mine", "My shared clips"));
  const mineList = el("ul", "clip-share__list");
  const mineEmpty = el("p", "clip-share__empty", tx("mine_empty", "Nothing shared yet."));
  mine.append(mineSummary, mineList, mineEmpty);

  sheet.append(head, lead, form, status, actions, mine);

  function update() {
    range = windowAt(center);
    lengthButtons.forEach((button) => {
      const on = Number(button.dataset.seconds) === length;
      button.classList.toggle("is-on", on);
      button.setAttribute("aria-pressed", String(on));
      button.disabled = Number(button.dataset.seconds) > range.maxEnd + 0.01;
    });
    const pct = (s) => `${(100 * s / range.maxEnd).toFixed(2)}%`;
    barWindow.style.left = pct(range.start);
    barWindow.style.width = pct(range.end - range.start);
    barNow.style.left = pct(clamp(Number(options.currentTime) || 0, 0, range.maxEnd));
    barBoundary.hidden = !hasNext;
    barBoundary.style.left = pct(range.segmentLength);
    const seconds = Math.round(range.end - range.start);
    rangeLabel.textContent = `${formatClock(range.start)} – ${formatClock(range.end)} · ${seconds}${tx("seconds_short", "s")}`;
    bar.setAttribute("aria-valuemin", "0");
    bar.setAttribute("aria-valuemax", String(Math.round(range.maxEnd)));
    bar.setAttribute("aria-valuenow", String(Math.round(range.start)));
    bar.setAttribute("aria-valuetext", rangeLabel.textContent);
    if (!titleEdited) titleInput.value = String(titleFor(range.start, range.end) || "").slice(0, 80);
    shiftBack.disabled = range.start <= 0;
    shiftFwd.disabled = windowAt(range.start + SHIFT_S + (range.end - range.start) / 2).start === range.start;
  }

  function shift(delta) {
    center = range.start + delta + (range.end - range.start) / 2;
    update();
  }
  shiftBack.addEventListener("click", () => shift(-SHIFT_S));
  shiftFwd.addEventListener("click", () => shift(SHIFT_S));
  bar.addEventListener("click", (event) => {
    const rect = barTrack.getBoundingClientRect();
    center = clamp((event.clientX - rect.left) / Math.max(1, rect.width), 0, 1) * range.maxEnd;
    update();
  });
  bar.addEventListener("keydown", (event) => {
    if (event.key === "ArrowLeft") { shift(-1); event.preventDefault(); }
    if (event.key === "ArrowRight") { shift(1); event.preventDefault(); }
  });

  function setBusy(busy) {
    form.querySelectorAll("button, input, textarea").forEach((node) => { node.disabled = busy; });
    bar.setAttribute("aria-disabled", String(busy));
    bar.classList.toggle("is-disabled", busy);
    startBtn.disabled = busy;
    if (!busy) update();
  }

  function showJob(job) {
    status.hidden = false;
    const phase = job?.phase || "";
    statusText.textContent = phase === "failed" ? (job.error || tx("failed", "Could not share.")) : (job?.message || "");
    statusText.classList.toggle("is-error", phase === "failed");
    progress.hidden = phase === "ready" || phase === "failed";
    progressFill.style.width = `${clamp(Number(job?.percent) || 0, 2, 100)}%`;
    const url = phase === "ready" ? safeLink(job.url) : "";
    linkRow.hidden = !url;
    if (url) {
      linkInput.value = url;
      openLink.href = url;
      const quality = job.video === "hevc"
        ? tx("ready_original", "In original quality.")
        : (job.original ? tx("ready_low", "No usable original video on the device, so it is in low quality.") : "");
      statusText.textContent = [tx("ready", "Link ready. Anyone with it can watch."), quality].filter(Boolean).join(" ");
    }
    const done = TERMINAL.has(phase);
    startBtn.hidden = phase === "ready";
    againBtn.hidden = phase !== "ready";
    setBusy(!done);
    if (phase === "ready") loadShares();
  }

  async function poll() {
    if (closed) return;
    try {
      const { job } = await api("/api/dashcam/share/job");
      if (job) showJob(job);
      if (job && !TERMINAL.has(job.phase)) pollTimer = window.setTimeout(poll, POLL_MS);
    } catch {
      pollTimer = window.setTimeout(poll, POLL_MS * 3);
    }
  }

  startBtn.addEventListener("click", async () => {
    setBusy(true);
    showJob({ phase: "building", message: tx("starting", "Starting…"), percent: 1 });
    try {
      const { job } = await api("/api/dashcam/share/start", {
        method: "POST",
        body: JSON.stringify({
          ...sharedRange({ range, segment, nextSegment: hasNext ? options.nextSegment : "", nextLength }),
          title: titleInput.value.trim(),
          note: noteInput.value.trim(),
          original: originalBox.checked,
        }),
      });
      showJob(job);
      window.clearTimeout(pollTimer);
      pollTimer = window.setTimeout(poll, POLL_MS);
    } catch (error) {
      showJob({ phase: "failed", error: error.message || tx("failed", "Could not share.") });
      if (error.body?.job && !TERMINAL.has(error.body.job.phase)) {
        showJob(error.body.job);
        pollTimer = window.setTimeout(poll, POLL_MS);
      }
    }
  });
  againBtn.addEventListener("click", () => {
    status.hidden = true;
    linkRow.hidden = true;
    startBtn.hidden = false;
    againBtn.hidden = true;
    setBusy(false);
  });
  copyBtn.addEventListener("click", async () => {
    linkInput.select();
    await copyText(linkInput.value);
    toast(tx("copied", "Link copied"));
  });

  async function loadShares() {
    try {
      const { shares } = await api("/api/dashcam/share/list");
      renderShares(Array.isArray(shares) ? shares : []);
    } catch {
      renderShares([]);
    }
  }

  function renderShares(shares) {
    mineList.textContent = "";
    mineSummary.textContent = `${tx("mine", "My shared clips")} (${shares.length})`;
    mineEmpty.hidden = shares.length > 0;
    for (const share of shares) {
      const expired = Number(share.expiresAt) > 0 && Number(share.expiresAt) * 1000 <= Date.now();
      const url = expired ? "" : safeLink(share.url);
      const item = el("li", "clip-share__item");
      const text = el("div", "clip-share__itemText");
      text.appendChild(el("strong", "", share.title || tx("untitled", "Untitled")));
      const when = Number(share.created) > 0
        ? new Date(Number(share.created) * 1000).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })
        : "";
      const meta = [`${Math.round(Number(share.durationS) || 0)}${tx("seconds_short", "s")}`,
        share.video === "hevc" ? tx("quality_original", "Original") : "", when].filter(Boolean).join(" · ");
      text.appendChild(el("span", "", meta));
      if (share.note) text.appendChild(el("span", "clip-share__itemNote", share.note));
      if (expired) {
        text.appendChild(el("span", "clip-share__itemState", tx("expired", "Link expired")));
      } else if (share.state === "failed") {
        text.appendChild(el("span", "clip-share__itemState", tx("state_failed", "Not finished. Delete it to clean up.")));
      } else if (share.state === "uploading" || share.state === "processing") {
        text.appendChild(el("span", "clip-share__itemState", tx("state_pending", "May not be finished. Open it to check.")));
      }
      const buttons = el("div", "clip-share__itemActions");
      if (url) {
        const copy = el("button", "btn", tx("copy", "Copy"));
        copy.type = "button";
        copy.addEventListener("click", async () => {
          await copyText(url);
          toast(tx("copied", "Link copied"));
        });
        const open = el("a", "btn", tx("open", "Open"));
        open.href = url;
        open.target = "_blank";
        open.rel = "noopener noreferrer";
        buttons.append(copy, open);
      }
      const del = el("button", "btn btn--danger", tx("delete", "Delete"));
      del.type = "button";
      let armed = false;
      del.addEventListener("click", async () => {
        if (!armed) {
          armed = true;
          del.textContent = tx("delete_confirm", "Delete for everyone?");
          return;
        }
        del.disabled = true;
        try {
          await api("/api/dashcam/share/delete", { method: "POST", body: JSON.stringify({ id: share.id }) });
          toast(tx("deleted", "Link deleted"));
          loadShares();
        } catch (error) {
          del.disabled = false;
          toast(error.message || tx("delete_failed", "Could not delete"), "error");
        }
      });
      buttons.appendChild(del);
      item.append(text, buttons);
      mineList.appendChild(item);
    }
  }

  function close() {
    if (closed) return;
    closed = true;
    window.clearTimeout(pollTimer);
    document.removeEventListener("keydown", onKey, true);
    scrim.classList.remove("is-open");
    window.setTimeout(() => scrim.remove(), 160);
    resolveClosed();
  }
  function onKey(event) {
    if (event.key === "Escape") {
      event.stopPropagation();
      close();
    }
  }
  closeBtn.addEventListener("click", close);
  scrim.addEventListener("click", (event) => { if (event.target === scrim) close(); });
  ["pointerdown", "mousedown", "touchstart", "keydown"].forEach((name) => {
    sheet.addEventListener(name, (event) => event.stopPropagation(), { passive: name !== "keydown" });
  });
  document.addEventListener("keydown", onKey, true);

  (options.host || document.body).appendChild(scrim);
  update();
  requestAnimationFrame(() => {
    scrim.classList.add("is-open");
    startBtn.focus({ preventScroll: true });
  });
  loadShares();
  api("/api/dashcam/share/job").then(({ job }) => {
    if (job && !TERMINAL.has(job.phase)) {
      showJob(job);
      pollTimer = window.setTimeout(poll, POLL_MS);
    }
  }).catch(() => {});

  return closedPromise;
}
