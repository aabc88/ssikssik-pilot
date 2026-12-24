"""EV4 low-speed entry damping on narrow roads without painted lane guidance."""
import math
from collections import deque

from openpilot.cereal import log


def _samples(line):
  # Require real support at each distance, never extrapolate near a blind bend.
  xs, ys = line.x, line.y
  if len(xs) != len(ys) or len(xs) < 2 or not math.isfinite(xs[0]) or xs[0] > 1.:
    return None
  out = []
  i = 0
  for distance in (1., 5., 10.):
    while i + 1 < len(xs) and xs[i+1] < distance:
      if not xs[i] < xs[i+1]:
        return None
      i += 1
    if i + 1 >= len(xs) or not xs[i] < xs[i+1] or not math.isfinite(xs[i+1]):
      return None
    value = ys[i] + (ys[i+1] - ys[i]) * (distance - xs[i]) / (xs[i+1] - xs[i])
    if not math.isfinite(value):
      return None
    out.append(value)
  return out


def _geometry(model, side):
  if (len(model.roadEdges) != 2 or len(model.roadEdgeStds) != 2 or len(model.laneLineProbs) != 4 or
      not all(0. < s <= 1.5 for s in model.roadEdgeStds) or
      not all(0. <= model.laneLineProbs[i] < .35 for i in (1, 2))):
    return None
  left, right = (_samples(edge) for edge in model.roadEdges)
  path = _samples(model.position)
  if not left or not right or not path or not left[0] < -1. or not right[0] > 1.:
    return None
  widths = [r-l for l, r in zip(left, right, strict=True)]
  if min(widths) < 2.8 or max(widths) > 6.2 or max(widths) - min(widths) > .55:
    return None
  # Subtract the near tangent. A straight road seen obliquely is not a curve.
  if not all(side * (z[2] - z[1] - 1.25 * (z[1] - z[0])) > .045 for z in (left, right)):
    return None
  return left, right, path, widths


def _inside_growth(geometry, side):
  left, right, path, widths = geometry
  bias = [side * (p - (l+r)*.5) for p, l, r in zip(path, left, right, strict=True)]
  if (bias[1] > .20 and bias[2] > .32 and
      all(1.05 <= w*.5 - b <= 1.65 for w, b in zip(widths[1:], bias[1:], strict=True))):
    return bias[2] - bias[0]
  return None


