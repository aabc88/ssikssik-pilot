import subprocess
from types import SimpleNamespace

import pytest

import ssikssik_jetpack as jetpack
import ssikssik_update as receiver

PLAN = """Inst nvidia-l4t-core [39.2.1-20260901] (39.2.2-20261101 repo:r39.2/main [arm64])
Inst libnvinfer11 (11.4.1.31-1+cuda13.4 repo:r39.2/main [arm64])
Inst libnvinfer-plugin11 (11.4.1.31-1+cuda13.4 repo:r39.2/main [arm64])
Inst libnvonnxparsers11 (11.4.1.31-1+cuda13.4 repo:r39.2/main [arm64])
"""


@pytest.fixture
def host(tmp_path, monkeypatch):
  for name in ("STATE_DIR", "RUN_DIR", "UNIT_PATH", "AWAKE_LOCK", "BOOT_ID"):
    monkeypatch.setattr(jetpack, name, tmp_path / name)
  (tmp_path / "BOOT_ID").write_text("boot-a\n")
  calls = []
  monkeypatch.setattr(jetpack.subprocess, "run", lambda args, **_: calls.append(args) or SimpleNamespace(returncode=0, stdout="", stderr=""))
  monkeypatch.setattr(jetpack.time, "sleep", lambda _: calls.append("sleep"))
  monkeypatch.setattr(jetpack, "package_version", lambda _: "39.2.1-20260901")
  steps = ("check", "download_server", "install", "finish")
  for name in steps:
    monkeypatch.setattr(jetpack, name, lambda name=name: calls.append((name, jetpack.load()["phase"])))
  monkeypatch.setattr(jetpack, "run_apt", lambda *_: True)
  return SimpleNamespace(calls=calls, steps=lambda: [c for c in calls if isinstance(c, tuple) and c[0] != "apt-get"])


def test_receiver_only_forwards_the_two_fixed_requests(tmp_path, monkeypatch):
  monkeypatch.setattr(receiver, "ROOT", tmp_path)
  (tmp_path / "0.9/bin").mkdir(parents=True)
  (tmp_path / "0.9/VERSION").write_text("0.11.2-ssikssik-0.9.4e")
  (tmp_path / "current").symlink_to(tmp_path / "0.9")
  monkeypatch.setattr(receiver.signal, "signal", lambda *_: None)
  ran = []
  monkeypatch.setattr(receiver.os, "execv", lambda path, args: ran.append(args[1:]))
  for request, action in (("jetpack-status-1", "status"), ("jetpack-7.2.2-1", "start")):
    monkeypatch.setattr(receiver, "receive", lambda _, request=request: request)
    receiver.main()
    assert ran.pop() == ["-I", "-B", "-u", str((tmp_path / "0.9").resolve() / "bin/ssikssik_jetpack.py"), action]
  for request in ("jetpack-7.2.3-1", "jetpack-7.2.2-1 now", "jetpack"):
    monkeypatch.setattr(receiver, "receive", lambda _, request=request: request)
    with pytest.raises(ValueError):
      receiver.main()
  assert not ran


def test_plan_accepts_only_the_tested_releases(monkeypatch):
  monkeypatch.setattr(jetpack, "package_version", lambda _: "")
  jetpack.check_plan(PLAN)
  for plan, reason in ((PLAN + "Remv jetlink-custom [1]\n", "plan"), (PLAN.replace("39.2.2", "39.2.3"), "version"),
                       (PLAN.replace("11.4.1.31", "11.5.0.1"), "version"), ("", "version")):
    with pytest.raises(jetpack.Stop, match=reason):
      jetpack.check_plan(plan)
  # A retry after the packages were installed has nothing left to plan.
  monkeypatch.setattr(jetpack, "package_version", lambda name: "39.2.2-1" if name == "nvidia-l4t-core" else "11.4.1.31-1")
  jetpack.check_plan("")


