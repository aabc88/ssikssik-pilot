"""EV4 GT low-speed MDPS fault recovery. Mirror controlsd/ev4_recovery.rs."""

import math


class Ev4Recovery:
  def __init__(self):
    self.pending = False
    self.start = self.last = 0
    self.anchor = 0.

  def update(self, cs, now):
    if cs.steerFaultTemporary and abs(cs.vEgo) <= 30 / 3.6:
      self.pending = True
    if not self.pending:
      return True

    angle = cs.steeringAngleDeg
    if (cs.steerFaultTemporary or cs.steerFaultPermanent or not cs.canValid or cs.canTimeout or
        not math.isfinite(angle) or now <= 0):
      self.start = self.last = 0
      return False

    # steeringRateDeg can stay zero during unwind. Compare measured angles directly.
    if not self.start or not 0 < now - self.last <= 30_000_000:
      self.start, self.anchor = now, angle
    self.last = now
    moving = cs.steeringPressed or abs(angle) > 150 or abs(angle - self.anchor) > 10
    # Bound extra inhibition. The existing driver handover and safety gates still apply.
    if now - self.start >= (350_000_000 if moving else 200_000_000):
      self.pending = False
    return not self.pending
