/* ---------- Home Runtime State ---------- */
function setHomeServerState(summary, detail = summary, tone = "idle") {
  void summary;
  void detail;
  void tone;
}

function summarizeLiveRuntimeState(payload, errorMessage = "") {
  if (!payload?.ok) {
    const summary = errorMessage || getUIText("reconnecting", "Reconnecting...");
    return {
      summary,
      detail: JSON.stringify({ ok: false, error: errorMessage || "live_runtime unavailable" }, null, 2),
      tone: "error",
    };
  }

  const ageMs = Number.isFinite(Number(payload.snapshotAgeMs)) ? Number(payload.snapshotAgeMs) : null;
  const servicesCount = payload.services && typeof payload.services === "object" ? Object.keys(payload.services).length : 0;
  const paramsCount = payload.runtime?.params && typeof payload.runtime.params === "object" ? Object.keys(payload.runtime.params).length : 0;
  const summary = ageMs != null && ageMs > 1500
    ? `${getUIText("reconnecting", "Reconnecting...")} ${Math.round(ageMs)}ms`
    : getUIText("connected", "Connected");
  const tone = ageMs != null && ageMs > 1500 ? "error" : "connected";
  const detail = JSON.stringify({
    ok: true,
    snapshotAgeMs: ageMs,
    servicesCount,
    paramsCount,
    meta: payload.meta || {},
  }, null, 2);

  return { summary, detail, tone };
}

const SSIKSSIK_LIVE_RUNTIME_STATE = {
  ok: false,
  meta: {},
  runtime: { params: {} },
  services: {},
  snapshotAgeMs: null,
  fetchedAtMs: 0,
  receivedAtMonotonicMs: null,
  dataSignature: "",
};
window.SsikssikLiveRuntimeState = SSIKSSIK_LIVE_RUNTIME_STATE;

let LIVE_RUNTIME_FETCH_T = null;
let LIVE_RUNTIME_FETCH_IN_FLIGHT = null;
let LIVE_RUNTIME_POLL_ACTIVE = false;
let SSIKSSIK_VISION_TEST_FETCH_T = null;
let SSIKSSIK_VISION_TEST_FETCH_IN_FLIGHT = null;
const SSIKSSIK_VISION_TEST_STATE = {
  active: false,
  status: "stopped",
  runnerAlive: false,
  children: {},
  vipcStreams: [],
  portOpen: false,
  error: "",
  fetchedAtMs: 0,
};
window.SsikssikVisionTestState = SSIKSSIK_VISION_TEST_STATE;
const SSIKSSIK_DEVICE_RUNTIME_STATE = {
  carrotVisionEnabled: null,
  clusterHud: null,
  isOffroad: null,
  isOnroad: null,
  fetchedAtMs: 0,
};
window.SsikssikDeviceRuntimeState = SSIKSSIK_DEVICE_RUNTIME_STATE;
const SSIKSSIK_VISION_CONTENT_STATE = {
  active: true,
  keepWarm: false,
};
var SSIKSSIK_VISION_PHASE = window.SsikssikVisionPhase;
var SSIKSSIK_VISION_CONTROL = window.SsikssikVisionControl;
var SSIKSSIK_VISION_STATE = window.SsikssikVisionState;
var isSsikssikVisionActive = window.isSsikssikVisionActive;
var setSsikssikVisionPhase = window.SsikssikVisionSetPhase;
var setSsikssikVisionState = window.SsikssikVisionSetState;
var setSsikssikVisionAvailable = window.SsikssikVisionSetAvailable;
var setSsikssikVisionActive = window.SsikssikVisionSetActive;

function isSsikssikPageActive() {
  return document.body?.dataset?.page === "carrot";
}

function isSsikssikPageVisible() {
  return isSsikssikPageActive() && !document.hidden;
}

function isSsikssikRecordedReplayActive() {
  return Boolean(window.SsikssikVisionReplay?.isActive?.());
}

function isSsikssikVisionContentActive() {
  return SSIKSSIK_VISION_CONTENT_STATE.active;
}

function isSsikssikVisionContentRuntimeWanted() {
  return SSIKSSIK_VISION_CONTENT_STATE.active || SSIKSSIK_VISION_CONTENT_STATE.keepWarm;
}

function shouldRunSsikssikHudRealtime() {
  if (isSsikssikRecordedReplayActive()) return false;
  return !document.hidden && (
    (isSsikssikPageActive() && isSsikssikVisionContentRuntimeWanted())
    || Boolean(window.SsikssikMiniHudMode?.isActive?.())
  );
}

function isSsikssikDriveDataRequested(channel = null) {
  return Boolean(window.SsikssikDriveDataActivity?.isActive?.(channel));
}

function shouldRunSsikssikHudData() {
  return shouldRunSsikssikHudRealtime() || isSsikssikDriveDataRequested("hud");
}

function shouldRunSsikssikDriveDataRealtime() {
  return shouldRunSsikssikHudData() || isSsikssikDriveDataRequested("overlay");
}

function isSsikssikVisionTestActive() {
  return Boolean(window.SsikssikVisionTestState?.active);
}
window.isSsikssikVisionTestActive = isSsikssikVisionTestActive;

function activateSsikssikVisionForRunningTest() {
  if (
    !isSsikssikPageActive()
    || !isSsikssikVisionTestActive()
    || isSsikssikVisionActive()
  ) return false;
  window.SsikssikVisionRtc?.prepareOwnershipRetry?.("camera test active");
  setSsikssikVisionActive(true, {
    phase: SSIKSSIK_VISION_PHASE.STARTING,
    reason: "camera test active",
    updateRtcStatus: false,
  });
  syncSsikssikVisionStartOverlay();
  return true;
}

function normalizeRuntimeBool(value) {
  if (typeof value === "boolean") return value;
  if (typeof value === "number") return value !== 0;
  const text = String(value ?? "").trim().toLowerCase();
  if (["1", "true", "yes", "on"].includes(text)) return true;
  if (["0", "false", "no", "off", ""].includes(text)) return false;
  return null;
}

function updateSsikssikDeviceRuntimeState(patch = {}) {
  const previous = JSON.stringify({
    carrotVisionEnabled: SSIKSSIK_DEVICE_RUNTIME_STATE.carrotVisionEnabled,
    clusterHud: SSIKSSIK_DEVICE_RUNTIME_STATE.clusterHud,
    isOffroad: SSIKSSIK_DEVICE_RUNTIME_STATE.isOffroad,
    isOnroad: SSIKSSIK_DEVICE_RUNTIME_STATE.isOnroad,
  });
  if (Object.prototype.hasOwnProperty.call(patch, "carrotVisionEnabled")) {
    const value = normalizeRuntimeBool(patch.carrotVisionEnabled);
    SSIKSSIK_DEVICE_RUNTIME_STATE.carrotVisionEnabled = value === null ? null : Number(value);
  }
  if (Object.prototype.hasOwnProperty.call(patch, "clusterHud")) {
    const value = Number.parseInt(String(patch.clusterHud ?? ""), 10);
    SSIKSSIK_DEVICE_RUNTIME_STATE.clusterHud = Number.isFinite(value) ? value : null;
  }
  if (Object.prototype.hasOwnProperty.call(patch, "isOffroad")) {
    SSIKSSIK_DEVICE_RUNTIME_STATE.isOffroad = normalizeRuntimeBool(patch.isOffroad);
  }
  if (Object.prototype.hasOwnProperty.call(patch, "isOnroad")) {
    SSIKSSIK_DEVICE_RUNTIME_STATE.isOnroad = normalizeRuntimeBool(patch.isOnroad);
  }
  SSIKSSIK_DEVICE_RUNTIME_STATE.fetchedAtMs = Date.now();
  window.SsikssikDeviceRuntimeState = SSIKSSIK_DEVICE_RUNTIME_STATE;
  return previous !== JSON.stringify({
    carrotVisionEnabled: SSIKSSIK_DEVICE_RUNTIME_STATE.carrotVisionEnabled,
    clusterHud: SSIKSSIK_DEVICE_RUNTIME_STATE.clusterHud,
    isOffroad: SSIKSSIK_DEVICE_RUNTIME_STATE.isOffroad,
    isOnroad: SSIKSSIK_DEVICE_RUNTIME_STATE.isOnroad,
  });
}

