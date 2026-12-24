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
  state.vehicleNaviGv80ForkEvents = []
  state.vehicleNaviGv80MainStubBuffer = []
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


def _frame(offset, path, btype, rattr, angle_deg, sub=0, lane_fow=0):
  header = offset | (path << 13) | (sub << 21)
  angle_raw = round(angle_deg / 1.40625) & 0xff
  return bytes([header & 0xff, (header >> 8) & 0xff, (header >> 16) & 0xff,
                btype, rattr, angle_raw, lane_fow & 0xff, 0])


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


def test_4b5_paired_stub_matches_real_right_and_left_exits_and_ignores_mainline():
  # 1) 2026-12-23 000000a7 seg 14 실측 재현: 본선 좌커브(sub=0 FOW=2 본선, -12.7°) 옆 우측 출구(sub=1, +5.6°) 통과.
  #    본선 커브가 있어도 선택 경로 FOW가 본선(2)이므로 절대 우측 분기(4)로 오판하지 않는다.
  state = _state()
  mainline_frames = [
    _frame(1999, 8, 0xa9, 0x0a, -12.7, sub=0, lane_fow=0x22),  # 2차로 본선(FOW=2)
    _frame(1995, 8, 0x49, 0x0a, +5.6, sub=1, lane_fow=0x22),   # 비선택 우측 가지
  ]
  cp = _parser(mainline_frames)
  state._gv80_consume_tbt_turn_frames(cp, 0, cp._last_update_nanos, 8)
  state.vehicleNaviCurves = [{"target": 1990.0, "span": 40.0, "curvature": 0.015, "speed": 62.0}]
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1

  # 2) 2026-12-21 000000a5 seg 40 김포공항 우측 분기 실측 재현:
  #    sub=0(선택 경로: 1차로 램프 FOW=5, +5.6°) vs sub=1(비선택 부천 방향: 2차로, -9.8°) -> 우측 분기(4) 확정!
  exit_frames = [
    _frame(1997, 8, 0xa9, 0x0a, +5.6, sub=0, lane_fow=0x15),   # 1차로 램프(FOW=5)
    _frame(1993, 8, 0x49, 0x0a, -9.8, sub=1, lane_fow=0x25),   # 비선택 좌측 가지
  ]
  cp2 = _parser(exit_frames)
  state._gv80_consume_tbt_turn_frames(cp2, 0, cp2._last_update_nanos, 8)
  ret2 = _ret()
  state._update_gv80_navi_match_output(ret2, link_class=2, hda_fresh=True)
  assert (ret2.vehicleNaviTurnInfo, ret2.vehicleNaviTurnDistance, ret2.vehicleNaviTurnSource) == (4, 1993.0, 1)

  # 3) 좌측 출구 분기: sub=0(램프 FOW=5, -14.1°) vs sub=1(본선 FOW=2, +4.2°) -> 좌측 분기(3) 확정!
  state_left = _state()
  left_frames = [
    _frame(800, 8, 0xa9, 0x0a, -14.1, sub=0, lane_fow=0x15),
    _frame(796, 8, 0x49, 0x0a, +4.2, sub=1, lane_fow=0x42),
  ]
  cp_l = _parser(left_frames)
  state_left._gv80_consume_tbt_turn_frames(cp_l, 0, cp_l._last_update_nanos, 8)
  ret_l = _ret()
  state_left._update_gv80_navi_match_output(ret_l, link_class=1, hda_fresh=True)
  assert (ret_l.vehicleNaviTurnInfo, ret_l.vehicleNaviTurnDistance, ret_l.vehicleNaviTurnSource) == (3, 796.0, 1)

  # 안내 OFF(routeActive=False)일 때는 분기 출력을 차단한다.
  state_left.vehicleNaviCurveRouteActive = False
  ret_off = _ret()
  state_left._update_gv80_navi_match_output(ret_off, link_class=1, hda_fresh=True)
  assert ret_off.vehicleNaviTurnInfo == -1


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


