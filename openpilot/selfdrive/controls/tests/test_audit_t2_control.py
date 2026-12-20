"""Regression tests for issue #119 Track 2 (Control, Safety, CAN & Clock)."""
import importlib
import math
import sys
import types
import unittest
from types import SimpleNamespace
from unittest import mock


def _install_stubs():
  from pathlib import Path
  root = Path(__file__).resolve().parents[4]

  if "numpy" not in sys.modules:
    np = types.ModuleType("numpy")
    np.float32 = float
    def _interp(x, xp, fp):
      if x <= xp[0]:
        return fp[0]
      if x >= xp[-1]:
        return fp[-1]
      for i in range(len(xp) - 1):
        if xp[i] <= x <= xp[i + 1]:
          t = (x - xp[i]) / (xp[i + 1] - xp[i])
          return fp[i] + t * (fp[i + 1] - fp[i])
      return fp[-1]
    np.interp = _interp
    np.asarray = lambda x, dtype=None: SimpleNamespace(reshape=lambda *_: SimpleNamespace(tolist=lambda: list(x)))
    np.array = lambda x, dtype=None: list(x)
    np.diff = lambda a: [a[i + 1] - a[i] for i in range(len(a) - 1)]
    sys.modules["numpy"] = np

  if "opendbc.car" not in sys.modules:
    pkg = types.ModuleType("opendbc.car")
    pkg.DT_CTRL = 0.01
    pkg.__path__ = [str(root / "opendbc_repo/opendbc/car")]
    op = sys.modules.setdefault("opendbc", types.ModuleType("opendbc"))
    if not hasattr(op, "__path__"):
      op.__path__ = [str(root / "opendbc_repo/opendbc")]
    sys.modules["opendbc.car"] = pkg

  if "openpilot.selfdrive.modeld.parallax" not in sys.modules:
    px_pkg = types.ModuleType("openpilot.selfdrive.modeld.parallax")
    px_pkg.PARALLAX_SHA = "dummy-sha"
    px_pkg.__path__ = [str(root / "openpilot/selfdrive/modeld/parallax")]
    sys.modules.setdefault("openpilot.selfdrive", types.ModuleType("openpilot.selfdrive"))
    sys.modules.setdefault("openpilot.selfdrive.modeld", types.ModuleType("openpilot.selfdrive.modeld"))
    sys.modules["openpilot.selfdrive.modeld.parallax"] = px_pkg


def _load_latcontrol_module():
  _install_stubs()
  # Only inject minimal stubs for modules unavailable in bare macOS Python.
  missing = {}
  def _stub(name, **attrs):
    if name not in sys.modules:
      mod = types.ModuleType(name)
      for k, v in attrs.items():
        setattr(mod, k, v)
      missing[name] = mod
      sys.modules[name] = mod

  class _LatState:
    active = False
    p = i = d = f = output = actualLateralAccel = desiredLateralAccel = 0.0
    saturated = False

  _stub("openpilot.cereal", log=SimpleNamespace(
    ControlsState=SimpleNamespace(LateralTorqueState=SimpleNamespace(new_message=_LatState))
  ))
  _stub("openpilot.common.filter_simple", FirstOrderFilter=object)
  _stub("openpilot.selfdrive.modeld.constants", ModelConstants=SimpleNamespace(T_IDXS=[0.0, 0.1, 0.2]))
  _stub("openpilot.selfdrive.controls.lib.drive_helpers", CONTROL_N=1)
  _stub("opendbc.car.interfaces", LatControlInputs=lambda *a, **kw: SimpleNamespace(args=a, kw=kw))
  _stub("opendbc.car.vehicle_model", ACCELERATION_DUE_TO_GRAVITY=9.81)
  class _BaseLat:
    def __init__(self, CP, CI):
      self.steer_max = 1.0
    def _check_saturation(self, *a, **kw):
      return False
  _stub("openpilot.selfdrive.controls.lib.latcontrol", LatControl=_BaseLat)
  class _PID:
    def __init__(self, kp, ki, k_f=0.0, pos_limit=1.0, neg_limit=-1.0):
      self._k_p = [[0], [kp]]
      self._k_i = [[0], [ki]]
      self._k_d = [[0], [0.0]]
      self.k_f = k_f
      self.p = self.i = self.d = self.f = 0.0
    def update(self, error, feedforward=0.0, speed=0.0, freeze_integrator=False):
      self.p = error * self._k_p[1][0]
      self.f = feedforward * self.k_f
      return self.p + self.f
  _stub("openpilot.common.pid", PIDController=_PID)
  _stub("openpilot.common.params", Params=lambda: SimpleNamespace(
    get_int=lambda k: 0, get_float=lambda k: 0.0
  ))
  try:
    return importlib.import_module("openpilot.selfdrive.controls.lib.latcontrol_torque")
  finally:
    pass


