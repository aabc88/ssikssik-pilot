from __future__ import annotations

import asyncio
import os
import re
import socket
import time
from pathlib import Path
from typing import Any

from openpilot.common.async_process import run_process
from openpilot.common.repo_update import RepoBusyError, repo_lock
from .git_transfer import git_onroad, git_road_known, local_git, run_transfer, transfer_thread


REPO_DIR = "/data/openpilot"
GIT_STATUS_TTL = 600.0
GIT_STATUS_POLL_INTERVAL = 60.0
ROUTE_INTERVAL = 1.0
PROBE_INTERVAL = 5.0
STATUS_TIMEOUT = 15.0
MAX_RETRY = 1800.0
GIT_TIMEOUT = 8.0

_cache: dict[str, Any] | None = None
_lock: asyncio.Lock | None = None
_retry_at = 0.0
_failures = 0


def _now() -> float:
  return time.time()


def _lock_for_loop() -> asyncio.Lock:
  global _lock
  if _lock is None:
    _lock = asyncio.Lock()
  return _lock


def _error_state(message: str, **extra: Any) -> dict[str, Any]:
  return {
    "available": False,
    "counts_known": False,
    "state": "error",
    "behind": 0,
    "ahead": 0,
    "branch": "",
    "upstream": "",
    "checked_at": int(_now()),
    "error": message,
    **extra,
  }


async def _git(args: list[str], timeout: float = GIT_TIMEOUT) -> tuple[int, str]:
  try:
    if args[0] == "ls-remote":
      return await transfer_thread(run_transfer, REPO_DIR, ["git", *args], timeout, allow_onroad=True)
    command = local_git(*args)
    # Count and preview the advertised revision from a completed manual Get,
    # without importing it or changing the active repository's alternates.
    if os.name != "nt" and args[0] in ("merge-base", "rev-list", "log"):
      cache = Path(REPO_DIR).parent / ".ssikssik-git-download"
      if await asyncio.to_thread((cache / "ready").is_file):
        command.insert(1, f"GIT_ALTERNATE_OBJECT_DIRECTORIES={cache}/objects.git/objects")
    return await run_process(command, cwd=REPO_DIR, timeout=timeout)
  except asyncio.TimeoutError:
    return 124, "timeout"
  except Exception as exc:
    return 1, str(exc)


async def _git_text(args: list[str], timeout: float = GIT_TIMEOUT) -> str:
  rc, out = await _git(args, timeout=timeout)
  return out if rc == 0 else ""


