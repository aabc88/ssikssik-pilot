import math
from types import SimpleNamespace

import pytest

from openpilot.selfdrive.controls.lib.latcontrol_angle import LatControlAngle, STEER_ANGLE_LAG_WINDOW_FRAMES


@pytest.mark.parametrize("limited", [False, True])
@pytest.mark.parametrize("curvature_limited", [False, True])
def test_saturation_respects_controller_output_limit(limited, curvature_limited):
  controller = LatControlAngle(SimpleNamespace(steerLimitTimer=0.4), None)
  state = SimpleNamespace(vEgo=15.0, steeringAngleDeg=0.0, steeringPressed=False)
  model = SimpleNamespace(get_steer_from_curvature=lambda *_args: 0.2)
  params = SimpleNamespace(roll=0.0, angleOffsetDeg=0.0)
  for _ in range(STEER_ANGLE_LAG_WINDOW_FRAMES + 50):
    _, _, status = controller.update(True, state, model, params, limited, 0.01, None, curvature_limited)
  assert status.saturated == (not limited)

  for _ in range(50):
    _, _, status = controller.update(False, state, model, params, False, 0.01, None, False)
  assert not status.saturated
  assert controller.sat_count == 0.0
  assert len(controller.angle_des_history) == 0


def test_saturation_hysteresis_suppresses_boundary_flicker_and_recovers_cleanly():
  controller = LatControlAngle(SimpleNamespace(steerLimitTimer=0.4), None)
  state = SimpleNamespace(vEgo=15.0, steeringAngleDeg=0.0, steeringPressed=False)
  params = SimpleNamespace(roll=0.0, angleOffsetDeg=0.0)
  # 4 deg desired vs 0 deg actual -> above 3 deg threshold.
  model_sat = SimpleNamespace(get_steer_from_curvature=lambda *_args: math.radians(4.0))
  # 2.5 deg desired vs 0 deg actual -> below 3 deg threshold.
  model_ok = SimpleNamespace(get_steer_from_curvature=lambda *_args: math.radians(2.5))

  # Lag grace fills for STEER_ANGLE_LAG_WINDOW_FRAMES, then genuine sustained saturation
  # reaches True right at steerLimitTimer (40 frames = 0.40s).
  trigger_frame = STEER_ANGLE_LAG_WINDOW_FRAMES + 39
  for i in range(trigger_frame + 1):
    _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
    assert status.saturated == (i == trigger_frame)

  # Alternating 1-4 frame dips below threshold (10-40ms bursts) must NOT flicker OFF.
  for cycle in range(8):
    for _ in range(1 + (cycle % 4)):
      _, _, status = controller.update(True, state, model_ok, params, False, 0.01, None, False)
      assert status.saturated
    for _ in range(4):
      _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
      assert status.saturated

  # Sustained recovery clears cleanly within the hysteresis band (wait for lag echo to pass).
  cleared = False
  for _ in range(STEER_ANGLE_LAG_WINDOW_FRAMES + 25):
    _, _, status = controller.update(True, state, model_ok, params, False, 0.01, None, False)
    if not status.saturated:
      cleared = True
      break
  assert cleared

  # Brief 1-4 frame re-saturation spike after clearing must NOT flicker back ON.
  for _ in range(4):
    _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
    assert not status.saturated


def test_saturation_clears_immediately_on_override_inactive_or_low_speed():
  params = SimpleNamespace(roll=0.0, angleOffsetDeg=0.0)
  model_sat = SimpleNamespace(get_steer_from_curvature=lambda *_args: math.radians(5.0))

  for trigger in ("override", "inactive", "low_speed"):
    controller = LatControlAngle(SimpleNamespace(steerLimitTimer=0.4), None)
    state = SimpleNamespace(vEgo=15.0, steeringAngleDeg=0.0, steeringPressed=False)
    for _ in range(STEER_ANGLE_LAG_WINDOW_FRAMES + 40):
      _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
    assert status.saturated

    if trigger == "override":
      state.steeringPressed = True
      _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
      assert len(controller.angle_des_history) == 0
    elif trigger == "inactive":
      _, _, status = controller.update(False, state, model_sat, params, False, 0.01, None, False)
      assert len(controller.angle_des_history) == 0
    else:
      state.vEgo = 4.5
      _, _, status = controller.update(True, state, model_sat, params, False, 0.01, None, False)
    assert not status.saturated


def test_saturation_ignores_normal_low_speed_phase_lag_and_fast_reversal():
  controller = LatControlAngle(SimpleNamespace(steerLimitTimer=0.4), None)
  params = SimpleNamespace(roll=0.0, angleOffsetDeg=0.0)
  # Smooth EV4 corner: desired ramps at 35 deg/s, actual tracks cleanly with 0.14s phase lag
  # (instantaneous error is 4.9 deg > 3.0 deg threshold, lag error is ~0.35 deg).
  v_ego = 26.2 / 3.6
  for i in range(150):
    des = 25.0 + 0.35 * i
    act = 25.0 + 0.35 * max(0.0, i - 14)
    state = SimpleNamespace(vEgo=v_ego, steeringAngleDeg=act, steeringPressed=False)
    model = SimpleNamespace(get_steer_from_curvature=lambda *_args, d=des: math.radians(d))
    _, _, status = controller.update(True, state, model, params, False, 0.01, None, False)
    assert not status.saturated, f"false saturation at frame {i} (des={des:.1f}, act={act:.1f})"

  # Fast reversal across actual angle: desired jumps from +35 to -5 while actual is +24.
  # Opposite signs between current error and lagged error must not trigger saturation.
  for i in range(12):
    des = -5.0
    act = 24.0 - 1.0 * i
    state = SimpleNamespace(vEgo=v_ego, steeringAngleDeg=act, steeringPressed=False)
    model = SimpleNamespace(get_steer_from_curvature=lambda *_args, d=des: math.radians(d))
    _, _, status = controller.update(True, state, model, params, False, 0.01, None, False)
    assert not status.saturated


def test_saturation_fires_promptly_on_sustained_angle_stall():
  controller = LatControlAngle(SimpleNamespace(steerLimitTimer=0.4), None)
  params = SimpleNamespace(roll=0.0, angleOffsetDeg=0.0)
  v_ego = 26.0 / 3.6
  # Warm up in a normal ramp before stalling near 64.7 deg (mirrors 00000490 seg12 753.9..754.4).
  for i in range(110):
    des = 45.0 + 0.55 * i
    act = min(64.7, 45.0 + 0.55 * max(0.0, i - 14))
    state = SimpleNamespace(vEgo=v_ego, steeringAngleDeg=act, steeringPressed=False)
    model = SimpleNamespace(get_steer_from_curvature=lambda *_args, d=des: math.radians(d))
    _, _, status = controller.update(True, state, model, params, False, 0.01, None, False)
  assert status.saturated
