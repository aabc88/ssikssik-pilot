from types import SimpleNamespace

import pytest

from opendbc.can import CANPacker, CANParser
from opendbc.can.parser import CAN_INVALID_CNT, MAX_BAD_COUNTER
from opendbc.car.hyundai.radar_interface import get_radar_can_parser_scc
from opendbc.car.hyundai.values import CAR, HyundaiFlags


SCC = 0x1A0
FIELDS = {"ACC_ObjDist", "ACC_ObjRelSpd", "CHECKSUM", "COUNTER"}


def radar_parser(car=CAR.KIA_K8_HEV_PE, flags=HyundaiFlags.CANFD, pandas=1):
  cp = SimpleNamespace(carFingerprint=car, flags=flags, safetyConfigs=[None] * pandas)
  return get_radar_can_parser_scc(cp)


@pytest.mark.parametrize(("camera", "pandas", "bus"), [(False, 1, 0), (True, 1, 2), (True, 2, 6)])
def test_pe_radar_subset_is_local(camera, pandas, bus):
  flags = HyundaiFlags.CANFD | (HyundaiFlags.CAMERA_SCC if camera else 0)
  radar = radar_parser(flags=flags, pandas=pandas)
  full = CANParser(radar.dbc_name, [("SCC_CONTROL", 50)], bus)
  assert radar.bus == bus
  assert radar.message_states[SCC].frequency == 50
  assert radar.vl[SCC].keys() == radar.ts_nanos[SCC].keys() == FIELDS
  assert full.vl[SCC].keys() == full.dbc.addr_to_msg[SCC].sigs.keys() > FIELDS
  assert "ACC_ObjLatPos" in full.vl[SCC]

  packer = CANPacker(radar.dbc_name)
  frames = [packer.make_can_msg(SCC, bus, {"COUNTER": i, "ACC_ObjDist": 30 + i, "ACC_ObjRelSpd": v})
            for i, v in enumerate((-2.5, 1.5), 1)]
  assert radar.update([(1, [(*frames[0][:2], bus + 1)])]) == set()
  batch = [(20_000_000, [frames[0]]), (40_000_000, [frames[1]])]
  assert radar.update(batch) == full.update(batch) == {SCC}
  assert radar.vl_all[SCC]["ACC_ObjDist"] == pytest.approx([31, 32])
  assert radar.vl_all[SCC]["ACC_ObjRelSpd"] == pytest.approx([-2.5, 1.5])
  for name in FIELDS:
    assert radar.vl[SCC][name] == full.vl[SCC][name]
    assert radar.vl_all[SCC][name] == full.vl_all[SCC][name]
    assert radar.ts_nanos[SCC][name] == full.ts_nanos[SCC][name]
  assert radar.dat == full.dat


def test_pe_radar_keeps_checksum_counter_and_timeout_checks():
  radar = radar_parser()
  full = CANParser(radar.dbc_name, [("SCC_CONTROL", 50)], radar.bus)
  packer = CANPacker(radar.dbc_name)

  def frame(counter):
    return packer.make_can_msg(SCC, radar.bus, {"COUNTER": counter, "ACC_ObjDist": 45})

  def check(ms, frames, accepted):
    batch = [(ms * 1_000_000, frames)]
    assert radar.update(batch) == full.update(batch) == ({SCC} if accepted else set())
    assert radar.dat == full.dat
    assert radar.bus_timeout == full.bus_timeout
    assert radar.can_valid == full.can_valid
    assert radar.message_states[SCC].counter_fail == full.message_states[SCC].counter_fail

  check(20, [frame(1)], True)
  addr, data, bus = frame(2)
  # The last byte is outside the selected fields but still covered by the checksum.
  check(40, [(addr, data[:-1] + bytes([data[-1] ^ 1]), bus)], False)
  check(60, [frame(3)], True)
  for i in range(MAX_BAD_COUNTER):
    check(80 + 20 * i, [frame(3)], i < MAX_BAD_COUNTER - 1)
  assert not radar.can_valid
  check(200, [frame(4)], True)
  assert radar.can_valid
  for i in range(CAN_INVALID_CNT):
    check(500 + 20 * i, [], False)
  assert radar.bus_timeout and not radar.can_valid
  check(700, [frame(5)], True)
  assert radar.can_valid


@pytest.mark.parametrize("car", [CAR.KIA_K8_HEV_1ST_GEN, CAR.KIA_EV4])
def test_other_canfd_radar_parsers_keep_full_message(car):
  parser = radar_parser(car)
  assert parser.vl[SCC].keys() == parser.dbc.addr_to_msg[SCC].sigs.keys() > FIELDS
  assert parser.message_states[SCC].ignore_counter == (car == CAR.KIA_EV4)


def test_classic_radar_keeps_object_status():
  parser = radar_parser(CAR.HYUNDAI_SONATA, flags=0)
  assert "ACC_ObjStatus" in parser.vl["SCC11"]


def test_unknown_signal_does_not_partially_register_message():
  parser = CANParser("hyundai_canfd_generated", [], 0)
  with pytest.raises(ValueError, match="unknown_field"):
    parser._add_message(SCC, 50, only_signals=frozenset({"unknown_field"}))
  assert SCC not in parser.addresses
  parser._add_message(SCC, 50)
  assert parser.vl[SCC].keys() > FIELDS
