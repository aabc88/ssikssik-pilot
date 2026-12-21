import ast
from pathlib import Path
from types import SimpleNamespace as NS


def _load_outermost_navi_lane_wait():
  src_path = Path(__file__).resolve().parents[1] / "selfdrived.py"
  tree = ast.parse(src_path.read_text())
  fn_node = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "outermost_navi_lane_wait")
  mod = ast.Module(body=[fn_node], type_ignores=[])
  ast.fix_missing_locations(mod)
  ns = {
    "LaneChangeDirection": NS(left="left", right="right", none="none"),
  }
  exec(compile(mod, str(src_path), "exec"), ns)
  return ns["outermost_navi_lane_wait"], ns["LaneChangeDirection"]


def _cs(available=True, lane=1, count=5, left_blinker=False, right_blinker=False):
  return NS(
    vehicleNaviAvailable=available,
    vehicleNaviCurrentLane=lane,
    vehicleNaviLaneCount=count,
    leftBlinker=left_blinker,
    rightBlinker=right_blinker,
  )


def test_suppresses_idle_outermost_navi_lane_wait_only():
  fn, LCD = _load_outermost_navi_lane_wait()
  # Replays 0000049c--21: lane 1/5 or 1/4, fork left, no blinker -> suppressed.
  assert fn(_cs(True, 1, 5, False, False), LCD.left) is True
  assert fn(_cs(True, 1, 4, False, False), LCD.left) is True
  assert fn(_cs(True, 4, 4, False, False), LCD.right) is True
  # Manual blinker keeps the alert.
  assert fn(_cs(True, 1, 5, True, False), LCD.left) is False
  assert fn(_cs(True, 4, 4, False, True), LCD.right) is False
  # Interior lanes keep the alert.
  assert fn(_cs(True, 2, 4, False, False), LCD.left) is False
  assert fn(_cs(True, 3, 4, False, False), LCD.right) is False
  # Unavailable or unknown navi keeps the alert.
  assert fn(_cs(False, 1, 5, False, False), LCD.left) is False
  assert fn(_cs(True, 0, 0, False, False), LCD.left) is False
  assert fn(_cs(True, 1, 15, False, False), LCD.left) is False
  assert fn(_cs(True, 1, 5, False, False), LCD.none) is False
