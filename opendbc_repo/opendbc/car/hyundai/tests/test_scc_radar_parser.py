from types import SimpleNamespace

import pytest

from opendbc.can import CANPacker, CANParser
from opendbc.can.parser import CAN_INVALID_CNT, MAX_BAD_COUNTER, MessageState
from opendbc.car import structs
from opendbc.car.hyundai.radar_interface import get_radar_can_parser_scc
from opendbc.car.hyundai.shared_scc import SccPublisher, SccRadarParser
from opendbc.car.hyundai.values import CAR, HyundaiFlags


SCC = 0x1A0
FIELDS = {"ACC_ObjDist", "ACC_ObjRelSpd", "CHECKSUM", "COUNTER"}


def radar_parser(car=CAR.KIA_K8_HEV_PE, flags=HyundaiFlags.CANFD, pandas=1):
  cp = SimpleNamespace(carFingerprint=car, flags=flags, safetyConfigs=[None] * pandas)
  return get_radar_can_parser_scc(cp)


@pytest.mark.parametrize(("camera", "pandas", "bus"), [(False, 1, 0), (True, 1, 2), (True, 2, 6)])
def test_pe_decodes_once_and_shares_all_values(camera, pandas, bus, monkeypatch):
  flags = HyundaiFlags.CANFD | (HyundaiFlags.CAMERA_SCC if camera else 0)
  radar = radar_parser(flags=flags, pandas=pandas)
  full = CANParser(radar.dbc_name, [("SCC_CONTROL", 50)], bus)
  assert radar.bus == bus
  assert radar.message_states[SCC].frequency == 50
  assert isinstance(radar, SccRadarParser)
  assert radar.vl[SCC].keys() == radar.ts_nanos[SCC].keys() == full.vl[SCC].keys()
  assert len(radar.vl[SCC]) == 30
  publisher = SccPublisher(full)
  assert full.vl[SCC].keys() == full.dbc.addr_to_msg[SCC].sigs.keys() > FIELDS
  assert "ACC_ObjLatPos" in full.vl[SCC]

  packer = CANPacker(radar.dbc_name)
  frames = [packer.make_can_msg(SCC, bus, {"COUNTER": i, "ACC_ObjDist": 30 + i, "ACC_ObjRelSpd": v})
            for i, v in enumerate((-2.5, 1.5), 1)]
  assert radar.update([(1, [(*frames[0][:2], bus + 1)])]) == set()
  batch = [(20_000_000, [frames[0]]), (40_000_000, [frames[1]])]
  calls = []
  parse = MessageState.parse

  def count(self, ts, dat):
    calls.append(self)
    return parse(self, ts, dat)

  monkeypatch.setattr(MessageState, "parse", count)
  assert full.update(batch) == {SCC}
  cs = structs.CarState()
  publisher.publish(cs)
  with structs.CarState.from_bytes(cs.to_bytes()) as received:
    radar.set_batch(received.radarInput.sharedScc)
  assert radar.update(batch) == {SCC}
  assert calls == [full.message_states[SCC]] * 2
  assert radar.message_states[SCC].counter == 2
  assert radar.vl_all[SCC]["ACC_ObjDist"] == pytest.approx([31, 32])
  assert radar.vl_all[SCC]["ACC_ObjRelSpd"] == pytest.approx([-2.5, 1.5])
  for name in full.vl[SCC]:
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
  # A corrupt last byte must invalidate even an otherwise unchanged lead.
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
  assert not isinstance(parser, SccRadarParser)
  assert parser.vl[SCC].keys() == parser.dbc.addr_to_msg[SCC].sigs.keys() > FIELDS
  assert parser.message_states[SCC].ignore_counter == (car == CAR.KIA_EV4)


def test_classic_radar_keeps_object_status():
  parser = radar_parser(CAR.HYUNDAI_SONATA, flags=0)
  assert "ACC_ObjStatus" in parser.vl["SCC11"]


def publish(publisher):
  cs = structs.CarState()
  publisher.publish(cs)
  return cs.radarInput.sharedScc


@pytest.mark.parametrize("fault", ["time", "payload", "bus", "corrupt", "truncated", "missing", "expired"])
def test_unmatched_cache_uses_checked_raw_frame(fault, monkeypatch):
  radar = radar_parser()
  source = CANParser(radar.dbc_name, [(SCC, 50)], int(fault == "bus"))
  publisher = SccPublisher(source)
  packer = CANPacker(radar.dbc_name)
  frame = packer.make_can_msg(SCC, source.bus, {"COUNTER": 1, "ACC_ObjDist": 50})
  source.update([(100, [frame])])
  data = publish(publisher)
  assert data and not publish(publisher)
  if fault == "corrupt":
    data = data[:-1] + bytes([data[-1] ^ 1])
  elif fault == "truncated":
    data = data[:-1]
  elif fault == "missing":
    data = b""
  radar.set_batch(data)
  if fault == "expired":
    radar.update([])
  dist = 42 if fault == "payload" else 50
  msg = packer.make_can_msg(SCC, radar.bus, {"COUNTER": 1, "ACC_ObjDist": dist})
  calls = []
  parse = MessageState.parse

  def count(self, ts, dat):
    calls.append(self)
    return parse(self, ts, dat)

  monkeypatch.setattr(MessageState, "parse", count)
  assert radar.update([(101 if fault == "time" else 100, [msg])]) == {SCC}
  assert calls == [radar.scc]
  assert radar.vl[SCC]["ACC_ObjDist"] == dist


