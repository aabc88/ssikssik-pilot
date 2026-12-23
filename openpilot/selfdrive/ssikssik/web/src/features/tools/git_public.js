// The device supplies the range, never a URL. Look up only fixed public feeds
// in the browser so a status check cannot fetch Git objects on the device.
const REPO = "https://api.github.com/repos/ssikssik/ssikssik-pilot";
const FEEDS = new Map([
  ["main", REPO + "/commits?sha=main"],
  ["ssikssik-rust", REPO + "/commits?sha=ssikssik-rust"],
]);
const SHA = /^[a-f0-9]{40}$/;
const PAGE_SIZE = 30;
const FEED_SIZE = 100;
const MAX_PAGES = 5;
const STALE_FEED = Symbol("stale feed");
const publicMessages = new WeakMap();
let rangeCache;
let releaseCache;

async function readList(url, signal) {
  const response = await fetch(url, {
    signal, credentials: "omit", referrerPolicy: "no-referrer", redirect: "error",
  });
  if (!response.ok) throw new Error("GitHub unavailable");
  const items = await response.json();
  if (!Array.isArray(items)) throw new Error("Unexpected GitHub response");
  return items;
}

async function bounded(read, timeout = 7000) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeout);
  try {
    return await read(controller.signal);
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

function ancestors(graph, start, exclude = new Set()) {
  const seen = new Set();
  const stack = [start];
  while (stack.length) {
    const sha = stack.pop();
    if (seen.has(sha) || exclude.has(sha)) continue;
    seen.add(sha);
    const item = graph.get(sha);
    if (item) stack.push(...item.parents);
  }
  return seen;
}

async function readRange(feed, head, target, signal) {
  const graph = new Map();
  for (let page = 1; page <= MAX_PAGES; page++) {
    const items = await readList(feed + "&per_page=" + FEED_SIZE + "&page=" + page, signal);
    for (const item of items) {
      const { sha, commit, parents } = item;
      if (!SHA.test(sha) || typeof commit?.message !== "string" ||
          !Array.isArray(parents) || !parents.every(parent => SHA.test(parent.sha))) return null;
      graph.set(sha, {
        sha, parents: parents.map(parent => parent.sha), message: commit.message,
        date: String(commit.committer?.date || commit.author?.date || "").slice(0, 10),
      });
    }
    // GitHub may still serve the previous tip for a minute after a push.
    // Once we see the installed revision, older pages will not fill that gap.
    if (graph.has(head) && !graph.has(target)) return STALE_FEED;
    // The feed can interleave branches of a merge. Count target ancestors
    // minus installed ancestors and never guess across a missing parent.
    if (graph.has(head) && graph.has(target) && ancestors(graph, target).has(head)) {
      const incoming = ancestors(graph, target, ancestors(graph, head));
      if ([...incoming].every(sha => graph.has(sha))) {
        const rows = [...graph.values()].filter(item => incoming.has(item.sha));
        return { graph, rows };
      }
    }
    if (items.length < FEED_SIZE) break;
  }
  return null;
}

// Match the installer's first-parent selection. Only the final uploaded
// descriptor marks a complete runtime, not a draft or an empty release tag.
async function waitingForBuild({ graph, rows }, target, head) {
  if (!releaseCache || releaseCache.until <= Date.now()) {
    releaseCache = {
      until: Date.now() + 120000,
      promise: bounded(async signal => {
        const releases = await readList(REPO + "/releases?per_page=15", signal);
        return new Set(releases.filter(r => !r.draft && r.assets?.some(a =>
          a.name === "runtime-release.json" && a.state === "uploaded")).map(r => r.tag_name));
      }, 2000),
    };
  }
  const tags = await releaseCache.promise;
  if (!tags) return null;
  let sha = target;
  for (let i = 0; i < 16 && sha; i++) {
    if (tags.has("runtime-" + sha)) {
      const ready = ancestors(graph, sha);
      return {
        readySha: sha,
        waiting: new Set(rows.filter(item => !ready.has(item.sha)).map(item => item.sha)),
      };
    }
    if (sha === head) break;
    sha = graph.get(sha)?.parents[0];
  }
  return null;
}

function commitRow(item, waiting) {
  const [title, ...rest] = item.message.trim().split(/\r?\n\s*\n/);
  return {
    hash: item.sha.slice(0, 10), subject: title.replace(/\r?\n/g, " "),
    body: rest.join("\n\n").trim(), date: item.date, building: waiting?.has(item.sha) === true,
  };
}

// A device that already fetched the commits can count them, but still cannot
// tell which of them have a finished runtime build.
export function needsPublicUpdate({ state, counts_known, behind, remote_branch, branch }) {
  return state === "ok" && (counts_known === false ||
    (counts_known === true && behind > 0 && (remote_branch || branch) === "ssikssik-rust"));
}

// Share in-flight requests between the badge, the dialog and "Show more".
// Successful ranges are immutable. Back off on an incomplete feed or API failure.
export async function publicUpdate(status, offset = null, retry = false) {
  const { head, target_head: target, remote_branch, branch } = status;
  const feed = FEEDS.get(remote_branch || branch);
  if (!feed || !needsPublicUpdate(status) || !SHA.test(head) || !SHA.test(target) || head === target) return status;
  const key = [feed, head, target].join(":");
  // A finite retry time marks a failed feed. Keep sharing in-flight and successful reads.
  if (rangeCache?.key !== key || rangeCache.retry <= Date.now() || (retry && Number.isFinite(rangeCache.retry))) {
    const entry = { key, retry: Infinity };
    entry.promise = bounded(signal => readRange(feed, head, target, signal)).then(range => {
      if (range === STALE_FEED) {
        entry.retry = Date.now() + 60000;
        return null;
      }
      if (!range) entry.retry = Date.now() + 300000;
      return range;
    });
    rangeCache = entry;
  }
  const range = await rangeCache.promise;
  if (!range) return status;
  const build = feed === FEEDS.get("ssikssik-rust") ? await waitingForBuild(range, target, head) : null;
  if (status.counts_known && !build) return status;
  const waiting = build?.waiting || null;
  const readyRows = waiting ? range.rows.filter(item => !waiting.has(item.sha)) : range.rows;
  const result = {
    ...status,
    counts_known: true,
    behind: readyRows.length,
    ahead: 0,
    target_head: build?.readySha || target,
    ...(waiting ? { build_pending_count: waiting.size } : {}),
    ...(waiting?.size ? { prebuilt_pending: true } : {}),
  };
  if (offset !== null) {
    // Include ready rows on the first page even if the build queue spans pages.
    const rows = waiting ? readyRows.concat(range.rows.filter(item => waiting.has(item.sha))) : range.rows;
    const page = rows.slice(offset, offset + PAGE_SIZE);
    result.commits = page.map(item => commitRow(item, waiting));
    publicMessages.set(result, page);
  }
  return result;
}

// Keep the original public messages for translation verification. Never
// accept a verification flag or a public message from a device response.
export function publishedPage(status) {
  return publicMessages.get(status);
}
