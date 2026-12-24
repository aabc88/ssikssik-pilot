"use strict";

import { planRulerGlide, releaseSpeed, rulerGlideAt } from "../settings/ruler_glide.js";
import {
  buildDrive, countGroups, currentEvent, epochAt, formatElapsed, GROUPS, LEAD_IN_S, locate, momentAt, neighbourEvent,
  SCENE_HALF_S, sceneAround, SPAN, timeIn,
} from "./drive_timeline.js";
import { createDriveVideos } from "./drive_videos.js";
import {
  clockLabel, dayLabel, driveLineHtml, eventNote, eventTitle, groupLabel, pendingText,
} from "./drive_view.js";

// The whole-drive player (user request 2026-12-24): a drive plays through from start to end; the line under the picture
// shows who was driving and where something came up; the strip under it is the scene, 30 s on both sides of the moment
// on screen, which one tap sends or shares.

const RATES = Object.freeze([1, 1.5, 2, 4]);
const STEP_S = 10;
const PRELOAD_LEFT_S = 30;
const CAPTION_MIN_S = 3;
const LIST_REST_MS = 5000;      // the list follows the drive again this long after it was scrolled by hand
const FULL_HIDE_MS = 3000;
const PICTURE_WAIT_MS = 10000;
export const MARK_REACH_PX = 10;

const ICONS = Object.freeze({
  play: '<path d="M8 5v14l11-7z"/>',
  pause: '<path d="M7 5h4v14H7zm6 0h4v14h-4z"/>',
  back: '<path d="M12 5V1L7 6l5 5V7a6 6 0 1 1-6 6H4a8 8 0 1 0 8-8z"/><text x="12" y="16.4" text-anchor="middle">10</text>',
  forward: '<path d="M12 5V1l5 5-5 5V7a6 6 0 1 0 6 6h2a8 8 0 1 1-8-8z"/><text x="12" y="16.4" text-anchor="middle">10</text>',
  previous: '<path d="M6 6h2v12H6zm3.5 6L18 6v12z"/>',
  next: '<path d="M16 6h2v12h-2zM6 18V6l8.5 6z"/>',
  full: '<path d="M4 9V4h5v2H6v3zm11-5h5v5h-2V6h-3zM6 15v3h3v2H4v-5zm12 0h2v5h-5v-2h3z"/>',
  menu: '<path d="M12 8a2 2 0 1 0 0-4 2 2 0 0 0 0 4m0 2a2 2 0 1 0 0 4 2 2 0 0 0 0-4m0 6a2 2 0 1 0 0 4 2 2 0 0 0 0-4"/>',
});
const icon = (name) => `<svg viewBox="0 0 24 24" aria-hidden="true" fill="currentColor">${ICONS[name]}</svg>`;

