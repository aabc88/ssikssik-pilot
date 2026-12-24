"use strict";

export const DASHCAM_SEGMENT_READ_STATE = Object.freeze({
  READING: "reading",
  RECENT: "recent",
});

function normalizeSegment(value) {
  return String(value || "").trim();
}

export function dashcamSegmentReadState(state, segment) {
  const target = normalizeSegment(segment);
  if (!target) return "";
  if (target === state?.activeSegment) return DASHCAM_SEGMENT_READ_STATE.READING;
  if (target === state?.previousSegment) return DASHCAM_SEGMENT_READ_STATE.RECENT;
  return "";
}

export function createDashcamReadStateStore(initialState = {}) {
  let activeSegment = normalizeSegment(initialState.activeSegment);
  let previousSegment = normalizeSegment(initialState.previousSegment);
  const listeners = new Set();
  if (previousSegment === activeSegment) previousSegment = "";

  const snapshot = () => Object.freeze({ activeSegment, previousSegment });
  const result = (changed) => Object.freeze({ changed, state: snapshot() });
  const notify = () => {
    const state = snapshot();
    listeners.forEach((listener) => listener(state));
  };
  const select = (segment) => {
    const target = normalizeSegment(segment);
    if (!target || target === activeSegment) return result(false);
    if (activeSegment) previousSegment = activeSegment;
    else if (previousSegment === target) previousSegment = "";
    activeSegment = target;
    notify();
    return result(true);
  };
  const restoreRecent = (segment) => {
    const target = normalizeSegment(segment);
    if (!target || target === activeSegment || target === previousSegment) return result(false);
    previousSegment = target;
    notify();
    return result(true);
  };
  const finish = () => {
    if (!activeSegment) return result(false);
    previousSegment = activeSegment;
    activeSegment = "";
    notify();
    return result(true);
  };
  const statusFor = (segment) => dashcamSegmentReadState(
    { activeSegment, previousSegment },
    segment,
  );
  const subscribe = (listener) => {
    if (typeof listener !== "function") return () => {};
    listeners.add(listener);
    return () => listeners.delete(listener);
  };

  return Object.freeze({
    finish,
    restoreRecent,
    select,
    snapshot,
    statusFor,
    subscribe,
  });
}

export const dashcamReadStateStore = createDashcamReadStateStore();
