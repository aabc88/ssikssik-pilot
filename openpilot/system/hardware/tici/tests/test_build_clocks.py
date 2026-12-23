from types import SimpleNamespace

import pytest

from openpilot.system.hardware.tici import build_clocks
from openpilot.system.hardware.tici.build_clocks import monitor


@pytest.fixture(autouse=True)
def fan_gpio(mocker):
  direction, value = mocker.Mock(), mocker.Mock()
  direction.read_text.return_value, value.read_text.return_value = "in", "1"

  def set_direction(state):
    direction.read_text.return_value = "in" if state == "in" else "out"
    if state != "in":
      value.read_text.return_value = "1" if state == "high" else "0"

  direction.write_text.side_effect = set_direction
  pin = mocker.MagicMock()
  pin.__truediv__.side_effect = {"direction": direction, "value": value}.__getitem__
  mocker.patch.object(build_clocks, "FAN_GPIO", pin)
  return direction, value


def hardware_with_temp(mocker, sample):
  board = mocker.Mock()
  board.get_device_type.return_value = "mici"
  zone = mocker.Mock()
  zone.read.side_effect = sample
  board.get_thermal_config.return_value = SimpleNamespace(cpu=[zone], gpu=[], memory=mocker.Mock(read=lambda: 50), pmic=[])
  return board


def test_build_clocks_follow_heat_then_restore_stock(mocker):
  board = hardware_with_temp(mocker, [65, 75, 80, 76, 70])
  monitor(board, mocker.Mock(side_effect=[False, False, False, False, False, True]))
  assert board.set_build_clocks.call_args_list == [mocker.call(True), mocker.call(False), mocker.call(True), mocker.call(False)]


@pytest.mark.parametrize("bad_temp", [0, 83, OSError(), ValueError()])
def test_unavailable_or_hot_sensor_stays_capped_even_on_exit(mocker, bad_temp):
  board = hardware_with_temp(mocker, [bad_temp])
  monitor(board, mocker.Mock(side_effect=[False, True]))
  assert board.set_build_clocks.call_args_list == [mocker.call(False), mocker.call(False)]


def test_clock_write_failure_keeps_fan_on_and_rechecks_temperature(fan_gpio, mocker):
  direction, value = fan_gpio
  direction.read_text.return_value = "in"
  board = hardware_with_temp(mocker, [60, 83])
  board.set_build_clocks.side_effect = [OSError(22, "offline"), None, None]
  reads = []
  def finished(timeout):
    if timeout:
      reads.append(value.read_text())
    return len(reads) == 2
  monitor(board, finished)
  assert reads == ["1", "1"]
  assert board.set_build_clocks.call_args_list == [mocker.call(True), mocker.call(False), mocker.call(False)]
  assert direction.write_text.call_args_list == [mocker.call("high"), mocker.call("in")]


@pytest.mark.parametrize("unlocked", [True, False])
def test_clock_write_failure_still_applies_other_domains(mocker, unlocked):
  board = build_clocks.Tici()
  cpu = mocker.patch.object(board, "_apply_cpu_max_freq", side_effect=[OSError(22, "offline"), None])
  gpu = mocker.patch.object(board, "_apply_gpu_pwrlevel")
  with pytest.raises(OSError, match="offline"):
    board.set_build_clocks(unlocked)
  assert cpu.call_args_list == [mocker.call("0", unlocked), mocker.call("4", unlocked)]
  gpu.assert_called_once_with(unlocked)


def test_interrupted_build_restores_stock(mocker):
  board = hardware_with_temp(mocker, [60])
  with pytest.raises(InterruptedError):
    monitor(board, mocker.Mock(side_effect=[False, InterruptedError]))
  assert board.set_build_clocks.call_args_list == [mocker.call(True), mocker.call(False)]


@pytest.mark.parametrize("model,finished", [("mici", True), ("tici", False)])
def test_finished_build_and_other_boards_do_not_change_clocks(mocker, model, finished):
  board = hardware_with_temp(mocker, [])
  board.get_device_type.return_value = model
  monitor(board, lambda _: finished)
  board.set_build_clocks.assert_not_called()


@pytest.mark.parametrize("initial,level,restore", [("in", "1", "in"), ("out", "0", "low"), ("out", "1", "high")])
def test_boot_fan_restores_gpio_even_on_build_failure(fan_gpio, mocker, initial, level, restore):
  direction, value = fan_gpio
  direction.read_text.return_value, value.read_text.return_value = initial, level
  with pytest.raises(InterruptedError), build_clocks.boot_fan() as enabled:
    assert enabled and value.read_text() == "1"
    raise InterruptedError
  assert direction.write_text.call_args_list == [mocker.call("high"), mocker.call(restore)]


