"use strict";

import { buildDrive } from "./drive_timeline.js";

// Keeps the drives' timelines (/api/dashcam/timeline). The comma reads the logs of a drive only after it is asked, a few
// at a time, so an answer may be incomplete: whoever watches a drive gets every fuller answer until it is complete.
// One request at a time, the drive asked for last first: the open player comes before the cards behind it.

const POLL_MS = 2000;
const WAIT_MS = 15000;          // while the car is driving the comma does not read logs
const FAIL_MS = 6000;
const FAILED_AGAIN_MS = 30 * 60000;   // a drive with logs that did not read, when it is looked at again
const KEEP_DRIVES = 60;

export function createTimelineFeed({ load, setTimer = (fn, ms) => setTimeout(fn, ms), clearTimer = (id) => clearTimeout(id) }) {
  const drives = new Map();
  const grown = new Set();        // drives that have more segments now than when they were answered
  const watches = [];
  let busy = false;
  let timer = 0;

  const answeredAt = new Map();

  const complete = (route) => {
    const drive = drives.get(route);
    return drive?.pending === 0 && !grown.has(route) && !(drive.failed && Date.now() - answeredAt.get(route) > FAILED_AGAIN_MS);
  };

  function due(now = Date.now()) {
    const open = watches.filter((watch) => !complete(watch.route));
    open.sort((a, b) => b.order - a.order);
    return { next: open.find((watch) => watch.at <= now), later: Math.min(...open.map((watch) => watch.at)) };
  }

  function schedule() {
    clearTimer(timer);
    timer = 0;
    if (busy) return;
    const now = Date.now();
    const { next, later } = due(now);
    if (next) void run(next.route);
    else if (Number.isFinite(later)) timer = setTimer(schedule, Math.max(50, later - now));
  }

  async function run(route) {
    busy = true;
    let wait = FAIL_MS;
    grown.delete(route);
    try {
      const drive = buildDrive(await load(route));
      drives.delete(route);
      drives.set(route, drive);
      answeredAt.set(route, Date.now());
      while (drives.size > KEEP_DRIVES) drives.delete(drives.keys().next().value);
      wait = drive.waiting ? WAIT_MS : POLL_MS;
      watches.filter((watch) => watch.route === route).forEach((watch) => watch.onDrive(drive));
    } catch {
      // the next try may reach the comma again
    } finally {
      busy = false;
      watches.forEach((watch) => { if (watch.route === route) watch.at = Date.now() + wait; });
      schedule();
    }
  }

  let order = 0;
  return {
    get: (route) => drives.get(route) || null,
    // Calls onDrive now if the drive is known, and again with every fuller answer. Returns what stops it.
    watch(route, onDrive, { first = false } = {}) {
      order += 1;
      const watch = { route, onDrive, at: 0, order: first ? order + 1e9 : -order };
      watches.push(watch);
      const known = drives.get(route);
      if (known) onDrive(known);
      schedule();
      return () => {
        const index = watches.indexOf(watch);
        if (index >= 0) watches.splice(index, 1);
        schedule();
      };
    },
    // The newest drive grows while the car drives: what is known stays on screen and the rest is asked for.
    refresh(route) {
      if (!drives.has(route)) return;
      grown.add(route);
      watches.forEach((watch) => { if (watch.route === route) watch.at = 0; });
      schedule();
    },
  };
}
