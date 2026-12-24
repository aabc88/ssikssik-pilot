"use strict";

// A drive is recorded as one-minute videos; two <video> elements play them as one. While one plays, the next minute
// loads in the other. A jump into another minute keeps the old picture until the new one has its first frame.

export function createDriveVideos({ host, videoUrl, onTime, onEnd, onState }) {
  let rate = 1;
  let wantsPlay = false;
  let closed = false;
  let broken = "";        // the segment whose video does not play
  let coming = null;      // { player }: shown as soon as it has a picture
  const players = [0, 1].map(() => {
    const video = document.createElement("video");
    video.className = "drive-stage__video";
    video.playsInline = true;
    video.setAttribute("webkit-playsinline", "");
    video.disablePictureInPicture = true;
    video.disableRemotePlayback = true;
    video.preload = "auto";
    host.append(video);
    return { video, segment: "", seek: null };
  });
  let shown = players[0];
  const other = (player) => (player === players[0] ? players[1] : players[0]);

  function state() {
    const player = coming?.player || shown;
    return {
      playing: wantsPlay && !broken,
      waiting: !broken && Boolean(player.segment) && (Boolean(coming) || player.video.readyState < 2 || (wantsPlay && player.video.readyState < 3)),
      broken,
    };
  }
  const waiters = [];
  const settled = () => Boolean(broken) || (!coming && shown.video.readyState >= 2 && !shown.video.seeking);
  const report = () => {
    if (closed) return;
    if (settled()) waiters.splice(0).forEach((done) => done());
    onState(state());
  };

  function start(player) {
    const { video } = player;
    video.playbackRate = rate;
    const result = video.play();
    result?.catch?.((error) => {
      if (closed || player !== shown || error?.name === "AbortError") return;     // another jump took over
      wantsPlay = false;
      report();
    });
  }

  function load(player, segment) {
    if (player.segment === segment) return;
    player.segment = segment;
    player.seek = null;
    player.video.pause();
    player.video.src = videoUrl(segment);
    player.video.defaultPlaybackRate = rate;
    player.video.load();
  }

  function seekTo(player, offset) {
    const { video } = player;
    if (video.readyState < 1) { player.seek = offset; return; }
    player.seek = null;
    const end = Number.isFinite(video.duration) ? Math.max(0, video.duration - 0.05) : offset;
    const next = Math.min(offset, end);
    // Assigning the current position again needlessly waits for a seek event.
    if (Math.abs(video.currentTime - next) > 0.001) video.currentTime = next;
  }

  function reveal(player) {
    coming = null;
    const before = shown;
    shown = player;
    players.forEach((item) => item.video.classList.toggle("is-shown", item === player));
    if (before !== player) before.video.pause();
    if (wantsPlay) start(player);
    report();
  }

  players.forEach((player) => {
    const { video } = player;
    video.addEventListener("loadedmetadata", () => {
      video.playbackRate = rate;
      if (player.seek !== null) seekTo(player, player.seek);
    });
    // "seeked" is a real picture of the asked moment; "loadeddata" is enough when no seek is under way.
    const ready = () => {
      if (coming?.player === player && player.seek === null && !video.seeking && video.readyState >= 2) reveal(player);
      else if (player === shown) report();
    };
    video.addEventListener("loadeddata", ready);
    video.addEventListener("seeked", ready);
    video.addEventListener("canplay", ready);
    ["waiting", "playing"].forEach((name) => video.addEventListener(name, () => { if (player === shown) report(); }));
    video.addEventListener("pause", () => {
      // paused from outside (a phone call, the lock screen); the end of a minute pauses too, just before "ended"
      if (player !== shown || coming || video.ended || !wantsPlay) return;
      if (Number.isFinite(video.duration) && video.duration - video.currentTime < 0.3) return;
      wantsPlay = false;
      report();
    });
    video.addEventListener("timeupdate", () => { if (player === shown && !coming && !broken) onTime(player.segment, video.currentTime); });
    video.addEventListener("ended", () => { if (player === shown && !coming) onEnd(player.segment); });
    video.addEventListener("error", () => {
      if (closed || !player.segment || !video.getAttribute("src")) return;
      if (player === shown || coming?.player === player) {
        broken = player.segment;
        coming = null;
        shown.video.pause();       // the minute before it must not play on under the words
        report();
      }
      player.segment = "";
    });
  });
  shown.video.classList.add("is-shown");

  return {
    show(segment, offset, { play = wantsPlay } = {}) {
      wantsPlay = play;
      broken = "";
      if (shown.segment === segment) {
        coming = null;
        seekTo(shown, offset);
        if (play) start(shown);
        else shown.video.pause();
        report();
        return;
      }
      const player = !shown.segment ? shown : coming?.player || other(shown);
      load(player, segment);
      coming = { player };
      seekTo(player, offset);
      if (player.seek === null && player.video.readyState >= 2 && !player.video.seeking) reveal(player);
      else report();
    },
    // Moves inside the minute on screen while a finger drags; another minute waits for the finger to lift.
    nudge(segment, offset) {
      if (coming || shown.segment !== segment || shown.video.seeking) return false;
      seekTo(shown, offset);
      return true;
    },
    preload(segment) {
      if (!coming && shown.segment !== segment) load(other(shown), segment);
    },
    play() {
      wantsPlay = true;
      if (!coming && shown.segment) start(shown);
      report();
    },
    pause() {
      wantsPlay = false;
      shown.video.pause();
      report();
    },
    setRate(value) {
      rate = value;
      players.forEach(({ video }) => { video.defaultPlaybackRate = value; video.playbackRate = value; });
    },
    state,
    at: () => ({ segment: shown.segment, offset: shown.video.currentTime, live: !broken && !coming && shown.video.readyState >= 2 }),
    // Resolves once the asked moment is on screen, its minute turns out to have no video, or after `ms`.
    settled(ms) {
      if (settled()) return Promise.resolve();
      return new Promise((done) => {
        const timer = setTimeout(done, ms);
        waiters.push(() => { clearTimeout(timer); done(); });
      });
    },
    // The length the browser plays a segment for, once it is known.
    lengthOf(segment) {
      const player = players.find((item) => item.segment === segment);
      const length = Number(player?.video.duration);
      return Number.isFinite(length) && length > 0 ? length : 0;
    },
    fullscreenVideo: () => shown.video,
    close() {
      closed = true;
      waiters.splice(0).forEach((done) => done());
      players.forEach(({ video }) => { video.pause(); video.removeAttribute("src"); video.load(); });
    },
  };
}
