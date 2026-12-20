import subprocess

from openpilot.selfdrive.ssikssik.recovery import server as recovery


def test_recovery_lists_live_heads_without_fetching_or_mutating_repo(tmp_path, monkeypatch):
  monkeypatch.setenv("GIT_CONFIG_NOSYSTEM", "1")
  monkeypatch.setenv("GIT_CONFIG_GLOBAL", "/dev/null")

  def git(path, *args):
    return subprocess.check_output(["git", *args], cwd=path, text=True).strip()

  def repo(name, branch):
    path = tmp_path / name
    path.mkdir()
    git(path, "init", "-q", "-b", branch)
    git(path, "-c", "user.name=test", "-c", "user.email=test@example.invalid", "commit", "--allow-empty", "-qm", name)
    return path

  local = repo("local", "main")
  origin = repo("origin", "topic/new")
  upstream = repo("upstream", "main")
  monkeypatch.setattr(recovery, "REPO_ROOT", local)
  git(local, "remote", "add", "origin", str(origin))
  git(local, "remote", "add", "upstream", str(upstream))
  git(local, "update-ref", "refs/remotes/origin/stale", "HEAD")
  git(local, "branch", "--set-upstream-to=origin/stale")
  git(origin, "tag", "hidden")
  before = git(local, "show-ref")
  objects = git(local, "count-objects", "-v")

  assert recovery._git_action("git_branches", {}) == {
    "ok": True, "current": "main",
    "branches": [
      {"name": "main", "kind": "local", "tracking": "origin/stale"},
      {"name": "origin/topic/new", "kind": "remote", "tracking": ""},
      {"name": "upstream/main", "kind": "remote", "tracking": ""},
    ],
  }
  assert git(local, "show-ref") == before
  assert git(local, "count-objects", "-v") == objects
  assert not (local / ".git/FETCH_HEAD").exists()
  assert "git switch -C topic/new --track origin/topic/new" in recovery._git_command("git_checkout", {"branch": "origin/topic/new"})


def test_recovery_propagates_remote_failure_without_fetch_fallback(monkeypatch):
  def execute(cmd, timeout):
    assert "fetch" not in cmd
    if cmd[1] == "remote":
      return 0, "origin\n"
    if cmd[1] == "ls-remote":
      return 1, "offline"
    return 0, ""

  monkeypatch.setattr(recovery, "_run_exec", execute)
  assert recovery._git_branches() == {"ok": False, "error": "offline"}
