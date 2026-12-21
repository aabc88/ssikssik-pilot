import { publishedPage } from "./git_public.js";

// Only text independently found in an anonymous public branch feed can reach MyMemory.
// Neither the remote URL nor a branch/revision supplied by the device is interpolated into an external URL.
const PUBLIC_COMMITS = "https://api.github.com/repos/ssikssik/ssikssik-pilot/commits";
const PUBLIC_BRANCHES = new Map([
  ["main", "main"],
  ["ssikssik-rust", "ssikssik-rust"],
]);
const translations = new Map();
const encoder = new TextEncoder();
const PAGE_SIZE = 30;  // Matches pending_commits() in server/services/git_status.py

async function fetchJson(url) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 7000);
  try {
    const response = await fetch(url, {
      signal: controller.signal, credentials: "omit", referrerPolicy: "no-referrer", redirect: "error",
    });
    if (!response.ok) throw new Error("Translation unavailable");
    return await response.json();
  } finally {
    clearTimeout(timer);
  }
}

function isEnglish(text) {
  return /[a-z]{2}/i.test(text) && !/[\u0400-\u052f\u3040-\u30ff\u3400-\u9fff가-힣]/u.test(text);
}

function paragraphs(text) {
  return text.trim().split(/\r?\n\s*\n/).map(p => p.trim());
}

function translatable(text) {
  return isEnglish(text) && !/@|https?:\/\/|^(?:[a-z-]+-by|docs-not-needed):/im.test(text);
}

// MyMemory accepts up to 500 UTF-8 bytes per query. Prefer whole sentences.
function chunks(text) {
  const parts = [];
  let current = "";
  for (const sentence of text.replace(/([.!?])\s+/g, "$1\n").split("\n")) {
    if (encoder.encode(current + " " + sentence).length > 500 && current) {
      parts.push(current);
      current = "";
    }
    if (encoder.encode(sentence).length <= 500) {
      current = current ? current + " " + sentence : sentence;
      continue;
    }
    for (const word of sentence.split(/\s+/)) {
      if (encoder.encode(word).length > 500) return [];
      if (encoder.encode(current + " " + word).length > 500) {
        parts.push(current);
        current = "";
      }
      current = current ? current + " " + word : word;
    }
  }
  return [...parts, current];
}

async function translateChunk(text) {
  if (translations.has(text)) return translations.get(text);
  const params = new URLSearchParams({ langpair: "en|ko", q: text });
  const result = await fetchJson("https://api.mymemory.translated.net/get?" + params);
  const ko = result.responseData?.translatedText;
  if (result.responseStatus !== 200 || result.quotaFinished) {
    throw new Error("Translation unavailable");
  }
  // A product name or identifier may have no Korean equivalent. Continue with the next message.
  if (typeof ko !== "string" || !/[가-힣]/.test(ko)) return text;
  if (translations.size >= 256) translations.delete(translations.keys().next().value);
  translations.set(text, ko);
  return ko;
}

async function translateText(text, active) {
  const output = [];
  for (const paragraph of paragraphs(text)) {
    if (!translatable(paragraph)) {
      output.push(paragraph);
      continue;
    }
    // Keep list markers outside the translator and fold only wrapped lines within each item.
    const lines = [];
    for (const item of paragraph.split(/\r?\n(?=[ \t]*(?:[-*+]|\d+\.)[ \t]+)/)) {
      const marker = item.match(/^[ \t]*(?:[-*+]|\d+\.)[ \t]+/)?.[0] || "";
      const translated = [];
      for (const part of chunks(item.slice(marker.length).replace(/\r?\n[ \t]*/g, " "))) {
        if (!active()) return text;
        translated.push(await translateChunk(part));
      }
      lines.push(translated.length ? marker + translated.join(" ") : item);
    }
    output.push(lines.join("\n"));
  }
  return output.join("\n\n");
}

export function translatePreview(data, offset, active, update) {
  return translateCommits(data, offset, active, update, ["subject", "body"]);
}

function historyOffset(status) {
  return Number.isSafeInteger(status.behind) && status.behind > 0 ? status.behind : 0;
}

export function translateHistory(commits, status, active, update, pages) {
  const entries = commits.map(({ hash, message }) => ({ hash, subject: message }));
  return translateCommits({ branch: status.branch, commits: entries }, historyOffset(status), active, update, ["subject"], pages);
}

export function translateHistoryBody(commit, index, status, active, update, pages) {
  // The list contains titles only. Verify the selected local body against the public message separately.
  return translateCommits({ branch: status.branch, commits: [commit] }, historyOffset(status) + index, active,
    (_, field, text) => update(text), ["body"], pages);
}

async function translateCommits(data, offset, active, update, fields, pages = new Map()) {
  const { branch, commits } = data;
  const publicBranch = PUBLIC_BRANCHES.get(branch);
  if (!publicBranch || !commits.some(c => fields.some(field => paragraphs(c[field] || "").some(translatable)))) return;
  // Installed history starts after the pending commits and can straddle two public pages.
  const first = Math.floor(offset / PAGE_SIZE) + 1;
  const last = Math.floor((offset + commits.length - 1) / PAGE_SIZE) + 1;
  const published = publishedPage(data);
  const feed = published?.map(({ sha, message }) => ({ sha, commit: { message } })) || [];
  for (let page = first; !published && page <= last; page++) {
    const pageKey = `${publicBranch}:${page}`;
    try {
      // Share in-flight lookups between the list and its details only while this dialog is open.
      if (!pages.has(pageKey)) pages.set(pageKey, fetchJson(PUBLIC_COMMITS + "?sha=" + publicBranch + "&per_page=" + PAGE_SIZE + "&page=" + page));
      const items = await pages.get(pageKey);
      if (!active()) return;
      if (Array.isArray(items)) feed.push(...items);
    } catch {
      pages.delete(pageKey);
      break;
    }
  }
  const verified = commits.map(({ hash, subject, body }) => {
    if (!/^[0-9a-f]{4,40}$/.test(hash)) return null;
    const source = feed.find(item => item.sha?.startsWith(hash))?.commit?.message;
    if (typeof source !== "string") return null;
    const [title, ...rest] = paragraphs(source);
    const message = { subject: title.replace(/\r?\n/g, " "), body: rest.join("\n\n") };
    if (message.subject !== subject) return null;
    if (fields.includes("body") && message.body !== paragraphs(body || "").join("\n\n")) return null;
    return message;
  });

  // Titles first, so one long description doesn't hold up the rest of the list.
  for (const field of fields) {
    for (const [index, message] of verified.entries()) {
      if (!active()) return;
      if (!message || !paragraphs(message[field]).some(translatable)) continue;
      try {
        const ko = await translateText(message[field], active);
        if (active() && ko !== message[field] && /[가-힣]/.test(ko)) update(index, field, ko);
      } catch {
        // Offline or quota exhausted: keep the original and stop sending requests.
        return;
      }
    }
  }
}
