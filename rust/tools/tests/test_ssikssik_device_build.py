"""Offline regression tests for ssikssik_device_build.sh, ssikssik_toolchain.sh, and launch_openpilot.sh."""
from __future__ import annotations

import hashlib
import json
import os
import shlex
import stat
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
DEVICE_BUILD = ROOT / "rust/tools/ssikssik_device_build.sh"
TOOLCHAIN = ROOT / "rust/tools/ssikssik_toolchain.sh"
LAUNCH = ROOT / "launch_openpilot.sh"
BUILD_ARGS = ROOT / "rust/ci/runtime/build-args.json"


class TestOnDeviceBuildScripts(unittest.TestCase):
  def test_c3x_native_boot_and_board_isolation(self) -> None:
    import tempfile
    with tempfile.TemporaryDirectory() as tmp:
      root = Path(tmp)
      (root / "AGNOS").touch()
      (root / "rust/bin").mkdir(parents=True)
      (root / "rust/.device-built").touch()
      for name, command in [("rust/bin/openpilot-launch", 'echo "native $USBGPU_NATIVE_WORKER"'),
                            ("launch_chffrplus.sh", "echo legacy")]:
        script = root / name
        script.write_text("#!/bin/bash\n" + command + "\n")
        script.chmod(0o755)
      shell = LAUNCH.read_text()
      for source, target in [("/sys/firmware/devicetree/base/model", "model"), ("/VERSION", "VERSION"), ("/AGNOS", "AGNOS")]:
        shell = shell.replace(source, str(root / target))
      shell = shell.replace("    prepare_agnos_device\n", '    echo "board $board"\n')
      shell = shell.replace("/data/ssikssik-private-archive", str(root / "absent"))
      (root / "launch_openpilot.sh").write_text(shell)
      for board, version, override, expected in [
        ("tizi", "20.8-carrot-bt1", "0", "board tizi\nnative 1"),
        ("tizi", "20.8", "0", "board tizi\nnative 1"),
        ("tizi", "20.8", "1", "legacy"),
        ("tizi", "19.8-carrot-bt1", "0", "legacy"),
        ("mici", "20.8", "0", "board mici\nnative 1"),
        ("mici", "20.8-carrot-bt1", "0", "legacy"),
        ("tici", "20.8", "0", "legacy"),
      ]:
        (root / "model").write_bytes(f"comma {board}\0".encode())
        (root / "VERSION").write_text(version + "\n")
        env = {"PATH": os.environ["PATH"], "SSIKSSIK_RUST_ALLOW_PYTHON": override}
        out = subprocess.check_output(["bash", str(root / "launch_openpilot.sh")], env=env, text=True)
        self.assertEqual(out.strip(), expected)

  def test_shell_scripts_syntax_and_executable(self) -> None:
    for script in (DEVICE_BUILD, TOOLCHAIN, LAUNCH):
      res = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True)
      self.assertEqual(res.returncode, 0, f"bash -n failed for {script}: {res.stderr}")
    self.assertTrue(os.access(DEVICE_BUILD, os.X_OK), "ssikssik_device_build.sh must be executable")
    self.assertTrue(os.access(LAUNCH, os.X_OK), "launch_openpilot.sh must be executable")

  def test_device_build_rejects_unknown_options_and_bad_bin_names(self) -> None:
    res = subprocess.run(["bash", str(DEVICE_BUILD), "--unknown-flag"], capture_output=True, text=True)
    self.assertEqual(res.returncode, 2)
    self.assertIn("usage: ssikssik_device_build.sh", res.stderr)

    res_bad_bin = subprocess.run(["bash", str(DEVICE_BUILD), "--bin", "../evil"], capture_output=True, text=True)
    self.assertEqual(res_bad_bin.returncode, 2)

    res_bad_jobs = subprocess.run(["bash", str(DEVICE_BUILD), "--jobs", "0"], capture_output=True, text=True)
    self.assertEqual(res_bad_jobs.returncode, 2)

  def test_build_args_json_selection_preserves_feature_unification(self) -> None:
    args = json.loads(BUILD_ARGS.read_text(encoding="utf-8"))
    self.assertIn("-p", args)
    self.assertIn("--features", args)
    bins = [args[i + 1] for i in range(len(args) - 1) if args[i] == "--bin"]
    self.assertIn("openpilot-runtime-install", bins)
    self.assertIn("openpilot-launch", bins)
    self.assertIn("openpilot-ui", bins)
    self.assertIn("jetlinkd-rs", bins)
    self.assertGreaterEqual(len(bins), 90)

  def test_toolchain_stage_x264_prefers_verified_copy_and_rejects_symlink_or_tamper(self) -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as td:
      tmp = Path(td)
      sdk = tmp / "sdk"
      root = tmp / "repo"
      store = tmp / "store"
      (sdk / "ffmpeg/lib").mkdir(parents=True)
      (root / "rust/bin/lib").mkdir(parents=True)
      store.mkdir(parents=True)

      # Tampered x264 in rust/bin/lib must be rejected when required=1.
      bad_x264 = root / "rust/bin/lib/libx264.so.164"
      bad_x264.write_bytes(b"not-a-valid-x264-library")
      q_toolchain = shlex.quote(str(TOOLCHAIN))
      cmd = (
        f"set -euo pipefail; source {q_toolchain}; "
        f"SSIKSSIK_SYSTEM_X264={shlex.quote(str(tmp / 'nonexistent'))} "
        f"ssikssik_stage_x264 {shlex.quote(str(sdk))} {shlex.quote(str(root))} {shlex.quote(str(store))} 1"
      )
      res = subprocess.run(["bash", "-c", cmd], capture_output=True, text=True)
      self.assertNotEqual(res.returncode, 0)
      self.assertIn("Ignoring unverified libx264.so.164", res.stderr)

      # Verified x264 matching SSIKSSIK_X264_SHA256 succeeds even with overridden digest.
      payload = b"verified-x264-fixture-bytes"
      digest = hashlib.sha256(payload).hexdigest()
      bad_x264.write_bytes(payload)
      cmd_ok = (
        f"set -euo pipefail; source {q_toolchain}; "
        f"SSIKSSIK_X264_SHA256={digest}; "
        f"SSIKSSIK_SYSTEM_X264={shlex.quote(str(tmp / 'nonexistent'))} "
        f"ssikssik_stage_x264 {shlex.quote(str(sdk))} {shlex.quote(str(root))} {shlex.quote(str(store))} 1; "
        f"echo STAGE=$SSIKSSIK_X264_STAGE_DIR; "
        f"rm -rf -- \"$SSIKSSIK_X264_STAGE_DIR\""
      )
      res_ok = subprocess.run(["bash", "-c", cmd_ok], capture_output=True, text=True)
      self.assertEqual(res_ok.returncode, 0, res_ok.stderr)
      self.assertIn("STAGE=", res_ok.stdout)

      # Symlinked x264 at rust/bin/lib/libx264.so.164 must be ignored.
      real_file = tmp / "real_x264"
      real_file.write_bytes(payload)
      bad_x264.unlink()
      bad_x264.symlink_to(real_file)
      res_sym = subprocess.run(["bash", "-c", cmd_ok], capture_output=True, text=True)
      self.assertNotEqual(res_sym.returncode, 0)
      self.assertIn("Ignoring symlinked libx264.so.164", res_sym.stderr)

  def test_launch_openpilot_check_services_fails_closed_without_launcher(self) -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as td:
      tmp = Path(td)
      copy_launch = tmp / "launch_openpilot.sh"
      copy_launch.write_text(LAUNCH.read_text(encoding="utf-8"), encoding="utf-8")
      copy_launch.chmod(stat.S_IRWXU)
      res = subprocess.run([str(copy_launch), "--check-services"], capture_output=True, text=True)
      self.assertNotEqual(res.returncode, 0)
      self.assertIn("100% Rust runtime is not installed", res.stderr)

  def test_device_build_guards_panda_firmware_and_checks_services_before_commit(self) -> None:
    text = DEVICE_BUILD.read_text(encoding="utf-8")
    for fw in (
      "bootstub.panda.bin",
      "bootstub.panda_h7.bin",
      "panda.bin.signed",
      "panda_h7.bin.signed",
      "panda_tesla_wake.bin.signed",
      "panda_h7_tesla_wake.bin.signed",
    ):
      self.assertIn(fw, text)
    # Service verification and Panda firmware check must happen before writing .device-built
    # or removing .runtime-packages.
    check_pos = text.index("--check-services")
    commit_pos = text.index('echo "$head" > "$stamp"')
    cleanup_pos = text.index('rm -rf "$root/rust/.runtime-packages"')
    self.assertLess(check_pos, commit_pos)
    self.assertLess(check_pos, cleanup_pos)

  def test_device_build_boot_clocks_fifo_closes_on_exit(self) -> None:
    import re
    import tempfile

    text = DEVICE_BUILD.read_text(encoding="utf-8")
    m_start = re.search(r"(start_boot_clocks\(\) \{.*?\n\})", text, re.S)
    m_clean = re.search(r"(cleanup_all\(\) \{.*?\n\})", text, re.S)
    self.assertIsNotNone(m_start)
    self.assertIsNotNone(m_clean)
    # UI helpers must not inherit the boot-clocks FIFO (FD 7) or build.lock (FD 8).
    start_ui_block = text.split("start_ui() {", 1)[1].split("\n}", 1)[0]
    self.assertEqual(start_ui_block.count("7>&- 8>&-"), 3)

    with tempfile.TemporaryDirectory() as td:
      tmp = Path(td)
      store = tmp / "store"
      root = tmp / "repo"
      (root / "rust/bin/lib").mkdir(parents=True)
      store.mkdir()
      events = tmp / "events.log"
      fake_launch = root / "rust/bin/openpilot-launch"
      fake_launch.write_text(
        "#!/usr/bin/env bash\n"
        "if [[ ${1:-} == --help ]]; then echo 'usage: openpilot-launch [--boot-clocks]'; exit 0; fi\n"
        "fd8=closed; if { true >&8; } 2>/dev/null; then fd8=open; fi\n"
        f"echo START:fd8=$fd8:$* >> {shlex.quote(str(events))}\n"
        "cat >/dev/null\n"
        f"echo RESTORED >> {shlex.quote(str(events))}\n",
        encoding="utf-8",
      )
      fake_launch.chmod(stat.S_IRWXU)

      script = "\n".join([
        "set -euo pipefail",
        f"root={shlex.quote(str(root))}",
        f"store={shlex.quote(str(store))}",
        f"log={shlex.quote(str(tmp / 'build.log'))}",
        'exec 8>"$store/build.lock"',
        "ui= feeder= recovery= x264_stage= cpu_boosted=0 clocks_pid= clocks_fifo= clocks_fd_open=0",
        "helper_bin() { echo \"$root/rust/bin/$1\"; }",
        "set_cpu_limit() { :; }",
        m_start.group(1),
        m_clean.group(1),
        "trap cleanup_all EXIT",
        "SSIKSSIK_BOOT_CLOCKS_TEST=1 start_boot_clocks",
        "echo lock-held >&8",
        "sleep 0.15",
        f"echo WORK_DONE >> {shlex.quote(str(events))}",
      ])
      res = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=10)
      self.assertEqual(res.returncode, 0, res.stderr)
      lines = events.read_text(encoding="utf-8").splitlines()
      self.assertEqual(lines[0], f"START:fd8=closed:--boot-clocks --root {root}")
      self.assertEqual(lines[1], "WORK_DONE")
      self.assertEqual(lines[2], "RESTORED")
      self.assertEqual((store / "build.lock").read_text(encoding="utf-8").strip(), "lock-held")
      self.assertFalse((store / "boot-clocks.fifo").exists())

  def test_device_build_ignores_stale_is_onroad_only_during_pre_manager_boot(self) -> None:
    import re
    import tempfile

    text = DEVICE_BUILD.read_text(encoding="utf-8")
    m_mgr = re.search(r"(manager_running\(\) \{.*?\n\})", text, re.S)
    m_guard = re.search(r"(check_onroad_guard\(\) \{.*?\n\})", text, re.S)
    self.assertIsNotNone(m_mgr)
    self.assertIsNotNone(m_guard)
    # Never rely on `pgrep -x openpilot-manager` (Linux truncates /proc/<pid>/comm to 15 chars).
    self.assertNotIn("pgrep -x openpilot-manager", m_mgr.group(1))

    with tempfile.TemporaryDirectory() as td:
      onroad_file = Path(td) / "IsOnroad"

      def run_case(onroad_val: str, boot_mode: int, allow_onroad: int, manager_running: int):
        onroad_file.write_text(onroad_val, encoding="utf-8")
        script = "\n".join([
          "set -uo pipefail",
          f"boot_mode={boot_mode}",
          f"allow_onroad={allow_onroad}",
          f"SSIKSSIK_ONROAD_PARAM={shlex.quote(str(onroad_file))}",
          f"SSIKSSIK_MANAGER_RUNNING_OVERRIDE={manager_running}",
          "stale_onroad_ignored=0",
          m_mgr.group(1),
          m_guard.group(1),
          "check_onroad_guard",
          "rc=$?",
          'echo "STALE=$stale_onroad_ignored RC=$rc"',
          'exit "$rc"',
        ])
        return subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=10)

      # Boot build before openpilot-manager starts: stale IsOnroad=1 from previous session must not block.
      res = run_case("1", boot_mode=1, allow_onroad=0, manager_running=0)
      self.assertEqual(res.returncode, 0, res.stderr)
      self.assertIn("STALE=1 RC=0", res.stdout)

      # Boot build invoked while openpilot-manager is live and IsOnroad=1: must still refuse.
      res = run_case("1", boot_mode=1, allow_onroad=0, manager_running=1)
      self.assertEqual(res.returncode, 1)
      self.assertIn("Refusing on-device build while IsOnroad=1", res.stderr)

      # Manual build (non-boot) with IsOnroad=1: still refuses unless --allow-onroad is set.
      res = run_case("1", boot_mode=0, allow_onroad=0, manager_running=0)
      self.assertEqual(res.returncode, 1)
      self.assertIn("Refusing on-device build while IsOnroad=1", res.stderr)

      # Manual build with explicit --allow-onroad: allowed.
      res = run_case("1", boot_mode=0, allow_onroad=1, manager_running=1)
      self.assertEqual(res.returncode, 0, res.stderr)
      self.assertIn("STALE=0 RC=0", res.stdout)

      # Offroad (IsOnroad=0): allowed without stale flag.
      res = run_case("0", boot_mode=1, allow_onroad=0, manager_running=1)
      self.assertEqual(res.returncode, 0, res.stderr)
      self.assertIn("STALE=0 RC=0", res.stdout)

  def test_prebuilt_boot_avoids_device_build_git_probe(self) -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as td:
      root = Path(td)
      (root / "rust/tools").mkdir(parents=True)
      (root / "rust/tools/ssikssik_device_build.sh").write_text("echo build\n")
      probe = root / "git"
      probe.write_text("#!/bin/sh\necho probe >> probes; echo head\n")
      probe.chmod(0o755)
      # Exercise just the device-build decision, without running AGNOS setup.
      text = LAUNCH.read_text()
      begin = text.index('  if [[ -f "$DIR/rust/tools/ssikssik_device_build.sh" ]]; then')
      end = text.index('  launch_bin="$DIR/rust/bin/openpilot-launch"', begin)
      script = root / "decision.sh"
      script.write_text('set -uo pipefail\nDIR="$PWD"\n' + text[begin:end])
      env = {"PATH": f"{root}:{os.environ['PATH']}"}
      for marker, stamp, probes, builds in [
        (None, "", 0, 0), (".device-built", "head", 1, 0),
        (".device-built", "stale", 1, 1), (".device-build-pending", "", 0, 1),
      ]:
        if marker:
          (root / "rust" / marker).write_text(stamp)
        result = subprocess.run(["bash", str(script)], env=env, cwd=root, text=True, capture_output=True, timeout=5, check=True)
        trace = root / "probes"
        self.assertEqual(trace.read_text().splitlines() if trace.exists() else [], ["probe"] * probes)
        trace.unlink(missing_ok=True)
        self.assertEqual(result.stdout.splitlines(), ["build"] * builds)
        if marker:
          (root / "rust" / marker).unlink()

  def test_launch_openpilot_clock_floor_runs_before_curl_and_advances_stale_clock(self) -> None:
    import re
    import tempfile

    text = LAUNCH.read_text(encoding="utf-8")
    m_floor = re.search(r"(ensure_clock_floor\(\) \{.*?\n\})", text, re.S)
    self.assertIsNotNone(m_floor)
    # In launch_openpilot.sh, ensure_clock_floor must be invoked before bootstrap_rust_runtime.
    loop_block = text.split("while ! runtime_ready; do", 1)[1].split("done", 1)[0]
    self.assertLess(loop_block.index("ensure_clock_floor"), loop_block.index("bootstrap_rust_runtime"))

    with tempfile.TemporaryDirectory() as td:
      tmp = Path(td)
      repo = tmp / "repo"
      repo.mkdir()
      for args in (
        ["init", "--quiet"],
        ["config", "user.name", "Test"],
        ["config", "user.email", "t@e"],
        ["config", "commit.gpgsign", "false"],
      ):
        subprocess.run(["git", "-C", str(repo), *args], check=True)
      (repo / "README").write_text("hi\n", encoding="utf-8")
      subprocess.run(["git", "-C", str(repo), "add", "README"], check=True)
      commit_ts = 1791158400
      git_env = dict(
        os.environ,
        GIT_AUTHOR_DATE=f"{commit_ts} +0000",
        GIT_COMMITTER_DATE=f"{commit_ts} +0000",
      )
      subprocess.run(["git", "-C", str(repo), "commit", "--quiet", "-m", "init"], check=True, env=git_env)

      # Prepare launcher copy + pending marker so non-AGNOS launch_openpilot.sh enters bootstrap loop.
      copy_launch = repo / "launch_openpilot.sh"
      copy_launch.write_text(text, encoding="utf-8")
      copy_launch.chmod(stat.S_IRWXU)
      (repo / "rust/bin").mkdir(parents=True)
      (repo / "rust/.device-build-pending").write_text("pending\n", encoding="utf-8")
      stub_launch = repo / "rust/bin/openpilot-launch"
      stub_launch.write_text("#!/usr/bin/env bash\nexit 1\n", encoding="utf-8")
      stub_launch.chmod(stat.S_IRWXU)

      # Verified local generation for offline fallback after curl fails.
      gen_dir = repo / "rust/.runtime-packages" / f"gen-{'a'*40}-{'b'*64}-prev"
      (gen_dir / "rust/bin").mkdir(parents=True)
      (gen_dir / "rust/runtime-manifest.json").write_text("{}\n", encoding="utf-8")
      gen_launch = gen_dir / "rust/bin/openpilot-launch"
      gen_launch.write_text(
        "#!/usr/bin/env bash\n"
        "if [[ ${1:-} == --verify-package ]]; then exit 0; fi\n"
        "printf 'FALLBACK_BOOT:%s\\n' \"$*\"\n",
        encoding="utf-8",
      )
      gen_launch.chmod(stat.S_IRWXU)

      events = tmp / "events.log"
      fake_bin = tmp / "bin"
      fake_bin.mkdir()
      (fake_bin / "date").write_text(
        "#!/usr/bin/env bash\n"
        "if [[ ${1:-} == -u && ${2:-} == +%s ]]; then echo \"${FAKE_NOW_TS:-1000}\"; exit 0; fi\n"
        "exec /bin/date \"$@\"\n",
        encoding="utf-8",
      )
      (fake_bin / "date").chmod(stat.S_IRWXU)
      (fake_bin / "sudo").write_text(
        "#!/usr/bin/env bash\n"
        f"echo \"SUDO:$*\" >> {shlex.quote(str(events))}\n",
        encoding="utf-8",
      )
      (fake_bin / "sudo").chmod(stat.S_IRWXU)
      (fake_bin / "curl").write_text(
        "#!/usr/bin/env bash\n"
        f"echo \"CURL:$*\" >> {shlex.quote(str(events))}\n"
        "exit 6\n",
        encoding="utf-8",
      )
      (fake_bin / "curl").chmod(stat.S_IRWXU)

      env = dict(
        os.environ,
        PATH=f"{fake_bin}:{os.environ['PATH']}",
        FAKE_NOW_TS="1000",
        SSIKSSIK_NO_BOOT_SPINNER="1",
        SSIKSSIK_OFFLINE_FALLBACK_ROOT=str(tmp / "no-standalone"),
      )
      res = subprocess.run(["bash", str(copy_launch)], cwd=repo, env=env, capture_output=True, text=True, timeout=10)
      self.assertEqual(res.returncode, 0, res.stderr)
      event_lines = events.read_text(encoding="utf-8").splitlines()
      self.assertGreaterEqual(len(event_lines), 2, event_lines)
      self.assertEqual(event_lines[0], f"SUDO:-n date -u -s @{commit_ts + 1}")
      self.assertTrue(event_lines[1].startswith("CURL:"), event_lines)
      self.assertIn(f"[build-time] Advancing clock from 1000 to {commit_ts + 1}", res.stdout)
      self.assertIn(f"FALLBACK_BOOT:--root {gen_dir.resolve()}", res.stdout)

      # When clock is already ahead of commit floor, sudo must NOT be called.
      events.unlink()
      env_ahead = dict(env, FAKE_NOW_TS=str(commit_ts + 60))
      res_ahead = subprocess.run(["bash", str(copy_launch)], cwd=repo, env=env_ahead, capture_output=True, text=True, timeout=10)
      self.assertEqual(res_ahead.returncode, 0, res_ahead.stderr)
      ahead_lines = events.read_text(encoding="utf-8").splitlines()
      self.assertFalse(any(line.startswith("SUDO:") for line in ahead_lines), ahead_lines)
      self.assertTrue(any(line.startswith("CURL:") for line in ahead_lines), ahead_lines)

      # Direct fail-safe check: ensure_clock_floor still succeeds when sudo is absent.
      no_sudo_script = "\n".join([
        "set -uo pipefail",
        f"DIR={shlex.quote(str(repo))}",
        "command() { if [[ ${1:-} == -v && ${2:-} == sudo ]]; then return 1; fi; builtin command \"$@\"; }",
        m_floor.group(1),
        "ensure_clock_floor",
      ])
      res_no_sudo = subprocess.run(["bash", "-c", no_sudo_script], env=env, capture_output=True, text=True, timeout=10)
      self.assertEqual(res_no_sudo.returncode, 0, res_no_sudo.stderr)

  def test_launch_openpilot_offline_fallback_verifies_integrity_and_blocks_tamper(self) -> None:
    import gzip
    import tempfile

    text = LAUNCH.read_text(encoding="utf-8")
    with tempfile.TemporaryDirectory() as td:
      tmp = Path(td)
      repo = tmp / "repo"
      repo.mkdir()
      for args in (
        ["init", "--quiet"],
        ["config", "user.name", "Test"],
        ["config", "user.email", "t@e"],
        ["config", "commit.gpgsign", "false"],
      ):
        subprocess.run(["git", "-C", str(repo), *args], check=True)
      (repo / "README").write_text("hi\n", encoding="utf-8")
      subprocess.run(["git", "-C", str(repo), "add", "README"], check=True)
      subprocess.run(["git", "-C", str(repo), "commit", "--quiet", "-m", "init"], check=True)
      head = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], text=True).strip()

      copy_launch = repo / "launch_openpilot.sh"
      copy_launch.write_text(text, encoding="utf-8")
      copy_launch.chmod(stat.S_IRWXU)
      (repo / "rust/bin").mkdir(parents=True)
      (repo / "rust/.device-build-pending").write_text("pending\n", encoding="utf-8")
      (repo / "rust/bin/openpilot-launch").write_text("#!/usr/bin/env bash\nexit 1\n", encoding="utf-8")
      (repo / "rust/bin/openpilot-launch").chmod(stat.S_IRWXU)
      py_stub = repo / "launch_chffrplus.sh"
      py_stub.write_text("#!/usr/bin/env bash\necho PYTHON_FALLBACK >&2\nexit 99\n", encoding="utf-8")
      py_stub.chmod(stat.S_IRWXU)

      # Verified local generation
      gen_dir = repo / "rust/.runtime-packages" / f"gen-{'c'*40}-{'d'*64}-ok"
      (gen_dir / "rust/bin").mkdir(parents=True)
      (gen_dir / "rust/runtime-manifest.json").write_text("{}\n", encoding="utf-8")
      gen_launch = gen_dir / "rust/bin/openpilot-launch"
      gen_launch.write_text(
        "#!/usr/bin/env bash\n"
        "if [[ ${1:-} == --verify-package ]]; then exit \"${VERIFY_RC:-0}\"; fi\n"
        "printf 'VERIFIED_OFFLINE_BOOT:%s\\n' \"$*\"\n",
        encoding="utf-8",
      )
      gen_launch.chmod(stat.S_IRWXU)

      fake_bin = tmp / "bin"
      fake_bin.mkdir()
      # Fake sleep breaks out of retry loop immediately by signaling the launcher process.
      (fake_bin / "sleep").write_text("#!/usr/bin/env bash\necho SLEEP_RETRY >&2\nkill -TERM \"$PPID\" 2>/dev/null || true\nexit 42\n", encoding="utf-8")
      (fake_bin / "sleep").chmod(stat.S_IRWXU)

      # Case 1: Offline curl (exit 7) + verified local generation -> boots verified local runtime.
      (fake_bin / "curl").write_text("#!/usr/bin/env bash\nexit 7\n", encoding="utf-8")
      (fake_bin / "curl").chmod(stat.S_IRWXU)
      base_env = dict(
        os.environ,
        PATH=f"{fake_bin}:{os.environ['PATH']}",
        SSIKSSIK_NO_BOOT_SPINNER="1",
        SSIKSSIK_OFFLINE_FALLBACK_ROOT=str(tmp / "no-standalone"),
      )
      res_ok = subprocess.run(["bash", str(copy_launch)], cwd=repo, env=base_env, capture_output=True, text=True, timeout=10)
      self.assertEqual(res_ok.returncode, 0, res_ok.stderr)
      self.assertIn("falling back to previously verified local Rust runtime", res_ok.stderr)
      self.assertIn(f"VERIFIED_OFFLINE_BOOT:--root {gen_dir.resolve()}", res_ok.stdout)
      self.assertNotIn("PYTHON_FALLBACK", res_ok.stderr)

      # Case 2: Offline curl (exit 7) + local generation fails --verify-package -> refuses fallback.
      res_unverified = subprocess.run(
        ["bash", str(copy_launch)],
        cwd=repo,
        env=dict(base_env, VERIFY_RC="1"),
        capture_output=True,
        text=True,
        timeout=10,
      )
      self.assertNotEqual(res_unverified.returncode, 0)
      self.assertIn("retrying in 15s", res_unverified.stderr)
      self.assertNotIn("VERIFIED_OFFLINE_BOOT", res_unverified.stdout)

      # Case 3: Tampered remote installer.gz (SHA-256 mismatch) -> NEVER falls back even though
      # a verified local generation exists!
      good_payload = b"legitimate-installer"
      tampered_gz = gzip.compress(b"tampered-installer")
      rel_json_data = json.dumps({
        "delta_files": {
          "rust/bin/openpilot-runtime-install": {
            "release_tag": f"runtime-{head}",
            "asset": "bin-openpilot-runtime-install.gz",
            "gz_sha256": "0" * 64,
            "sha256": hashlib.sha256(good_payload).hexdigest(),
          }
        }
      })
      rel_fixture = tmp / "rel.json"
      rel_fixture.write_text(rel_json_data, encoding="utf-8")
      gz_fixture = tmp / "tampered.gz"
      gz_fixture.write_bytes(tampered_gz)
      (fake_bin / "curl").write_text(
        "#!/usr/bin/env bash\n"
        "out=''\n"
        "url=''\n"
        "while [[ $# -gt 0 ]]; do\n"
        "  if [[ $1 == -o ]]; then out=$2; shift 2; continue; fi\n"
        "  url=$1; shift\n"
        "done\n"
        f"if [[ $url == *runtime-release.json ]]; then cp {shlex.quote(str(rel_fixture))} \"$out\"; exit 0; fi\n"
        f"cp {shlex.quote(str(gz_fixture))} \"$out\"; exit 0\n",
        encoding="utf-8",
      )
      (fake_bin / "curl").chmod(stat.S_IRWXU)
      # Provide sha256sum shim on macOS where only shasum may exist.
      (fake_bin / "sha256sum").write_text("#!/usr/bin/env bash\nexec shasum -a 256 \"$@\"\n", encoding="utf-8")
      (fake_bin / "sha256sum").chmod(stat.S_IRWXU)

      res_tamper = subprocess.run(
        ["bash", str(copy_launch)],
        cwd=repo,
        env=base_env,
        capture_output=True,
        text=True,
        timeout=10,
      )
      self.assertNotEqual(res_tamper.returncode, 0)
      self.assertIn("retrying in 15s", res_tamper.stderr)
      self.assertNotIn("falling back to previously verified local Rust runtime", res_tamper.stderr)
      self.assertNotIn("VERIFIED_OFFLINE_BOOT", res_tamper.stdout)


if __name__ == "__main__":
  unittest.main()