async def _resolve_tracking(branch: str) -> dict[str, str]:
  remote = ""
  remote_branch = ""
  upstream = ""

  if branch:
    remote = await _git_text(["config", "--get", f"branch.{branch}.remote"])
    merge_refs = (await _git_text(["config", "--get-all", f"branch.{branch}.merge"])).splitlines()
    # The repair path reconnects duplicate entries to this selected branch.
    merge_ref = f"refs/heads/{branch}" if len(set(merge_refs)) > 1 else next(iter(merge_refs), "")
    if remote and merge_ref.startswith("refs/heads/"):
      remote_branch = merge_ref[len("refs/heads/"):]
      upstream = f"{remote}/{remote_branch}"

  if not upstream:
    upstream = await _git_text(["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])
    if upstream and "/" in upstream:
      remote, remote_branch = upstream.split("/", 1)

  if not remote:
    remotes = (await _git_text(["remote"])).split()
    remote = "origin" if "origin" in remotes else (remotes[0] if remotes else "")

  if remote and not remote_branch and branch:
    remote_branch = branch
    upstream = upstream or f"{remote}/{remote_branch}"

  return {
    "remote": remote,
    "remote_branch": remote_branch,
    "upstream": upstream,
  }


async def _downloaded_base(target: str) -> tuple[str, str] | None:
  # Read the existing cache only. A missing/damaged receipt must not hide updates.
  ready = Path(REPO_DIR).parent / ".ssikssik-git-download/ready"
  if os.name == "nt" or not await asyncio.to_thread(ready.is_file):
    return None
  try:
    rc, text = await run_process(["bash", "scripts/ssikssik_git_download.sh", "status", target], cwd=REPO_DIR, timeout=GIT_TIMEOUT)
  except (OSError, TimeoutError):
    return None
  if not rc and (match := re.fullmatch(r"([0-9a-f]{40}) ([0-9a-f]{40})", text.strip())):
    return match[1], match[2]
  return None


async def _read_status() -> dict[str, Any]:
  rc, inside = await _git(["rev-parse", "--is-inside-work-tree"])
  if rc != 0 or inside.lower() != "true":
    return _error_state("not a git repository")

  head = await _git_text(["rev-parse", "HEAD"])
  branch = await _git_text(["branch", "--show-current"])
  if not branch:
    branch = await _git_text(["rev-parse", "--short", "HEAD"])

  tracking = await _resolve_tracking(branch)
  remote = tracking["remote"]
  remote_branch = tracking["remote_branch"]
  upstream = tracking["upstream"]

  identity = {"branch": branch, "head": head, "target_head": "", "upstream": upstream,
              "remote": remote, "remote_branch": remote_branch}
  if not upstream or not remote or not remote_branch:
    return _error_state("no upstream branch", state="no_upstream", **identity)
  if not git_road_known():
    return _error_state("Git checks require offroad", state="onroad", download_only=False)

  ref = f"refs/heads/{remote_branch}"
  rc, output = await _git(["ls-remote", "--exit-code", "--heads", "--", remote, ref], timeout=STATUS_TIMEOUT)
  if rc == 125:
    return _error_state("Git checks require offroad", state="onroad", download_only=git_onroad())
  if rc == 124 and (await _git_text(["remote", "get-url", "--", remote])).lower().startswith("https://github.com/"):
    # The transfer watchdog drops the original host from its timeout message.
    output = "Connection to github.com timed out"
  tips = [fields[0] for fields in map(str.split, output.splitlines()) if fields[1:] == [ref]]
  if rc or len(tips) != 1 or not re.fullmatch(r"[0-9a-f]{40}(?:[0-9a-f]{24})?", tips[0]):
    return _error_state((output if rc else "") or "invalid remote branch response", state="fetch_error", **identity)

  target = tips[0]
  identity["target_head"] = target
  if head != target and (download := await _downloaded_base(target)):
    # The preview and the browser's public history need the same comparison
    # base. Import still requires the exact advertised tip from this download.
    head, tip = download
    identity["active_head"] = identity["head"]
    identity["head"] = head
    if tip == target:
      identity["downloaded_head"] = head
  # Do not compare with the stale remote-tracking ref. With no connected history
  # (missing tip or shallow boundary) only the difference in revisions is known.
  ahead = behind = 0
  known = target == head
  if not known and await _git_text(["merge-base", head, target]):
    counts = (await _git_text(["rev-list", "--left-right", "--count", f"{head}...{target}"])).split()
    if len(counts) == 2 and all(count.isdigit() for count in counts):
      ahead, behind = map(int, counts)
      known = True

  return {
    **identity, "available": True, "state": "ok", "checked_at": int(_now()), "error": "",
    "behind": behind, "ahead": ahead, "counts_known": known, "download_only": git_onroad(),
  }


async def get_git_status(force: bool = False, *, retry: bool = False) -> dict[str, Any]:
  global _cache, _retry_at, _failures
  previous = _cache
  async with _lock_for_loop():
    if not git_road_known():
      return _error_state("Git checks require offroad", state="onroad", download_only=False)
    if _cache:
      cached = dict(_cache)
      if cached.get("state") == "ok":
        cached["download_only"] = git_onroad()
      # Retry and reconnect bypass backoff. Share a check completed while we waited.
      if retry:
        if previous is not _cache:
          return cached
      elif _retry_at > time.monotonic() or (not _failures and not force and 0 <= _now() - float(_cache["checked_at"]) < GIT_STATUS_TTL):
        return cached
    try:
      with repo_lock():
        status = await _read_status()
    except RepoBusyError:
      return _error_state("Build or another Git operation is running", state="busy")
    if status["state"] == "onroad":
      return status
    if status["state"] in ("error", "fetch_error"):
      _failures = min(_failures + 1, 5)
      delay = min(MAX_RETRY, GIT_STATUS_POLL_INTERVAL * 2 ** _failures)
      _retry_at = time.monotonic() + delay
      status["retry_at"] = int(_now() + delay)
    else:
      _failures = 0
      _retry_at = 0.0
    _cache = status
    return dict(status)


async def pending_commits(status: dict[str, Any], offset: int = 0) -> list[dict[str, str]]:
  """Read a page from the same two revisions that produced the pending count."""
  if status.get("state") != "ok" or not 0 <= offset < status.get("behind", 0):
    return []
  return await _commit_messages(f"{status['head']}..{status['target_head']}", 30, offset)


async def history_commit(short_hash: str) -> dict[str, str] | None:
  # Match the visible git log list. Never pass the browser's value to Git as a revision.
  entries = await _commit_messages("HEAD", 20)
  return next((entry for entry in entries if entry["hash"] == short_hash), None)


async def downloaded_commits(target: str, offset: int) -> dict[str, Any] | None:
  if not re.fullmatch(r"[0-9a-f]{40}", target) or not 0 <= offset <= 9_999_999_999:
    return None
  try:
    rc, output = await run_process(["bash", "scripts/ssikssik_git_download.sh", "preview", target, str(offset)],
                                   cwd=REPO_DIR, timeout=GIT_TIMEOUT)
  except (OSError, TimeoutError):
    return None
  count, _, log = output.partition("\n")
  if rc or not re.fullmatch(r"[1-9][0-9]*", count):
    return None
  return {"downloaded_head": target, "behind": int(count), "commits": _parse_commit_messages(log)}


async def _commit_messages(revisions: str, count: int, offset: int = 0) -> list[dict[str, str]]:
  rc, log = await _git(["log", "--no-color", "--no-show-signature", "-z", "--format=%h%x00%cs%x00%s%x00%b",
                        f"--max-count={count}", f"--skip={offset}", revisions, "--"])
  return [] if rc else _parse_commit_messages(log)


def _parse_commit_messages(log: str) -> list[dict[str, str]]:
  # NUL separators keep multiline messages and tabs intact.
  fields = log.split("\0")
  commits = []
  for i in range(0, len(fields) - 3, 4):
    sha, date, subject, body = fields[i:i + 4]
    commits.append({"hash": sha, "date": date, "subject": subject, "body": body.strip()})
  return commits


def clear_git_status_cache() -> None:
  global _cache, _failures, _retry_at
  _cache = None
  _failures = 0
  _retry_at = 0.0


def _outbound_address() -> str | None:
  # UDP connect asks the kernel to select a source address. No packets or DNS
  # requests are sent to these documentation addresses.
  for family, host in ((socket.AF_INET, "192.0.2.1"), (socket.AF_INET6, "2001:db8::1")):
    try:
      with socket.socket(family, socket.SOCK_DGRAM) as sock:
        sock.connect((host, 443))
        return sock.getsockname()[0]
    except OSError:
      continue
  return None


def _github_unreachable(status: dict[str, Any] | None) -> bool:
  if not status or status.get("state") != "fetch_error":
    return False
  error = status.get("error", "").lower()
  return "github.com" in error and any(message in error for message in (
    "resolve host", "failed to connect", "couldn't connect", "timed out", "network is unreachable",
  ))


async def _github_reachable() -> bool:
  # A phone can lose mobile data without dropping Wi-Fi. Only probe after a
  # GitHub transport failure. Send no HTTP request, repository name or token.
  try:
    _, writer = await asyncio.wait_for(asyncio.open_connection("github.com", 443, happy_eyeballs_delay=0.25), timeout=2)
    writer.close()
    return True
  except OSError:  # Includes TimeoutError.
    return False


async def git_status_loop(interval: float = GIT_STATUS_POLL_INTERVAL, initial_delay: float = 8.0) -> None:
  address = _outbound_address()
  due = time.monotonic() + initial_delay
  reconnect = False
  probe_at = 0.0
  while True:
    current = _outbound_address()
    if current != address:
      address = current
      reconnect = current is not None
      probe_at = 0.0

    if current is None:
      # No usable route yet. Do not cache another failure during boot.
      await asyncio.sleep(ROUTE_INTERVAL)
      continue

    if not _github_unreachable(_cache):
      probe_at = 0.0
    elif not reconnect and time.monotonic() >= probe_at:
      previous = _cache
      reachable = await _github_reachable()
      if reachable and previous is _cache:
        # Allow one early retry per outage, even if GitHub still rejects Git.
        probe_at = float("inf")
        reconnect = True
      else:
        probe_at = time.monotonic() + PROBE_INTERVAL

    if reconnect or time.monotonic() >= due:
      try:
        status = await get_git_status(force=True, retry=reconnect)
        # Do not lose the event while another job holds the Git lock or
        # ignition state is not known yet.
        if status["state"] not in ("busy", "onroad"):
          reconnect = False
      except asyncio.CancelledError:
        raise
      except Exception as exc:
        print(f"[git_status] periodic check failed: {exc}")
        reconnect = False
      due = time.monotonic() + interval

    await asyncio.sleep(min(ROUTE_INTERVAL, max(0.0, due - time.monotonic())))
