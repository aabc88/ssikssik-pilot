"""GV80 순정내비 매치: 0x4B4 차로 수, 톨게이트, 0x4B5 단독 TBT 회전 폴백.

새 기능이 아니라 기존 표준 vNAVI 필드(vehicleNaviMappedLaneCount,
vehicleNaviTurnInfo)에 GV80 CAN 신호를 연결하는 매치 층만 검증한다.
분기(0x49/0x01)는 회전 안내로 승격하지 않는다.
"""
from types import SimpleNamespace

from opendbc.car.hyundai.carstate import CarState, LEGACY_NAVI_SEGMENT_4B5_MSG


def _state(gv80=True):
  state = CarState.__new__(CarState)
  state.gv80_navi = gv80
  state.totalDistance = 0.0
  state.vehicleNaviLaneHorizon = []
  state.vehicleNaviTbtTurnEvents = []
  state.vehicleNaviGv80TollgateTarget = None
  state.vehicleNaviRouteState = 1
  state.vehicleNaviRoutePathIndex = 8
  state.vehicleNaviRouteResetTimestamp = 0
  state.vehicleNaviCurveRouteActive = True
  state.vehicleNaviCurves = []
  state.vehicleNaviRampCurves = []
  state.vehicleNaviJunctions = []
  state.vehicleNaviRoadHorizon = []
  state.vehicleNaviGv80SteerHistory = []
  state.vehicleNaviGv80YawDeltaHistory = []
  state.hda_info_4a3 = None
  return state


def _ret(**kwargs):
  ret = SimpleNamespace(vehicleNaviTurnInfo=-1, vehicleNaviTurnDistance=0.0,
                        vehicleNaviTurnSource=0, vehicleNaviMappedLaneCount=0,
                        vehicleNaviAvailable=False)
  for key, value in kwargs.items():
    setattr(ret, key, value)
  return ret


def _frame(offset, path, btype, rattr, angle_deg):
  header = offset | (path << 13)
  angle_raw = round(angle_deg / 1.40625) & 0xff
  return bytes([header & 0xff, (header >> 8) & 0xff, (header >> 16) & 0xff,
                btype, rattr, angle_raw, 0, 0])


def _parser(frames):
  values = {f'BYTE_{n}': [frame[n - 1] for frame in frames] for n in range(1, 9)}
  timestamps = [(i + 1) * 100_000_000 for i in range(len(frames))]
  return SimpleNamespace(
    message_states={0x4B5: SimpleNamespace(size=8, timestamps=timestamps)},
    vl_all={LEGACY_NAVI_SEGMENT_4B5_MSG: values},
    _last_update_nanos=len(frames) * 100_000_000,
  )


def test_lane_horizon_current_and_expiry():
  state = _state()
  state._gv80_update_lane_horizon(0.0, 3)
  state._gv80_update_lane_horizon(1000.0, 2)
  assert state._gv80_current_road_lanes() == 3
  state.totalDistance = 1000.0
  assert state._gv80_current_road_lanes() == 2
  state.totalDistance = 1000.0 + 15001.0
  assert state._gv80_current_road_lanes() == 0
  state._gv80_update_lane_horizon(state.totalDistance, 7)  # invalid count ignored
  assert state._gv80_current_road_lanes() == 0


def test_lane_count_fallback_output():
  state = _state()
  state._gv80_update_lane_horizon(0.0, 4)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviMappedLaneCount == 4
  ret = _ret(vehicleNaviMappedLaneCount=2)  # existing value wins
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviMappedLaneCount == 2


def test_tollgate_from_target_and_toll_exist():
  state = _state()
  state.vehicleNaviGv80TollgateTarget = 300.0
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (6, 300.0)

  state = _state()
  state.hda_info_4a3 = {'TollExist': 1}
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (6, 40.0)


def test_toll_exist_does_not_rearm_right_after_passing():
  # 2026-12-16 실측: TollExist가 유지·깜빡이면 지날 때마다 새 40m 목표가 생겨 1분에 6회 카운트다운.
  state = _state()
  state.hda_info_4a3 = {'TollExist': 1}
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (6, 40.0)

  # 목표(40m)를 15m 넘게 지나면 해제되고, 신호가 남아 있어도 500m 동안 다시 무장하지 않는다.
  for distance in (56.0, 200.0, 400.0, 555.0):
    state.totalDistance = distance
    ret = _ret()
    state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
    assert ret.vehicleNaviTurnInfo == -1

  # 쿨다운이 끝나면 다시 정상 예고
  state.totalDistance = 557.0
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (6, 40.0)


def test_toll_cooldown_does_not_block_4b8_tollgate_preview():
  state = _state()
  state.vehicleNaviGv80TollCooldownUntil = 1000.0
  state.vehicleNaviGv80TollgateTarget = 300.0  # 0x4B8 kind=8 실제 거리 예고
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (6, 300.0)


