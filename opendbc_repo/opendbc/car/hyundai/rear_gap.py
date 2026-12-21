"""Fresh rear display observations and OEM blind-spot inputs."""

import math
from opendbc.car.hyundai.canfd_signals import front_bsd

REAR_GAP_MIN_M = 20.0
# Both display messages plateau at raw 249; 250 also occurs as a special value.
# Neither is evidence of a measured gap or a zero relative speed.
REAR_GAP_SATURATION_M = 24.9
REAR_INPUT_MAX_AGE_NS = 150_000_000
REAR_SOURCES = {
  "ADRV_0x1ea": (0x1EA, frozenset((1, 2, 3))),
  "CCNC_0x162": (0x162, frozenset(range(1, 15))),
}


def _fresh(parser, name, address, size, now):
  if parser is None:
    return False
  stamp = max(parser.ts_nanos.get(name, {}).values(), default=0)
  return (not parser.bus_timeout and stamp > 0 and
          0 <= now - stamp <= REAR_INPUT_MAX_AGE_NS and
          len(parser.dat.get(address, b"")) == size)


def ev4_rear_display_active(camera, now, lfahda, adrv):
  """True only when fresh 0x1E0 HDA_CntrlModSta > 0 and fresh 0x1EA rear slots are present."""
  if lfahda is None or adrv is None:
    return False
  if not (_fresh(camera, "LFAHDA_CLUSTER", 0x1E0, 16, now) and
          _fresh(camera, "ADRV_0x1ea", 0x1EA, 32, now)):
    return False
  try:
    hda_status = float(lfahda.get("HDA_CntrlModSta", 0))
  except (TypeError, ValueError):
    return False
  return math.isfinite(hda_status) and hda_status > 0


def ev4_rear_targets(camera, now, adrv, ccnc, ret):
  """Pair range and lateral position from the same nearest valid display slot."""
  sources = []
  for name, values in (("ADRV_0x1ea", adrv), ("CCNC_0x162", ccnc)):
    if values is None:
      continue
    address, states = REAR_SOURCES[name]
    if _fresh(camera, name, address, 32, now):
      sources.append((values, states))
    else:
      # A lost channel must not clear either side or feed a frozen TTC history.
      ret.leftBlindspot = ret.rightBlindspot = True

  for side in ("LR", "RR"):
    distance = lateral = 0.0
    blocked = False
    for values, states in sources:
      state = values[f"{side}_DETECT"]
      d = values[f"{side}_DETECT_DISTANCE"]
      if state == 0 and d == 0:
        continue
      if state not in states or not 0 < d <= 25.0:
        blocked = True
      elif not distance or d < distance:
        distance, lateral = d, values[f"{side}_DETECT_LATERAL"]
    if side == "LR":
      ret.leftRearLongDist, ret.leftRearLatDist = distance, lateral
      ret.leftBlindspot |= blocked
    else:
      ret.rightRearLongDist, ret.rightRearLatDist = distance, lateral
      ret.rightBlindspot |= blocked


def rear_distance_blocks(values, side, detected_states):
  """A fresh 'none' adds no obstacle; unknown/hidden is never an all-clear."""
  try:
    state = float(values[f"{side}_DETECT"])
    distance = float(values[f"{side}_DETECT_DISTANCE"])
  except (KeyError, TypeError, ValueError):
    return True
  if not math.isfinite(state) or not math.isfinite(distance):
    return True
  if state == 0 and distance == 0:
    return False
  return not (state in detected_states and REAR_GAP_MIN_M <= distance < REAR_GAP_SATURATION_M)


def rear_lane_change_blocks(camera, bsm, sources, front=None):
  """Combine received OEM BSD and independently validated rear display slots.

  `sources` contains only camera messages discovered on this vehicle. Once a
  source is discovered, losing it blocks admission instead of granting a gap.
  A false result only removes this veto; ordinary lane/front/driver gates remain.
  """
  if not sources:
    return False, False
  now = camera._last_update_nanos
  if bsm is not None:
    now = max(now, bsm._last_update_nanos)
  name = "BLINDSPOTS_REAR_CORNERS"
  if not _fresh(bsm, name, 0x1BA, 24, now):
    return True, True
  values = bsm.vl[name]
  blocked = [any(values.get(key, None) != 0 for key in keys) for keys in (
    ("FL_INDICATOR", "INDICATOR_LEFT_TWO", "INDICATOR_LEFT_FOUR"),
    ("FR_INDICATOR", "INDICATOR_RIGHT_TWO", "INDICATOR_RIGHT_FOUR"),
  )]
  front_blocked = front_bsd(front if front is not None else bsm, now)
  if front_blocked is not None:
    blocked[0] |= front_blocked[0]
    blocked[1] |= front_blocked[1]
  for name in sources:
    address, states = REAR_SOURCES[name]
    if not _fresh(camera, name, address, 32, now):
      return True, True
    for index, side in enumerate(("LR", "RR")):
      blocked[index] |= rear_distance_blocks(camera.vl[name], side, states)
  return tuple(blocked)



def tbt_bsd_inputs(bsm, now, front=None, *, ev4_extended=False):
  """Fresh OEM right BSD only; corner distance/display slots have no authority."""
  name = "BLINDSPOTS_REAR_CORNERS"
  if not _fresh(bsm, name, 0x1BA, 24, now):
    return False, True
  values = bsm.vl.get(name, {})
  fields = ("FR_INDICATOR", "INDICATOR_RIGHT_TWO", "INDICATOR_RIGHT_FOUR")
  if ev4_extended:
    fields += ("INDICATOR_RIGHT_THREE", "WARNING_RIGHT_STAGE2")
  if any(key not in values for key in fields):
    return False, True
  right_blocked = any(values[key] != 0 for key in fields)
  front_blocked = front_bsd(front if front is not None else bsm, now)
  if front_blocked is not None:
    right_blocked |= front_blocked[1]
  return True, right_blocked
