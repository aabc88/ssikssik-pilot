"""Apply the reviewed K8 series to an isolated upstream checkout. No network or publication."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent


def load_series(folder=ROOT):
    manifest = json.loads((folder / "series.json").read_text(encoding="utf-8"))
    for key in ("base", "source", "base_result_tree"):
        if not re.fullmatch(r"[0-9a-f]{40}", manifest[key]):
            raise ValueError(f"잘못된 Git ID / {key}")
    patches = {}
    for item in manifest["patches"]:
        name = item["file"]
        if not re.fullmatch(r"\d\d-[a-z0-9-]+\.patch", name) or name in patches:
            raise ValueError(f"잘못되거나 중복된 패치 / {name}")
        data = (folder / "patches" / name).read_bytes()
        if hashlib.sha256(data).hexdigest() != item["sha256"]:
            raise ValueError(f"패치 무결성 오류 / {name}")
        patches[name] = data
    if not patches or set(patches) != {p.name for p in (folder / "patches").glob("*.patch")}:
        raise ValueError("패치 목록이 비었거나 파일 목록과 다릅니다.")
    return manifest, patches


class Repository:
    def __init__(self, folder, env=None):
        self.path = Path(folder).resolve()
        self.env = os.environ.copy() if env is None else env.copy()

    def git(self, *args, data=None):
        proc = subprocess.run(["git", *args], cwd=self.path, env=self.env, input=data,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if proc.returncode:
            detail = (proc.stderr + proc.stdout).decode(errors="replace")
            raise RuntimeError(f"git {args[0]} 실패\n{detail[-5000:]}")
        return proc.stdout.decode().strip()

    def replay(self, patches, start):
        with tempfile.TemporaryDirectory() as scratch:
            idx = Repository(self.path, self.env)
            idx.env["GIT_INDEX_FILE"] = str(Path(scratch) / "index")
            idx.git("read-tree", start)
            for name, data in patches.items():
                try:
                    idx.git("apply", "--cached", "--3way", "--whitespace=error-all", "-", data=data)
                except RuntimeError as err:
                    files = idx.git("diff", "--cached", "--name-only", "--diff-filter=U")
                    raise RuntimeError(f"{name} 적용 중단 ({start[:10]})\n{files}\n{err}") from err
            idx.git("diff", "--cached", "--check", start)
            return idx.git("write-tree")

    def candidate(self, tip, manifest, patches):
        base = manifest["base"]
        self.git("merge-base", "--is-ancestor", base, tip)
        original = self.replay(patches, base)
        if original != manifest["base_result_tree"]:
            raise ValueError(f"기준 버전 복원 실패 / {original}")
        print("기준 버전 파일 전체 일치", original, flush=True)
        if tip == base:
            return original
        return self.replay(patches, tip)

    def materialize(self, tip, tree):
        # This step runs only inside the disposable checkout, after all preflight checks.
        if self.git("rev-parse", "HEAD") != tip or self.git("status", "--porcelain", "--untracked-files=all"):
            raise RuntimeError("작업 폴더에 변경이 있거나 HEAD가 이동했습니다.")
        self.git("read-tree", "-m", "-u", tip, tree)
        if self.git("write-tree") != tree or self.git("diff", "--name-only"):
            raise RuntimeError("작업 폴더와 검증된 결과가 다릅니다.")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("checkout", type=Path)
    ap.add_argument("--apply", action="store_true", help="일회용 체크아웃에 검증된 결과 반영")
    ap.add_argument("--check-ref", default="HEAD", help="검증 전용 Git 리비전")
    ap.add_argument("--report", type=Path)
    args = ap.parse_args()
    repo = Repository(args.checkout)
    manifest, patches = load_series()
    tip = repo.git("rev-parse", "--verify", "--end-of-options", args.check_ref + "^{commit}")
    print("업스트림", tip, flush=True)
    tree = repo.candidate(tip, manifest, patches)
    if args.apply:
        repo.materialize(tip, tree)
    result = {"upstream": tip, "tree_before_web": tree, "base": manifest["base"],
              "patches": list(patches), "changes": repo.git("diff", "--shortstat", tip, tree)}
    print(json.dumps(result, indent=2, ensure_ascii=False))
    if args.report:
        args.report.write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