def test_fork_reanchors_on_approach_and_near_fork_survives_straight_freeway_reset():
  # 2km 전 최초 우측 분기 수신 후 790m 주행한 뒤 1201m 근접 재수신 시 최신 오프셋으로 재보정하고,
  # 분기 임박(<=250m) 상태에서 직진 고속도로 리셋이 오면 분기 큐를 보존하되 원거리 잔상은 정리한다.
  state = _state()
  f_far = [
    _frame(1997, 8, 0xa9, 0x0a, +15.5, sub=0, lane_fow=0x15),
    _frame(1993, 8, 0x49, 0x0a, -4.2, sub=1, lane_fow=0x42),
  ]
  cp_far = _parser(f_far)
  state._gv80_consume_tbt_turn_frames(cp_far, 0, cp_far._last_update_nanos, 8, link_class=1, hda_fresh=True)
  state.totalDistance = 790.0

  # 1201m 재수신(적분 오차 2m 보정)
  f_mid = [
    _frame(1204, 8, 0xa9, 0x0a, +15.5, sub=0, lane_fow=0x15),
    _frame(1201, 8, 0x49, 0x0a, -4.2, sub=1, lane_fow=0x42),
  ]
  cp_mid = _parser(f_mid)
  cp_mid.message_states[0x4B5].timestamps = [1_000_000_000, 1_100_000_000]
  cp_mid._last_update_nanos = 1_100_000_000
  state._gv80_consume_tbt_turn_frames(cp_mid, 900_000_000, 1_100_000_000, 8, link_class=1, hda_fresh=True)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (4, 1201.0)

  # 원거리(1201m) 직진 고속도로 리셋에서도 출구 분기는 끊김 없이 보존된다.
  state.vehicleNaviGv80SteerHistory = [1.5, 3.0]
  state._gv80_prune_turns_on_reset(road_class_4b4=2)
  assert len(state.vehicleNaviGv80ForkEvents) == 1

  # 일반도로(link_class=0) 주행 중 고속도로 진입로(On-ramp)는 시내에서는 우분기 안내하고,
  # 고속도로/전용도로(link_class=2)에 올라타면 즉시 자동 종료한다.
  state_city = _state()
  cp_onramp = _parser(f_far)
  state_city._gv80_consume_tbt_turn_frames(cp_onramp, 0, cp_onramp._last_update_nanos, 8, link_class=0, hda_fresh=True)
  ret_city = _ret()
  state_city._update_gv80_navi_match_output(ret_city, link_class=0, hda_fresh=True)
  assert (ret_city.vehicleNaviTurnInfo, ret_city.vehicleNaviTurnDistance) == (4, 1993.0)
  ret_after_entry = _ret()
  state_city._update_gv80_navi_match_output(ret_after_entry, link_class=2, hda_fresh=True)
  assert ret_after_entry.vehicleNaviTurnInfo == -1


def test_city_intersection_turn_into_onramp_stays_a_turn():
  # 시내 교차로에서 90도로 꺾어 진입로에 들어가면 4m 앞의 가지가 회전 안내를 분기로 바꾸지 않는다.
  for angle, turn in ((90.0, 2), (-90.0, 1)):
    state = _state()
    cp = _parser([
      _frame(300, 8, 0xa9, 0x0d, angle, sub=0, lane_fow=0x15),
      _frame(296, 8, 0x49, 0x0d, 0.0, sub=1, lane_fow=0x22),
    ])
    state._gv80_consume_tbt_turn_frames(cp, 0, cp._last_update_nanos, 8, link_class=0, hda_fresh=True)
    ret = _ret()
    state._update_gv80_navi_match_output(ret, link_class=0, hda_fresh=True)
    assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (turn, 300.0)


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


def test_reroute_to_mainline_clears_previously_queued_fork():
  # 출구 분기가 등록된 뒤 같은 지점에서 본선 직진(FOW=2) 쌍이 재수신되면 기존 분기를 즉시 해제한다.
  state = _state()
  exit_pair = [
    _frame(600, 8, 0xa9, 0x0a, +15.5, sub=0, lane_fow=0x15),
    _frame(596, 8, 0x49, 0x0a, -4.2, sub=1, lane_fow=0x42),
  ]
  cp1 = _parser(exit_pair)
  state._gv80_consume_tbt_turn_frames(cp1, 0, cp1._last_update_nanos, 8)
  assert len(state.vehicleNaviGv80ForkEvents) == 1

  mainline_pair = [
    _frame(600, 8, 0xa9, 0x0a, 0.0, sub=0, lane_fow=0x42),
    _frame(596, 8, 0x49, 0x0a, +19.7, sub=1, lane_fow=0x15),
  ]
  cp2 = _parser(mainline_pair)
  cp2.message_states[0x4B5].timestamps = [1_000_000_000, 1_100_000_000]
  cp2._last_update_nanos = 1_100_000_000
  state._gv80_consume_tbt_turn_frames(cp2, 900_000_000, 1_100_000_000, 8)
  assert state.vehicleNaviGv80ForkEvents == []


