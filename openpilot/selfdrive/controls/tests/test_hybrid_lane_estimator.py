from types import SimpleNamespace

from openpilot.selfdrive.controls.lib.desire_helper import BLINKER_NONE, BLINKER_RIGHT, DesireHelper
from openpilot.selfdrive.controls.lib.desire_lib.lane_estimator import HybridLaneEstimator


def test_stock_navi_priority_and_seamless_dropout_anchoring():
  est = HybridLaneEstimator()

  # 1. Valid stock navi takes priority with confidence 1.0 and anchors the background EMA.
  pos = est.update(
      navi_current_lane=2,
      navi_lane_count=4,
      lane_width_m=3.5,
      left_road_edge_m=5.2,
      right_road_edge_m=8.8,
      left_lane_available=True,
      right_lane_available=True,
  )
  assert (pos.current_lane, pos.total_lanes) == (2, 4)
  assert pos.source == "navi" and pos.confidence == 1.0 and pos.label == "2/4"

  # 2. Stock navi drops to 0/0 (e.g. tunnel or new road): sensor fallback continues seamlessly at 2/4.
  pos_drop = est.update(
      navi_current_lane=0,
      navi_lane_count=0,
      lane_width_m=3.5,
      left_road_edge_m=5.2,
      right_road_edge_m=8.8,
      left_lane_available=True,
      right_lane_available=True,
  )
  assert (pos_drop.current_lane, pos_drop.total_lanes) == (2, 4)
  assert pos_drop.source == "sensor" and pos_drop.confidence >= 0.65

  # 3. Completing a right lane change shifts EMA immediately to 3/4.
  est.notify_lane_change_completed("right", lane_w=3.5)
  pos_after = est.update(
      navi_current_lane=0,
      navi_lane_count=0,
      lane_width_m=3.5,
      left_road_edge_m=8.7,
      right_road_edge_m=5.3,
      left_lane_available=True,
      right_lane_available=True,
  )
  assert (pos_after.current_lane, pos_after.total_lanes) == (3, 4)
  assert pos_after.lanes_right == 1


def test_multi_sensor_fallback_uses_yellow_line_and_radar_tracks():
  est = HybridLaneEstimator()
  right_far_car = SimpleNamespace(status=True, dRel=45.0, yRel=-7.2)

  # Left yellow centerline -> Lane 1; radar vehicle 2 lanes to the right -> at least 3 total lanes.
  pos = est.update(
      navi_current_lane=0,
      navi_lane_count=0,
      lane_width_m=3.5,
      left_road_edge_m=1.8,
      right_road_edge_m=5.0,
      left_lane_available=False,
      right_lane_available=True,
      left_line_yellow=True,
      right_radar_leads=[right_far_car],
  )
  assert pos.current_lane == 1
  assert pos.total_lanes >= 3
  assert pos.source == "sensor"


def test_desire_helper_uses_fallback_for_highway_pre_lane_and_overtake_guard():
  h = DesireHelper(has_rear_bsm=True, fingerprint="KIA_EV4")
  h.atcPreLaneChange = True
  # Simulate anchored 2/4 estimate during a temporary stock-navi 0/0 dropout.
  h.lane_position = h.lane_estimator.update(
      navi_current_lane=2, navi_lane_count=4, lane_width_m=3.5,
      left_road_edge_m=5.2, right_road_edge_m=8.8,
      left_lane_available=True, right_lane_available=True,
  )
  h.lane_position = h.lane_estimator.update(
      navi_current_lane=0, navi_lane_count=0, lane_width_m=3.5,
      left_road_edge_m=5.2, right_road_edge_m=8.8,
      left_lane_available=True, right_lane_available=True,
  )
  h.right.lane_available = True
  h.right.lane_change_available_geom = True
  h.right.lane_exist_count.counter = 10

  cs = SimpleNamespace(
      canValid=True,
      vEgo=28.0,
      vehicleNaviControlledAccessRoad=True,
      vehicleNaviCurrentLane=0,
      vehicleNaviLaneCount=0,
  )
  nav = SimpleNamespace(atcType="fork right prepare", xDistToTurn=2400.0)

  # A vision estimate of two remaining lanes cannot extend the selected right window.
  assert h._atc_pre_lane_direction(cs, nav, True, True, 1000) == BLINKER_NONE
  nav.xDistToTurn = 1000
  assert h._atc_pre_lane_direction(cs, nav, True, True, 1000) == BLINKER_RIGHT
  assert h._right_exit_blocks_left_overtake(cs, nav)

  # Stock navi Lane 2/4 immediately prevents false Lane-1 keep-right even if left vision momentarily drops.
  cs_lane2 = SimpleNamespace(canValid=True, vehicleNaviCurrentLane=2, vehicleNaviLaneCount=4)
  cs_lane1 = SimpleNamespace(canValid=True, vehicleNaviCurrentLane=1, vehicleNaviLaneCount=4)
  h.left.lane_exist_count.counter = 0
  h.left.lane_change_available_geom = False
  assert not h._in_highway_lane1(cs_lane2, None)
  assert h._in_highway_lane1(cs_lane1, None)
  assert h._atc_pre_lane_direction(
      SimpleNamespace(canValid=True, vEgo=28.0, vehicleNaviControlledAccessRoad=True,
                      vehicleNaviCurrentLane=4, vehicleNaviLaneCount=4),
      nav, True, True, 1000,
  ) == BLINKER_NONE


