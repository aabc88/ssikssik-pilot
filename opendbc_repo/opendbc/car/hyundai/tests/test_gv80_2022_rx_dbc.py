"""2022 제네시스 GV80 (GENESIS_GV80 · HDA2 · P6 · 3.0D) 수신 전용 DBC 무결성 및 실차 프레임 디코딩 검증."""
from pathlib import Path

from opendbc import DBC_PATH
from opendbc.can import CANDefine, CANParser
from opendbc.can.dbc import DBC
from opendbc.dbc.generator.generator import create_dbc


def _approx(actual: float, expected: float, tol: float = 1e-3) -> bool:
  return abs(actual - expected) <= tol


def test_hyundai_canfd_generated_parity(tmp_path: Path):
  root = Path(DBC_PATH)
  source = root / 'generator' / 'hyundai'
  create_dbc(str(source), 'hyundai_canfd.dbc', str(tmp_path))
  generated_tmp = (tmp_path / 'hyundai_canfd_generated.dbc').read_bytes().replace(b'\r\n', b'\n')
  generated_repo = (root / 'hyundai_canfd_generated.dbc').read_bytes().replace(b'\r\n', b'\n')
  assert generated_tmp == generated_repo


def test_gv80_2022_bus_inventory_and_dlc_isolation():
  b0 = DBC('genesis_gv80_2022_rx_bus0')
  b1 = DBC('genesis_gv80_2022_rx_bus1')
  b2 = DBC('genesis_gv80_2022_rx_bus2')
  assert len(b0.addr_to_msg) == 91
  assert len(b1.addr_to_msg) == 89
  assert len(b2.addr_to_msg) == 9

  # 타 차종(EV4 등)과 DLC가 충돌하는 ID가 공용 DBC를 오염시키지 않고 버스 전용 DBC에 격리되었는지 검증
  ev4_b0 = DBC('kia_ev4_rx_bus0')
  ev4_b1 = DBC('kia_ev4_rx_bus1')
  shared = DBC('hyundai_canfd_generated')
  assert b0.addr_to_msg[0x380].size == 8
  assert ev4_b1.addr_to_msg[0x380].size == 24
  assert b0.addr_to_msg[0x418].size == 8
  assert ev4_b0.addr_to_msg[0x418].size == 32
  assert 0x418 not in shared.addr_to_msg
  assert b1.addr_to_msg[0x241].size == 24
  assert ev4_b0.addr_to_msg[0x241].size == 32
  assert b1.addr_to_msg[0x287].size == 24
  assert shared.addr_to_msg[0x287].size == 8


def test_logged_bus0_powertrain_cluster_and_urea():
  # 실차 주행 로그(000000a1) 프레임으로 HKG CAN-FD 체크섬 검증을 포함한 공용 DBC 디코딩 확인
  frames = [
    (0x040, bytes.fromhex('29efb40015ff07084444ff071f76ff0108111f0040ff00ff1400000000000000'), 0),
    (0x0B5, bytes.fromhex('bcdbb61d00001d001d001d0000001b184900005014003c0f000b000020020000'), 0),
    (0x100, bytes.fromhex('91f4b60010c582741000304e0000000000001d009e000000fe0f000000400000'), 0),
    (0x225, bytes.fromhex('7ad8522b8811144001a1fc3140126b02'), 0),
    (0x260, bytes.fromhex('4db460001d4e8d6e00004c00000000000000a400e52b401e95dc401220000000'), 0),
    (0x31A, bytes.fromhex('34c00a01fa308800578aff000065360600000000000000000000000000000000'), 0),
    (0x412, bytes.fromhex('e990000000000400'), 0),
  ]
  parser = CANParser('hyundai_canfd_generated', [(addr, 0) for addr, _, _ in frames], 0)
  updated = parser.update([(1_000_000_000, frames)])
  assert updated == {addr for addr, _, _ in frames}

  assert parser.vl[0x040]['CURRENT_GEAR'] == 4
  assert parser.vl[0x040]['TARGET_GEAR'] == 4
  assert _approx(parser.vl[0x040]['TCU_VEHICLE_SPEED'], 31.0273)
  assert _approx(parser.vl[0x040]['TURBINE_RPM'], 1090.0)

  assert _approx(parser.vl[0x0B5]['ENGINE_RPM'], 975.0)
  assert parser.vl[0x0B5]['ENGINE_TORQUE_ACTUAL'] == 29
  assert parser.vl[0x0B5]['FUEL_CUT_ACTIVE'] == 1
  assert parser.vl[0x0B5]['EMS_VEHICLE_SPEED'] == 32

  assert _approx(parser.vl[0x100]['COOLANT_TEMP'], 99.75)
  assert _approx(parser.vl[0x100]['VIRTUAL_ACCEL_PEDAL'], 7.6246)
  assert parser.vl[0x100]['FUEL_INJECTION_RATE_RAW'] == 158

  assert parser.vl[0x225]['CLUSTER_OUTDOOR_TEMP'] == 3
  assert parser.vl[0x225]['DTE_RANGE_KM'] == 392
  assert _approx(parser.vl[0x225]['AVG_FUEL_ECONOMY'], 8.0)
  assert _approx(parser.vl[0x225]['ODOMETER'], 327593.7)

  assert parser.vl[0x260]['FUEL_OR_OIL_TEMP'] == 70
  assert _approx(parser.vl[0x260]['INTAKE_AIR_TEMP'], 9.0)
  assert _approx(parser.vl[0x260]['UREA_LEVEL_PCT'], 64.3137)
  assert parser.vl[0x260]['UREA_DTE_KM'] == 11237

  assert _approx(parser.vl[0x31A]['OUTDOOR_TEMP'], 3.5)
  assert _approx(parser.vl[0x31A]['INDOOR_CABIN_TEMP'], 29.0)
  assert parser.vl[0x412]['STOP_LAMP'] == 1
  assert parser.vl[0x412]['REVERSE_LAMP'] == 0