def _feed(state, frames, start, link_class=1):
  # frames는 start(ms)부터 100ms 간격으로 들어온다.
  cp = _parser(frames)
  stamps = [start * 1_000_000 + i * 100_000_000 for i in range(len(frames))]
  cp.message_states[0x4B5].timestamps = stamps
  cp._last_update_nanos = stamps[-1]
  state._gv80_consume_tbt_turn_frames(cp, 0, stamps[-1], 8, link_class=link_class, hda_fresh=True)


RIGHT_EXIT = (_frame(300, 8, 0xa9, 0x09, 15.5, sub=0, lane_fow=0x15), _frame(296, 8, 0x49, 0x09, -4.2, sub=1, lane_fow=0x42))


def test_reset_or_guidance_break_does_not_pair_with_old_selected_path():
  state = _state()
  _feed(state, RIGHT_EXIT[:1], 1000)
  state.vehicleNaviRouteResetTimestamp = 1_050_000_000
  _feed(state, RIGHT_EXIT[1:], 1100)
  assert state.vehicleNaviGv80ForkEvents == []

  state = _state()
  _feed(state, [RIGHT_EXIT[0], _frame(300, 8, 0xa9, 0x01, 15.5), RIGHT_EXIT[1]], 1000)
  assert state.vehicleNaviGv80ForkEvents == []


def test_reroute_shifted_by_a_metre_uses_the_new_selected_path():
  state = _state()
  _feed(state, RIGHT_EXIT, 1000)
  assert len(state.vehicleNaviGv80ForkEvents) == 1
  _feed(state, [_frame(301, 8, 0xa9, 0x09, 0.0, sub=0, lane_fow=0x42), _frame(297, 8, 0x49, 0x09, 19.7, sub=1, lane_fow=0x15)], 1200)
  assert state.vehicleNaviGv80ForkEvents == []


def test_onramp_pair_completed_after_freeway_entry_is_not_announced():
  state = _state()
  _feed(state, RIGHT_EXIT[:1], 1000, link_class=0)
  _feed(state, RIGHT_EXIT[1:], 1100, link_class=1)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=1, hda_fresh=True)
  assert ret.vehicleNaviTurnInfo == -1


def test_city_turn_replaces_a_queued_onramp_at_the_same_node():
  state = _state()
  _feed(state, RIGHT_EXIT, 1000, link_class=0)
  assert len(state.vehicleNaviGv80ForkEvents) == 1
  _feed(state, [_frame(300, 8, 0xa9, 0x09, 90.0, sub=0, lane_fow=0x15), _frame(296, 8, 0x49, 0x09, 0.0, sub=1, lane_fow=0x22)], 1200, link_class=0)
  ret = _ret()
  state._update_gv80_navi_match_output(ret, link_class=0, hda_fresh=True)
  assert (ret.vehicleNaviTurnInfo, ret.vehicleNaviTurnDistance) == (2, 300.0)


def test_branch_frames_keep_their_own_timestamps():
  # 한 묶음에 분기 두 곳이 오면 앞 가지는 뒤 지점의 선택 경로와 짝짓지 않는다.
  state = _state()
  frames = [
    _frame(300, 8, 0xa9, 0x09, 5.6, sub=0, lane_fow=0x15), _frame(296, 8, 0x49, 0x09, -9.8, sub=1, lane_fow=0x42),
    _frame(312, 8, 0xa9, 0x09, -14.1, sub=0, lane_fow=0x15), _frame(308, 8, 0x49, 0x09, 4.2, sub=1, lane_fow=0x42),
  ]
  _feed(state, frames, 1000)
  branches = state._gv80_branch_frames(_parser(frames), 0, 400_000_000, 8, True)
  assert [ts for ts, _ in branches] == [200_000_000, 400_000_000]
  assert state._gv80_match_main_stub(1_100_000_000, 8, 296)["offset"] == 300.0
  assert state._gv80_match_main_stub(1_300_000_000, 8, 308)["offset"] == 312.0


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
