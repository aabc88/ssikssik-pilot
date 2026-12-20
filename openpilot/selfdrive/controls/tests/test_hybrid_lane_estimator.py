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