let _ssikssikVisionEnvironmentSignature = "";
function syncSsikssikVisionEnvironmentState(reason = "environment update") {
  const environment = {
    carrotVisionEnabled: SSIKSSIK_DEVICE_RUNTIME_STATE.carrotVisionEnabled,
    clusterHud: SSIKSSIK_DEVICE_RUNTIME_STATE.clusterHud,
    isOffroad: SSIKSSIK_DEVICE_RUNTIME_STATE.isOffroad,
    isOnroad: SSIKSSIK_DEVICE_RUNTIME_STATE.isOnroad,
    testActive: SSIKSSIK_VISION_TEST_STATE.active,
    testStatus: SSIKSSIK_VISION_TEST_STATE.status,
    testError: SSIKSSIK_VISION_TEST_STATE.error,
    testChildren: SSIKSSIK_VISION_TEST_STATE.children,
    testPortOpen: SSIKSSIK_VISION_TEST_STATE.portOpen,
  };
  const signature = JSON.stringify(environment);
  if (_ssikssikVisionEnvironmentSignature === signature) return false;
  _ssikssikVisionEnvironmentSignature = signature;
  setSsikssikVisionState({ environment }, { reason, silent: true });
  if (!isSsikssikRecordedReplayActive()) {
    setSsikssikVisionPhase(SSIKSSIK_VISION_STATE.phase, {
      reason,
      updateRtcStatus: false,
    });
  }
  return true;
}

function isSsikssikVisionParked() {
  return SSIKSSIK_DEVICE_RUNTIME_STATE.isOffroad === true && SSIKSSIK_DEVICE_RUNTIME_STATE.isOnroad !== true;
}

function getSsikssikVisionRealtimeBlockReason() {
  if (!isSsikssikPageActive() || !isSsikssikVisionActive()) return "";
  if (isSsikssikRecordedReplayActive()) return "recorded-replay";
  if (window.SsikssikMiniHudMode?.isActive?.()) return "mini-hud";
  if (isSsikssikVisionParked() && !isSsikssikVisionTestActive()) {
    if (SSIKSSIK_VISION_TEST_STATE.status === "starting") return "camera-test-starting";
    return "vehicle-parked";
  }
  return "";
}

function isSsikssikVisionRealtimeSourceReady() {
  return !getSsikssikVisionRealtimeBlockReason();
}

function getSsikssikVisionRuntimeWaitDetail(reason = getSsikssikVisionRealtimeBlockReason()) {
  if (reason === "recorded-replay") {
    return getUIText("replay_loading_detail", "Matching the saved road video with driving information.");
  }
  if (reason === "camera-test-starting") {
    return getUIText("vision_step_starting", "Preparing the device camera.");
  }
  if (reason === "vehicle-parked") {
    return getUIText("vision_parked_detail", "The camera will connect automatically when driving starts.");
  }
  if (reason === "services-missing") {
    return getUIText("vision_step_waiting_car", "Waiting for car camera services.");
  }
  return getUIText("vision_step_waiting_runtime", "Waiting for car runtime connection.");
}

function getSsikssikVisionRuntimeWaitStatus(reason = getSsikssikVisionRealtimeBlockReason()) {
  if (reason === "recorded-replay") {
    return getUIText("replay_loading", "Preparing drive replay...");
  }
  if (reason === "camera-test-starting") {
    return getUIText("vision_test_starting_title", "Preparing camera check");
  }
  if (reason === "vehicle-parked") {
    return getUIText("vision_parked_title", "Vehicle is parked");
  }
  return getUIText("connecting", "Connecting...");
}

function shouldRunSsikssikVisionRealtime() {
  return isSsikssikPageVisible()
    && isSsikssikVisionContentRuntimeWanted()
    && isSsikssikVisionActive()
    && isSsikssikVisionRealtimeSourceReady();
}

function getSsikssikVisionContentRuntimeStatus() {
  return {
    active: SSIKSSIK_VISION_CONTENT_STATE.active,
    keepWarm: SSIKSSIK_VISION_CONTENT_STATE.keepWarm,
    userActive: Boolean(isSsikssikVisionActive()),
    pageActive: isSsikssikPageActive(),
  };
}

function setSsikssikVisionContentActive(value, options = {}) {
  const nextActive = Boolean(value);
  const nextKeepWarm = !nextActive && Boolean(options.keepWarm) && isSsikssikVisionActive();
  const changed = SSIKSSIK_VISION_CONTENT_STATE.active !== nextActive
    || SSIKSSIK_VISION_CONTENT_STATE.keepWarm !== nextKeepWarm;
  if (!changed) return false;

  SSIKSSIK_VISION_CONTENT_STATE.active = nextActive;
  SSIKSSIK_VISION_CONTENT_STATE.keepWarm = nextKeepWarm;
  syncSsikssikRealtimeLifecycle(true);
  if (nextActive) requestSsikssikVisionRender({ reason: options.reason || "content active" });
  window.dispatchEvent(new CustomEvent("carrot:visioncontentchange", {
    detail: {
      ...getSsikssikVisionContentRuntimeStatus(),
      reason: String(options.reason || "content state change"),
    },
  }));
  return true;
}

window.SsikssikVisionContentRuntime = Object.freeze({
  isActive: isSsikssikVisionContentActive,
  isRuntimeWanted: isSsikssikVisionContentRuntimeWanted,
  setActive: setSsikssikVisionContentActive,
  status: getSsikssikVisionContentRuntimeStatus,
});

function isLandscapeOrientation() {
  if (window.SsikssikLayout?.isWide) return window.SsikssikLayout.isWide();
  if (typeof window.matchMedia === "function") {
    try {
      return window.matchMedia("(min-aspect-ratio: 13/10), (horizontal-viewport-segments: 2), (vertical-viewport-segments: 2), (min-width: 640px) and (min-height: 650px)").matches;
    } catch {}
  }
  return Number(window.innerWidth || 0) > Number(window.innerHeight || 0);
}

function isFullscreenActive() {
  return Boolean(
    document.fullscreenElement ||
    document.webkitFullscreenElement ||
    document.msFullscreenElement
  );
}

async function requestSsikssikFullscreen(options = {}) {
  const quiet = Boolean(options.quiet);
  if (!isLandscapeOrientation()) return false;
  if (isFullscreenActive()) return true;

  const root = document.documentElement || document.body;
  if (!root) return false;

  const request =
    root.requestFullscreen ||
    root.webkitRequestFullscreen ||
    root.msRequestFullscreen;
  if (typeof request !== "function") {
    if (!quiet && typeof showAppToast === "function") {
      showAppToast(getUIText("fullscreen_not_supported", "Fullscreen not supported on this browser."), { tone: "error" });
    }
    return false;
  }

  try {
    const result = request.call(root);
    if (result && typeof result.then === "function") {
      await result;
    }
    return true;
  } catch (error) {
    console.log("[fullscreen] request failed", error);
    return false;
  }
}