def test_rejected_frames_never_published_and_same_time_samples_preserved(monkeypatch):
  radar = radar_parser()
  source = CANParser(radar.dbc_name, [], radar.bus)
  publisher = SccPublisher(source)
  packer = CANPacker(radar.dbc_name)

  def frame(i):
    return packer.make_can_msg(SCC, radar.bus, {"COUNTER": i, "ACC_ObjDist": i + 10})

  source.update([(100, [frame(1)])])
  assert not publish(publisher) and SCC not in source.addresses
  source._add_message(SCC, 50)
  addr, raw, bus = frame(2)
  bad = (addr, raw[:-1] + bytes([raw[-1] ^ 1]), bus)
  batch = [(200, [frame(1), bad, frame(3)])]
  source.update(batch)
  radar.set_batch(publish(publisher))
  calls = []
  parse = MessageState.parse

  def count(self, ts, dat):
    calls.append(dat)
    return parse(self, ts, dat)

  monkeypatch.setattr(MessageState, "parse", count)
  radar.update(batch)
  assert radar.vl_all[SCC]["ACC_ObjDist"] == [11, 13]
  assert calls == [bad[1]]
  assert not radar.batch
  assert source.dat == radar.dat


def test_local_counter_failure_is_not_hidden_by_valid_shared_frame():
  radar = radar_parser()
  source = CANParser(radar.dbc_name, [(SCC, 50)], radar.bus)
  publisher = SccPublisher(source)
  packer = CANPacker(radar.dbc_name)
  first = packer.make_can_msg(SCC, radar.bus, {"COUNTER": 1})
  radar.update([(100, [first] * MAX_BAD_COUNTER)])
  batch = [(200, [first])]
  assert source.update(batch) == {SCC}
  radar.set_batch(publish(publisher))
  assert radar.update(batch) == set()
  assert radar.scc.counter_fail == MAX_BAD_COUNTER
  assert not radar.can_valid
  batch = [(300, [packer.make_can_msg(SCC, radar.bus, {"COUNTER": 2})])]
  source.update(batch)
  radar.set_batch(publish(publisher))
  assert radar.update(batch) == {SCC}
  assert radar.can_valid


def test_unknown_signal_does_not_partially_register_message():
  parser = CANParser("hyundai_canfd_generated", [], 0)
  with pytest.raises(ValueError, match="unknown_field"):
    parser._add_message(SCC, 50, only_signals=frozenset({"unknown_field"}))
  assert SCC not in parser.addresses
  parser._add_message(SCC, 50)
  assert parser.vl[SCC].keys() > FIELDS


@pytest.mark.parametrize("mode", ["partial", "unchecked"])
def test_only_complete_checked_snapshots_are_published(mode):
  source = CANParser("hyundai_canfd_generated", [], 2)
  publisher = SccPublisher(source)
  fields = frozenset({"ACC_ObjDist"}) if mode == "partial" else None
  source._add_message(SCC, 50, only_signals=fields)
  source.message_states[SCC].ignore_checksum = mode == "unchecked"
  frame = CANPacker(source.dbc_name).make_can_msg(SCC, 2, {"COUNTER": 1})
  assert source.update([(100, [frame])]) == {SCC}
  assert not publish(publisher)


def test_bounded_cache_and_mixed_packets_match_full_parser():
  radar = radar_parser()
  source = CANParser(radar.dbc_name, [(SCC, 50)], radar.bus)
  reference = CANParser(radar.dbc_name, [(SCC, 50)], radar.bus)
  publisher = SccPublisher(source)
  packer = CANPacker(radar.dbc_name)
  frames = [packer.make_can_msg(SCC, radar.bus, {"COUNTER": i, "ACC_ObjDist": i, "VSetDis": 50 + i}) for i in range(1, 70)]
  radar.controls_ready = reference.controls_ready = True
  hist = radar.vl_all[SCC]["VSetDis"]
  batches = [
    [(100, frames[:65]), (110, frames[65:])],
    [(120, [(SCC, b"bad", radar.bus + 1), (0x123, b"other", radar.bus)])],
    [], [(600_000_000, [])], [(700_000_000, [frames[0]])],
  ]
  for batch in batches:
    source.update(batch)
    data = publish(publisher)
    assert len(data) <= radar.max_bytes + 4
    radar.set_batch(data)
    assert radar.update(batch) == reference.update(batch)
    assert radar.vl[SCC] == reference.vl[SCC]
    assert radar.ts_nanos[SCC] == reference.ts_nanos[SCC]
    assert radar.vl_all[SCC] == reference.vl_all[SCC]
    assert hist is radar.vl_all["SCC_CONTROL"]["VSetDis"]
    assert radar.dat == reference.dat
    assert radar.seen_addresses == reference.seen_addresses
    assert radar.bus_timeout == reference.bus_timeout
    assert radar.can_valid == reference.can_valid
    assert radar.scc.counter_fail == reference.message_states[SCC].counter_fail
    assert radar.scc.timestamps == reference.message_states[SCC].timestamps
