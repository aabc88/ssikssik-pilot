import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from rust.tools import ci_restore_git_mtime as mtime_tool


class CiRestoreGitMtimeTests(unittest.TestCase):
  def _git(self, repo: Path, *args: str) -> None:
    subprocess.run(["git", "-C", str(repo), *args], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

  def _watched_repo(self, prefix="msgq_repo/msgq"):
    tmp = tempfile.TemporaryDirectory()
    self.addCleanup(tmp.cleanup)
    repo = Path(tmp.name) / "repo"
    folder = repo / prefix
    (folder / "nested").mkdir(parents=True)
    self._git(repo, "init")
    self._git(repo, "config", "core.autocrlf", "false")
    for filename in ("a.h", "nested/b.h"):
      path = folder / filename
      path.write_bytes(b"v1\n")
      os.utime(path, (1700000000, 1700000000))
    self._git(repo, "add", "--", prefix)
    state = repo.parent / "state.json"
    self.assertEqual(mtime_tool.save_mtimes(repo, state)["saved"], 2)
    return repo, folder, state

  def test_matching_trees_restore_nested_directory_times(self):
    for prefix in mtime_tool.WATCHED:
      with self.subTest(prefix=prefix):
        repo, folder, state = self._watched_repo(prefix)
        for path in (folder, folder / "nested", folder / "nested/b.h"):
          os.utime(path, (1750000000, 1750000000))
        mtime_tool.restore_mtimes(repo, state)
        for path in (folder, folder / "nested", folder / "nested/b.h"):
          self.assertEqual(path.stat().st_mtime, 1700000000)

  def test_modified_trees_keep_directory_times(self):
    for case in ("added", "modified", "deleted", "unstaged", "untracked", "empty_dir", "symlink"):
      with self.subTest(case=case):
        repo, folder, state = self._watched_repo()
        path = folder / "nested/b.h"
        if case in ("modified", "unstaged"):
          path.write_bytes(b"v2\n")
        elif case in ("added", "untracked"):
          (folder / "new.h").write_bytes(b"new")
        elif case == "deleted":
          path.unlink()
        elif case == "symlink":
          sibling = repo.parent / "other"
          (folder / "nested").rename(sibling)
          os.symlink(sibling, folder / "nested", target_is_directory=True)
          os.utime(path, (1750000000, 1750000000))
        else:
          (folder / "empty").mkdir()
        if case in ("added", "modified", "deleted"):
          self._git(repo, "add", "--", "msgq_repo/msgq")
        os.utime(folder, (1750000000, 1750000000))
        mtime_tool.restore_mtimes(repo, state)
        self.assertEqual(folder.stat().st_mtime, 1750000000)
        if case == "symlink":
          self.assertEqual(path.stat().st_mtime, 1750000000)

  def test_restore_preserves_exact_mtime_for_unchanged_and_keeps_new_mtime_for_modified(self):
    with tempfile.TemporaryDirectory() as tmp:
      root = Path(tmp)
      repo = root / "repo"
      repo.mkdir()
      self._git(repo, "init")
      self._git(repo, "config", "user.name", "Test")
      self._git(repo, "config", "user.email", "test@example.com")
      self._git(repo, "config", "commit.gpgsign", "false")

      a = repo / "a.rs"
      b = repo / "b.rs"
      link = repo / "link.rs"
      a.write_text("fn a() {}\n", encoding="utf-8")
      b.write_text("fn b() { /* v1 */ }\n", encoding="utf-8")
      os.symlink("a.rs", link)
      self._git(repo, "add", "a.rs", "b.rs", "link.rs")
      self._git(repo, "commit", "-m", "v1")

      t_old_a = 1_700_000_123_456_789_000
      t_old_b = 1_700_000_222_333_444_000
      os.utime(a, ns=(t_old_a, t_old_a))
      os.utime(b, ns=(t_old_b, t_old_b))
      # Account for filesystem timestamp granularity (e.g. macOS APFS vs Linux ext4)
      recorded_a = a.lstat().st_mtime_ns
      recorded_b = b.lstat().st_mtime_ns

      state = root / "target/.source-mtimes.json"
      saved = mtime_tool.save_mtimes(repo, state)
      self.assertEqual(saved["saved"], 2)  # regular files only, symlink excluded

      # Simulate fresh checkout: modify b.rs and bump mtimes on all files to a newer time.
      b.write_text("fn b() { /* v2 */ }\n", encoding="utf-8")
      c = repo / "c.rs"
      c.write_text("fn c() {}\n", encoding="utf-8")
      self._git(repo, "add", "b.rs", "c.rs")
      self._git(repo, "commit", "-m", "v2")

      t_new = 1_760_000_000_000_000_000
      for f in (a, b, c):
        os.utime(f, ns=(t_new, t_new))
      new_b = b.lstat().st_mtime_ns
      new_c = c.lstat().st_mtime_ns

      res = mtime_tool.restore_mtimes(repo, state)
      self.assertEqual(res, {"restored": 1, "changed": 2, "total": 3})
      self.assertEqual(a.lstat().st_mtime_ns, recorded_a)
      self.assertEqual(b.lstat().st_mtime_ns, new_b)
      self.assertNotEqual(b.lstat().st_mtime_ns, recorded_b)
      self.assertEqual(c.lstat().st_mtime_ns, new_c)
      self.assertTrue(link.is_symlink())


if __name__ == "__main__":
  unittest.main()
