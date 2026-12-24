"""Preserve exact tracked-file mtimes across CI checkouts when Git blob hashes match.

On a fresh `actions/checkout`, Git writes every tracked file with `now` as its mtime,
which invalidates Cargo's cached `.fingerprint` entries for every workspace crate even
when zero Rust files changed. Saving `(git_blob_sha, st_mtime_ns)` inside the Cargo
target cache and restoring exact mtimes ONLY for files whose Git blob SHA is identical
keeps incremental builds sound (any modified, reverted, or newly added file keeps its
fresh checkout timestamp > previous build completion time).
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import stat
import subprocess


# Cargo also checks the directory mtimes of these recursive rerun-if-changed inputs.
WATCHED = ("msgq_repo/msgq/", "third_party/linux/include/", "rust/crates/jpeg/native/vendor/")


def watched_directories(repo: Path, prefix: str, files: set[str]) -> list[Path]:
  """Return only clean, fully tracked trees, without following directory symlinks."""
  expected = {repo / path for path in files}
  parents = {parent for path in expected for parent in path.parents if parent.is_relative_to(repo / prefix)}
  try:
    root = repo
    for part in Path(prefix).parts:
      root /= part
      if not stat.S_ISDIR(root.lstat().st_mode):
        return []
    pending = [root]
    directories = []
    while pending:
      directory = pending.pop()
      directories.append(directory)
      for path in directory.iterdir():
        mode = path.lstat().st_mode
        if stat.S_ISDIR(mode) and path in parents:
          pending.append(path)
        elif stat.S_ISREG(mode) and path in expected:
          expected.remove(path)
        else:
          return []  # Symlink, special file or extra entry (including ignored files).
    if expected or subprocess.run(["git", "-C", str(repo), "diff", "--quiet", "--", prefix]).returncode:
      return []
    return directories
  except OSError:
    return []


def checked_inputs(repo: Path, blobs: dict[str, str]) -> dict[str, tuple[set[str], list[Path]]]:
  result = {}
  for prefix in WATCHED:
    files = {name for name in blobs if name.startswith(prefix)}
    if files:
      result[prefix] = files, watched_directories(repo, prefix, files)
  return result


def git_tracked_blobs(repo: Path) -> dict[str, str]:
  """Return `{rel_path: blob_sha}` for every tracked regular file in the Git index."""
  raw = subprocess.check_output(
    ["git", "-C", str(repo), "ls-files", "--stage", "-z"],
  )
  blobs: dict[str, str] = {}
  for entry in raw.split(b"\0"):
    if not entry:
      continue
    tab = entry.find(b"\t")
    if tab <= 0:
      continue
    meta = entry[:tab].decode("ascii", errors="strict").split()
    if len(meta) < 2:
      continue
    mode, blob_sha = meta[0], meta[1]
    # Only touch regular files (100644 / 100755); never dereference symlinks (120000) or submodules (160000).
    if mode not in ("100644", "100755"):
      continue
    rel = entry[tab + 1:].decode("utf-8", errors="surrogateescape")
    blobs[rel] = blob_sha
  return blobs


def restore_mtimes(repo: Path, state_file: Path) -> dict[str, int]:
  """Restore exact saved mtimes for tracked files whose blob SHA matches `state_file`."""
  if not state_file.is_file():
    return {"restored": 0, "changed": 0, "total": 0}
  try:
    saved = json.loads(state_file.read_text(encoding="utf-8"))
  except (OSError, UnicodeDecodeError, json.JSONDecodeError):
    return {"restored": 0, "changed": 0, "total": 0}
  if not isinstance(saved, dict):
    return {"restored": 0, "changed": 0, "total": 0}

  blobs = git_tracked_blobs(repo)
  watched = checked_inputs(repo, blobs)
  unsafe = tuple(prefix for prefix, (_, dirs) in watched.items() if not dirs)
  restored = set()
  changed = 0
  for rel, blob_sha in blobs.items():
    rec = saved.get(rel)
    if (
      not rel.startswith(unsafe)
      and isinstance(rec, list)
      and len(rec) == 2
      and rec[0] == blob_sha
      and type(rec[1]) is int
      and rec[1] > 0
    ):
      target = repo / rel
      try:
        st = target.lstat()
      except OSError:
        continue
      if os.path.islink(target):
        continue
      if st.st_mtime_ns != rec[1]:
        os.utime(target, ns=(rec[1], rec[1]))
      restored.add(rel)
    else:
      changed += 1
  for prefix, (files, dirs) in watched.items():
    if not dirs or not files <= restored or files != {rel for rel in saved if rel.startswith(prefix)}:
      continue
    # File-only caches predate directory tracking. Cargo uses the newest timestamp
    # in the tree, so keep the newest unchanged input as its upper bound.
    stamp = max(saved[rel][1] for rel in files)
    for directory in dirs:
      if stat.S_ISDIR(directory.lstat().st_mode):
        os.utime(directory, ns=(stamp, stamp), follow_symlinks=os.utime not in os.supports_follow_symlinks)
  return {"restored": len(restored), "changed": changed, "total": len(blobs)}


def save_mtimes(repo: Path, state_file: Path) -> dict[str, int]:
  """Save current `(blob_sha, st_mtime_ns)` for all tracked regular files."""
  blobs = git_tracked_blobs(repo)
  unsafe = tuple(prefix for prefix, (_, dirs) in checked_inputs(repo, blobs).items() if not dirs)
  data: dict[str, list] = {}
  for rel, blob_sha in sorted(blobs.items()):
    if rel.startswith(unsafe):
      continue
    target = repo / rel
    try:
      st = target.lstat()
    except OSError:
      continue
    if os.path.islink(target):
      continue
    data[rel] = [blob_sha, st.st_mtime_ns]
  state_file.parent.mkdir(parents=True, exist_ok=True)
  tmp = state_file.with_suffix(".json.tmp")
  tmp.write_text(json.dumps(data, separators=(",", ":")) + "\n", encoding="utf-8")
  tmp.replace(state_file)
  return {"saved": len(data)}


def main() -> None:
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("action", choices=("restore", "save"))
  parser.add_argument("--repo", type=Path, default=Path("."))
  parser.add_argument("--state", type=Path, required=True)
  args = parser.parse_args()

  repo = args.repo.resolve()
  if args.action == "restore":
    result = restore_mtimes(repo, args.state)
  else:
    result = save_mtimes(repo, args.state)
  print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
  main()
