"""Build optional binary patches from recent releases to the release being published.

The device installer downloads these instead of complete executables when its
installed files match. They are never required: a missing or unusable patch
only means the complete file is downloaded.
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import gzip
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

COMMIT_RE = re.compile(r"^[0-9a-f]{40}$")
# Large match tables find moved code; higher levels take ~20x longer for ~20% less.
ZSTD_ARGS = ["-q", "-f", "-T1", "-12", "--long=27", "--zstd=hlog=24,clog=24"]
MIN_TOTAL_BYTES = 1024 * 1024
MAX_PATCH_RATIO = 0.7
PART_BYTES = 6 * 1024 * 1024


def fetch(url: str, dest: Path) -> None:
  subprocess.run([
    "curl", "--proto", "=https", "--proto-redir", "=https", "-fLsS", "--retry", "4",
    "--connect-timeout", "15", "--max-time", "180", "-o", str(dest), url,
  ], check=True)


def sha256(path: Path) -> str:
  with path.open("rb") as f:
    return hashlib.file_digest(f, "sha256").hexdigest()


def changed_pairs(old: dict, new: dict) -> dict[tuple[str, str], tuple[dict, dict]]:
  """(old sha, new sha) -> descriptors for each executable that differs."""
  pairs = {}
  for path, info in new["delta_files"].items():
    before = old["delta_files"].get(path)
    if before is not None and before["sha256"] != info["sha256"]:
      pairs.setdefault((before["sha256"], info["sha256"]), (before, info))
  return pairs


class PatchBuilder:
  def __init__(self, url_base: str, local_assets: Path, scratch: Path) -> None:
    self.url_base = url_base
    self.local_assets = local_assets
    self.scratch = scratch
    self.patches: dict[tuple[str, str], Path | None] = {}

  def _asset(self, info: dict) -> Path:
    local = self.local_assets / info["asset"]
    if local.is_file():
      return local
    cached = self.scratch / info["asset"]
    if not cached.is_file():
      fetch(f"{self.url_base}/{info['release_tag']}/{info['asset']}", cached)
    return cached

  def _unpack(self, info: dict, dest: Path) -> None:
    with gzip.open(self._asset(info), "rb") as src, dest.open("wb") as dst:
      shutil.copyfileobj(src, dst, 1024 * 1024)
    if sha256(dest) != info["sha256"]:
      raise ValueError(f"asset does not match its SHA-256: {info['asset']}")

  def _build(self, old: dict, new: dict) -> Path | None:
    with tempfile.TemporaryDirectory(dir=self.scratch) as tmp:
      a, b, patch, check = (Path(tmp) / n for n in ("old", "new", "patch", "check"))
      self._unpack(old, a)
      self._unpack(new, b)
      subprocess.run(["zstd", *ZSTD_ARGS, f"--patch-from={a}", str(b), "-o", str(patch)], check=True)
      if patch.stat().st_size > new["gz_bytes"] * MAX_PATCH_RATIO:
        return None
      subprocess.run(["zstd", "-q", "-f", "-d", "--long=27", f"--patch-from={a}", str(patch), "-o", str(check)], check=True)
      if sha256(check) != new["sha256"]:
        raise ValueError(f"patch does not reproduce {new['asset']}")
      return patch.rename(self.scratch / f"{old['sha256']}-{new['sha256']}.zst")

  def build(self, pairs: dict[tuple[str, str], tuple[dict, dict]], workers: int) -> dict[tuple[str, str], Path]:
    todo = [key for key in pairs if key not in self.patches]
    # One download/compression per asset or pair; prefetch avoids concurrent writes of one file.
    assets = {info["asset"]: info for key in todo for info in pairs[key]}
    with ThreadPoolExecutor(max_workers=8) as pool:
      list(pool.map(self._asset, assets.values()))
    with ThreadPoolExecutor(max_workers=workers) as pool:
      for key, path in zip(todo, pool.map(lambda k: self._build(*pairs[k]), todo), strict=True):
        self.patches[key] = path
    return {key: path for key in pairs if (path := self.patches[key]) is not None}


def write_parts(patches: dict[tuple[str, str], Path], base_commit: str, out: Path) -> list[dict]:
  """Concatenate patches into a few similar files the device can fetch in parallel."""
  groups: list[list[tuple[tuple[str, str], Path]]] = []
  size = PART_BYTES
  for item in sorted(patches.items()):
    length = item[1].stat().st_size
    if size + length > PART_BYTES:
      groups.append([])
      size = 0
    groups[-1].append(item)
    size += length
  parts = []
  for i, group in enumerate(groups):
    name = f"runtime-patch-{base_commit[:16]}-{i}.bin"
    entries, data = [], bytearray()
    for (old, new), path in group:
      raw = path.read_bytes()
      entries.append({"base_sha256": old, "sha256": new, "offset": len(data), "bytes": len(raw)})
      data += raw
    (out / name).write_bytes(data)
    parts.append({"name": name, "sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data), "patches": entries})
  return parts


def build_index(descriptor: dict, bases: list[dict], builder: PatchBuilder, out: Path,
                *, max_bases: int, budget: float, workers: int = 4) -> dict:
  start = time.monotonic()
  result: list[dict] = []
  seen: set[frozenset] = set()
  for old in bases:
    if len(result) >= max_bases or time.monotonic() - start > budget:
      break
    pairs = changed_pairs(old, descriptor)
    # Consecutive releases often ship identical executables.
    if frozenset(pairs) in seen or sum(new["gz_bytes"] for _, new in pairs.values()) < MIN_TOTAL_BYTES:
      continue
    seen.add(frozenset(pairs))
    patches = builder.build(pairs, workers)
    if not patches:
      continue
    parts = write_parts(patches, old["source_commit"], out)
    result.append({"base_commit": old["source_commit"], "parts": parts})
    print(f"{old['source_commit'][:10]}: {len(patches)}/{len(pairs)} patches, "
          f"{sum(p['bytes'] for p in parts)} bytes instead of {sum(n['gz_bytes'] for _, n in pairs.values())} "
          f"({time.monotonic() - start:.0f}s)", flush=True)
  return {"schema": 1, "source_commit": descriptor["source_commit"], "bases": result}


def recent_releases(repo: str, url_base: str, commit: str, scratch: Path, limit: int) -> list[dict]:
  """Published schema-3 descriptors of this commit's ancestors, newest first."""
  tags = set(subprocess.check_output(
    ["gh", "api", "--paginate", f"repos/{repo}/releases?per_page=100", "--jq", ".[].tag_name"], text=True).split())
  history = subprocess.check_output(["git", "log", "--first-parent", "-n", "100", "--format=%H", f"{commit}^"], text=True).split()
  found = []
  for sha in (s for s in history if COMMIT_RE.match(s) and f"runtime-{s}" in tags):
    if len(found) >= limit:
      break
    path = scratch / f"release-{sha}.json"
    try:
      fetch(f"{url_base}/runtime-{sha}/runtime-release.json", path)
    except subprocess.CalledProcessError:
      print(f"No descriptor for {sha[:10]}; skipped", file=sys.stderr)
      continue
    descriptor = json.loads(path.read_text(encoding="utf-8"))
    if descriptor.get("schema") == 3 and descriptor.get("source_commit") == sha:
      found.append(descriptor)
  return found


def main() -> None:
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("--repo", required=True)
  parser.add_argument("--release-out", type=Path, required=True, help="Directory written by ssikssik_release_pack.py")
  parser.add_argument("--max-bases", type=int, default=5)
  parser.add_argument("--budget", type=float, default=150, help="Seconds after which no further base is started")
  args = parser.parse_args()

  descriptor = json.loads((args.release_out / "runtime-release.json").read_text(encoding="utf-8"))
  url_base = f"https://github.com/{args.repo}/releases/download"
  out = args.release_out / "patches-upload"
  shutil.rmtree(out, ignore_errors=True)
  out.mkdir()
  with tempfile.TemporaryDirectory(prefix="ssikssik-patches-") as tmp:
    scratch = Path(tmp)
    bases = recent_releases(args.repo, url_base, descriptor["source_commit"], scratch, 8)
    builder = PatchBuilder(url_base, args.release_out / "bins-upload", scratch)
    index = build_index(descriptor, bases, builder, out, max_bases=args.max_bases, budget=args.budget)
  if index["bases"]:
    # Written last: its presence means every part above is complete.
    (out / "runtime-patches.json").write_text(json.dumps(index, separators=(",", ":")) + "\n", encoding="utf-8")


if __name__ == "__main__":
  main()
