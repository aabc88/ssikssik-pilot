"""EV4: attenuate residual steering into an aborted automatic lane change."""


class PassRecovery:
  def __init__(self):
    self.armed = self.side = 0
    self.last_seen = self.since = 0
    self.override = False

  def update(self, now, active, meta, cs, target):
    if not active or now < self.last_seen or now < self.since:
      self.__init__()
      return target, 250.
    phase = str(getattr(meta, 'laneChangeState', ''))
    if phase == 'laneChangeStarting':
      direction = str(getattr(meta, 'laneChangeDirection', ''))
      origin = str(getattr(meta, 'autoOvertakeDirection', ''))
      self.armed = {'left': 1, 'right': -1}.get(direction, 0) if origin == direction else 0
      self.last_seen = now
    elif phase == 'off' and self.armed:
      if now - self.last_seen <= 150_000_000:
        self.side, self.since, self.override = self.armed, now, False
      self.armed = 0
    elif phase in ('laneChangeFinishing', 'preLaneChange'):
      self.armed = 0

    if not self.side or now - self.since >= 2_000_000_000:
      self.side = 0
      return target, 250.
    if cs.steeringPressed and self.side * cs.steeringTorque < 0:
      self.since, self.override = now, True

    # No steering into the cancelled side for one second, then fade back over one second.
    # Never request a correction in the opposite direction or increase handover authority.
    blend = max(0., (now - self.since) * 1e-9 - 1.)
    if self.side * (target - cs.steeringAngleDeg) > 0:
      target = cs.steeringAngleDeg + blend * (target - cs.steeringAngleDeg)
    return target, 25. + 225. * blend if self.override else 250.
