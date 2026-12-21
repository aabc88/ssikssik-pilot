from collections import deque
import math

from openpilot.cereal import log
from openpilot.common.realtime import DT_CTRL
from openpilot.selfdrive.controls.lib.latcontrol import LatControl

STEER_ANGLE_SATURATION_THRESHOLD = 3.0  # Degrees
STEER_ANGLE_LAG_WINDOW_S = 0.15  # Matched to EV4 EPS phase lag (~0.14-0.15 s)
STEER_ANGLE_LAG_WINDOW_FRAMES = max(1, round(STEER_ANGLE_LAG_WINDOW_S / DT_CTRL))


class LatControlAngle(LatControl):
  def __init__(self, CP, CI):
    super().__init__(CP, CI)
    self.sat_check_min_speed = 5.
    self.angle_des_history = deque(maxlen=STEER_ANGLE_LAG_WINDOW_FRAMES)

  def reset(self):
    super().reset()
    self.angle_des_history.clear()

  def update(self, active, CS, VM, params, steer_limited_by_controls, desired_curvature, CC, curvature_limited, model_data=None):  
    angle_log = log.ControlsState.LateralAngleState.new_message()

    if not active:
      self.saturated = False
      self.angle_des_history.clear()
      angle_log.active = False
      angle_steers_des = float(CS.steeringAngleDeg)
      angle_control_saturated = False
    else:
      angle_log.active = True
      angle_steers_des = math.degrees(VM.get_steer_from_curvature(-desired_curvature, CS.vEgo, params.roll))
      angle_steers_des += params.angleOffsetDeg
      if CS.steeringPressed:
        self.angle_des_history.clear()
        angle_control_saturated = False
      else:
        err = angle_steers_des - CS.steeringAngleDeg
        if len(self.angle_des_history) == STEER_ANGLE_LAG_WINDOW_FRAMES:
          lag_err = self.angle_des_history[0] - CS.steeringAngleDeg
          angle_control_saturated = (
            abs(err) > STEER_ANGLE_SATURATION_THRESHOLD and
            abs(lag_err) > STEER_ANGLE_SATURATION_THRESHOLD and
            err * lag_err > 0.0
          )
        else:
          angle_control_saturated = False
        self.angle_des_history.append(angle_steers_des)

    angle_log.saturated = bool(self._check_saturation(angle_control_saturated, CS, steer_limited_by_controls, curvature_limited))
    angle_log.steeringAngleDeg = float(CS.steeringAngleDeg)
    angle_log.steeringAngleDesiredDeg = float(angle_steers_des) if not CS.steeringPressed else float(CS.steeringAngleDeg)
    return 0, float(angle_steers_des), angle_log