class NarrowCurveEntry:
  def __init__(self):
    self._growth = deque(maxlen=6)
    self.reset()

  def reset(self):
    self._reset_detection()

  def _reset_detection(self):
    self._narrow_since = self._last_narrow = 0.
    self._inner_distance = self._outer_distance = 0.
    self._growth.clear()
    self._mean_start = 0.
    self._edge_start = self._last_margin = 0.
    self._smoothing = 0.
    self.stamp = self.start = self.side = self.weight = 0

  def update(self, cs, model, radar, nav, now, active):
    v, k = cs.vEgo, model.action.desiredCurvature
    stamp = model.timestampEof * 1e-9
    if not active:
      self._reset_detection()
      return 0.
    errors = radar.radarErrors
    if (not cs.canValid or str(cs.gearShifter) != 'drive' or not 4. <= v < 40./3.6 or
        not .004 <= abs(k) <= .035 or stamp <= 0. or not 0. <= now - stamp < .18 or
        cs.steeringPressed or cs.brakePressed or cs.leftBlinker or cs.rightBlinker or
        (cs.turnSignalDriverValid and cs.turnSignalDriverDirection != 0) or cs.leftBlindspot or cs.rightBlindspot or
        not cs.vehicleNaviAvailable or cs.naviMotorway or cs.vehicleNaviControlledAccessRoad or cs.vehicleNaviCurveRoadAllowed or
        cs.vehicleNaviMainline or cs.vehicleNaviJunctionType or max(cs.vehicleNaviLaneCount, cs.vehicleNaviMappedLaneCount) > 1 or
        (cs.vehicleNaviTurnInfo > 0 and not cs.vehicleNaviTurnDistance > 60.) or
        (nav.xTurnInfo > 0 and not nav.xDistToTurn > 60.) or
        model.meta.desire != log.Desire.none or model.meta.laneChangeState != log.LaneChangeState.off or
        errors.canError or errors.radarFault or errors.wrongConfig or errors.radarUnavailableTemporary or
        radar.closingMerge or radar.leadCutInRisk.status or
        any(l.status and l.dRel < 40. for l in (radar.leadOne, radar.leadTwo, radar.leadLeft, radar.leadRight)) or
        any(l.dRel < 40. for group in (radar.leadsCenter, radar.leadsLeft, radar.leadsRight, radar.leadsLeft2, radar.leadsRight2, radar.leadsCutIn) for l in group)):
      self._reset_detection()
      return 0.
    side = 1 if k > 0 else -1
    if stamp == self.stamp and side == self.side:
      if self._edge_start and v >= 30./3.6:
        self._reset_detection()
      return self.weight
    geometry = _geometry(model, side)
    if geometry is None or side != self.side or not .02 <= stamp - self.stamp <= .12:
      self._reset_detection()
    if geometry is None:
      return 0.
    self.stamp, self.side = stamp, side
    return self._update_geometry(geometry, model, v)

  def _update_geometry(self, geometry, model, v):
    stamp, side = self.stamp, self.side
    left, right, path, widths = geometry
    i = int(side > 0)
    inner, outer = model.roadEdgeStds[i], model.roadEdgeStds[1-i]
    edge, far_edge = (right, left) if side > 0 else (left, right)
    narrow = max(widths) <= 4.2
    unmarked = max(model.laneLineProbs[1], model.laneLineProbs[2]) < .20
    # Remember a narrow approach only while following the same continuous
    # bend. A wider, well observed road invalidates it immediately.
    if not unmarked or v >= 30./3.6 or inner > .65 or (not narrow and outer <= .55):
      self._last_narrow = 0.
    if narrow and unmarked and v < 30./3.6 and inner <= .50 and outer <= .75:
      self._narrow_since = self._narrow_since or stamp
      if stamp - self._narrow_since >= .40:
        self._last_narrow = stamp
        self._inner_distance = side * edge[0]
        self._outer_distance = -side * far_edge[0]
    else:
      self._narrow_since = 0.

    speed_weight = min(1., (40. - v*3.6) / 5., (v-4.) / 1.5)
    if not narrow or max(inner, outer) > .55:
      self.start = self.weight = self._smoothing = 0.
      self._growth.clear()
      self._mean_start = 0.
      # Never use the midpoint of a widening road. Require a reliable
      # inside edge, a closing gap and a path bending more than that edge.
      gap = [side * (x-y) for x, y in zip(edge, path, strict=True)]
      closing = gap[1] - gap[2] - 1.25 * (gap[0] - gap[1])
      if (not narrow and self._last_narrow and stamp - self._last_narrow <= 2.5 and
          abs(side * edge[0] - self._inner_distance) <= .40 and -side * far_edge[0] >= self._outer_distance + .75 and
          v < 30./3.6 and inner <= .50 and .55 < outer <= 1.05 and
          min(gap) >= 1.15 and max(gap) <= 1.8 and gap[2] <= 1.65 and
          gap[2] < gap[1] and closing > .04):
        if not self._edge_start or abs(gap[2] - self._last_margin) > .30:
          self._edge_start = stamp
        self._last_margin = gap[2]
        self.weight = .35 * max(0., min(speed_weight, (stamp - self._edge_start - .20) / .20,
                                        (30. - v*3.6) / 3., (2.5 - stamp + self._last_narrow) / .20))
      else:
        self._edge_start = 0.
      return self.weight

    self._edge_start = 0.
    growth = _inside_growth(geometry, side)
    if growth is None or growth <= 0.:
      self.start = self.weight = self._smoothing = 0.
      self._growth.clear()
      self._mean_start = 0.
      return 0.
    # Preserve the original continuous trigger. Also accept a sustained
    # mean above 8 cm; bound the influence of any single noisy estimate.
    self.start = (self.start or stamp) if growth > .08 else 0.
    continuous = (stamp - self.start - .20) / .20 if self.start else 0.
    # Once continuous evidence has triggered, preserve its original release.
    if growth < .05 or (continuous > 0. and not self._mean_start):
      self._growth.clear()
    else:
      self._growth.append((stamp, min(.12, growth)))
    threshold = .075 if self._mean_start else .08
    if (len(self._growth) == self._growth.maxlen and .20 <= stamp - self._growth[0][0] <= .32 and
        sum(g for _, g in self._growth) > threshold * len(self._growth)):
      self._mean_start = self._mean_start or stamp
    else:
      self._mean_start = 0.
    # The rolling window already includes 200 ms of confirmation.
    averaged = (stamp - self._mean_start) / .20 if self._mean_start else 0.
    self.weight = min(speed_weight, max(0., continuous, min(.50, averaged)))
    return self.weight

  def smoothing_weight(self, growing, dt):
    # Only a confirmed entry can seed this fade. Decay at control frequency
    # over at most 200 ms, with a gentle end as the normal gain returns.
    if not growing or self.weight or not self._smoothing:
      self._smoothing = self.weight if growing else 0.
    else:
      self._smoothing = max(0., math.sqrt(self._smoothing) - dt / .20) ** 2
    return self._smoothing