def test_mainline_map_disagreement_preserves_lane_without_inventing_total():
  estimator = HybridLaneEstimator()
  estimate = estimator.update(navi_current_lane=3, navi_lane_count=6, mapped_lane_count=4)
  assert (estimate.current_lane, estimate.total_lanes, estimate.label) == (3, 0, "3/?")
  assert estimator.update(navi_current_lane=5, navi_lane_count=6, mapped_lane_count=4).label == "?/?"
  assert estimator.update(navi_current_lane=4, navi_lane_count=5, mapped_lane_count=5).label == "4/5"


def test_mainline_camera_extra_lanes_do_not_extend_exit_approach():
  h = DesireHelper(has_rear_bsm=True, fingerprint="KIA_EV4")
  cs = SimpleNamespace(canValid=True, vehicleNaviControlledAccessRoad=True,
                       vehicleNaviCurrentLane=3, vehicleNaviLaneCount=6, vehicleNaviMappedLaneCount=4)
  nav = SimpleNamespace(atcType="fork right prepare", xDistToTurn=3000)
  assert h._atc_pre_lane_direction(cs, nav, True, True, 2000) == BLINKER_NONE
  nav.xDistToTurn = 1795
  cs.vehicleNaviCurrentLane, cs.vehicleNaviLaneCount, cs.vehicleNaviMappedLaneCount = 4, 5, 5
  assert h._atc_pre_lane_direction(cs, nav, True, True, 2000) == BLINKER_RIGHT
  cs.vehicleNaviCurrentLane = 5
  cs.vehicleNaviMappedLaneCount = 6
  assert h._atc_pre_lane_direction(cs, nav, True, True, 2000) == BLINKER_NONE


def test_mapped_lane_count_anchors_edge_and_interior_lanes():
  # 4차로 고속도로 끝차로(오른쪽 실선 + 우측 차로 없음): 비전이 왼쪽을 좁게 봐도 4/4로 확정.
  est_right = HybridLaneEstimator()
  pos_r = est_right.update(
      navi_current_lane=0,
      navi_lane_count=0,
      mapped_lane_count=4,
      lane_width_m=3.5,
      left_road_edge_m=5.0,
      right_road_edge_m=1.8,
      left_lane_available=True,
      right_lane_available=False,
      right_line_solid=True,
  )
  assert (pos_r.current_lane, pos_r.total_lanes, pos_r.label) == (4, 4, "4/4")
  assert pos_r.confidence >= 0.85

  # 4차로 고속도로 1차로(왼쪽 흰색 실선 + 좌측 차로 없음): 비전이 오른쪽을 좁게 봐도 1/4로 확정.
  est_left = HybridLaneEstimator()
  pos_l = est_left.update(
      navi_current_lane=0,
      navi_lane_count=0,
      mapped_lane_count=4,
      lane_width_m=3.5,
      left_road_edge_m=1.9,
      right_road_edge_m=5.2,
      left_lane_available=False,
      right_lane_available=True,
      left_line_solid=True,
  )
  assert (pos_l.current_lane, pos_l.total_lanes, pos_l.label) == (1, 4, "1/4")

  # 4차로 고속도로 3차로(오른쪽 벽이 더 가까움): 오른쪽 경계 기준 3/4로 보정.
  est_mid = HybridLaneEstimator()
  pos_m = est_mid.update(
      navi_current_lane=0,
      navi_lane_count=0,
      mapped_lane_count=4,
      lane_width_m=3.5,
      left_road_edge_m=9.5,
      right_road_edge_m=5.2,
      left_lane_available=True,
      right_lane_available=True,
      left_line_dashed=True,
      right_line_dashed=True,
  )
  assert (pos_m.current_lane, pos_m.total_lanes, pos_m.label) == (3, 4, "3/4")


