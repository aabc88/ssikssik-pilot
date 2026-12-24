"use strict";

function element(tag, className = "", text = "") {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== "") node.textContent = String(text);
  return node;
}

const SEGMENT_STATUS_STATES = new Set(["reading", "recent"]);

export function createLogsSegmentStatusTag(state, labels = {}) {
  const normalizedState = String(state || "").trim().toLowerCase();
  if (!SEGMENT_STATUS_STATES.has(normalizedState)) return null;

  const tag = element(
    "span",
    "dashcam-player-status-tag",
    normalizedState === "reading" ? labels.reading : labels.recent,
  );
  tag.dataset.state = normalizedState;
  return tag;
}

export function createLogsPlayerDialog() {
  const dialog = element("div", "dashcam-player-dialog");
  const layout = element("div", "dashcam-player-layout");
  const frame = element("div", "dashcam-player-frame");
  dialog.setAttribute("role", "dialog");
  dialog.setAttribute("aria-modal", "true");
  layout.append(frame);
  dialog.append(layout);
  return Object.freeze({ dialog, frame });
}
