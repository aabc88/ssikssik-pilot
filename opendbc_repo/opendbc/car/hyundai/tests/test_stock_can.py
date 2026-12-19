from unittest.mock import Mock

import pytest

from opendbc.can import CANPacker
from opendbc.can.parser import MessageState
from opendbc.car import Bus, structs
from opendbc.car.hyundai import carstate, hyundaicanfd
from opendbc.car.hyundai.fingerprints import FW_VERSIONS
from opendbc.car.hyundai.values import CAR, HyundaiFlags
from opendbc.car.interfaces import get_torque_params
from opendbc.car.selected_car import get_selected_car_platform

PE = CAR.KIA_K8_HEV_PE
ORIGINAL = CAR.KIA_K8_HEV_1ST_GEN
T = 1_000_000_000


def test_manual_selection():
  assert get_selected_car_platform("Kia K8 Hybrid PE (with HDA II) 2026") == PE
  assert get_selected_car_platform("Kia K8 Hybrid (with HDA II) 2023") == ORIGINAL
  assert PE not in FW_VERSIONS and ORIGINAL in FW_VERSIONS
  assert PE.config.specs == ORIGINAL.config.specs
  assert PE.config.dbc_dict == ORIGINAL.config.dbc_dict
  assert get_torque_params()[PE] == get_torque_params()[ORIGINAL]


@pytest.fixture
def vehicle(monkeypatch):
  params = Mock()
  params.get_int.return_value = 0
  params.get_bool.return_value = False
  params.get.return_value = str({bus: {} for bus in range(8)})
  monkeypatch.setattr(carstate, "Params", lambda: params)
  monkeypatch.setattr(hyundaicanfd, "Params", lambda: params)

  def make(car=PE, hda2=False, pandas=1):
    flags = HyundaiFlags.CANFD | HyundaiFlags.HYBRID
    if hda2:
      flags |= HyundaiFlags.CANFD_HDA2
    cp = structs.CarParams(carFingerprint=car, flags=int(flags), safetyConfigs=[{} for _ in range(pandas)])
    cs = carstate.CarState(cp)
    return cs, cs.get_can_parsers(cp), CANPacker("hyundai_canfd_generated")
  return make


def tick(cs, parsers, *packets):
  for parser in parsers.values():
    parser.update(packets)
  return cs.update(parsers)


def curve(address, path, offset=100, code=611, bus=0):
  word = offset | (path << 13) | (10 << 23) | (code << 33) | (1 << 53)
  return address, word.to_bytes(8, "little"), bus


def test_only_pe_observes_and_no_extra_required_messages(vehicle):
  original, baseline, _ = vehicle(ORIGINAL)
  cs, parsers, packer = vehicle()
  assert original.stock_can is None
  assert not any(p.frame_observers for p in baseline.values())
  assert {bus: p.addresses for bus, p in parsers.items()} == {bus: p.addresses for bus, p in baseline.items()}
  msg = packer.make_can_msg("LIGHT_SENSOR", 0, {"LIGHT_LEVEL": 512, "IS_DARK": 1})
  old = tick(original, baseline, (T, [msg]))
  new = tick(cs, parsers, (T, [msg]))
  assert old.stockAmbientLevel == 0
  assert new.stockAmbientLevel == 512 and new.stockAmbientDark
  for bus, parser in parsers.items():
    assert parser.addresses == baseline[bus].addresses
    assert parser.can_valid == baseline[bus].can_valid
    assert parser.bus_timeout == baseline[bus].bus_timeout


@pytest.mark.parametrize("car", [PE, ORIGINAL])
def test_scc_cache_follows_existing_carstate_registration(vehicle, car):
  cs, parsers, packer = vehicle(car)
  pt = parsers[Bus.pt]
  first = packer.make_can_msg("SCC_CONTROL", pt.bus, {"COUNTER": 1, "ACC_ObjDist": 35})
  second = packer.make_can_msg("SCC_CONTROL", pt.bus, {"COUNTER": 2, "ACC_ObjDist": 32})
  assert not tick(cs, parsers, (T, [first])).radarInput.sharedScc
  if 0x1A0 not in pt.addresses:
    pt._add_message("SCC_CONTROL", 50)
  state = tick(cs, parsers, (T + 20_000_000, [second]))
  assert bool(state.radarInput.sharedScc) == (car == PE)
  assert pt.vl["SCC_CONTROL"]["ACC_ObjDist"] == 32
  assert not tick(cs, parsers, (T + 30_000_000, [])).radarInput.sharedScc