def test_build_stays_capped_if_fan_request_fails(fan_gpio, mocker):
  direction, _ = fan_gpio
  direction.write_text.side_effect = PermissionError
  board = hardware_with_temp(mocker, [55])
  monitor(board, mocker.Mock(side_effect=[False, True]))
  assert board.set_build_clocks.call_args_list == [mocker.call(False), mocker.call(False)]


def test_launch_chffrplus_boot_clocks_lifecycle_and_sconstruct_dedup(tmp_path):
  import os
  import re
  import shlex
  import subprocess
  import sys
  import time
  from pathlib import Path

  repo = Path(__file__).resolve().parents[5]
  sconstruct = (repo / "SConstruct").read_text(encoding="utf-8")
  assert 'os.environ.get("SSIKSSIK_BOOT_CLOCKS_ACTIVE") != "1"' in sconstruct

  launcher_text = (repo / "launch_chffrplus.sh").read_text(encoding="utf-8")
  start_pos = launcher_text.index("start_boot_clocks\n")
  stop_pos = launcher_text.index("stop_boot_clocks\n  start_big_model_update\n  if ! run_startup_command start_manager")
  assert start_pos < stop_pos
  assert "exec 7>&- 9>&-\n    unset CARROT_BOOT_LOCK_FD\n    start_ssikssik_web" in launcher_text
  assert "stop_boot_clocks" in launcher_text.split("function show_startup_failure", 1)[1].split("function start_jetlink_usb", 1)[0]

  m_fns = re.search(r"(BOOT_CLOCKS_PID=\"\".*?function stop_boot_clocks \{.*?\n\})", launcher_text, re.S)
  assert m_fns is not None
  events = tmp_path / "events.log"
  fake_pkg = tmp_path / "py"
  (fake_pkg / "openpilot/cereal").mkdir(parents=True)
  (fake_pkg / "openpilot/system/hardware/tici").mkdir(parents=True)
  for pkg_dir in (
    fake_pkg / "openpilot",
    fake_pkg / "openpilot/cereal",
    fake_pkg / "openpilot/system",
    fake_pkg / "openpilot/system/hardware",
    fake_pkg / "openpilot/system/hardware/tici",
  ):
    (pkg_dir / "__init__.py").write_text("", encoding="utf-8")
  (fake_pkg / "openpilot/cereal/log.py").write_text("pass\n", encoding="utf-8")
  (fake_pkg / "openpilot/system/hardware/tici/build_clocks.py").write_text(
    "import os, sys\n"
    f"ev = {str(events)!r}\n"
    "def is_open(fd):\n"
    "  try:\n"
    "    os.fstat(fd)\n"
    "    return True\n"
    "  except OSError:\n"
    "    return False\n"
    "with open(ev, 'a') as f:\n"
    "  f.write(f'START:fd6={is_open(6)},fd9={is_open(9)}\\n')\n"
    "sys.stdin.read()\n"
    "with open(ev, 'a') as f:\n"
    "  f.write('RESTORED\\n')\n",
    encoding="utf-8",
  )

  lock_file = tmp_path / "repo.lock"
  script = "\n".join([
    "set -euo pipefail",
    f"exec 9>{shlex.quote(str(lock_file))}",
    m_fns.group(1),
    "trap stop_boot_clocks EXIT",
    "SSIKSSIK_BOOT_CLOCKS_TEST=1 start_boot_clocks",
    'test "${SSIKSSIK_BOOT_CLOCKS_ACTIVE:-0}" = "1"',
    "( exec 7>&- 9>&-; sleep 1.5 ) & bg_pid=$!",
    "sleep 0.15",
    f"echo BOOT_WORK_DONE >> {shlex.quote(str(events))}",
    "stop_boot_clocks",
    'test "${SSIKSSIK_BOOT_CLOCKS_ACTIVE:-0}" = "0"',
    "kill \"$bg_pid\" 2>/dev/null || true",
    "wait \"$bg_pid\" 2>/dev/null || true",
  ])
  env = dict(os.environ, PYTHONPATH=str(fake_pkg), PATH=f"{Path(sys.executable).parent}:{os.environ.get('PATH', '')}")
  t0 = time.monotonic()
  res = subprocess.run(["bash", "-c", script], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=10)
  elapsed = time.monotonic() - t0
  assert res.returncode == 0, res.stderr
  assert elapsed < 1.5, f"stop_boot_clocks took {elapsed:.2f}s (expected prompt EOF exit)"
  assert events.read_text(encoding="utf-8").splitlines() == [
    "START:fd6=False,fd9=False",
    "BOOT_WORK_DONE",
    "RESTORED",
  ]