async function exitSsikssikFullscreen(options = {}) {
  const quiet = Boolean(options.quiet);
  if (!isFullscreenActive()) return true;

  const exit =
    document.exitFullscreen ||
    document.webkitExitFullscreen ||
    document.msExitFullscreen;
  if (typeof exit !== "function") {
    if (!quiet && typeof showAppToast === "function") {
      showAppToast(getUIText("fullscreen_not_supported", "Fullscreen not supported on this browser."), { tone: "error" });
    }
    return false;
  }

  try {
    const result = exit.call(document);
    if (result && typeof result.then === "function") {
      await result;
    }
    return true;
  } catch (error) {
    console.log("[fullscreen] exit failed", error);
    return false;
  }
}

async function toggleSsikssikFullscreen(options = {}) {
  if (isFullscreenActive()) {
    return exitSsikssikFullscreen(options);
  }
  return requestSsikssikFullscreen(options);
}

function isBooleanWebSettingEnabled(key, fallback = false) {
  const settings = window.SsikssikWebSettingsState || {};
  const value = Object.prototype.hasOwnProperty.call(settings, key)
    ? settings[key]
    : fallback;
  if (typeof value === "string") return ["1", "true", "yes", "on"].includes(value.trim().toLowerCase());
  return Boolean(value);
}

function isSsikssikVisionDefaultFullscreenEnabled() {
  return isBooleanWebSettingEnabled("vision_fullscreen_default", true);
}

function isSsikssikNaviFullscreenOnTapEnabled() {
  return isBooleanWebSettingEnabled("carrot_navi_fullscreen_on_tap", false);
}

function isSsikssikNavigationContentActive() {
  try {
    const status = window.DriveSsikssikNaviFacade?.content?.status?.();
    return Boolean(status?.contentActive && status?.layoutVisible);
  } catch {
    return false;
  }
}

function requestSsikssikVisionDefaultFullscreen(options = {}) {
  if (!isSsikssikVisionDefaultFullscreenEnabled()) return Promise.resolve(false);
  return requestSsikssikFullscreen(options);
}

function bindSsikssikNaviFullscreenOnTap() {
  const pane = document.getElementById("carrotNaviPane");
  if (!pane || pane.dataset.fullscreenTapBound === "1") return false;
  pane.dataset.fullscreenTapBound = "1";
  pane.addEventListener("click", (event) => {
    if (event.defaultPrevented || isFullscreenActive()) return;
    if (!isSsikssikNaviFullscreenOnTapEnabled() || !isSsikssikNavigationContentActive()) return;
    if (window.SsikssikMiniHudMode?.isActive?.()) return;
    if (event.target?.closest?.("button, a, input, select, textarea, [role='button']")) return;
    void requestSsikssikFullscreen({ quiet: false }).catch(() => {});
  });
  return true;
}

function shouldKeepSsikssikFullscreen() {
  return document.body?.dataset?.page === "carrot"
    && (isSsikssikVisionActive() || isSsikssikNavigationContentActive())
    && !window.SsikssikMiniHudMode?.isActive?.();
}

function hasEnabledSsikssikFullscreenContent() {
  return (isSsikssikVisionActive() && isSsikssikVisionDefaultFullscreenEnabled())
    || (isSsikssikNavigationContentActive() && isSsikssikNaviFullscreenOnTapEnabled());
}

async function syncSsikssikFullscreenLifecycle() {
  if (shouldKeepSsikssikFullscreen()) return;
  await exitSsikssikFullscreen({ quiet: true }).catch(() => {});
}

window.RequestSsikssikFullscreen = requestSsikssikFullscreen;
window.ExitSsikssikFullscreen = exitSsikssikFullscreen;
window.ToggleSsikssikFullscreen = toggleSsikssikFullscreen;

window.addEventListener("carrot:pagechange", () => {
  void syncSsikssikFullscreenLifecycle();
});
window.addEventListener("carrot:visionchange", () => {
  void syncSsikssikFullscreenLifecycle();
});
window.addEventListener("drive:workspacelayoutchange", () => {
  void syncSsikssikFullscreenLifecycle();
});
window.addEventListener("drive:workspacecontentchange", () => {
  void syncSsikssikFullscreenLifecycle();
});
window.addEventListener("carrot:minihudchange", () => {
  void syncSsikssikFullscreenLifecycle();
  syncSsikssikRealtimeLifecycle(true);
});
window.addEventListener("carrot:drivedataactivitychange", () => {
  syncSsikssikRealtimeLifecycle(false);
});
window.addEventListener("carrot:websettingschange", (event) => {
  const keys = Array.isArray(event?.detail?.keys) ? event.detail.keys : [event?.detail?.key];
  if (!keys.some((key) => key === "vision_fullscreen_default" || key === "carrot_navi_fullscreen_on_tap")) return;
  if (hasEnabledSsikssikFullscreenContent()) return;
  void exitSsikssikFullscreen({ quiet: true }).catch(() => {});
});

function emitSsikssikRenderRequest(detail = {}) {
  window.dispatchEvent(new CustomEvent("carrot:render-request", { detail }));
}

function requestSsikssikVisionRender(detail = {}) {
  emitSsikssikRenderRequest({ force: true, overlayDirty: true, hudDirty: true, ...detail });
}
window.requestSsikssikVisionRender = requestSsikssikVisionRender;

function emitSsikssikVisionChange(active) {
  window.dispatchEvent(new CustomEvent("carrot:visionchange", { detail: { active: Boolean(active) } }));
}
window.emitSsikssikVisionChange = emitSsikssikVisionChange;

function getLiveRuntimeDataSignature(payload) {
  try {
    return JSON.stringify({
      meta: payload?.meta || {},
      runtime: payload?.runtime || { params: {} },
      services: payload?.services || {},
    });
  } catch {
    return "";
  }
}

async function fetchLiveRuntimeState(force = false) {
  if (LIVE_RUNTIME_FETCH_IN_FLIGHT) return LIVE_RUNTIME_FETCH_IN_FLIGHT;

  LIVE_RUNTIME_FETCH_IN_FLIGHT = (async () => {
    let shouldNotifyRender = Boolean(force);
    try {
      const suffix = force ? "?force=1" : "";
      const response = await fetch(`/api/live_runtime${suffix}`, { cache: "no-store" });
      const payload = await response.json();
      if (!payload?.ok) throw new Error(payload?.error || "live_runtime failed");

      const wasOk = SSIKSSIK_LIVE_RUNTIME_STATE.ok;
      const nextDataSignature = getLiveRuntimeDataSignature(payload);
      const dataChanged = nextDataSignature !== SSIKSSIK_LIVE_RUNTIME_STATE.dataSignature;

      SSIKSSIK_LIVE_RUNTIME_STATE.ok = true;
      if (dataChanged) {
        SSIKSSIK_LIVE_RUNTIME_STATE.meta = payload.meta || {};
        SSIKSSIK_LIVE_RUNTIME_STATE.runtime = payload.runtime || { params: {} };
        SSIKSSIK_LIVE_RUNTIME_STATE.services = payload.services || {};
        SSIKSSIK_LIVE_RUNTIME_STATE.dataSignature = nextDataSignature;
      }
      SSIKSSIK_LIVE_RUNTIME_STATE.snapshotAgeMs = Number.isFinite(Number(payload.snapshotAgeMs)) ? Number(payload.snapshotAgeMs) : null;
      SSIKSSIK_LIVE_RUNTIME_STATE.fetchedAtMs = Date.now();
      window.SsikssikLiveRuntimeState = SSIKSSIK_LIVE_RUNTIME_STATE;
      try {
        const liveSnapshot = window.SsikssikDriveLiveStateProvider?.noteLiveRuntimeReceived?.();
        const receivedAt = Number(liveSnapshot?.receivedAtMonotonic?.liveRuntime);
        SSIKSSIK_LIVE_RUNTIME_STATE.receivedAtMonotonicMs = Number.isFinite(receivedAt) ? receivedAt : null;
      } catch (error) {
        console.warn("[live runtime] provider receipt rejected", error);
      }
      const serverState = summarizeLiveRuntimeState(payload);
      setHomeServerState(serverState.summary, serverState.detail, serverState.tone);
      shouldNotifyRender = shouldNotifyRender || dataChanged || !wasOk;
	    } catch (_error) {
      const wasOk = SSIKSSIK_LIVE_RUNTIME_STATE.ok;
      SSIKSSIK_LIVE_RUNTIME_STATE.ok = false;
      SSIKSSIK_LIVE_RUNTIME_STATE.fetchedAtMs = Date.now();
      window.SsikssikLiveRuntimeState = SSIKSSIK_LIVE_RUNTIME_STATE;
      try {
        const liveSnapshot = window.SsikssikDriveLiveStateProvider?.noteLiveRuntimeReceived?.({ received: false });
        const receivedAt = Number(liveSnapshot?.receivedAtMonotonic?.liveRuntime);
        SSIKSSIK_LIVE_RUNTIME_STATE.receivedAtMonotonicMs = Number.isFinite(receivedAt) ? receivedAt : null;
      } catch (error) {
        console.warn("[live runtime] provider failure state rejected", error);
      }
	      const serverState = summarizeLiveRuntimeState(null, _error?.message || "");
	      setHomeServerState(serverState.summary, serverState.detail, serverState.tone);
      shouldNotifyRender = shouldNotifyRender || wasOk;
	    } finally {
      if (shouldNotifyRender) {
        _hudMarkDirty();
        emitSsikssikRenderRequest({ force: false, overlayDirty: true, hudDirty: true });
      }
      if (typeof syncSsikssikRealtimeLifecycle === "function") {
        syncSsikssikRealtimeLifecycle(false);
      }
	      LIVE_RUNTIME_FETCH_IN_FLIGHT = null;
	    }
  })();

  return LIVE_RUNTIME_FETCH_IN_FLIGHT;
}