def test_explicit_tbt_is_never_overwritten():
  state = _state()
  state.vehicleNaviGv80TollgateTarget = 100.0
  state._gv80_add_tbt_turn(2, 200.0, 90.0)
  ret = _ret(vehicleNaviTurnInfo=3, vehicleNaviTurnDistance=500.0, vehicleNaviTurnSource=1)
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (3, 500.0)
  # Explicit TBT pending (source=1, no turn yet) also blocks the fallback.
  ret = _ret(vehicleNaviTurnSource=1)
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1


def test_tbt_turn_double_lock_and_mainline_suppression():
  state = _state()
  state._gv80_add_tbt_turn(1, 250.0, -90.0)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance, ret.vehicleNaviTurnSource) == (1, 250.0, 1)

  state.vehicleNaviRouteState = 2  # guidance off: second lock closed
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1

  state.vehicleNaviRouteState = 1
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)  # freeway mainline
  assert ret.vehicleNaviTurnInfo == -1

  # 일반 시내도로(LinkClass == 0)에서는 교차로 회전이 정상 출력되어야 한다.
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=0, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance, ret.vehicleNaviTurnSource) == (1, 250.0, 1)


def test_highway_fork_promoted_only_when_route_curve_matches():
  # 2026-12-20 000000a1 seg 8 실측 재현: 앞쪽 타 우측 진출로(600m)와 뒤쪽 실제 좌측 진출로(773m)가
  # 함께 존재하고, 내 선택 경로(0x4B7) 램프 커브(46.7km/h)는 실제 진출로 +66m 지점(839m)에 위치한다.
  state = _state()
  state.vehicleNaviJunctions = [
    {"type": 1, "side": 2, "start": 600.0, "end": 640.0, "lane": 5, "source": "stub"},
    {"type": 1, "side": 1, "start": 773.0, "end": 813.0, "lane": 3, "source": "stub"},
  ]
  state.vehicleNaviCurves = [
    {"target": 839.0, "span": 40.0, "curvature": 0.015, "speed": 46.7},
  ]
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance, ret.vehicleNaviTurnSource) == (3, 773.0, 1)

  # 본선 직진 시(내 선택 경로에 램프 커브 없음)는 절대 분기로 승격하지 않는다.
  state.vehicleNaviCurves = []
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1

  # 고속 완만 커브(95 km/h)만 있거나 안내 OFF(routeActive=False)일 때도 차단.
  state.vehicleNaviCurves = [{"target": 839.0, "span": 40.0, "curvature": 0.003, "speed": 95.0}]
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1

  state.vehicleNaviCurves = [{"target": 839.0, "span": 40.0, "curvature": 0.015, "speed": 46.7}]
  state.vehicleNaviCurveRouteActive = False
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1


def test_straight_horizon_reset_preserves_turns_but_turn_or_major_entry_clears():
  state = _state()
  state._gv80_add_tbt_turn(1, 120.0, -90.0)
  state.vehicleNaviGv80TollgateTarget = 300.0
  state.vehicleNaviGv80SteerHistory = [2.0, 8.5, 4.0]

  # 직진·완만 호라이즌 재동기화(FRC 5/6)에서는 회전·톨게이트 큐 보존
  state._gv80_prune_turns_on_reset(road_class_4b4=6)
  assert len(state.vehicleNaviTbtTurnEvents) == 1
  assert state.vehicleNaviGv80TollgateTarget == 300.0

  # 큰 도로 진입(FRC 1~4) 리셋이면 초기화
  state._gv80_prune_turns_on_reset(road_class_4b4=2)
  assert state.vehicleNaviTbtTurnEvents == []
  assert state.vehicleNaviGv80TollgateTarget is None

  # 실제 회전(|steer| >= 60°) 리셋이면 초기화
  state._gv80_add_tbt_turn(2, 80.0, 90.0)
  state.vehicleNaviGv80SteerHistory = [15.0, 85.0]
  state._gv80_prune_turns_on_reset(road_class_4b4=6)
  assert state.vehicleNaviTbtTurnEvents == []


def test_contradictory_and_uturn_compound_turns_are_invalidated():
  # 15m 이내 좌·우 모순 신호 무효화
  state = _state()
  state._gv80_add_tbt_turn(1, 200.0, -90.0)
  state._gv80_add_tbt_turn(2, 205.0, 90.0)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=0, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1

  # 60m 이내 급회전 두 개 합이 135° 초과(유턴·복합교차로)이면 둘 다 무효화
  state2 = _state()
  state2._gv80_add_tbt_turn(1, 300.0, -90.0)
  state2._gv80_add_tbt_turn(1, 340.0, -85.0)
  ret2 = _ret()
  state2._update_gv80_navi_match_output(ret2, link_class=0, hda_fresh=True)
  assert ret2.vehicleNaviTurnInfo == -1


def test_straight_ic_exit_promoted_by_frc_drop_without_sharp_curve():
  # 급커브(<=75km/h)가 없는 완만 직선형 IC 진출로라도 고속도로(FRC 1·2) -> 일반도로(FRC 5·6) 하강 시 확정
  state = _state()
  state.vehicleNaviJunctions = [
    {"type": 1, "side": 2, "start": 450.0, "end": 490.0, "lane": 4, "source": "stub"},
  ]
  state.vehicleNaviRoadHorizon = [(0.0, 1), (560.0, 5)]
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance, ret.vehicleNaviTurnSource) == (4, 450.0, 1)

  # 본선 직진(FRC 2 유지)이면 차단
  state.vehicleNaviRoadHorizon = [(0.0, 1), (560.0, 2)]
  ret2 = _ret()
  state._update_gv80_navi_match_output(ret2, link_class=1, hda_fresh=True)
  assert ret2.vehicleNaviTurnInfo == -1