export function openDrivePlayer({
  route, segments, startEpochs = {}, startSegment = "", startTime = 0, feed, videoUrl, thumbnailUrl, onSegment, onClose, onSend, onShare, onMenu,
}) {
  let drive = feed.get(route) || buildDrive({
    route,
    pending: segments.length,
    segments: segments.map((segment) => ({ segment, index: Number(segment.split("--").pop()), startEpoch: startEpochs[segment] })),
  });
  let time = 0;
  let filter = "";
  let shownEvents = [];
  let active = -1;
  let drag = "";                // "line" or "scene" while a finger moves it
  let glideFrame = 0;
  let playFrame = 0;
  let listTouchedAt = -Infinity;
  let fullTimer = 0;
  let busy = false;
  let held = false;            // the picture of the scene to hand over is still coming
  let closed = false;
  const opener = document.activeElement;
  const text = (key, fallback, vars) => escapeHtml(getUIText(key, fallback, vars));
  const button = (name, label, extra = "") => `<button class="drive-key drive-key--${name}" type="button" data-key="${name}" aria-label="${label}" title="${label}"${extra}>${icon(name)}</button>`;

  const root = document.createElement("div");
  root.className = "drive-player";
  root.innerHTML = `
    <section class="drive-player__panel" role="dialog" aria-modal="true" tabindex="-1" aria-labelledby="drivePlayerTitle">
      <header class="drive-player__head">
        <h2 class="drive-player__title" id="drivePlayerTitle"></h2>
        ${button("menu", text("drive_menu", "Drive menu"))}
        <button class="drive-key c-close" type="button" data-key="close" aria-label="${text("close", "Close")}">
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7 7l10 10M17 7L7 17"/></svg>
        </button>
      </header>
      <div class="drive-stage" data-stage>
        <div class="drive-stage__videos" data-videos></div>
        <img class="drive-stage__peek" alt="" hidden>
        <span class="drive-stage__mode" data-mode></span>
        <div class="drive-stage__caption" data-caption hidden><strong></strong><span></span></div>
        <div class="drive-stage__wait" data-wait hidden></div>
        <p class="drive-stage__broken" data-broken hidden>${text("drive_no_video", "This minute has no video.")}</p>
        ${button("full", text("fullscreen", "Fullscreen"))}
      </div>
      <div class="drive-deck">
        <div class="drive-deck__time">
          <strong data-clock></strong><span data-elapsed></span>
          <button class="drive-deck__rate" type="button" data-key="rate" aria-label="${text("drive_speed", "Playback speed")}">1×</button>
        </div>
        <div class="drive-line" data-line role="slider" tabindex="0" aria-label="${text("drive_line", "Whole drive")}" aria-valuemin="0">
          <div class="drive-line__content" data-line-content></div>
          <i class="drive-line__scene" data-line-scene></i>
          <i class="drive-line__head" data-line-head></i>
        </div>
        <div class="drive-deck__ends"><span data-first></span><span class="drive-deck__legend">
          <i class="drive-line__span--engaged"></i>${text("drive_span_engaged", "Cruise")}
          <i class="drive-line__span--steering"></i>${text("drive_span_steering", "Steering only")}</span><span data-last></span></div>
        <div class="drive-deck__keys">
          ${button("back", text("drive_back_10", "Back 10 seconds"))}
          ${button("previous", text("drive_previous_mark", "Previous mark"))}
          ${button("play", text("play", "Play"))}
          ${button("next", text("drive_next_mark", "Next mark"))}
          ${button("forward", text("drive_forward_10", "Forward 10 seconds"))}
        </div>
        <div class="drive-scene">
          <div class="drive-scene__label"><span>${text("drive_scene", "This scene, 30 s on both sides")}</span><span data-scene-range></span></div>
          <canvas class="drive-scene__strip" data-scene aria-hidden="true"></canvas>
          <div class="drive-scene__actions">
            <button class="btn btn--filled" type="button" data-key="send">${text("drive_send_scene", "Send this scene")}</button>
            <button class="btn" type="button" data-key="share">${text("drive_share_scene", "Share")}</button>
          </div>
        </div>
      </div>
      <section class="drive-list">
        <div class="drive-list__filters" data-filters role="group" aria-label="${text("drive_filter", "Show only")}"></div>
        <p class="drive-list__pending" data-pending hidden></p>
        <ol class="drive-list__items" data-items></ol>
      </section>
    </section>`;
  const $ = (selector) => root.querySelector(selector);
  const panel = $(".drive-player__panel");
  const stage = $("[data-stage]");
  const line = $("[data-line]");
  const canvas = $("[data-scene]");
  const items = $("[data-items]");
  const peek = $(".drive-stage__peek");
  const key = (name) => $(`[data-key="${name}"]`);

  const videos = createDriveVideos({
    host: $("[data-videos]"),
    videoUrl,
    onTime: (segment, offset) => {
      if (drag || glideFrame) return;
      const now = timeIn(drive, segment, offset);
      if (!now) return;
      time = now.time;
      if (now.item.end - time < PRELOAD_LEFT_S) preloadAfter(now.item);
      paint();
    },
    onEnd: (segment) => {
      const item = drive.segments.find((candidate) => candidate.segment === segment);
      const next = item && drive.segments[item.position + 1];
      if (!next) { videos.pause(); return; }
      time = next.start;
      videos.show(next.segment, 0, { play: true });
      enter(next.segment);
      paint();
    },
    onState: paintState,
  });

  let entered = "";
  function enter(segment) {
    if (entered === segment) return;
    entered = segment;
    onSegment?.(segment);
  }

  function preloadAfter(item) {
    const next = drive.segments[item.position + 1];
    if (next) videos.preload(next.segment);
  }

  function seek(target, options) {
    const place = locate(drive, target);
    if (!place) return;
    time = place.item.start + place.offset;
    videos.show(place.item.segment, place.offset, options);
    enter(place.item.segment);
    paint();
  }

  const jumpTo = (event) => seek(Math.max(0, event.start - LEAD_IN_S));

  // --- drawing
  const colours = {};
  function readColours() {
    const style = getComputedStyle(panel);
    ["engaged", "steering", "manual", "critical", "warn", "brake", "bookmark", "info", "ink", "edge"].forEach((name) => {
      colours[name] = style.getPropertyValue(`--drive-${name}`).trim() || "#888";
    });
  }

  function paintScene() {
    const width = canvas.clientWidth;
    const height = canvas.clientHeight;
    if (!width || !height) return;
    const ratio = Math.min(3, window.devicePixelRatio || 1);
    if (canvas.width !== Math.round(width * ratio)) {
      canvas.width = Math.round(width * ratio);
      canvas.height = Math.round(height * ratio);
    }
    const context = canvas.getContext("2d");
    const scale = width / (2 * SCENE_HALF_S);
    const x = (at) => width / 2 + (at - time) * scale;
    context.setTransform(ratio, 0, 0, ratio, 0, 0);
    context.clearRect(0, 0, width, height);
    context.fillStyle = colours.manual;
    context.fillRect(Math.max(0, x(0)), 0, Math.min(width, x(drive.duration)) - Math.max(0, x(0)), height);
    const seen = (from, to) => to > time - SCENE_HALF_S && from < time + SCENE_HALF_S;
    drive.spans.forEach((span) => {
      if (span.level === SPAN.manual || !seen(span.start, span.end)) return;
      context.fillStyle = span.level === SPAN.engaged ? colours.engaged : colours.steering;
      context.fillRect(x(span.start), height - 6, (span.end - span.start) * scale, 6);
    });
    context.fillStyle = colours.edge;
    for (let tick = Math.ceil((time - SCENE_HALF_S) / 5) * 5; tick <= time + SCENE_HALF_S; tick += 5) {
      if (tick >= 0 && tick <= drive.duration) context.fillRect(x(tick), 0, 1, tick % 10 === 0 ? 8 : 4);
    }
    drive.events.forEach((event) => {
      if (event.group === "cruise" || !seen(event.start, event.end)) return;
      context.fillStyle = colours[event.group];
      context.beginPath();
      context.roundRect(x(event.start), 12, Math.max(6, (event.end - event.start) * scale), height - 22, 3);
      context.fill();
    });
    context.fillStyle = colours.ink;
    context.fillRect(width / 2 - 1, 0, 2, height);
  }

  function paint() {
    if (closed) return;
    const share = drive.duration > 0 ? time / drive.duration : 0;
    $("[data-line-head]").style.left = `${(100 * share).toFixed(3)}%`;
    const scene = sceneAround(drive, time);
    if (scene) {
      const mark = $("[data-line-scene]").style;
      mark.left = `${(100 * scene.start / drive.duration).toFixed(3)}%`;
      mark.width = `${(100 * (scene.end - scene.start) / drive.duration).toFixed(3)}%`;
    }
    const epoch = epochAt(drive, time);
    $("[data-clock]").textContent = clockLabel(epoch) || formatElapsed(time, drive.duration);
    $("[data-elapsed]").textContent = `${formatElapsed(time, drive.duration)} / ${formatElapsed(drive.duration)}`;
    $("[data-scene-range]").textContent = scene
      ? [scene.start, scene.end].map((at) => clockLabel(epochAt(drive, at)) || formatElapsed(at, drive.duration)).join(" – ") : "";
    line.setAttribute("aria-valuemax", String(Math.round(drive.duration)));
    line.setAttribute("aria-valuenow", String(Math.round(time)));
    line.setAttribute("aria-valuetext", $("[data-clock]").textContent);

    const span = drive.spans.findLast((candidate) => candidate.start <= time && time <= candidate.end + 0.3);
    const mode = $("[data-mode]");
    mode.className = `drive-stage__mode is-${span?.level === SPAN.engaged ? "engaged" : span?.level === SPAN.steering ? "steering" : "manual"}`;
    mode.textContent = !span ? "" : span.level === SPAN.engaged ? getUIText("drive_span_engaged", "Cruise")
      : span.level === SPAN.steering ? getUIText("drive_span_steering", "Steering only") : getUIText("drive_span_manual", "Manual");

    // What the comma's own screen said at this moment; the recorded picture does not have it.
    const said = drive.events.filter((event) => event.group !== "cruise" && event.start <= time + 0.1
      && Math.max(event.end, event.start + CAPTION_MIN_S) >= time)
      .sort((a, b) => GROUPS.indexOf(a.group) - GROUPS.indexOf(b.group))[0];
    const caption = $("[data-caption]");
    caption.hidden = !said;
    if (said && caption.dataset.id !== String(said.id)) {
      caption.dataset.id = String(said.id);
      caption.className = `drive-stage__caption is-${said.group}`;
      caption.children[0].textContent = eventTitle(said);
      caption.children[1].textContent = eventNote(said);
    }
    paintScene();

    const now = currentEvent(shownEvents, time);
    if (now !== active) {
      items.children[active]?.firstElementChild?.removeAttribute("aria-current");
      active = now;
      const row = items.children[active];
      row?.firstElementChild?.setAttribute("aria-current", "true");
      if (row && performance.now() - listTouchedAt > LIST_REST_MS) {
        items.scrollTo({ top: row.offsetTop - items.clientHeight / 3, behavior: "smooth" });
      }
    }
  }

  // timeupdate comes four times a second; between two of them the line moves on with the video's own clock.
  function follow() {
    cancelAnimationFrame(playFrame);
    if (closed || !videos.state().playing) return;
    playFrame = requestAnimationFrame(follow);
    const at = videos.at();
    if (drag || glideFrame || !at.live) return;
    const now = timeIn(drive, at.segment, at.offset);
    if (now) { time = now.time; paint(); }
  }

  let waitTimer = 0;
  function paintState(state) {
    const play = key("play");
    const label = state.playing ? getUIText("pause", "Pause") : getUIText("play", "Play");
    play.innerHTML = icon(state.playing ? "pause" : "play");
    play.setAttribute("aria-label", label);
    play.title = label;
    $("[data-broken]").hidden = !state.broken;
    clearTimeout(waitTimer);
    if (!state.waiting) $("[data-wait]").hidden = true;
    else waitTimer = setTimeout(() => { $("[data-wait]").hidden = false; }, 250);
    if (state.playing) follow();
    showControls();
  }

  function paintDrive() {
    $("[data-line-content]").innerHTML = driveLineHtml(drive);
    const first = epochAt(drive, 0);
    $("[data-first]").textContent = clockLabel(first, { seconds: false });
    $("[data-last]").textContent = clockLabel(epochAt(drive, drive.duration), { seconds: false });
    $("#drivePlayerTitle").textContent = first
      ? `${dayLabel(first)} ${clockLabel(first, { seconds: false })} – ${clockLabel(epochAt(drive, drive.duration), { seconds: false })}` : route;
    const pending = pendingText(drive);
    $("[data-pending]").textContent = pending;
    $("[data-pending]").hidden = !pending;

    const counts = countGroups(drive.events);
    if (filter && !counts[filter]) filter = "";
    const groups = GROUPS.filter((group) => counts[group]);
    const chip = (group, label, count) => `<button class="drive-chip${filter === group ? " is-on" : ""}" type="button" data-filter="${group}" aria-pressed="${filter === group}">${group && group !== "cruise" ? `<b class="drive-mark drive-mark--${group}"></b>` : ""}${escapeHtml(label)} ${count}</button>`;
    $("[data-filters]").innerHTML = groups.length > 1
      ? chip("", getUIText("drive_filter_all", "All"), drive.events.length) + groups.map((group) => chip(group, groupLabel(group), counts[group])).join("") : "";
    delete $("[data-caption]").dataset.id;        // the numbers of the events may have moved
    shownEvents = filter ? drive.events.filter((event) => event.group === filter) : drive.events;
    active = -1;
    items.innerHTML = shownEvents.map((event) => {
      const note = eventNote(event);
      return `<li><button class="drive-item" type="button" data-event="${event.id}">
        <b class="drive-mark drive-mark--${event.group}${event.kind === "engage" ? " is-on" : ""}"></b>
        <time>${escapeHtml(clockLabel(epochAt(drive, event.start)) || formatElapsed(event.start, drive.duration))}</time>
        <span class="drive-item__text"><strong>${escapeHtml(eventTitle(event))}</strong>${note ? `<small>${escapeHtml(note)}</small>` : ""}</span>
      </button></li>`;
    }).join("") || (drive.pending || drive.recording || drive.failed ? "" : `<li class="drive-list__none">${text("drive_nothing", "Nothing came up on this drive.")}</li>`);
    paint();
  }

  // --- moving through the drive
  function stopGlide() {
    cancelAnimationFrame(glideFrame);
    glideFrame = 0;
  }

  // A key pressed while the strip still rolls: the drive goes on from where the strip was.
  function landGlide() {
    if (!glideFrame) return;
    stopGlide();
    settle();
  }

  let peekTimer = 0;
  function preview() {
    const place = locate(drive, time);
    if (!place || videos.nudge(place.item.segment, place.offset) || videos.at().segment === place.item.segment) {
      clearTimeout(peekTimer);
      peek.hidden = true;
      return;
    }
    const url = thumbnailUrl(place.item.segment);
    if (peek.dataset.url === url) { peek.hidden = false; return; }
    clearTimeout(peekTimer);
    peekTimer = setTimeout(() => {
      peek.dataset.url = url;
      peek.src = url;
      peek.hidden = !drag;
    }, 120);
  }

  function settle() {
    clearTimeout(peekTimer);
    drag = "";
    peek.hidden = true;
    seek(time);
  }

  function moveTo(target) {
    time = Math.max(0, Math.min(drive.duration, target));
    paint();
    preview();
  }

  function trackPointer(element, name, handlers) {
    let pointer = null;
    element.addEventListener("pointerdown", (event) => {
      if (held || pointer !== null || event.button > 0) return;
      pointer = event.pointerId;
      element.setPointerCapture(pointer);
      stopGlide();
      drag = name;
      handlers.down(event);
    });
    element.addEventListener("pointermove", (event) => { if (event.pointerId === pointer) handlers.move(event); });
    ["pointerup", "pointercancel"].forEach((type) => element.addEventListener(type, (event) => {
      if (event.pointerId !== pointer) return;
      pointer = null;
      handlers.up(event);
    }));
  }

  let pressed = null;
  const shareAt = (clientX) => {
    const box = line.getBoundingClientRect();
    return (clientX - box.left) / Math.max(1, box.width);
  };
  trackPointer(line, "line", {
    down: (event) => { pressed = { x: event.clientX, moved: false }; },
    move: (event) => {
      if (!pressed.moved && Math.abs(event.clientX - pressed.x) < 4) return;
      pressed.moved = true;
      moveTo(shareAt(event.clientX) * drive.duration);
    },
    up: (event) => {
      if (!pressed.moved && event.type === "pointerup") {
        time = momentAt(drive, shareAt(event.clientX), MARK_REACH_PX / Math.max(1, line.clientWidth));
      }
      settle();
    },
  });

  let pull = null;
  trackPointer(canvas, "scene", {
    down: (event) => { pull = { x: event.clientX, from: time, samples: [{ t: performance.now(), x: event.clientX }] }; },
    move: (event) => {
      pull.samples.push({ t: performance.now(), x: event.clientX });
      moveTo(pull.from - ((event.clientX - pull.x) / canvas.clientWidth) * 2 * SCENE_HALF_S);
    },
    up: () => {
      const plan = planRulerGlide({
        from: time, start: 0, step: 0.1, speedPx: releaseSpeed(pull.samples, performance.now()),
        pxPerStep: canvas.clientWidth / (2 * SCENE_HALF_S) / 10, min: 0, max: drive.duration,
        reducedMotion: matchMedia("(prefers-reduced-motion: reduce)").matches,
      });
      if (!plan.rolls) { settle(); return; }
      const began = performance.now();
      const roll = () => {
        const at = rulerGlideAt(plan, performance.now() - began);
        moveTo(at.position);
        if (at.done) { glideFrame = 0; settle(); } else glideFrame = requestAnimationFrame(roll);
      };
      glideFrame = requestAnimationFrame(roll);
    },
  });

  // --- the picture and its keys
  const isFull = () => (document.fullscreenElement || document.webkitFullscreenElement) === panel;
  function showControls() {
    root.classList.remove("is-idle");
    clearTimeout(fullTimer);
    if (isFull() && videos.state().playing) fullTimer = setTimeout(() => root.classList.add("is-idle"), FULL_HIDE_MS);
  }
  async function leaveFull() {
    if (isFull()) await (document.exitFullscreen?.() ?? document.webkitExitFullscreen?.());
  }
  async function toggleFull() {
    if (isFull()) { await leaveFull(); return; }
    if (panel.requestFullscreen) await panel.requestFullscreen();
    else if (panel.webkitRequestFullscreen) panel.webkitRequestFullscreen();
    else videos.fullscreenVideo().webkitEnterFullscreen?.();     // iPhone: only a video can fill the screen
  }
  const onFull = () => { root.classList.toggle("is-full", isFull()); showControls(); requestAnimationFrame(paint); };

  function toggle() {
    if (videos.state().playing) { videos.pause(); return; }
    if (time >= drive.duration - 0.2) seek(0, { play: true });
    else if (videos.at().segment && !videos.state().broken) videos.play();
    else seek(time, { play: true });
  }

  // Holds the player still until the asked moment is on screen; it is then where the picture is, which may be the last
  // one of a video that is shorter than its place on the line.
  async function picture() {
    const keys = [key("send"), key("share")];
    held = true;
    keys.forEach((button_) => { button_.disabled = true; });
    try {
      await videos.settled(PICTURE_WAIT_MS);
    } finally {
      held = false;
      keys.forEach((button_) => { button_.disabled = false; });
    }
    const at = videos.at();
    const now = at.live && timeIn(drive, at.segment, at.offset);
    if (!now || closed) return;
    time = now.time;
    paint();
  }

  // The scene leaves the player as it stands on screen; the drive waits behind the dialog. After a jump the picture
  // comes a moment later than the clock, and what is sent is what the driver saw.
  async function hand(action, { seen = false } = {}) {
    if (busy) return;
    busy = true;
    videos.pause();
    try {
      if (seen) await picture();
      const scene = closed ? null : sceneAround(drive, time);
      if (!scene) return;
      await leaveFull();
      const at = videos.at();
      const playedAt = at.live && at.segment === scene.item.segment ? at.offset : scene.offset;
      await action({ ...scene, drive, playedAt, length: videos.lengthOf(scene.item.segment) });
    } catch (error) {
      showAppToast?.(error?.message || String(error), { tone: "error" });
    } finally {
      busy = false;
    }
  }

  const actions = {
    close: () => close(),
    menu: () => hand((scene) => onMenu(scene, { close })),
    send: () => hand(onSend, { seen: true }),
    share: () => hand((scene) => onShare(scene, { isOpen: () => !closed }), { seen: true }),
    play: toggle,
    back: () => seek(time - STEP_S),
    forward: () => seek(time + STEP_S),
    previous: () => { const event = neighbourEvent(marksOnly(), time, -1); if (event) jumpTo(event); else seek(0); },
    next: () => { const event = neighbourEvent(marksOnly(), time + LEAD_IN_S, 1); if (event) jumpTo(event); },
    full: () => { toggleFull().catch(() => {}); },
    rate: () => {
      const button_ = key("rate");
      const next = RATES[(RATES.indexOf(Number.parseFloat(button_.textContent)) + 1) % RATES.length];
      videos.setRate(next);
      button_.textContent = `${next}×`;
    },
  };
  // The keys step through what the list shows; with everything shown, through all but plain notices.
  function marksOnly() {
    return filter ? shownEvents : drive.events.filter((event) => event.group !== "info");
  }

  root.addEventListener("click", (event) => {
    if (event.target === root) { close(); return; }
    const pressedKey = event.target.closest("[data-key]");
    if (held && pressedKey?.dataset.key !== "close") return;
    if (pressedKey) { landGlide(); actions[pressedKey.dataset.key]?.(); return; }
    const chip = event.target.closest("[data-filter]");
    if (chip) { filter = chip.dataset.filter; paintDrive(); items.scrollTop = 0; return; }
    const row = event.target.closest("[data-event]");
    if (row) { landGlide(); jumpTo(drive.events[Number(row.dataset.event)]); return; }
    if (event.target.closest("[data-stage]")) {
      if (isFull() && root.classList.contains("is-idle")) showControls();
      else toggle();
    }
  });
  ["pointerdown", "wheel"].forEach((type) => items.addEventListener(type, () => { listTouchedAt = performance.now(); }, { passive: true }));
  panel.addEventListener("pointermove", showControls, { passive: true });

  function onKey(event) {
    if (event.defaultPrevented || busy || event.ctrlKey || event.metaKey || event.altKey || document.querySelector(".clip-share")) return;
    if (event.target.closest?.("input, textarea, select")) return;
    const onButton = event.target.closest?.("button");
    const run = {
      Escape: () => { if (!isFull()) close(); },
      " ": onButton ? null : toggle,
      k: toggle,
      ArrowLeft: () => seek(time - 5),
      ArrowRight: () => seek(time + 5),
      ArrowUp: actions.previous,
      ArrowDown: actions.next,
      f: actions.full,
    }[event.key];
    if (!run) return;
    event.preventDefault();
    landGlide();
    run();
  }

  const resize = new ResizeObserver(() => { readColours(); paint(); });

  function close() {
    if (closed) return;
    closed = true;
    stopWatching();
    stopGlide();
    cancelAnimationFrame(playFrame);
    [waitTimer, peekTimer, fullTimer].forEach(clearTimeout);
    resize.disconnect();
    document.removeEventListener("keydown", onKey);
    ["fullscreenchange", "webkitfullscreenchange"].forEach((type) => document.removeEventListener(type, onFull));
    void Promise.resolve(leaveFull()).catch(() => {});
    videos.close();
    root.remove();
    onClose?.();
    opener?.focus?.({ preventScroll: true });
  }

  document.body.append(root);
  document.addEventListener("keydown", onKey);
  ["fullscreenchange", "webkitfullscreenchange"].forEach((type) => document.addEventListener(type, onFull));
  readColours();
  resize.observe(canvas);
  paintDrive();
  seek(startSegment ? drive.segments.find((item) => item.segment === startSegment)?.start || 0 : startTime, { play: true });
  const stopWatching = feed.watch(route, (next) => {
    if (next === drive || !next.segments.length) return;
    // A fuller answer moves the later segments by fractions of a second: stay on the same picture.
    const place = locate(drive, time);
    drive = next;
    const item = place && drive.segments.find((candidate) => candidate.segment === place.item.segment);
    if (item) time = item.start + Math.min(place.offset, item.duration);
    paintDrive();
  }, {
    first: true,
    onError() {
      const notice = $("[data-pending]");
      notice.textContent = getUIText("drive_timeline_retrying", "No response while loading the timeline. Retrying…");
      notice.hidden = false;
    },
  });
  requestAnimationFrame(() => root.classList.add("is-open"));
  panel.focus({ preventScroll: true });
  return Object.freeze({ close, isOpen: () => !closed });
}
