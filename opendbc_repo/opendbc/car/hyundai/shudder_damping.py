"""EV4 low-speed steering shudder mitigation that keeps full LKAS angle torque.

Two independent pieces, both driven at DT_CTRL (100 Hz):

AngleStepSmoother
  card publishes carOutput on every CAN tick, but carControl arrives late or in
  bursts, so the 0xCB angle repeats for 1-4 ticks and then jumps. During fast
  low-speed steering this staircase excites the EV4 column's 9-10 Hz mode. A
  short first-order filter below 50 km/h removes most of it.

ShudderDamper
  Full torque (250) can still self-excite the MDPS angle loop at 9-10 Hz after
  a road input even with a constant command. We watch the column torque for a
  sustained 6-16 Hz alternating oscillation and only then briefly drop the
  torque ceiling, ramping straight back to full authority once it is gone.
"""
from collections import deque
import math

import numpy as np

from opendbc.car import DT_CTRL

# --- low-speed 0xCB step smoothing ---
# Replay of 34/35/000001df--6: a 15-18 ms first-order filter cuts the 7-13 Hz
# step content by ~33% and 13-50 Hz by ~65% for ~0.2 deg of lag. Extrapolating
# stale ticks was tried and doubled the 7-13 Hz content (bursty carControl).
SMOOTH_SPEED_BP = [0.0, 11.1, 13.9]  # m/s (0, 40, 50 km/h)
SMOOTH_TAU_V = [0.018, 0.015, 0.0]

# --- shudder detection on STEERING_COL_TORQUE ---
HP_TAU = 0.03            # s, high-pass corner ~5.3 Hz removes driver/slow torque
ENERGY_TAU = 0.10        # s, band-energy smoothing
FLIP_DEADBAND = 12.0     # torque units, Schmitt deadband for sign flips
FLIP_WINDOW = int(0.4 / DT_CTRL)
FLIP_MIN_INTERVAL = 3    # ticks (<=16.7 Hz)
FLIP_MAX_INTERVAL = 8    # ticks (>=6.25 Hz)
FLIP_MIN_COUNT = 5       # qualifying half-periods inside the window
RMS_ENTER = 30.0         # quiet OP driving 7-11, manual 9, shudder p90 72
RMS_HOLD = 18.0          # keep damping while still ringing above this

# --- damping action ---
DAMP_HOLD = int(0.3 / DT_CTRL)
DAMP_SPEED_BP = [8.3, 16.7]          # m/s (30, 60 km/h)
DAMP_TORQUE_V = [150.0, 190.0]
DAMP_RATE_DOWN = 10.0                # per tick, ~0.1 s from 250 to 150
DAMP_RATE_UP = 4.0                   # per tick, ~0.25 s back to 250


class AngleStepSmoother:
  def __init__(self, *, gt=False):
    self.gt = gt
    self.history = deque(maxlen=10)
    self.reset()

  def reset(self):
    self.history.clear()
    self.value = None

  def update(self, target: float, v_ego: float, active: bool) -> float:
    if not (math.isfinite(target) and math.isfinite(v_ego)):
      self.history.clear()
      return self.value if (self.value is not None and math.isfinite(self.value)) else 0.0
    tau = float(np.interp(v_ego, SMOOTH_SPEED_BP, SMOOTH_TAU_V))
    if not active or self.value is None or tau <= 0.0:
      self.history.clear()
      self.value = target
      return target
    self.value += DT_CTRL / (tau + DT_CTRL) * (target - self.value)
    if not self.gt:
      return self.value

    # Five ticks are half a cycle at 10 Hz. The second difference cancels
    # constant-rate turns. Use only uncorrected samples, never extrapolate.
    blend = max(0., min(1., (40. - v_ego * 3.6) / 10.))
    if not blend:
      self.history.clear()
      return self.value
    correction = 0.
    if len(self.history) == 10:
      middle, oldest = self.history[5], self.history[0]
      delta = 0.1 * (2. * middle - oldest - self.value)
      # Stay within the span from the current angle to the midpoint.
      span = middle - self.value
      bounded = max(min(span, 0.), min(max(span, 0.), delta))
      correction = max(-0.25, min(0.25, bounded))
    self.history.append(self.value)
    return self.value + blend * correction


class ShudderDamper:
  def __init__(self, full_torque: float):
    self.full_torque = float(full_torque)
    self.reset()

  def reset(self):
    self.lp = None
    self.energy = 0.0
    self.flip_sign = 0
    self.last_flip = None
    self.flips = deque()
    self.frame = 0
    self.hold = 0
    self.cap = self.full_torque
    self.active = False

  @property
  def rms(self) -> float:
    return math.sqrt(self.energy)

  def _detect(self, torque: float) -> bool:
    if self.lp is None:
      self.lp = torque
    self.lp += DT_CTRL / (HP_TAU + DT_CTRL) * (torque - self.lp)
    hp = torque - self.lp
    self.energy += DT_CTRL / (ENERGY_TAU + DT_CTRL) * (hp * hp - self.energy)

    sign = 1 if hp > FLIP_DEADBAND else (-1 if hp < -FLIP_DEADBAND else 0)
    if sign != 0 and sign != self.flip_sign:
      if self.flip_sign != 0 and self.last_flip is not None:
        interval = self.frame - self.last_flip
        if FLIP_MIN_INTERVAL <= interval <= FLIP_MAX_INTERVAL:
          self.flips.append(self.frame)
      self.flip_sign = sign
      self.last_flip = self.frame
    while self.flips and self.frame - self.flips[0] > FLIP_WINDOW:
      self.flips.popleft()

    oscillating = len(self.flips) >= FLIP_MIN_COUNT
    threshold = RMS_HOLD if self.hold > 0 else RMS_ENTER
    return oscillating and self.rms >= threshold

  def update(self, column_torque: float, v_ego: float, active: bool) -> float:
    self.frame += 1
    if not active:
      self.reset()
      return self.full_torque
    if not (math.isfinite(column_torque) and math.isfinite(v_ego)):
      self.reset()
      return self.full_torque

    if self._detect(float(column_torque)):
      self.hold = DAMP_HOLD
    elif self.hold > 0:
      self.hold -= 1
    if not (math.isfinite(self.lp) and math.isfinite(self.energy)):
      self.reset()
      return self.full_torque

    self.active = self.hold > 0
    target = float(np.interp(v_ego, DAMP_SPEED_BP, DAMP_TORQUE_V)) if self.active else self.full_torque
    if target < self.cap:
      self.cap = max(target, self.cap - DAMP_RATE_DOWN)
    else:
      self.cap = min(target, self.cap + DAMP_RATE_UP)
    return self.cap