def test_bsd_and_dashed_line_prevent_false_edge_lane():
  est = HybridLaneEstimator()
  # 비전이 우측 경계를 좁게 보더라도 우측 BSD에 차가 감지되면 끝차로(n_right=0)로 착각하지 않음.
  pos = est.update(
      navi_current_lane=0,
      navi_lane_count=0,
      mapped_lane_count=3,
      lane_width_m=3.5,
      left_road_edge_m=5.2,
      right_road_edge_m=2.0,
      left_lane_available=True,
      right_lane_available=False,
      right_blindspot=True,
  )
  assert pos.current_lane == 2
  assert pos.total_lanes == 3
  assert pos.lanes_right >= 1

  # 왼쪽이 노란선(중앙선)이면 반대편 차량으로 BSD가 울려도 1차로 유지.
  est_y = HybridLaneEstimator()
  pos_y = est_y.update(
      navi_current_lane=0,
      navi_lane_count=0,
      mapped_lane_count=3,
      lane_width_m=3.5,
      left_road_edge_m=1.8,
      right_road_edge_m=8.5,
      left_lane_available=False,
      right_lane_available=True,
      left_line_yellow=True,
      left_blindspot=True,
  )
  assert (pos_y.current_lane, pos_y.total_lanes) == (1, 3)


def test_outdated_map_lane_count_does_not_shrink_wide_road():
  # 구버전 지도가 2차로로 보내더라도 양쪽 도로 경계가 선명한 4차로 도로면 2차로로 강제 축소하지 않음.
  est = HybridLaneEstimator()
  pos = est.update(
      navi_current_lane=0,
      navi_lane_count=0,
      mapped_lane_count=2,
      lane_width_m=3.5,
      left_road_edge_m=5.2,
      right_road_edge_m=8.8,
      left_lane_available=True,
      right_lane_available=True,
      left_line_dashed=True,
      right_line_dashed=True,
  )
  assert (pos.current_lane, pos.total_lanes) == (2, 4)


def test_map_count_without_any_road_edge_is_not_trusted_for_lane_control():
  for solid, blindspot in (("left_line_solid", "right_blindspot"), ("right_line_solid", "left_blindspot")):
    pos = HybridLaneEstimator().update(
        mapped_lane_count=4,
        left_lane_available=True,
        right_lane_available=True,
        **{solid: True, blindspot: True},
    )
    assert pos.confidence < 0.65


def test_map_count_does_not_invent_position_when_both_sides_are_closed():
  # 3차로 도로의 어느 차로인지 모르는 상태를 1/3로 확정하지 않는다.
  pos = HybridLaneEstimator().update(
      mapped_lane_count=3,
      lane_width_m=3.5,
      left_road_edge_m=5.2,
      right_road_edge_m=5.2,
      left_line_solid=True,
      right_line_solid=True,
  )
  assert pos.total_lanes < 2


def test_six_lane_cap_keeps_the_lane_confirmed_on_the_right():
  pos = HybridLaneEstimator().update(
      lane_width_m=3.5,
      left_road_edge_m=19.25,
      right_road_edge_m=1.75,
      left_lane_available=True,
      right_lane_available=False,
      right_blindspot=True,
  )
  assert (pos.current_lane, pos.total_lanes, pos.lanes_right) == (5, 6, 1)
