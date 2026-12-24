import assert from "node:assert/strict";
import test from "node:test";
import { publicUpdate, publishedPage } from "../src/features/tools/git_public.js";
import { translatePreview } from "../src/features/tools/git_translation.js";

const sha = n => n.toString(16).padStart(10, "0").padEnd(40, "a");
const status = (head, tip, branch = "main") => ({
  state: "ok", branch, head: sha(head), target_head: sha(tip), counts_known: false, behind: 0,
});
const row = (n, parents, title = "변경 " + n) => ({
  sha: sha(n), parents: parents.map(sha).map(sha => ({ sha })),
  commit: { message: title, committer: { date: "2026-12-21T00:10:00Z" } },
});

function respond(t, response) {
  const requests = [];
  t.mock.method(globalThis, "fetch", async (url, options) => {
    assert.equal(options.credentials, "omit");
    assert.equal(options.referrerPolicy, "no-referrer");
    assert.equal(options.redirect, "error");
    requests.push(url);
    return response(new URL(url));
  });
  return requests;
}

test("a badge and two previews share a public range, exclude merged history and keep the message body", async t => {
  const input = status(10, 14);
  const requests = respond(t, () => Response.json([
    row(15, [14]), row(14, [10, 13]), row(10, [9]), row(9, []),
    row(13, [12], "새 기능\n\n설명입니다.\n두 번째 줄"), row(12, [9]),
  ]));
  const [badge, page] = await Promise.all([publicUpdate(input), publicUpdate(input, 0)]);
  assert.equal(badge.behind, 3);
  assert.equal(badge.counts_known, true);
  assert.equal(badge.commits, undefined);
  assert.equal(input.counts_known, false);
  assert.deepEqual(page.commits.map(entry => entry.subject), ["변경 14", "새 기능", "변경 12"]);
  assert.equal(page.commits[1].body, "설명입니다.\n두 번째 줄");
  assert.equal(page.commits[1].date, "2026-12-21");
  assert.deepEqual(await publicUpdate(input, 0), page);
  assert.deepEqual(requests, ["https://api.github.com/repos/ssikssik/ssikssik-pilot/commits?sha=main&per_page=100&page=1"]);
  assert.equal((await publicUpdate(status(12, 14))).behind, 3);
  assert.equal(requests.length, 2);
});

test("the Rust preview distinguishes pending commits from the last complete first-parent build", async t => {
  const input = status(20, 24, "ssikssik-rust");
  const descriptor = { name: "runtime-release.json", state: "uploaded" };
  const requests = respond(t, url => {
    if (url.pathname.endsWith("/releases")) return Response.json([
      { tag_name: "runtime-" + sha(24), assets: [{ name: "runtime-manifest.json", state: "uploaded" }] },
      { tag_name: "runtime-" + sha(23), assets: [descriptor] },
      { tag_name: "runtime-" + sha(22), assets: [descriptor] },
    ]);
    return Response.json([row(24, [22, 23]), row(23, [21]), row(22, [20, 21]), row(21, [19]), row(20, [19])]);
  });
  const badge = await publicUpdate(input);
  assert.equal(badge.behind, 2);
  assert.equal(badge.target_head, sha(22));
  assert.equal(badge.prebuilt_pending, true);
  assert.equal(requests.length, 2);
  const data = await publicUpdate(input, 0);
  assert.equal(data.build_pending_count, 2);
  assert.deepEqual(data.commits.map(c => c.building), [false, false, true, true]);
  await publicUpdate(input, 0);
  assert.equal(requests.length, 2);
  assert.ok(requests[0].includes("sha=ssikssik-rust&"));
});

test("the Rust badge stays up to date when every newer commit is still building", async t => {
  t.mock.method(Date, "now", () => 1_800_000_000_000);
  const input = status(30, 31, "ssikssik-rust");
  const descriptor = { name: "runtime-release.json", state: "uploaded" };
  respond(t, url => {
    if (url.pathname.endsWith("/releases")) return Response.json([
      { tag_name: "runtime-" + sha(30), assets: [descriptor] },
    ]);
    return Response.json([row(31, [30]), row(30, [29])]);
  });
  const badge = await publicUpdate(input);
  assert.equal(badge.behind, 0);
  assert.equal(badge.target_head, sha(30));
  assert.equal(badge.build_pending_count, 1);
  assert.equal(badge.prebuilt_pending, true);
});

test("show more reads the next 30 commits of the same range without another request", async t => {
  const input = status(100, 202);
  const feed = Array.from({ length: 103 }, (_, i) => row(202 - i, [201 - i]));
  const requests = respond(t, url => {
    const size = Number(url.searchParams.get("per_page"));
    const first = (Number(url.searchParams.get("page")) - 1) * size;
    return Response.json(feed.slice(first, first + size));
  });
  const page = await publicUpdate(input, 0);
  assert.equal(page.behind, 102);
  assert.equal(page.commits.length, 30);
  assert.equal((await publicUpdate(input, 30)).commits[0].subject, "변경 172");
  const next = await publicUpdate(input, 90);
  assert.equal(next.commits.length, 12);
  assert.equal(next.commits[0].subject, "변경 112");
  assert.equal(next.commits.at(-1).subject, "변경 101");
  assert.equal(requests.length, 2);
});

