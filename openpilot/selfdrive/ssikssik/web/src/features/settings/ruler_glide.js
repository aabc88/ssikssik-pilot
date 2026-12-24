/**
 * Momentum for the value sheet's ruler (user request 2026-12-24: "let go of a fast swipe and it should keep some of
 * that speed"). Positions are in the setting's own units, times in milliseconds.
 *
 * A quick release keeps rolling at the finger's speed and slows to a stop exactly on a step; a slow or held release
 * only settles onto the nearest step. Everything here is arithmetic: the sheet draws the frames and writes the value.
 */

const SAMPLE_WINDOW_MS = 90;     // the speed is taken over the last moves only
const HELD_MS = 70;              // no move for this long before letting go: the finger was resting, so no roll
const MIN_SPEED_PX = 0.22;       // px/ms, below this the release only settles
const MAX_SPEED_PX = 4;          // px/ms
const SETTLE_MS = 140;

// Finger speed at release in px/ms (positive = to the right). samples: [{ t, x }], oldest first.
export function releaseSpeed(samples, now) {
  if (!Array.isArray(samples) || samples.length < 2) return 0;
  const last = samples[samples.length - 1];
  if (!(now - last.t <= HELD_MS)) return 0;
  const recent = samples.filter((sample) => last.t - sample.t <= SAMPLE_WINDOW_MS);
  const first = recent[0];
  const elapsed = last.t - first.t;
  if (!(elapsed > 0)) return 0;
  const speed = (last.x - first.x) / elapsed;
  return Math.max(-MAX_SPEED_PX, Math.min(MAX_SPEED_PX, speed));
}

function snap(position, start, step) {
  return Number((start + Math.round((position - start) / step) * step).toFixed(6));
}

function clamp(value, min, max) {
  let next = value;
  if (Number.isFinite(min)) next = Math.max(min, next);
  if (Number.isFinite(max)) next = Math.min(max, next);
  return next;
}

// While the finger is down: the position to draw (it follows the finger) and the step under the needle.
export function rulerDragAt({ from, start, step, min, max }) {
  const position = clamp(from, min, max);
  return { position, value: clamp(snap(position, start, step), min, max) };
}

/**
 * from: where the ruler is now; start + step: the grid it may stop on; speedPx: releaseSpeed() of the finger;
 * pxPerStep: the ruler's scale. Dragging to the right lowers the value, so the roll goes against the finger's sign.
 */
export function planRulerGlide({ from, start, step, speedPx = 0, pxPerStep, min, max, reducedMotion = false }) {
  const speed = Math.abs(speedPx);
  const rolls = !reducedMotion && speed >= MIN_SPEED_PX;
  // Quartic ease-out: starts at the finger's speed (distance * 4 / duration) and has no long crawl at the end.
  const duration = reducedMotion ? 0 : (rolls ? 500 + 350 * Math.min(speed, 2.5) : SETTLE_MS);
  const travel = rolls ? (-Math.sign(speedPx) * speed * duration / 4 / pxPerStep) * step : 0;
  const target = snap(from + travel, start, step);
  return Object.freeze({ from, target, duration, rolls, start, step, min, max });
}

// Where the ruler is `elapsed` ms after the release: the position to draw, the value under the needle, and whether
// the roll is over (it stops early at either end of the range).
export function rulerGlideAt(plan, elapsed) {
  const progress = plan.duration > 0 ? Math.min(1, Math.max(0, elapsed / plan.duration)) : 1;
  const free = plan.from + (plan.target - plan.from) * (1 - (1 - progress) ** 4);
  const position = clamp(free, plan.min, plan.max);
  const { value } = rulerDragAt({ ...plan, from: position });
  return { position, value, done: progress >= 1 || position !== free };
}