def test_space_counts_the_download_and_the_installed_files():
  text = "Need to get 1,234 MB/1.5 GB of archives.\nAfter this operation, 1,000 MB of additional disk space will be used.\n"
  assert jetpack.needed_space(text) == 2_234_000_000 + jetpack.RESERVE
  assert jetpack.needed_space("Need to get 0 B of archives.") == jetpack.RESERVE


def test_upgrade_then_finishes_after_the_reboot(host):
  jetpack.touch_lease()
  jetpack.save("check")
  jetpack.run()
  assert host.steps() == [("check", "check"), ("download_server", "download"), ("install", "install")]
  assert jetpack.load() == {"phase": "reboot", "boot": "boot-a"} and host.calls[-1] == ["systemctl", "reboot"]
  assert jetpack.status() == "jetpack 39.2.1 reboot 0 -"
  # Started again in the same boot: only repeat the reboot.
  jetpack.run()
  assert len(host.steps()) == 3 and host.calls[-1] == ["systemctl", "reboot"]
  jetpack.BOOT_ID.write_text("boot-b\n")
  jetpack.run()
  assert host.steps()[3:] == [("finish", "finish")] and jetpack.load() == {"phase": "done"}
  jetpack.run()
  assert len(host.steps()) == 4


def test_power_loss_resumes_the_installation_without_a_comma(host, monkeypatch):
  monkeypatch.setattr(jetpack, "check", lambda: pytest.fail("planned a half-installed system"))
  monkeypatch.setattr(jetpack, "time", SimpleNamespace(sleep=lambda _: jetpack.touch_lease(), monotonic=lambda: 100.))
  jetpack.save("install")
  jetpack.run()
  assert host.steps() == [("install", "install")] and jetpack.load()["phase"] == "reboot"


def test_installation_waits_for_a_parked_comma(host, monkeypatch):
  now = [100.]
  def wait(_):
    assert jetpack.load()["phase"] == "ready"
    now[0] += 60
    if now[0] > 300:
      jetpack.touch_lease()
  monkeypatch.setattr(jetpack, "time", SimpleNamespace(sleep=wait, monotonic=lambda: now[0]))
  jetpack.save("check")
  monkeypatch.setattr(jetpack, "install", lambda: (_ for _ in ()).throw(jetpack.Stop("install")))
  jetpack.touch_lease()
  now[0] += jetpack.LEASE
  jetpack.run()
  assert now[0] > 300 and jetpack.load() == {"phase": "failed", "error": "install"}
  assert jetpack.status().endswith(" failed 0 install")
  assert ["systemctl", "disable", jetpack.UNIT] in host.calls


def test_second_press_never_restarts_running_work(host):
  jetpack.begin()
  assert ["systemctl", "start", "--no-block", jetpack.UNIT] in host.calls
  assert (jetpack.STATE_DIR / "ssikssik_jetpack.py").read_bytes() == jetpack.Path(jetpack.__file__).read_bytes()
  jetpack.save("install")
  jetpack.begin()
  assert jetpack.load()["phase"] == "install"


def test_unexpected_error_is_reported_without_details(host, monkeypatch):
  monkeypatch.setattr(jetpack, "check", lambda: (_ for _ in ()).throw(subprocess.TimeoutExpired("secret", 1)))
  jetpack.save("check")
  jetpack.run()
  assert jetpack.status() == "jetpack 39.2.1 failed 0 internal"


def test_installed_jetpack_packages_are_upgraded_by_name(monkeypatch):
  installed = {"nvidia-jetpack-runtime": "7.2.1-b49"}
  monkeypatch.setattr(jetpack, "package_version", lambda name: installed.get(name, ""))
  command = jetpack.upgrade("-s")
  assert "--no-remove" in command
  assert command[command.index("dist-upgrade"):] == ("dist-upgrade", *jetpack.TRT_PACKAGES, "nvidia-jetpack-runtime")