@pytest.mark.parametrize("hda2,pandas", [(False, 1), (True, 1), (False, 2), (True, 2)])
def test_bus_mapping_and_expiry(vehicle, hda2, pandas):
  cs, parsers, packer = vehicle(hda2=hda2, pandas=pandas)
  base = (pandas - 1) * 4
  pt = base + int(hda2)
  msgs = [
    packer.make_can_msg("CCNC_0x162", base + 2, {"FF_DETECT": 5, "FF_DISTANCE": 41.2, "FF_DETECT_ALT": 3,
                                                  "RR_DETECT": 12, "RR_DETECT_LATERAL": 3.1}),
    packer.make_can_msg("ADRV_0x161", base + 2, {"LANELINE_LEFT": 2, "LANELINE_RIGHT": 3}),
    packer.make_can_msg("LIGHT_SENSOR", base, {"LIGHT_LEVEL": 256, "IS_DARK": 1}),
    packer.make_can_msg("BLINKERS", base, {"LEFT_LAMP_ALT": 1, "RIGHT_LAMP": 1}),
    packer.make_can_msg("BRAKE_LIGHT_412", base, {"DISPLAY_STOP_LAMP": 1, "DISPLAY_STOP_LAMP_CONFIRM": 1}),
    curve(0x4DC, 9, bus=pt),
  ]
  wrong = tick(cs, parsers, (T - 1, [(a, d, b + 1) for a, d, b in msgs]))
  assert not wrong.stockDisplayIconMonoTime and not wrong.stockAmbientLevel and not wrong.rearLamps.available
  assert not wrong.stockHudLanes.receivedMonoTime and not wrong.stockNaviSamples
  state = tick(cs, parsers, (T, msgs))
  assert state.stockHudLanes.leftCode == 2 and state.stockHudLanes.rightCode == 3
  assert [(icon.zone, str(icon.kind)) for icon in state.stockDisplayIcons] == [(0, "truck"), (1, "cone"), (5, "motorcycle")]
  assert state.stockDisplayIcons[0].forwardDm == 412 and state.stockDisplayIcons[2].lateralDm == 31
  assert state.rearLamps.available and state.rearLamps.brake and state.rearLamps.leftTurn and state.rearLamps.rightTurn
  assert state.stockAmbientDark and state.stockAmbientLevel == 256
  assert state.stockNaviSamples[0].address == 0x4DC
  held = tick(cs, parsers, (T + 100_000_000, []))
  assert held.stockDisplayIconAgeMs == 100 and not held.stockNaviSamples
  no_icons = tick(cs, parsers, (T + 100_000_001, []))
  assert not no_icons.stockDisplayIconMonoTime and no_icons.stockHudLanes.receivedMonoTime == T
  gone = tick(cs, parsers, (T + 500_000_001, []))
  assert not gone.stockHudLanes.receivedMonoTime and not gone.stockAmbientLevel and not gone.rearLamps.available


def test_startup_handover_shares_one_decode_and_rejects_bad_crc(vehicle, monkeypatch):
  cs, parsers, packer = vehicle()
  cam = parsers[Bus.cam]
  addr = 0x161
  calls = []
  parse = MessageState.parse

  def count(self, ts, data):
    if self.address == addr:
      calls.append(self)
    return parse(self, ts, data)

  monkeypatch.setattr(MessageState, "parse", count)
  first = packer.make_can_msg(addr, 2, {"COUNTER": 1, "LANELINE_LEFT": 2})
  assert tick(cs, parsers, (T, [first])).stockHudLanes.leftCode == 2
  assert addr not in cam.message_states and calls == [cs.stock_can.fallback[addr]]
  cam._add_message(addr)
  second = packer.make_can_msg(addr, 2, {"COUNTER": 2, "LANELINE_LEFT": 3})
  assert tick(cs, parsers, (T + 1, [second])).stockHudLanes.leftCode == 3
  assert addr not in cs.stock_can.fallback
  bad = (addr, bytes([second[1][0] ^ 1]) + second[1][1:], 2)
  state = tick(cs, parsers, (T + 2, [bad]))
  assert state.stockHudLanes.receivedMonoTime == T + 1
  assert calls[1:] == [cam.message_states[addr]] * 2
  assert addr not in cs.stock_can.fallback


