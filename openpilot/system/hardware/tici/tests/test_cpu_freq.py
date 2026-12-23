from unittest.mock import patch

import pytest

from openpilot.cereal import log
from openpilot.system.hardware.base import next_cpu_thermal_cap
from openpilot.system.hardware.tici import hardware as tici_hw
from openpilot.system.hardware.tici.hardware import Tici

CPU = "/sys/devices/system/cpu/cpufreq"
GPU = "/sys/class/kgsl/kgsl-3d0"
FAKE_SYSFS = {
  f"{CPU}/policy0/cpuinfo_max_freq": "1766400\n",
  f"{CPU}/policy4/cpuinfo_max_freq": "2803200\n",
}
STOCK_GPU = [(f"{GPU}/max_pwrlevel", "1"), (f"{GPU}/min_pwrlevel", "1"), (f"{GPU}/devfreq/governor", "performance")]
UNLOCKED_GPU = [(f"{GPU}/min_pwrlevel", "0"), (f"{GPU}/max_pwrlevel", "0"), (f"{GPU}/devfreq/governor", "performance")]


@pytest.fixture
def sysfs():
  writes = []
  tici = Tici.__new__(Tici)
  tici.amplifier = None
  with patch.object(tici_hw, "sudo_read", side_effect=FAKE_SYSFS.__getitem__), \
       patch.object(tici_hw, "sudo_write", side_effect=lambda v, p: writes.append((p, v))), \
       patch.object(tici_hw, "affine_irq"):
    yield tici, writes


def test_driving_clocks_always_match_stock_openpilot(sysfs):
  tici, writes = sysfs
  tici.set_power_save(False)
  written = dict(writes)
  for policy in ("policy0", "policy4"):
    assert written[f"{CPU}/{policy}/scaling_governor"] == "performance"
    assert written[f"{CPU}/{policy}/scaling_max_freq"] == "1689600"
  assert [w for w in writes if GPU in w[0]] == STOCK_GPU


def test_build_clocks_unlock_then_return_to_stock_in_safe_order(sysfs):
  tici, writes = sysfs
  tici.set_build_clocks(True)
  assert writes == [
    (f"{CPU}/policy0/scaling_max_freq", "1766400"), (f"{CPU}/policy4/scaling_max_freq", "2803200"), *UNLOCKED_GPU,
  ]
  writes.clear()
  tici.set_build_clocks(False)
  assert writes == [
    (f"{CPU}/policy0/scaling_max_freq", "1689600"), (f"{CPU}/policy4/scaling_max_freq", "1689600"), *STOCK_GPU,
  ]


def test_next_cpu_thermal_cap_hysteresis():
  green = log.DeviceState.ThermalStatus.green
  yellow = log.DeviceState.ThermalStatus.yellow

  assert not next_cpu_thermal_cap(False, 56.0, green)
  assert not next_cpu_thermal_cap(False, 75.0, green)
  assert next_cpu_thermal_cap(False, 80.0, green)
  assert next_cpu_thermal_cap(False, 72.0, yellow)
  assert next_cpu_thermal_cap(True, 74.0, green)
  assert not next_cpu_thermal_cap(True, 70.0, green)
