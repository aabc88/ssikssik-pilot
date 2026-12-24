import hashlib
import json
from pathlib import Path
import os
from tempfile import TemporaryDirectory
import unittest
from apply_series import Repository, load_series


class PipelineTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.repo = Repository(self.root, dict(os.environ, GIT_AUTHOR_NAME="test", GIT_AUTHOR_EMAIL="test@example.org",
                                                GIT_COMMITTER_NAME="test", GIT_COMMITTER_EMAIL="test@example.org"))
        git = self.repo.git
        git("init", "--quiet")
        git("config", "core.autocrlf", "false")
        (self.root / "detail").write_bytes(b"one\ntwo\nthree\n")
        git("add", "detail")
        git("commit", "-qm", "base")
        self.base = git("rev-parse", "HEAD")
        (self.root / "detail").write_bytes(b"one\nmine\nthree\n")
        git("add", "detail")
        self.patch = (git("diff", "--cached", "--full-index") + "\n").encode()
        self.series = {"01-demo.patch": self.patch}
        self.manifest = {"base": self.base, "source": self.base, "base_result_tree": git("write-tree")}
        git("restore", "--source=HEAD", "--staged", "--worktree", "--", "detail")

    def test_preserve_upstream(self):
        git = self.repo.git
        (self.root / "other").write_bytes(b"keep")
        git("add", "other")
        git("commit", "-qm", "advance")
        tip = git("rev-parse", "HEAD")
        tree = self.repo.candidate(tip, self.manifest, self.series)
        self.repo.materialize(tip, tree)
        self.assertEqual((self.root / "other").read_bytes(), b"keep")
        self.assertEqual((self.root / "detail").read_bytes(), b"one\nmine\nthree\n")
        self.assertEqual(git("rev-parse", "HEAD"), tip)

    def test_conflict_leaves_checkout_intact(self):
        git = self.repo.git
        (self.root / "detail").write_bytes(b"one\nupstream\nthree\n")
        git("commit", "-qam", "upstream")
        tip = git("rev-parse", "HEAD")
        with self.assertRaisesRegex(RuntimeError, "01-demo.patch"):
            self.repo.candidate(tip, self.manifest, self.series)
        self.assertEqual(git("status", "--porcelain"), "")
        self.assertEqual(git("rev-parse", "HEAD"), tip)
        self.assertEqual((self.root / "detail").read_bytes(), b"one\nupstream\nthree\n")

    def test_guard_worktree_and_base(self):
        (self.root / "mine").write_bytes(b"private")
        with self.assertRaises(RuntimeError):
            self.repo.materialize(self.base, self.manifest["base_result_tree"])
        self.assertEqual((self.root / "mine").read_bytes(), b"private")
        with self.assertRaises(ValueError):
            self.repo.candidate(self.base, dict(self.manifest, base_result_tree="0"*40), self.series)

    def test_manifest(self):
        folder = self.root / "patches"
        folder.mkdir()
        name, data = next(iter(self.series.items()))
        (folder / name).write_bytes(data)
        spec = dict(self.manifest, patches=[{"file": name, "sha256": hashlib.sha256(data).hexdigest()}])
        (self.root / "series.json").write_text(json.dumps(spec))
        self.assertEqual(load_series(self.root)[1], self.series)
        (folder / name).write_bytes(data+b"_")
        with self.assertRaises(ValueError):
            load_series(self.root)
        (folder / name).write_bytes(data)
        (folder / "02-extra.patch").write_bytes(data)
        with self.assertRaises(ValueError):
            load_series(self.root)


if __name__ == "__main__":
    unittest.main()