def test_lane_quality_saturation_and_stuck_counter(vehicle):
  cs, parsers, packer = vehicle()
  fields = {"LEFT_QUAL": 3, "LEFT_POSITION": -1.7, "RIGHT_QUAL": 1, "RIGHT_POSITION": 1.8,
            "LEFT_HEADING": 511 * 0.000976563, "COUNTER": 1}
  msg = packer.make_can_msg(0x1B5, 0, fields)
  geo = tick(cs, parsers, (T, [msg])).stockLaneGeometry
  assert geo.leftValid and not geo.leftShapeValid and not geo.rightValid
  assert geo.leftPositionM == pytest.approx(-1.7, abs=0.002)
  assert tick(cs, parsers, (T + 150_000_000, [msg])).stockLaneGeometry.receivedMonoTime == T
  assert not tick(cs, parsers, (T + 150_000_001, [msg])).stockLaneGeometry.receivedMonoTime
  fields.update(COUNTER=2, LEFT_HEADING=0, RIGHT_QUAL=2)
  good = packer.make_can_msg(0x1B5, 0, fields)
  geo = tick(cs, parsers, (T + 160_000_000, [good])).stockLaneGeometry
  assert geo.leftShapeValid and geo.rightShapeValid


def test_unconfirmed_brake_and_invalid_light(vehicle):
  cs, parsers, packer = vehicle()
  for level in (255, 1023):
    msgs = [packer.make_can_msg(0x412, 0, {"DISPLAY_STOP_LAMP": 1, "DISPLAY_STOP_LAMP_CONFIRM": 0}),
            packer.make_can_msg(0x41C, 0, {"LIGHT_LEVEL": level, "IS_DARK": 1})]
    state = tick(cs, parsers, (T + level, msgs))
    assert not state.rearLamps.available and not state.rearLamps.brake
    assert not state.stockAmbientLevel and not state.stockAmbientDark


def test_nav_samples_preserve_order_timestamps_and_units(vehicle):
  cs, parsers, packer = vehicle()
  segment = (0x4B9, (99 | (8 << 13) | (2 << 22) | (0x34 << 32)).to_bytes(8, "little"), 0)
  branch = packer.make_can_msg(0x4BF, 0, {"STUB_OFFSET": 55, "STUB_PATH_INDEX": 8, "STUB_TURN_ANGLE": -45,
                                         "STUB_BRANCH_TYPE": 169, "STUB_LANE_FOW": 0x41})
  bump = packer.make_can_msg(0x4BE, 0, {"PROLONG_VALUE": 6, "PROLONG_OFFSET": 25, "PROLONG_PROFILE_TYPE": 16})
  state = tick(cs, parsers, (T, [segment, branch, curve(0x4BA, 8)]),
               (T + 10, [curve(0x4DC, 9), curve(0x4BA, 8, 90, 411), bump]))
  rows = state.stockNaviSamples
  assert [s.address for s in rows] == [0x4B9, 0x4BF, 0x4BA, 0x4DC, 0x4BA, 0x4BE]
  assert [s.receivedMonoTime for s in rows] == [T] * 3 + [T + 10] * 3
  assert (rows[0].routeState, rows[0].roadForm, rows[0].laneCountRaw) == (2, 4, 3)
  assert (rows[1].branchType, rows[1].turnAngleDeg, rows[1].laneCountRaw) == (169, -45, 4)
  assert [(s.offsetM, s.spanM, s.signedRadiusM) for s in rows if s.spanM] == [(100, 20, 380), (100, 20, 380), (90, 20, -380)]
  assert rows[5].speedBump and rows[5].offsetM == 25
  assert not tick(cs, parsers, (T + 20, [])).stockNaviSamples


def test_nav_rejects_invalid_frames_and_bounds_bursts(vehicle):
  cs, parsers, _ = vehicle()
  invalid = [(0x4B9, bytes(8), 0), (0x4B9, b"\xff" * 8, 0), (0x4BF, bytes(7), 0), (0x4BE, bytes(9), 0),
             curve(0x4BA, 9), curve(0x4DC, 8), curve(0x4BA, 8, 2501), curve(0x4BA, 8, code=511)]
  state = tick(cs, parsers, (0, [curve(0x4BA, 8)]), (T - 500_000_001, [curve(0x4DC, 9)]),
               (T + 1, [curve(0x4BA, 8)]), (T, invalid))
  assert not state.stockNaviSamples
  rows = tick(cs, parsers, (T + 1, [curve(0x4BA, 8, i) for i in range(70)])).stockNaviSamples
  assert [s.offsetM for s in rows] == list(range(64))