def test_logged_bus0_specific_hvac_and_ibu():
  frames = [
    (0x380, bytes.fromhex('f01c060e0e0e0e01'), 0),
    (0x418, bytes.fromhex('d7400080121cc000'), 0),
  ]
  parser = CANParser('genesis_gv80_2022_rx_bus0', [(0x380, 0), (0x418, 0)], 0)
  assert parser.update([(1_000_000_000, frames)]) == {0x380, 0x418}
  for zone in ('TEMP_ZONE1', 'TEMP_ZONE2', 'TEMP_ZONE3', 'TEMP_ZONE4'):
    assert _approx(parser.vl[0x380][zone], 21.0)
  assert parser.vl[0x418]['NOT_IN_PARK'] == 1
  assert parser.vl[0x418]['ALL_DOORS_LOCKED'] == 1


def test_logged_bus1_fusion_lanes_and_freespace():
  shared_frames = [
    (0x051, bytes.fromhex('2bd9b509b2ffceff78030000823c0cff030e083be45f000000401f0050000000'), 1),
    (0x180, bytes.fromhex('09633232ffe54022f300fd113ef4297073888723ff8510229881eb393ef54970'), 1),
    (0x2A2, bytes.fromhex('d315b756037304006e0100006f0100003a850000a18500005ca000001f950000'), 1),
    (0x2A3, bytes.fromhex('6089b73002a1050070010000730100007084000091840000dc8d000060900000'), 1),
  ]
  cp_shared = CANParser('hyundai_canfd_generated', [(addr, 0) for addr, _, _ in shared_frames], 1)
  assert cp_shared.update([(1_000_000_000, shared_frames)]) == {0x051, 0x180, 0x2A2, 0x2A3}

  assert cp_shared.vl[0x051]['DRIVE_GEAR_ACTIVE'] == 1
  assert _approx(cp_shared.vl[0x051]['EGO_YAW_RATE'], -0.39)
  assert _approx(cp_shared.vl[0x051]['EGO_STEER_ANGLE'], 5.0)
  assert _approx(cp_shared.vl[0x051]['EGO_SPEED'], 8.88)

  enums = CANDefine('hyundai_canfd_generated').dv[0x180]
  assert enums['SLOT1_OBJECT_CLASS'][cp_shared.vl[0x180]['SLOT1_OBJECT_CLASS']] == 'CAR'
  assert enums['SLOT1_MOTION_STATE'][cp_shared.vl[0x180]['SLOT1_MOTION_STATE']] == 'MOVING'
  assert _approx(cp_shared.vl[0x180]['SLOT1_REL_POS_X'], 12.15)
  assert _approx(cp_shared.vl[0x180]['SLOT1_REL_POS_Y'], -0.6)
  assert _approx(cp_shared.vl[0x180]['SLOT2_REL_POS_X'], 20.4)
  assert _approx(cp_shared.vl[0x180]['SLOT2_REL_POS_Y'], -4.1)

  assert _approx(cp_shared.vl[0x2A2]['LEFT_LANE_POS'], -1.46)
  assert _approx(cp_shared.vl[0x2A2]['RIGHT_LANE_POS'], 1.39)
  assert _approx(cp_shared.vl[0x2A3]['ADJ_LEFT_POS'], -4.4)
  assert _approx(cp_shared.vl[0x2A3]['ADJ_RIGHT_POS'], 4.41)

  bus1_frames = [
    (0x240, bytes.fromhex('ca18b400481f8c00823c000000000000'), 1),
    (0x270, bytes.fromhex('1d9bbaf900040100f9000401401f0d01401f0d01360a03012603090126030a01'), 1),
  ]
  cp_bus1 = CANParser('genesis_gv80_2022_rx_bus1', [(0x240, 0), (0x270, 0)], 1)
  assert cp_bus1.update([(1_000_000_000, bus1_frames)]) == {0x240, 0x270}
  assert cp_bus1.vl[0x240]['DRIVE_TRACK_ACTIVE'] == 1
  assert _approx(cp_bus1.vl[0x240]['RADAR_EGO_SPEED'], 8.75)
  assert _approx(cp_bus1.vl[0x270]['SECTOR1_DIST'], 2.49)
  assert _approx(cp_bus1.vl[0x270]['SECTOR3_DIST'], 80.0)