function getLiveRuntimePollMs() {
  if (!isSsikssikPageVisible()) return 15000;
  return 5000;
}

function scheduleLiveRuntimeStateFetch(ms = getLiveRuntimePollMs()) {
  if (!LIVE_RUNTIME_POLL_ACTIVE) return;
  if (LIVE_RUNTIME_FETCH_T) clearTimeout(LIVE_RUNTIME_FETCH_T);
  LIVE_RUNTIME_FETCH_T = setTimeout(async () => {
    LIVE_RUNTIME_FETCH_T = null;
    if (!LIVE_RUNTIME_POLL_ACTIVE) return;
    await fetchLiveRuntimeState(false).catch(() => {});
    scheduleLiveRuntimeStateFetch(getLiveRuntimePollMs());
  }, ms);
}

function stopLiveRuntimeStateFetch() {
  LIVE_RUNTIME_POLL_ACTIVE = false;
  if (LIVE_RUNTIME_FETCH_T) {
    clearTimeout(LIVE_RUNTIME_FETCH_T);
    LIVE_RUNTIME_FETCH_T = null;
  }
}

function startLiveRuntimeStateFetch(force = false, ms = getLiveRuntimePollMs()) {
  LIVE_RUNTIME_POLL_ACTIVE = true;
  if (force) fetchLiveRuntimeState(true).catch(() => {});
  scheduleLiveRuntimeStateFetch(ms);
}

async function fetchSsikssikVisionTestState() {
  if (SSIKSSIK_VISION_TEST_FETCH_IN_FLIGHT) return SSIKSSIK_VISION_TEST_FETCH_IN_FLIGHT;

  SSIKSSIK_VISION_TEST_FETCH_IN_FLIGHT = (async () => {
    const wasActive = SSIKSSIK_VISION_TEST_STATE.active;
    let runtimeChanged = false;
    try {
      const response = await fetch("/api/vision_test/status", { cache: "no-store" });
      const payload = await response.json();
      if (!payload?.ok) throw new Error(payload?.error || "vision_test status failed");
      SSIKSSIK_VISION_TEST_STATE.active = payload.status === "running" && payload.runner_alive === true;
      SSIKSSIK_VISION_TEST_STATE.status = String(payload.status || "stopped");
      SSIKSSIK_VISION_TEST_STATE.runnerAlive = payload.runner_alive === true;
      SSIKSSIK_VISION_TEST_STATE.children = payload.children && typeof payload.children === "object" ? payload.children : {};
      SSIKSSIK_VISION_TEST_STATE.vipcStreams = Array.isArray(payload.vipc_streams) ? payload.vipc_streams : [];
      SSIKSSIK_VISION_TEST_STATE.portOpen = payload.webrtcd_port_open === true;
      SSIKSSIK_VISION_TEST_STATE.error = String(payload.error || "");
      SSIKSSIK_VISION_TEST_STATE.fetchedAtMs = Date.now();
      const device = payload.device && typeof payload.device === "object" ? payload.device : {};
      runtimeChanged = updateSsikssikDeviceRuntimeState({
        carrotVisionEnabled: device.carrot_vision_enabled,
        isOffroad: device.is_offroad,
        isOnroad: device.is_onroad,
      });
      window.SsikssikVisionTestState = SSIKSSIK_VISION_TEST_STATE;
    } catch {
      SSIKSSIK_VISION_TEST_STATE.active = false;
      SSIKSSIK_VISION_TEST_STATE.status = "unavailable";
      SSIKSSIK_VISION_TEST_STATE.runnerAlive = false;
      SSIKSSIK_VISION_TEST_STATE.children = {};
      SSIKSSIK_VISION_TEST_STATE.vipcStreams = [];
      SSIKSSIK_VISION_TEST_STATE.portOpen = false;
      SSIKSSIK_VISION_TEST_STATE.fetchedAtMs = Date.now();
    } finally {
      SSIKSSIK_VISION_TEST_FETCH_IN_FLIGHT = null;
    }

    const environmentChanged = syncSsikssikVisionEnvironmentState("vision test status");
    const visionActivated = activateSsikssikVisionForRunningTest();
    if (environmentChanged) {
      requestSsikssikVisionRender({ reason: "vision test status" });
    }
    if (wasActive !== SSIKSSIK_VISION_TEST_STATE.active || runtimeChanged || visionActivated) {
      window.dispatchEvent(new CustomEvent("carrot:visiontestchange", {
        detail: { ...SSIKSSIK_VISION_TEST_STATE },
      }));
      syncSsikssikVisionAvailability().catch(() => {});
      syncSsikssikRealtimeLifecycle(true);
    }
    return SSIKSSIK_VISION_TEST_STATE;
  })();

  return SSIKSSIK_VISION_TEST_FETCH_IN_FLIGHT;
}

function scheduleSsikssikVisionTestStateFetch(ms = 1500) {
  if (SSIKSSIK_VISION_TEST_FETCH_T) clearTimeout(SSIKSSIK_VISION_TEST_FETCH_T);
  SSIKSSIK_VISION_TEST_FETCH_T = setTimeout(async () => {
    SSIKSSIK_VISION_TEST_FETCH_T = null;
    await fetchSsikssikVisionTestState().catch(() => {});
    scheduleSsikssikVisionTestStateFetch(document.hidden ? 4000 : 1500);
  }, ms);
}

function startSsikssikVisionTestStateFetch() {
  fetchSsikssikVisionTestState().catch(() => {});
  scheduleSsikssikVisionTestStateFetch(1500);
}

setSsikssikVisionAvailable(false, {
  disabledMessage: getUIText("vision_unavailable_hint", "Enable ssikssik Vision in settings."),
  reason: "init",
  updateRtcStatus: false,
  render: false,
});
let carrotVisionBadgeHintTimer = null;