class TestTrack2Audit(unittest.TestCase):
  def test_time_helpers_boottime_fallback(self):
    from openpilot.common import time_helpers
    fake_time = SimpleNamespace(
      CLOCK_BOOTTIME=7,
      CLOCK_MONOTONIC=1,
      clock_gettime=lambda c: 1200.5 if c == 7 else 200.5,
      clock_gettime_ns=lambda c: 1200_500_000_000 if c == 7 else 200_500_000_000,
    )
    with mock.patch.object(time_helpers, "time", fake_time):
      self.assertEqual(time_helpers.boottime(), 1200.5)
      self.assertEqual(time_helpers.boottime_ns(), 1200_500_000_000)

  def test_shudder_damping_guards_non_finite_values(self):
    _install_stubs()
    shudder = importlib.import_module("opendbc.car.hyundai.shudder_damping")

    smoother = shudder.AngleStepSmoother(gt=True)
    self.assertEqual(smoother.update(10.0, 5.0, True), 10.0)
    self.assertTrue(math.isfinite(smoother.update(math.nan, 5.0, True)))
    self.assertTrue(math.isfinite(smoother.update(12.0, math.inf, True)))
    self.assertTrue(math.isfinite(smoother.update(14.0, 5.0, True)))

    damper = shudder.ShudderDamper(250.0)
    self.assertEqual(damper.update(50.0, 5.0, True), 250.0)
    self.assertEqual(damper.update(math.nan, 5.0, True), 250.0)
    self.assertTrue(math.isfinite(damper.energy))
    self.assertEqual(damper.update(1e200, 5.0, True), 250.0)
    self.assertTrue(math.isfinite(damper.energy))

  def test_parallax_policy_uses_boottime_offset_for_timestamp_eof(self):
    _install_stubs()
    policy = importlib.import_module("openpilot.selfdrive.modeld.parallax.policy")
    suspend_s = 1000.0
    mono_now = 100.0
    boot_now = mono_now + suspend_s

    class _SM:
      valid = {"liveCalibration": True, "carState": True, "controlsState": True}
      alive = dict(valid)
      recv_time = {"carState": mono_now - 0.02, "controlsState": mono_now - 0.02}
      def __getitem__(self, key):
        if key == "carState":
          return SimpleNamespace(gearShifter="drive", vEgo=10.0, standstill=False, vEgoRaw=10.0)
        return SimpleNamespace(curvature=0.0)

    main = SimpleNamespace(timestamp_eof=int((boot_now - 0.02) * 1e9), timestamp_sof=1000)
    extra = SimpleNamespace(timestamp_sof=1000)
    fake_time = SimpleNamespace(
      CLOCK_BOOTTIME=7,
      CLOCK_MONOTONIC=1,
      clock_gettime=lambda c: boot_now if c == 7 else mono_now,
    )
    with mock.patch.object(policy, "time", fake_time):
      self.assertTrue(policy.valid_input(2, _SM(), main, extra, True, mono_now))
      stale_main = SimpleNamespace(timestamp_eof=int((mono_now - 0.02) * 1e9), timestamp_sof=1000)
      self.assertFalse(policy.valid_input(2, _SM(), stale_main, extra, True, mono_now))

  def test_parallax_sensors_audio_uses_boottime_ns(self):
    _install_stubs()
    sensors = importlib.import_module("openpilot.selfdrive.modeld.parallax.sensors")
    captured = []

    class _Audio:
      total = 0
      def step(self, frames, alerts, t_read, log_fn):
        captured.append(t_read)
        return ("ok", True)
      def reset(self):
        pass

    s = sensors.Sensors(SimpleNamespace(), SimpleNamespace(exception=lambda *_: None, error=lambda *_: None))
    s.audio = _Audio()
    s.mic = object()
    s.alert = object()
    s.drain = lambda _: []
    with mock.patch.object(sensors, "boottime_ns", return_value=999_000_000_000):
      self.assertEqual(s.read_audio(active=True), ("ok", True))
    self.assertEqual(captured, [999_000_000_000])

  def test_latcontrol_torque_zero_speed_and_custom_reset(self):
    mod = _load_latcontrol_module()

    class _TorqueParams:
      kp = 0.5
      ki = 0.1
      kf = 1.0
      useSteeringAngle = False
      steeringAngleDeadzoneDeg = 0.0
      latAccelFactor = 2.0
      latAccelOffset = 0.1
      friction = 0.05
      def as_builder(self):
        return self

    CP = SimpleNamespace(lateralTuning=SimpleNamespace(torque=_TorqueParams()))
    CI = SimpleNamespace(
      use_nnff=False,
      use_nnff_lite=False,
      torque_from_lateral_accel=lambda: (lambda inputs, tp, *a, **kw: inputs.args[0] / tp.latAccelFactor),
    )
    ctrl = mod.LatControlTorque(CP, CI)

    values = {"LateralTorqueCustom": 1, "LateralTorqueAccelFactor": 4000.0, "LateralTorqueFriction": 200.0,
              "LateralTorqueKpV": 90.0, "LateralTorqueKiV": 30.0, "LateralTorqueKf": 200.0, "LateralTorqueKd": 10.0}
    ctrl.params = SimpleNamespace(get_int=lambda k: int(values[k]), get_float=lambda k: float(values[k]))

    cs = SimpleNamespace(vEgo=0.0, aEgo=0.0, steeringAngleDeg=0.0, steeringRateDeg=0.0, steeringPressed=False)
    vm = SimpleNamespace(get_steer_from_curvature=lambda *a: 0.0, calc_curvature=lambda *a: 0.0)
    params = SimpleNamespace(roll=0.0, angleOffsetDeg=0.0)
    cc = SimpleNamespace(angularVelocity=[0.0, 0.0, 0.5], orientationNED=[0.0, 0.0, 0.0])

    # Run at frame 10 with custom=1 and vEgo=0.0: must not divide by zero and applies custom values.
    ctrl.frame = 9
    torque, _, _ = ctrl.update(True, cs, vm, params, False, 0.0, cc, False)
    self.assertTrue(math.isfinite(torque))
    self.assertEqual(ctrl.torque_params.latAccelFactor, 4.0)
    self.assertEqual(ctrl.pid._k_p, [[0], [0.9]])

    # Transition 1 -> 0 must reset defaults AND PID gains.
    values["LateralTorqueCustom"] = 0
    ctrl.frame = 19
    ctrl.update(True, cs, vm, params, False, 0.0, cc, False)
    self.assertEqual(ctrl.torque_params.latAccelFactor, 2.0)
    self.assertEqual(ctrl.torque_params.friction, 0.05)
    self.assertEqual(ctrl.torque_params.latAccelOffset, 0.1)
    self.assertEqual(ctrl.pid._k_p, [[0], [0.5]])
    self.assertEqual(ctrl.pid._k_i, [[0], [0.1]])
    self.assertEqual(ctrl.pid.k_f, 1.0)
    self.assertEqual(ctrl.pid._k_d, [[0], [0.0]])


if __name__ == "__main__":
  unittest.main()