def test_near_turn_reanchors_long_range_odometry_drift():
  # 2km 원거리 예고 후 1910m 주행(적분 오차 25m 발생) 뒤 근거리 63m 재수신 시 0m 수준으로 재보정
  state = _state()
  state._gv80_add_tbt_turn(1, 1998.0, -90.0)
  state.totalDistance = 1910.0
  state._gv80_add_tbt_turn(1, 63.0, -92.0)
  assert len(state.vehicleNaviTbtTurnEvents) == 1
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=0, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (1, 63.0)


def test_side_ramp_veto_and_lane_drop_fork_confirmation():
  # 4차로 -> 2차로 급감(완만 직선형 분기)은 0x4B0 옆 램프 Veto가 없을 때만 확정
  state = _state()
  state.vehicleNaviJunctions = [
    {"type": 1, "side": 2, "start": 500.0, "end": 540.0, "lane": 4, "source": "stub"},
  ]
  state.vehicleNaviLaneHorizon = [(0.0, 4), (580.0, 2)]
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (4, 500.0)

  # 0x4B0(path=9) 옆 램프에만 급커브가 있고 내 경로(0x4B7)엔 커브가 없으면 본선 직진으로 Veto
  state.vehicleNaviRampCurves = [{"target": 560.0, "span": 40.0, "curvature": 0.015, "speed": 50.0}]
  ret2 = _ret()
  state._update_gv80_navi_match_output(ret2, link_class=1, hda_fresh=True)
  assert ret2.vehicleNaviTurnInfo == -1


def test_stationary_steer_twitch_preserves_turns_until_real_yaw():
  state = _state()
  state._gv80_add_tbt_turn(1, 100.0, -90.0)
  # 정차/저속에서 핸들만 70° 살짝 꺾고 실제 차체는 3°만 회전 -> 큐 보존
  state.vehicleNaviGv80SteerHistory = [70.0]
  state.vehicleNaviGv80YawDeltaHistory = [1.0, 2.0]
  state._gv80_prune_turns_on_reset(road_class_4b4=6)
  assert len(state.vehicleNaviTbtTurnEvents) == 1

  # 실제 차체가 30° 이상 회전하면 교차로 통과로 보고 초기화
  state.vehicleNaviGv80YawDeltaHistory = [15.0, 18.0]
  state._gv80_prune_turns_on_reset(road_class_4b4=6)
  assert state.vehicleNaviTbtTurnEvents == []


def test_consume_tbt_turn_frames():
  state = _state()
  frames = [
    _frame(300, 8, 0xa9, 0x08, -90.0),   # left turn, calc bit set
    _frame(500, 8, 0xa9, 0x00, 90.0),    # calc bit clear: first lock closed
    _frame(700, 8, 0x49, 0x08, 45.0),    # branch: junction only, never a turn
    _frame(900, 8, 0xa9, 0x08, 32.0),    # angle too small (< 45 deg, gentle arterial bend)
    _frame(1000, 8, 0xa9, 0x08, 160.0),  # U-turn (> 135 deg) excluded
    _frame(1100, 9, 0xa9, 0x08, 90.0),   # wrong path
  ]
  state._gv80_consume_tbt_turn_frames(_parser(frames), 0, 500_000_000, 8)
  assert [(ev['type'], ev['target']) for ev in state.vehicleNaviTbtTurnEvents] == [(1, 300.0)]


def test_non_gv80_is_untouched():
  state = _state(gv80=False)
  state._gv80_update_lane_horizon(0.0, 3)
  state.vehicleNaviGv80TollgateTarget = 100.0
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1 and ret.vehicleNaviMappedLaneCount == 0


def test_unconfirmed_road_and_passed_turn_do_not_publish_a_turn():
  state = _state()
  state._gv80_add_tbt_turn(2, 100., 90.)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=0, hda_fresh=False)
  assert ret.vehicleNaviTurnInfo == -1
  state.totalDistance = 104.
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1


def test_new_path_does_not_reuse_a_previous_turn_or_toll():
  state = _state()
  state.vehicleNaviRoutePathIndex = 8
  state.vehicleNaviGv80TollgateTarget = 120.
  state._gv80_add_tbt_turn(2, 100., 90.)
  state._gv80_consume_tbt_turn_frames(_parser([_frame(500, 9, 0xa9, 8, -90)]), 0, 100_000_000, 9)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=5, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (1, 500.)


def test_invalid_road_class_never_queues_a_turn():
  state = _state()
  state._gv80_consume_tbt_turn_frames(_parser([_frame(100, 8, 0xa9, 15, -90)]), 0, 100_000_000, 8)
  assert not state.vehicleNaviTbtTurnEvents