function showSsikssikVisionBadgeHint(el) {
  if (!el) return;
  el.classList.add("is-tooltip-visible");
  if (carrotVisionBadgeHintTimer) clearTimeout(carrotVisionBadgeHintTimer);
  carrotVisionBadgeHintTimer = window.setTimeout(() => {
    el.classList.remove("is-tooltip-visible");
    if (document.activeElement === el) el.blur();
    carrotVisionBadgeHintTimer = null;
  }, 1400);
}

async function fetchSsikssikDeviceRuntimeState() {
  const r = await fetch("/api/params_bulk?names=SsikssikVisionEnabled,ClusterHud,IsOffroad,IsOnroad", { cache: "no-store" });
  const j = await r.json().catch(() => ({}));
  if (!r.ok || !j.ok) throw new Error(j.error || `HTTP ${r.status}`);
  const changed = updateSsikssikDeviceRuntimeState({
    carrotVisionEnabled: j.values?.SsikssikVisionEnabled,
    clusterHud: j.values?.ClusterHud,
    isOffroad: j.values?.IsOffroad,
    isOnroad: j.values?.IsOnroad,
  });
  syncSsikssikVisionEnvironmentState("device runtime");
  return { ...SSIKSSIK_DEVICE_RUNTIME_STATE, changed };
}

function updateSsikssikVisionAvailabilityUi(available, message = window.SSIKSSIK_VISION_DISABLED_MESSAGE) {
  const nextAvailable = Boolean(available);
  const wasActive = isSsikssikVisionActive();
  const button = document.getElementById("btnStartVision");
  const messageEl = document.getElementById("visionDisabledMessage");
  const defaultUnavailableHint = getUIText("vision_unavailable_hint", "Enable ssikssik Vision in settings.");
  const disabledMessage = nextAvailable ? "" : (message || defaultUnavailableHint);
  const unavailableHint = disabledMessage || defaultUnavailableHint;
  setSsikssikVisionAvailable(nextAvailable, {
    disabledMessage,
    reason: "availability ui",
    updateRtcStatus: false,
  });
  if (button) {
    button.disabled = !nextAvailable;
    button.setAttribute("aria-disabled", nextAvailable ? "false" : "true");
    button.title = nextAvailable ? "" : unavailableHint;
  }
  if (messageEl) {
    messageEl.hidden = Boolean(nextAvailable);
    messageEl.replaceChildren();
    if (!nextAvailable) {
      const hint = unavailableHint;
      messageEl.textContent = "!";
      messageEl.dataset.tooltip = hint;
      messageEl.title = hint;
      messageEl.setAttribute("aria-label", hint);
      messageEl.setAttribute("role", "button");
      messageEl.tabIndex = 0;
      messageEl.onclick = () => showSsikssikVisionBadgeHint(messageEl);
      messageEl.ontouchstart = () => showSsikssikVisionBadgeHint(messageEl);
      messageEl.onkeydown = (event) => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          showSsikssikVisionBadgeHint(messageEl);
        }
      };
    } else {
      messageEl.classList.remove("is-tooltip-visible");
      messageEl.removeAttribute("data-tooltip");
      messageEl.removeAttribute("title");
      messageEl.removeAttribute("aria-label");
      messageEl.removeAttribute("role");
      messageEl.removeAttribute("tabindex");
      messageEl.onclick = null;
      messageEl.ontouchstart = null;
      messageEl.onkeydown = null;
      if (carrotVisionBadgeHintTimer) {
        clearTimeout(carrotVisionBadgeHintTimer);
        carrotVisionBadgeHintTimer = null;
      }
    }
  }
  if (nextAvailable) {
    if (!isSsikssikVisionActive()) {
      setSsikssikVisionPhase(SSIKSSIK_VISION_PHASE.INACTIVE, {
        reason: "vision available",
        updateRtcStatus: false,
      });
      rtcStatusSet(getUIText("start_vision_hint", "Tap the start button to enable drive vision."));
    }
  } else {
    if (wasActive) {
      syncSsikssikRealtimeLifecycle(true);
    }
    rtcStatusSet(disabledMessage);
  }
}

async function syncSsikssikVisionAvailability() {
  try {
    const runtime = await fetchSsikssikDeviceRuntimeState();
    if (isSsikssikRecordedReplayActive()) return true;
    const available = isSsikssikVisionTestActive() || runtime.carrotVisionEnabled === 1;
    updateSsikssikVisionAvailabilityUi(available);
    if (runtime.changed) syncSsikssikRealtimeLifecycle(true);
    return available;
  } catch (e) {
    if (isSsikssikVisionTestActive()) {
      updateSsikssikVisionAvailabilityUi(true);
      return true;
    }
    updateSsikssikVisionAvailabilityUi(false, getUIText("carrot_vision_enabled_check_failed", "Could not check the ssikssik Vision setting."));
    return false;
  }
}
window.SsikssikVisionSyncAvailability = syncSsikssikVisionAvailability;

function syncSsikssikVisionStartOverlay() {
  const overlay = document.getElementById("visionStartOverlay");
  if (!overlay) return;
  overlay.hidden = isSsikssikVisionActive();
  overlay.style.removeProperty("display");
}

async function stopSsikssikVisionRealtime(reason = "user stop") {
  if (isSsikssikRecordedReplayActive()) {
    await window.SsikssikVisionReplay?.stop?.({ returnToLogs: true, reason });
    return;
  }
  if (!isSsikssikVisionActive()) return;
  console.warn("[vision] stop requested", reason);
  setSsikssikVisionActive(false, {
    phase: SSIKSSIK_VISION_PHASE.INACTIVE,
    reason,
    statusText: getUIText("start_vision_hint", "Tap the start button to enable drive vision."),
    updateRtcStatus: false,
  });
  syncSsikssikRealtimeLifecycle(true);
  await exitSsikssikFullscreen({ quiet: true }).catch(() => {});
  syncSsikssikVisionStartOverlay();
  rtcStatusSet(getUIText("start_vision_hint", "Tap the start button to enable drive vision."));
  requestSsikssikVisionRender({ reason });
}

window.SsikssikVisionStop = stopSsikssikVisionRealtime;

window.SsikssikVisionStart = async function() {
  if (isSsikssikVisionActive()) {
    syncSsikssikVisionStartOverlay();
    return;
  }
  if (!SSIKSSIK_VISION_STATE.available && !(await syncSsikssikVisionAvailability())) {
    if (typeof showAppToast === "function") showAppToast(window.SSIKSSIK_VISION_DISABLED_MESSAGE, { tone: "error" });
    return;
  }
  requestSsikssikVisionDefaultFullscreen({ quiet: false }).catch(() => {});
  window.SsikssikVisionRtc?.prepareOwnershipRetry?.("user start");
  setSsikssikVisionActive(true, {
    phase: SSIKSSIK_VISION_PHASE.STARTING,
    reason: "user start",
  });
  
  syncSsikssikVisionStartOverlay();

  rtcStatusSet(getUIText("connecting", "Connecting..."));
  syncSsikssikRealtimeLifecycle(true);
};

function rtcInitAuto() {
  const btn = document.getElementById("btnStartVision");
  if (btn) btn.onclick = window.SsikssikVisionStart;
  const stopButton = document.getElementById("btnVisionStop");
  let actionBusy = false;
  const runStopAction = async () => {
    if (actionBusy) return;
    actionBusy = true;
    if (stopButton) stopButton.disabled = true;
    try {
      await stopSsikssikVisionRealtime("loading panel stop");
    } finally {
      actionBusy = false;
      if (stopButton) stopButton.disabled = false;
    }
  };
  if (stopButton) stopButton.onclick = runStopAction;
  syncSsikssikVisionStartOverlay();
  syncSsikssikVisionAvailability().catch(() => {});
  rtcBindVideoEvents();
}