test("manual Retry skips a failed public feed while sharing successful and pending reads", async t => {
  const input = status(205, 206);
  let online = false;
  const calls = respond(t, () => {
    if (!online) throw new Error("offline");
    return Response.json([row(206, [205]), row(205, [204])]);
  });
  assert.equal(await publicUpdate(input), input);
  online = true;
  assert.equal(await publicUpdate(input, 0), input);
  assert.equal(calls.length, 1);
  const retry = () => publicUpdate(input, 0, true);
  const [first, second] = await Promise.all([retry(), retry()]);
  assert.equal(first.behind, 1);
  assert.deepEqual(second, first);
  assert.deepEqual(await retry(), first);
  assert.equal(calls.length, 2);
});

test("a stale public tip skips older pages and retries after the feed cache expires", async t => {
  const input = status(200, 201);
  let now = Date.now();
  t.mock.method(Date, "now", () => now);
  let newest = 200;
  const calls = respond(t, () => Response.json(Array.from({ length: 100 }, (_, i) =>
    row(newest - i, [newest - i - 1]))));
  assert.equal(await publicUpdate(input), input);
  newest = 201;
  now += 59000;
  assert.equal(await publicUpdate(input, 0), input);
  assert.equal(calls.length, 1);
  now += 1000;
  assert.equal((await publicUpdate(input)).behind, 1);
  assert.equal(calls.length, 2);
});

test("unknown, disconnected, incomplete and rate-limited revisions keep the fallback and back off", async t => {
  const replies = [
    () => Response.json([row(31, [29]), row(30, [29])]),
    () => Response.json([row(32, [30, 99]), row(30, [29])]),
    () => Response.json([row(34, [30]), row(30, [29])]),
    () => new Response("", { status: 403 }),
    () => { throw new Error("offline"); },
  ];
  const calls = respond(t, () => replies.shift()());
  for (const n of [31, 32, 33, 34, 35]) {
    const input = status(30, n);
    assert.equal(await publicUpdate(input), input);
    assert.equal(await publicUpdate(input, 0), input);
  }
  assert.equal(calls.length, 5);
  assert.equal(replies.length, 0);
});

test("no public lookup for local counts, busy, onroad, custom branches or malformed IDs", async t => {
  const calls = respond(t, () => { throw new Error("unexpected"); });
  const input = status(40, 41);
  for (const patch of [{ counts_known: true }, { state: "busy" }, { state: "onroad" }, { head: "HEAD" },
    { target_head: "example.com" }, { remote_branch: "custom" }, { branch: "private" }, { target_head: input.head }]) {
    const data = { ...input, ...patch };
    assert.equal(await publicUpdate(data), data);
  }
  assert.equal(calls.length, 0);
});

test("preview translation reuses the verified public message without trusting a copied device flag", async t => {
  const requests = respond(t, url => url.hostname === "api.github.com"
    ? Response.json([row(61, [60], "Update the preview"), row(60, [59])])
    : Response.json({ responseStatus: 200, responseData: { translatedText: "미리보기 변경" } }));
  const data = await publicUpdate(status(60, 61), 0);
  assert.equal(publishedPage({ ...data }), undefined);
  const changes = [];
  await translatePreview(data, 0, () => true, (...args) => changes.push(args));
  assert.deepEqual(changes, [[0, "subject", "미리보기 변경"]]);
  assert.equal(requests.filter(u => u.includes("api.github.com")).length, 1);
});

test("commits already fetched by the device are still checked for a finished Rust build", async t => {
  t.mock.method(Date, "now", () => 1_900_000_000_000);
  const input = { ...status(300, 302, "ssikssik-rust"), counts_known: true, behind: 2 };
  let releases = true;
  const requests = respond(t, url => {
    if (url.pathname.endsWith("/releases")) return releases ? Response.json([
      { tag_name: "runtime-" + sha(300), assets: [{ name: "runtime-release.json", state: "uploaded" }] },
    ]) : new Response("", { status: 403 });
    return Response.json([row(302, [301]), row(301, [300]), row(300, [299])]);
  });
  const data = await publicUpdate(input, 0);
  assert.equal(data.behind, 0);
  assert.equal(data.build_pending_count, 2);
  assert.deepEqual(data.commits.map(c => c.building), [true, true]);
  // Without release information keep the count the device already measured.
  Date.now.mock.mockImplementation(() => 1_900_001_000_000);
  releases = false;
  assert.equal(await publicUpdate(input, 0), input);
  const count = requests.length;
  const main = { ...input, branch: "main" };
  assert.equal(await publicUpdate(main, 0), main);
  assert.equal(requests.length, count);
});
