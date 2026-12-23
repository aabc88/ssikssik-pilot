import gzip
import hashlib
from pathlib import Path
import random
import subprocess
import tempfile
import unittest

from rust.tools import ssikssik_release_patches as patches


class ReleasePatchTests(unittest.TestCase):
  def setUp(self):
    self.tmp = tempfile.TemporaryDirectory()
    self.addCleanup(self.tmp.cleanup)
    root = Path(self.tmp.name)
    self.assets, self.scratch, self.out = root / "assets", root / "scratch", root / "out"
    for d in (self.assets, self.scratch, self.out):
      d.mkdir()
    self.raw: dict[str, bytes] = {}

  def release(self, commit: str, files: dict[str, bytes]) -> dict:
    delta = {}
    for name, data in files.items():
      sha = hashlib.sha256(data).hexdigest()
      gz = gzip.compress(data, mtime=0)
      asset = f"bin-{name}-{sha[:16]}.gz"
      (self.assets / asset).write_bytes(gz)
      self.raw[sha] = data
      delta[f"rust/bin/{name}"] = {"release_tag": "runtime-bins-v1", "asset": asset, "sha256": sha, "gz_bytes": len(gz)}
    return {"schema": 3, "source_commit": commit * 40, "delta_files": delta}

  def index(self, new: dict, bases: list[dict], **kwargs) -> dict:
    builder = patches.PatchBuilder("https://invalid.invalid", self.assets, self.scratch)
    return patches.build_index(new, bases, builder, self.out, **{"max_bases": 5, "budget": 60, **kwargs})

  def test_patches_reproduce_changed_files_and_skip_the_rest(self):
    rng = random.Random(1)
    server, same, rewritten = (rng.randbytes(900_000) for _ in range(3))
    new_server = server[:1000] + b"new setting" + server[1000:]
    old = self.release("a", {"server": server, "alias": server, "same": same, "other": rewritten})
    new = self.release("b", {"server": new_server, "alias": new_server, "same": same, "other": rng.randbytes(900_000), "added": b"x"})
    index = self.index(new, [old, dict(old, source_commit="c" * 40)])

    self.assertEqual(index["source_commit"], "b" * 40)
    # The second base ships identical executables, so it adds nothing.
    self.assertEqual([b["base_commit"] for b in index["bases"]], ["a" * 40])
    [part] = index["bases"][0]["parts"]
    data = (self.out / part["name"]).read_bytes()
    self.assertEqual((len(data), hashlib.sha256(data).hexdigest()), (part["bytes"], part["sha256"]))
    # One patch for both identical names; the unrelated rewrite is left to its complete file.
    [entry] = part["patches"]
    self.assertLess(entry["bytes"], 5000)
    base, patch = self.scratch / "base", self.scratch / "patch"
    base.write_bytes(self.raw[entry["base_sha256"]])
    patch.write_bytes(data[entry["offset"]:entry["offset"] + entry["bytes"]])
    result = subprocess.check_output(["zstd", "-q", "-d", "--long=27", f"--patch-from={base}", str(patch), "-c"])
    self.assertEqual(result, new_server)

  def test_small_updates_and_limits_produce_no_patches(self):
    big = random.Random(2).randbytes(1_500_000)
    small_old, small_new = self.release("a", {"x": b"1" * 100}), self.release("b", {"x": b"2" * 100})
    self.assertEqual(self.index(small_new, [small_old])["bases"], [])
    old, new = self.release("a", {"x": big}), self.release("b", {"x": big + b"!"})
    self.assertEqual(self.index(new, [old], max_bases=0)["bases"], [])
    self.assertEqual(self.index(new, [old], budget=-1)["bases"], [])
    self.assertEqual(len(self.index(new, [old])["bases"]), 1)

  def test_damaged_asset_is_an_error(self):
    big = random.Random(3).randbytes(1_500_000)
    old, new = self.release("a", {"x": big}), self.release("b", {"x": big + b"!"})
    (self.assets / old["delta_files"]["rust/bin/x"]["asset"]).write_bytes(gzip.compress(b"bad"))
    with self.assertRaises(ValueError):
      self.index(new, [old])

  def test_parts_are_split_by_size(self):
    files = {}
    for i in range(4):
      path = self.scratch / f"p{i}"
      path.write_bytes(bytes([i]) * (patches.PART_BYTES // 2))
      files[(str(i), "n")] = path
    parts = patches.write_parts(files, "a" * 40, self.out)
    self.assertEqual([len(p["patches"]) for p in parts], [2, 2])


if __name__ == "__main__":
  unittest.main()