window.addEventListener("carrot:paramchange", (ev) => {
  if (!["SsikssikVisionEnabled", "ClusterHud", "IsOffroad", "IsOnroad"].includes(ev?.detail?.name)) return;
  syncSsikssikVisionAvailability().catch(() => {});
});

window.addEventListener("carrot:visionchange", syncSsikssikVisionStartOverlay);
window.addEventListener("carrot:visionstatechange", syncSsikssikVisionStartOverlay);

window.addEventListener("carrot:pagechange", (ev) => {
  if (ev?.detail?.page !== "carrot") return;
  syncSsikssikVisionAvailability().catch(() => {});
});

async function syncServerTimeOnConnect() {
  try {
    const timezone = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
    const body = {
      epoch_ms: Date.now(),
      client_iso: new Date().toISOString(),
      timezone,
      debug: true, // server side debug print enabled
    };

    console.log("[time_sync] request", body);
    const r = await fetch("/api/time_sync", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const j = await r.json().catch(() => ({}));
    console.log("[time_sync] response", j);
    return j;
  } catch (e) {
    console.log("[time_sync] failed", e);
    return { ok: false, error: String(e) };
  }
}

async function startAll() {
  if (typeof syncWebLanguageFromDeviceDefault === "function") {
    await syncWebLanguageFromDeviceDefault();
  }
  renderUIText();
  if (typeof window.bootstrapWebStartPage === "function") {
    window.bootstrapWebStartPage("realtime");
  }
  console.log("[time_sync] syncing server time on page load");
  syncServerTimeOnConnect().catch(() => {});
  rtcInitAuto();
  bindSsikssikNaviFullscreenOnTap();
  startSsikssikVisionTestStateFetch();

  _hudMarkDirty();
  syncSsikssikRealtimeLifecycle(false);
}

let _ssikssikHudRealtimeActive = false;
let _ssikssikDriveDataRealtimeActive = false;
let _ssikssikDriveDataActivitySignature = "0|0";
let _ssikssikVisionRealtimeActive = false;
let _ssikssikVisionRealtimeBlockReason = "";
let _ssikssikVisionLifecycleController = null;
let _ssikssikVisionNetworkRecoveryController = null;

function recordSsikssikVisionLifecycleEvent(event, detail = {}) {
  try {
    window.dispatchEvent(new CustomEvent("carrot:visionlifecycle", { detail: { event, ...detail, ts: Date.now() } }));
  } catch (_) {}
}

function canReuseSsikssikVisionConnection() {
  try {
    return Boolean(window.SsikssikVisionRtc?.canResumeWithoutReconnect?.());
  } catch {
    return false;
  }
}

function getSsikssikVisionLifecyclePageState() {
  const page = window.DriveVisionSessionPolicy?.page;
  if (!page) return "hidden";
  return isSsikssikPageVisible() ? page.VISIBLE : page.HIDDEN;
}

function presentSsikssikVisionWaitingState(blockReason = getSsikssikVisionRealtimeBlockReason()) {
  if (!blockReason || blockReason === "recorded-replay") return;
  setSsikssikVisionPhase(SSIKSSIK_VISION_PHASE.STARTING, {
    reason: blockReason,
    statusText: getSsikssikVisionRuntimeWaitStatus(blockReason),
    detailText: getSsikssikVisionRuntimeWaitDetail(blockReason),
    updateRtcStatus: false,
  });
}

function presentSsikssikVisionInactiveState(reason = "vision lifecycle idle") {
  setSsikssikVisionPhase(SSIKSSIK_VISION_STATE.available ? SSIKSSIK_VISION_PHASE.INACTIVE : SSIKSSIK_VISION_PHASE.UNAVAILABLE, {
    reason,
    updateRtcStatus: false,
    render: false,
  });
}

async function stopSsikssikVisionLifecycleResources(context, stopped = false) {
  const reason = context?.detail?.reason || (stopped ? "vision lifecycle stopped" : "vision lifecycle suspended");
  recordSsikssikVisionLifecycleEvent(stopped ? "lifecycle_stop_start" : "lifecycle_suspend_start", {
    reason,
    revision: context?.revision ?? null,
  });
  rtcExitPictureInPicture();
  if (!stopped && isSsikssikVisionActive()) rtcCaptureVideoHoldFrame();
  stopSsikssikVisionHealthWatch();
  stopRtcPerfPolling();
  rtcCancelRetry();
  rtcCancelRecovery();
  rtcDisarmTrackTimeout();
  rtcDisarmFirstFrameTimeout();
  rtcCancelResumeCheck();
  await rawOverlayDisconnectAll().catch(() => {});
  await rtcDisconnect({ keepVideo: !stopped }).catch(() => {});

  const state = _ssikssikVisionLifecycleController?.snapshot?.() || context?.state;
  const networkUnreachable = state?.network === window.DriveVisionSessionPolicy?.network?.UNREACHABLE;
  if (state?.requested && state?.page === window.DriveVisionSessionPolicy?.page?.VISIBLE
      && (!state?.sourceAvailable || networkUnreachable)) {
    presentSsikssikVisionWaitingState(
      !state?.sourceAvailable ? _ssikssikVisionRealtimeBlockReason : "server-check",
    );
  } else if (stopped || !state?.requested) {
    presentSsikssikVisionInactiveState(reason);
  }
  requestSsikssikVisionRender({ reason });
  recordSsikssikVisionLifecycleEvent(stopped ? "lifecycle_stop_complete" : "lifecycle_suspend_complete", {
    reason,
    revision: context?.revision ?? null,
  });
}

async function ensureSsikssikVisionRunning(context = {}) {
  const state = _ssikssikVisionLifecycleController?.snapshot?.() || context.state;
  if (state?.desired !== window.DriveVisionSessionPolicy?.desired?.RUNNING || !shouldRunSsikssikVisionRealtime()) return;

  const reason = context.detail?.reason || "vision lifecycle running";
  recordSsikssikVisionLifecycleEvent("lifecycle_running_start", {
    reason,
    freshSession: Boolean(context.detail?.freshSession),
    revision: context.revision ?? null,
  });
  _ssikssikVisionRealtimeActive = true;
  window.SsikssikVisionRtc?.prepareOwnershipRetry?.(reason);
  startSsikssikVisionHealthWatch();
  startRtcPerfPolling(true);

  if (canReuseSsikssikVisionConnection() && !context.detail?.freshSession) {
    rtcScheduleResumeIfConnected(reason);
    requestSsikssikVisionRender({ reason });
    recordSsikssikVisionLifecycleEvent("lifecycle_running_reused", { reason });
    return;
  }

  setSsikssikVisionPhase(SSIKSSIK_VISION_PHASE.STARTING, {
    reason,
    updateRtcStatus: false,
  });
  rtcCancelRetry();
  rtcCancelRecovery();
  rtcDisarmTrackTimeout();
  rtcDisarmFirstFrameTimeout();
  rtcResetFailCount();

  if (context.detail?.freshSession) {
    stopSsikssikVisionHealthWatch();
    await rawOverlayDisconnectAll().catch(() => {});
    await rtcDisconnect({ keepVideo: true }).catch(() => {});
    if (_ssikssikVisionLifecycleController?.snapshot?.().desired !== window.DriveVisionSessionPolicy?.desired?.RUNNING) return;
    startSsikssikVisionHealthWatch();
  }

  const shouldConnect = typeof window.SsikssikVisionRtc?.shouldConnect === "function"
    ? window.SsikssikVisionRtc.shouldConnect()
    : rtcShouldConnect();
  if (shouldConnect) {
    await rtcConnectOnce({ force: Boolean(context.detail?.freshSession) }).catch(() => {});
  } else {
    rtcScheduleResumeIfConnected(reason);
  }
  requestSsikssikVisionRender({ reason });
  recordSsikssikVisionLifecycleEvent("lifecycle_running_complete", {
    reason,
    revision: context.revision ?? null,
  });
}

function getSsikssikVisionLifecycleController() {
  if (_ssikssikVisionLifecycleController) return _ssikssikVisionLifecycleController;
  const controllerApi = window.DriveVisionLifecycleController;
  const policy = window.DriveVisionSessionPolicy;
  if (!controllerApi?.create || !policy?.effect) {
    throw new Error("ssikssik Vision lifecycle controller is unavailable");
  }

  _ssikssikVisionLifecycleController = controllerApi.create({
    handlers: {
      [policy.effect.ENSURE_RUNNING]: ensureSsikssikVisionRunning,
      [policy.effect.ENSURE_SUSPENDED]: (context) => stopSsikssikVisionLifecycleResources(context, false),
      [policy.effect.ENSURE_STOPPED]: (context) => stopSsikssikVisionLifecycleResources(context, true),
      [policy.effect.SCHEDULE_RECOVERY]: ensureSsikssikVisionRunning,
    },
    onTransition(transition) {
      _ssikssikVisionRealtimeActive = transition.state.desired === policy.desired.RUNNING;
      recordSsikssikVisionLifecycleEvent("lifecycle_transition", {
        input: transition.type,
        desired: transition.state.desired,
        phase: transition.state.phase,
        revision: transition.state.revision,
        reason: transition.detail?.reason || "",
      });
    },
    onEffect(effect) {
      recordSsikssikVisionLifecycleEvent("lifecycle_effect", {
        effect: effect.effect,
        revision: effect.revision,
        reason: effect.detail?.reason || "",
      });
    },
    onError(error, effect) {
      console.error("[vision lifecycle]", effect?.effect || "effect", error);
      recordSsikssikVisionLifecycleEvent("lifecycle_effect_error", {
        effect: effect?.effect || "",
        error: String(error?.message || error || ""),
      });
    },
  });
  window.SsikssikVisionLifecycle = _ssikssikVisionLifecycleController;
  return _ssikssikVisionLifecycleController;
}

async function probeSsikssikVisionServer({ signal } = {}) {
  const target = new URL("/index.html", window.location.href);
  target.searchParams.set("_vision_reachability", String(Date.now()));
  await fetch(target, {
    method: "HEAD",
    cache: "no-store",
    credentials: "same-origin",
    signal,
  });
  // Any HTTP response proves that the current local ssikssik Web origin is
  // reachable. WebRTC negotiation owns service-level HTTP error handling.
  return { ok: true };
}

function presentSsikssikVisionNetworkRecoveryState(status) {
  if (!status?.enabled || !isSsikssikVisionActive() || !isSsikssikPageVisible()) return;
  if (status.reachable === true) {
    rtcStatusSet("server-reachable");
    return;
  }

  const checking = status.state === window.DriveVisionNetworkRecovery?.state?.CHECKING;
  rtcStatusSet(checking ? "server-check" : "server-unreachable");
  setSsikssikVisionPhase(SSIKSSIK_VISION_PHASE.STARTING, {
    reason: checking ? "server reachability check" : "server unreachable backoff",
    statusText: getSsikssikVisionRuntimeWaitStatus("server-check"),
    detailText: getSsikssikVisionRuntimeWaitDetail("server-check"),
    updateRtcStatus: false,
  });
}

function getSsikssikVisionNetworkRecoveryController() {
  if (_ssikssikVisionNetworkRecoveryController) return _ssikssikVisionNetworkRecoveryController;
  const recoveryApi = window.DriveVisionNetworkRecovery;
  const policy = window.DriveVisionSessionPolicy;
  if (!recoveryApi?.create || !policy?.network) {
    throw new Error("ssikssik Vision network recovery controller is unavailable");
  }

  _ssikssikVisionNetworkRecoveryController = recoveryApi.create({
    probe: probeSsikssikVisionServer,
    onState(status, detail) {
      window.SsikssikVisionNetworkRecoveryState = status;
      recordSsikssikVisionLifecycleEvent("network_recovery_state", {
        state: status.state,
        reachable: status.reachable,
        failureCount: status.failureCount,
        originClassification: status.originClassification,
        reason: detail?.reason || status.lastReason || "",
      });

      if (status.enabled && status.reachable !== null) {
        getSsikssikVisionLifecycleController().updateInputs({
          network: status.reachable ? policy.network.REACHABLE : policy.network.UNREACHABLE,
        }, {
          reason: status.reachable ? "server probe reachable" : "server probe unreachable",
        });
      }
      presentSsikssikVisionNetworkRecoveryState(status);
    },
  });
  window.SsikssikVisionNetworkRecovery = _ssikssikVisionNetworkRecoveryController;
  window.SsikssikVisionNetworkRecoveryState = _ssikssikVisionNetworkRecoveryController.snapshot();
  return _ssikssikVisionNetworkRecoveryController;
}

function syncSsikssikVisionLifecycleInputs(options = {}) {
  const controller = getSsikssikVisionLifecycleController();
  const policy = window.DriveVisionSessionPolicy;
  const blockReason = getSsikssikVisionRealtimeBlockReason();
  const sourceAvailable = !blockReason;
  const requested = Boolean(isSsikssikVisionActive() && isSsikssikVisionContentRuntimeWanted());
  const page = options.skipPage ? controller.snapshot().page : getSsikssikVisionLifecyclePageState();
  const networkEnabled = requested && sourceAvailable && page === policy.page.VISIBLE;
  const networkRecovery = getSsikssikVisionNetworkRecoveryController();
  networkRecovery.setEnabled(networkEnabled, {
    reason: networkEnabled ? "vision server reachability required" : "vision network recovery idle",
    force: networkEnabled && Boolean(options.forceFetch),
  });
  const networkStatus = networkRecovery.snapshot();
  const inputs = {
    requested,
    sourceAvailable,
  };
  if (!options.skipPage) inputs.page = page;
  if (networkEnabled) {
    inputs.network = networkStatus.reachable === true
      ? policy.network.REACHABLE
      : policy.network.UNREACHABLE;
  }
  const state = controller.updateInputs(inputs, {
    reason: options.reason || "vision lifecycle sync",
    restored: Boolean(options.restored),
    freshSession: Boolean(options.freshSession),
    forceFetch: Boolean(options.forceFetch),
  });

  _ssikssikVisionRealtimeActive = state.desired === window.DriveVisionSessionPolicy.desired.RUNNING;
  _ssikssikVisionRealtimeBlockReason = blockReason;
  if (state.requested && state.page === policy.page.VISIBLE
      && (!sourceAvailable || state.network === policy.network.UNREACHABLE)) {
    presentSsikssikVisionWaitingState(!sourceAvailable ? blockReason : "server-check");
  }
  return state;
}

function syncSsikssikRealtimeLifecycle(forceFetch = false, options = {}) {
  const nextHudActive = shouldRunSsikssikHudRealtime();
  const nextDriveDataActive = shouldRunSsikssikDriveDataRealtime();
  const nextDriveDataActivitySignature = [
    isSsikssikDriveDataRequested("hud") ? 1 : 0,
    isSsikssikDriveDataRequested("overlay") ? 1 : 0,
    isSsikssikDriveDataRequested("tracks") ? 1 : 0,
    isSsikssikDriveDataRequested("ar") ? 1 : 0,
  ].join("|");

  const hudLifecycleChanged = nextHudActive !== _ssikssikHudRealtimeActive;
  const dataLifecycleChanged = nextDriveDataActive !== _ssikssikDriveDataRealtimeActive
    || nextDriveDataActivitySignature !== _ssikssikDriveDataActivitySignature;

  _ssikssikHudRealtimeActive = nextHudActive;
  _ssikssikDriveDataRealtimeActive = nextDriveDataActive;
  _ssikssikDriveDataActivitySignature = nextDriveDataActivitySignature;

  if (hudLifecycleChanged || dataLifecycleChanged || forceFetch) {
    if (nextDriveDataActive) {
      console.log("[perf] carrot drive data realtime -> active");
      rawHudConnectAll();
      startLiveRuntimeStateFetch(forceFetch, 100);
      if (nextHudActive) _hudMarkDirty();
      else _hudStopRenderLoop();
    } else {
      console.log("[perf] carrot drive data realtime -> idle");
      _hudStopRenderLoop();
      stopLiveRuntimeStateFetch();
      rawHudDisconnectAll();
    }
  } else if (nextHudActive) {
    _hudScheduleRender();
  }

  const previousVisionActive = _ssikssikVisionRealtimeActive;
  const previousBlockReason = _ssikssikVisionRealtimeBlockReason;
  const lifecycleState = syncSsikssikVisionLifecycleInputs({
    forceFetch,
    skipPage: Boolean(options.skipVisionPage),
    reason: forceFetch ? "vision lifecycle refresh" : "vision lifecycle sync",
  });
  const visionLifecycleChanged = previousVisionActive !== _ssikssikVisionRealtimeActive
    || previousBlockReason !== _ssikssikVisionRealtimeBlockReason;

  if (hudLifecycleChanged || dataLifecycleChanged || visionLifecycleChanged || forceFetch) {
    recordSsikssikVisionLifecycleEvent("vision_lifecycle_synced", {
      desired: lifecycleState.desired,
      blockReason: _ssikssikVisionRealtimeBlockReason,
      forceFetch: Boolean(forceFetch),
      page: document.body?.dataset?.page || "",
    });
    emitSsikssikRenderRequest({ force: true, overlayDirty: true, hudDirty: true });
  }
}

document.addEventListener("visibilitychange", () => {
  const policy = window.DriveVisionSessionPolicy;
  getSsikssikVisionLifecycleController().dispatch(
    document.hidden ? policy.event.PAGE_HIDDEN : policy.event.PAGE_VISIBLE,
    {
      reason: document.hidden ? "visibility hidden" : "visibility visible",
      visibility: document.visibilityState,
    },
  );
  recordSsikssikVisionLifecycleEvent("visibility_input", {
    visibility: document.visibilityState,
  });
  syncSsikssikRealtimeLifecycle(false, { skipVisionPage: true });
});

window.addEventListener("offline", () => {
  getSsikssikVisionNetworkRecoveryController().noteBrowserHint(false, "browser offline hint");
  recordSsikssikVisionLifecycleEvent("network_input", {
    state: "offline",
  });
});

window.addEventListener("online", () => {
  getSsikssikVisionNetworkRecoveryController().noteBrowserHint(true, "browser online hint");
  recordSsikssikVisionLifecycleEvent("network_input", {
    state: "online",
  });
});

function handleSsikssikVisionPageSuspend(eventName, detail = {}) {
  const policy = window.DriveVisionSessionPolicy;
  getSsikssikVisionLifecycleController().dispatch(
    detail.persisted ? policy.event.PAGE_FROZEN : policy.event.PAGE_HIDDEN,
    {
      ...detail,
      reason: eventName,
      freshSession: Boolean(detail.persisted),
    },
  );
  recordSsikssikVisionLifecycleEvent("page_suspend_input", { eventName, ...detail });
  syncSsikssikRealtimeLifecycle(false, { skipVisionPage: true });
}

function handleSsikssikVisionPageResume(eventName, detail = {}) {
  const policy = window.DriveVisionSessionPolicy;
  getSsikssikVisionLifecycleController().dispatch(
    detail.persisted ? policy.event.PAGE_RESTORED : policy.event.PAGE_VISIBLE,
    {
      ...detail,
      reason: eventName,
      freshSession: Boolean(detail.persisted),
    },
  );
  recordSsikssikVisionLifecycleEvent("page_resume_input", { eventName, ...detail });
  if (isSsikssikPageActive() && isSsikssikVisionActive()) {
    syncSsikssikVisionAvailability().catch(() => {});
    fetchLiveRuntimeState(true).catch(() => {});
  }
  syncSsikssikRealtimeLifecycle(true, { skipVisionPage: true });
}

window.addEventListener("pagehide", (event) => {
  handleSsikssikVisionPageSuspend("pagehide", { persisted: Boolean(event?.persisted) });
});
window.addEventListener("pageshow", (event) => {
  handleSsikssikVisionPageResume("pageshow", { persisted: Boolean(event?.persisted) });
});
window.addEventListener("focus", () => {
  if (!document.hidden) {
    getSsikssikVisionLifecycleController().dispatch(
      window.DriveVisionSessionPolicy.event.WINDOW_FOCUS,
      { reason: "window focus" },
    );
  }
  syncSsikssikRealtimeLifecycle(false);
  getSsikssikVisionNetworkRecoveryController().requestCheck("window focus");
});
window.addEventListener("blur", () => {
  recordSsikssikVisionLifecycleEvent("window_blur_input", {
    page: document.body?.dataset?.page || "",
    visionActive: Boolean(isSsikssikVisionActive()),
  });
});
document.addEventListener("freeze", () => {
  handleSsikssikVisionPageSuspend("page_freeze", { persisted: true });
});
document.addEventListener("resume", () => {
  handleSsikssikVisionPageResume("page_resume", { persisted: true });
});

window.addEventListener("carrot:pagechange", (event) => {
  const page = event?.detail?.page || "";
  recordSsikssikVisionLifecycleEvent("page_change_input", {
    page,
    visionActive: Boolean(isSsikssikVisionActive()),
  });
  syncSsikssikRealtimeLifecycle(true);
});

// Staged overlay gate, driven by vision phase:
//   - Expand the shared compact WS to overlay fields only once the camera video
//     has produced its first renderable frame
//     (phase === "ready"). Until then the WebRTC first-frame/keyframe owns the
//     link + viewer CPU, so first-frame-waiting resolves fast.
//   - When phase leaves "ready" for an active (re)connection state, contract the
//     compact WS to HUD fields so the reconnect's keyframe gets a clean window. With
//     the tolerant freeze watchdog, transient stalls hold at phase "ready"
//     (no churn here); only genuine reconnects leave "ready", which is exactly
//     when we want the link freed.
// The _overlayStaged flag is REQUIRED: connectOverlay()/disconnectOverlay()
// themselves publish a (non-silent) vision state change, so acting on every
// event without an edge guard would re-enter this listener infinitely.
let _overlayStaged = false;
window.addEventListener("carrot:visionstatechange", (event) => {
  const state = event?.detail?.state || window.SsikssikVisionState;
  if (!state || !state.active) {
    _overlayStaged = false;
    return;
  }
  const isReady = state.controlState === SSIKSSIK_VISION_CONTROL.LIVE
    && !isSsikssikVisionTestActive()
    && !isSsikssikRecordedReplayActive();
  if (isReady && !_overlayStaged) {
    _overlayStaged = true;
    window.SsikssikVisionRaw?.connectOverlay?.();
  } else if (!isReady && _overlayStaged) {
    _overlayStaged = false;
    window.SsikssikVisionRaw?.disconnectOverlay?.();
  }
});

window.addEventListener("carrot:visiontestchange", () => {
  if (!isSsikssikVisionTestActive()) return;
  _overlayStaged = false;
  window.SsikssikVisionRaw?.disconnectOverlay?.();
});



if (document.readyState === "loading") {
  window.addEventListener("DOMContentLoaded", startAll);
} else {
  startAll();
}
