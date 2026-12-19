"""EV4 native fork lane inference. The only control effect is a veto on another ATC lane change."""
import math
from collections import deque
from typing import NamedTuple

from opendbc.car.hyundai.hyundaicanfd import hkg_can_fd_checksum

FRESH_NS = 450_000_000
STABLE_NS = 250_000_000
MAX_AGE_NS = 150_000_000_000
PATH = 8
FORK_WINDOW_M = 150.
TAPER_WINDOW_M = 50.
SHORT_TAPER_M = 100.


class Leg(NamedTuple):
  stamp: int
  offset: int
  target: float
  angle: float
  lanes: int
  form: int
  routed: bool


class Fork(NamedTuple):
  primary: Leg
  other: Leg
  selected: bool


class Taper(NamedTuple):
  stamp: int
  start: float
  end: float
  lane: int
  mainline: int


def _valid(cp, address, size):
  data = cp.dat.get(address, b'')
  return len(data) == size and int.from_bytes(data[:2], 'little') == hkg_can_fd_checksum(address, None, data)


class Ev4ForkLane:
  def __init__(self):
    self.last_time = 0
    self.distance = 0.
    self.segments = deque(maxlen=8)
    self.legs: deque[Leg] = deque(maxlen=8)
    self.forks: deque[Fork] = deque(maxlen=16)
    self.tapers: deque[Taper] = deque(maxlen=16)
    self.receipts = {}
    self.lanes = None
    self.lane_since = 0
    self.confirmed = None
    self.prep_confirmed = None
    self.opening_since = 0

  def _clear(self):
    self.segments.clear()
    self.legs.clear()
    self.forks.clear()
    self.tapers.clear()
    self.receipts.clear()
    self.lanes = None
    self.confirmed = None
    self.prep_confirmed = None

  def _receive(self, address, stamp, v, base):
    if address == 0x099:
      offset = int(v['SEGMENT_OFFSET'])
      if v['SEGMENT_CALCULATED_ROUTE'] != 1 or v['SEGMENT_PATH_INDEX'] != PATH or offset == 8191:
        self._clear()
      elif offset > 0:
        self.segments.append((stamp, offset, v['SEGMENT_LANE_COUNT'], v['SEGMENT_FOW']))
    elif address == 0x094:
      raw, length = int(v['PROSHORT_VALUE_1']), int(v['PROSHORT_DISTANCE'])
      offset = int(v['PROSHORT_OFFSET'])
      if (v['PROSHORT_PATH_INDEX'] == PATH and v['PROSHORT_PROFILE_TYPE'] == 16 and v['PROSHORT_VALUE_0'] == 1 and
          0 < offset <= 2500 and 0 < length < 1023 and 2 <= raw <= 12 and not raw % 2):
        # Empirical EV4 type-1 alignment only. Do not change the generic zone length used for speed or earlier exits.
        start = self.distance + offset
        self.tapers.append(Taper(stamp, start, start + 2 * length, raw // 2, base))
    else:
      offset = int(v['STUB_OFFSET'])
      if v['STUB_PATH_INDEX'] != PATH or not 0 < offset <= 2500:
        return
      leg = Leg(stamp, offset, self.distance + offset, v['STUB_TURN_ANGLE'], int(v['STUB_LANE_COUNT_RAW']),
                int(v['STUB_FOW']), bool(v['STUB_ROUTE_FLAG']))
      if v['STUB_BRANCH_TYPE'] == 0xA9 and v['STUB_SUB_PATH_FLAGS'] == 0:
        self.legs.append(leg)
      elif v['STUB_BRANCH_TYPE'] == 0x49:
        primary = [p for p in self.legs if 0 < stamp - p.stamp <= 850_000_000 and
                   abs(p.offset - offset) < 30 and abs(p.target - leg.target) < 30]
        if len(primary) != 1:
          return
        p = primary[0]
        # Both legs can have the route flag. Only the calculated segment establishes the selected one.
        matches = [(n, form) for ts, off, n, form in self.segments if abs(ts - p.stamp) <= 150_000_000 and off == p.offset]
        self.forks.append(Fork(p, leg, p.routed and leg.routed and matches == [(p.lanes, p.form)]))

  def update(self, cp, distance, ret, *, live, reset_time):
    ret.vehicleNaviForkLane = 0
    ret.vehicleNaviForkPrepLane = 0
    ret.vehicleNaviForkLaneHold = False
    previous_opening, self.opening_since = self.opening_since, 0
    ret.vehicleNaviForkLaneOpeningMonoTime = 0
    now = cp._last_update_nanos
    previous, self.last_time = self.last_time, now
    tbt = getattr(ret, 'vehicleNaviStockTbtMonoTime', 0)
    base = getattr(ret, 'vehicleNaviMappedLaneCount', 0)
    if (not live or not tbt or not 0 <= now - tbt <= FRESH_NS or ret.vehicleNaviTurnSource != 1 or
        ret.vehicleNaviTurnDistanceUnconfirmed or not math.isfinite(distance) or not 1 <= base <= 5 or
        cp.vl[0x363].get('POS_PATH_INDEX_RAW') != PATH or not _valid(cp, 0x363, 16) or not _valid(cp, 0x364, 16)):
      self._clear()
      return
    # A cancellation, source handover or loss of mainline can be followed by a
    # good frame in the same CAN update. Do not reuse the preceding route.
    tbts = cp.vl_all.get(0x2A3, {})
    # Only the final TBT was decoded by CarState. A hidden invalid turn
    # must not disappear behind a valid one in the same batch.
    if (len(tbts.get('TBT_DISPLAY_TYPE', ())) > 1 or
        any(path != PATH for path in cp.vl_all.get(0x363, {}).get('POS_PATH_INDEX_RAW', ())) or
        any(link != 1 for link in cp.vl_all.get(0x364, {}).get('LinkClass', ()))):
      self._clear()
      return
    if not 0 <= now - previous <= FRESH_NS or distance < self.distance - .5 or reset_time > previous:
      self._clear()
      self.distance = distance
    self.distance = max(distance, self.distance)

    # The parser retains only the last raw payload per address for checksum validation.
    # Do not guess which records (including a possible reset) preceded it in a burst.
    packets = []
    for address, key, size in ((0x099, 'SEGMENT_OFFSET', 24), (0x094, 'PROSHORT_OFFSET', 32), (0x09A, 'STUB_OFFSET', 24)):
      samples = cp.vl_all.get(address, {}).get(key, ())
      if not samples:
        continue
      if len(samples) != 1 or not _valid(cp, address, size):
        self._clear()
        return
      stamp = cp.ts_nanos[address][key]
      if not max(previous, reset_time) < stamp <= now:
        continue
      raw = cp.dat[address][8:16]
      if raw == b'\xff' * 8 or (address != 0x099 and raw == bytes(8)):
        continue
      if address == 0x099 and cp.vl[address]['SEGMENT_CALCULATED_ROUTE'] != 1:
        self._clear()
        return
      # Repeated broadcasts must not advance a stationary map feature with the car.
      prev = self.receipts.get(address)
      self.receipts[address] = (stamp, raw)
      if prev is None or prev[1] != raw or stamp - prev[0] >= STABLE_NS:
        packets.append((stamp, address))
    for stamp, address in sorted(packets):
      self._receive(address, stamp, cp.vl[address], base)

    previous_fork, self.confirmed = self.confirmed, None
    previous_prep, self.prep_confirmed = self.prep_confirmed, None
    lane, count = getattr(ret, 'vehicleNaviCurrentLane', 0), getattr(ret, 'vehicleNaviLaneCount', 0)
    if self.lanes != (lane, count, base):
      self.lanes, self.lane_since = (lane, count, base), now
    if not (self.forks and ret.vehicleNaviCurveRouteState == 1 and 1 <= lane <= count <= 6 and
            base >= 2 and count in (base, base + 1)):
      return
    turn, remaining = ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance
    if turn not in (3, 4) or not 30 <= remaining <= 2500:
      return
    ahead = [f for f in self.forks if now - f.other.stamp <= MAX_AGE_NS and f.other.target > self.distance - 40]
    matches = [f for f in ahead if abs(f.other.target - self.distance - remaining) <= FORK_WINDOW_M]
    if len(matches) != 1 or not matches[0].selected:
      return
    p, other, _ = matches[0]
    # Once the fork is confirmed, a newly reached lane can veto immediately.
    # Never release into a new exit lane during its 250 ms debounce.
    key = (other.stamp, turn, base)
    stable = now - self.lane_since >= STABLE_NS
    near = remaining <= 700 and (stable or previous_fork == key)
    earlier = any(f.other.target < other.target - 50 for f in ahead)
    # Only plan moves within a known mainline. Keep this confirmation separate
    # so a distant forecast cannot authorize an opening during camera debounce.
    prep = (count == base and not earlier and (stable or previous_prep == key) and
            abs(other.target - self.distance - remaining) <= 100)
    if not (near or prep):
      return
    delta = p.angle - other.angle
    if not (1 <= p.lanes <= 5 and 1 <= other.lanes <= 5 and abs(p.angle) <= 60 and abs(other.angle) <= 60 and 5 <= abs(delta) <= 80):
      return
    if turn == 3:
      # Only a simple left continuation. Stay in the nearest of the leftmost through lanes.
      if delta < 0 and p.angle <= 0 and p.lanes < base and p.lanes + other.lanes in (base, base + 1):
        if prep:
          ret.vehicleNaviForkPrepLane = min(lane, p.lanes)
          self.prep_confirmed = key
        if near:
          ret.vehicleNaviForkLane = min(lane, p.lanes)
          ret.vehicleNaviForkLaneHold = lane <= p.lanes
          self.confirmed = key
      return
    if delta <= 0 or p.angle <= 0:
      return
    tapers = [t for t in self.tapers if now - t.stamp <= MAX_AGE_NS and abs(t.end - other.target) <= TAPER_WINDOW_M]
    if len(tapers) != 1:
      return
    taper = tapers[0]
    # A widening mainline can absorb the originally announced extra lane.
    if taper.lane != base + 1 and not (taper.lane == base == taper.mainline + 1):
      return
    if prep and taper.lane == base + 1 and taper.mainline == base and abs(taper.end - other.target) <= 15:
      ret.vehicleNaviForkPrepLane = base
      self.prep_confirmed = key
    if not near:
      return
    ret.vehicleNaviForkLane = base + 1
    # The camera can keep reporting the preceding exit's extra lane after its
    # split. Wait for the selected taper as well as a stable extra lane.
    opening = stable and count == base + 1 and not earlier and self.distance >= taper.start
    ret.vehicleNaviForkLaneHold = lane > base or (lane == base and not opening)
    # Let ATC observe the divider during camera stabilization, never before the
    # extra lane is visible. Keep the original physical opening and hold above.
    # Exclude renumbered tapers and require a tighter match than the forecast.
    if (previous_fork == key and lane == base and count == base + 1 and not earlier and
        taper.lane == base + 1 and taper.mainline == base and taper.end - taper.start <= SHORT_TAPER_M and
        abs(taper.end - other.target) <= 10 and abs(other.target - self.distance - remaining) <= 30 and
        math.isfinite(ret.vEgo) and ret.vEgo > 0 and
        taper.start - min(10., ret.vEgo * STABLE_NS / 1e9) <= self.distance < taper.end):
      self.opening_since = previous_opening or now
      ret.vehicleNaviForkLaneOpeningMonoTime = self.opening_since
    self.confirmed = key
