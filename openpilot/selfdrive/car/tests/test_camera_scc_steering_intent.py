import ast
import random
from pathlib import Path
from types import SimpleNamespace

import pytest

from openpilot.cereal import car
from openpilot.selfdrive.car import cruise
from opendbc.car.hyundai.carstate import CarState
from opendbc.car.hyundai.values import Buttons, HyundaiFlags


@pytest.fixture
def setup_driver(monkeypatch):
  def setup(auto_engage=0, ev4_mode=0, cancel_mode=None):
    cancel_mode = (0 if ev4_mode else 1) if cancel_mode is None else cancel_mode

    class Settings:
      def __init__(self, *args):
        pass

      def get_int(self, key):
        return {"AutoEngage": auto_engage, "CruiseButtonLongDelay": 40,
                "CruiseSpeedUnit": 10, "CruiseSpeedUnitBasic": 1, "CancelButtonMode": cancel_mode}.get(key, 0)

      def get_float(self, key):
        return float(self.get_int(key))

      def get_bool(self, key):
        return False

    monkeypatch.setattr(cruise, "Params", Settings)
    monkeypatch.setattr(cruise, "CommandReader", lambda *args: SimpleNamespace(read=lambda **kwargs: None))
    cp = car.CarParams(brand="hyundai", flags=int(HyundaiFlags.CANFD | HyundaiFlags.CAMERA_SCC),
                       openpilotLongitudinalControl=True, pcmCruise=False)
    if ev4_mode:
      cp.carFingerprint = "KIA_EV4"
      cp.safetyConfigs = [dict(safetyModel="hyundaiCanfd", safetyParam=ev4_mode)]
    state = CarState.__new__(CarState)
    state.CP = cp
    state.main_enabled = auto_engage == 2
    state.manual_main_off_latched = False
    state.MainMode_ACC = False
    helper = cruise.VCruiseSsikssik(cp)
    cs = car.CarState(canValid=True, gearShifter="drive", vEgo=20., vEgoCluster=20.)
    sm = type("Messages", (dict,), {"alive": {"longitudinalPlan": False, "radarState": False,
                                             "drivingModelData": False}, "seen": {"carrotMan": False}})(
      carControl=car.CarControl(enabled=False, latActive=False, longActive=False))

    def tick(stock_main, *, main_release=False, button=Buttons.NONE, event=None):
      cs.radarInput.lastCanMonoTime += 10_000_000
      cs.radarInput.receiveMonoTime = cs.radarInput.lastCanMonoTime + 500_000
      cs.radarInput.canPacketCount = 1
      state.MainMode_ACC = stock_main
      state._update_canfd_main_enabled(button, main_release)
      cs.cruiseState.available = state.main_enabled  # Initialized/ready card path.
      cs.buttonEvents = [] if event is None else [car.CarState.ButtonEvent(type=event[0], pressed=event[1])]
      helper.update_v_cruise(cs, sm, True)
      cs.latEnabled = helper._lat_enabled  # Same publication as card.update.
      return cs

    return state, helper, tick
  return setup


EV4_MODE = 189 | 8192 | 16384
BUTTON_SEQUENCES = {
  "main_off_keeps_steering": ([("mainCruise", True), ("mainCruise", False)], [True, True]),
  "main_on_rearms_steering": ([("mainCruise", True), ("mainCruise", False), ("lfaButton", True), ("lfaButton", False),
                               ("mainCruise", True), ("mainCruise", False)], [True, True, True, False, False, True]),
  "cancel_keeps_steering": ([("cancel", True), ("cancel", False)], [True, True]),
  "lfa_toggles_after_main": ([("mainCruise", True), ("mainCruise", False), ("lfaButton", True), ("lfaButton", False),
                              ("lfaButton", True), ("lfaButton", False)], [True, True, True, False, False, True]),
  "set_after_main": ([("mainCruise", True), ("mainCruise", False), ("lfaButton", True), ("lfaButton", False),
                      ("decelCruise", True), ("decelCruise", False)], [True, True, True, False, True, True]),
}


@pytest.mark.parametrize("ev4_mode", [0, EV4_MODE])
@pytest.mark.parametrize("sequence", BUTTON_SEQUENCES)
def test_ev4_buttons_match_other_hyundai_kia(setup_driver, ev4_mode, sequence):
  state, helper, tick = setup_driver(auto_engage=2, ev4_mode=ev4_mode, cancel_mode=0)
  assert helper.ev4_alt2 == bool(ev4_mode)
  assert tick(False).latEnabled
  events, expected = BUTTON_SEQUENCES[sequence]
  seen = []
  for kind, pressed in events:
    button = Buttons.SET_DECEL if (kind, pressed) == ("decelCruise", True) else Buttons.NONE
    seen.append(tick(False, event=(kind, pressed), button=button, main_release=(kind, pressed) == ("mainCruise", False)).latEnabled)
  assert seen == expected
  # MAIN off withdraws cruise availability, which ends longitudinal control.
  assert state.main_enabled == (sequence not in ("main_off_keeps_steering", "lfa_toggles_after_main"))


def test_ev4_random_button_presses_match_other_hyundai_kia(setup_driver):
  rng = random.Random(157)
  presses = [rng.choice(("mainCruise", "cancel", "lfaButton", "accelCruise", "decelCruise")) for _ in range(300)]
  holds = [rng.choice((1, 3, 90)) for _ in presses]
  traces = []
  for ev4_mode in (0, EV4_MODE):
    state, helper, tick = setup_driver(auto_engage=2, ev4_mode=ev4_mode, cancel_mode=0)
    trace = []
    for kind, hold in zip(presses, holds, strict=True):
      button = {"accelCruise": Buttons.RES_ACCEL, "decelCruise": Buttons.SET_DECEL}.get(kind, Buttons.NONE)
      for i in range(hold):
        tick(False, event=(kind, True) if i == 0 else None, button=button)
      tick(False, event=(kind, False), main_release=kind == "mainCruise")
      trace.append((helper._lat_enabled, state.main_enabled, helper._cruise_cancel_state))
    traces.append(trace)
  assert traces[0] == traces[1]
  assert {lat for lat, _, _ in traces[0]} == {False, True}


def test_ev4_recorded_legacy_mode_preserves_cancel_setting(setup_driver):
  _, _, tick = setup_driver(auto_engage=1, ev4_mode=189)
  assert tick(False, event=("cancel", True)).latEnabled
  assert tick(False, event=("cancel", False)).latEnabled


@pytest.mark.parametrize("auto_engage", (0, 1, 2))
def test_stock_main_feedback_does_not_create_a_driver_enable(setup_driver, auto_engage):
  state, helper, tick = setup_driver(auto_engage)
  for stock_main in [False] * 5 + [True] * 20 + [False] * 5 + [True] * 20:
    cs = tick(stock_main)
    assert state.main_enabled == (auto_engage == 2)
    assert cs.latEnabled == (auto_engage > 0)
    assert helper._activate_cruise == 0


def test_driver_lfa_toggle_remains_off_through_stock_main_changes(setup_driver):
  _, _, tick = setup_driver()
  assert not tick(True).latEnabled
  for expected in (True, False, True, False):
    tick(True, event=("lfaButton", True))
    assert tick(True, event=("lfaButton", False)).latEnabled == expected
    for main in (False, True, True):
      assert tick(main).latEnabled == expected


def test_driver_main_button_can_arm_then_disable_while_oem_main_stays_on(setup_driver):
  state, _, tick = setup_driver()
  assert not tick(True).latEnabled
  assert tick(True, main_release=True).latEnabled
  tick(True, main_release=True)
  assert not state.main_enabled
  # Explicit LFA off must survive subsequent OEM MAIN feedback as well.
  tick(True, event=("lfaButton", True))
  assert not tick(True, event=("lfaButton", False)).latEnabled
  for main in (True, False, True):
    assert not tick(main).latEnabled


@pytest.mark.parametrize("button,event", [(Buttons.RES_ACCEL, "accelCruise"), (Buttons.SET_DECEL, "decelCruise")])
def test_driver_set_resume_can_enable_after_automatic_stock_main(setup_driver, button, event):
  state, _, tick = setup_driver()
  assert not tick(True).latEnabled
  tick(True, button=button, event=(event, True))
  assert tick(True, event=(event, False)).latEnabled
  assert state.main_enabled


@pytest.mark.parametrize("always_lateral", (False, True))
def test_production_lateral_gate_remains_closed_without_driver_intent(setup_driver, always_lateral):
  _, _, tick = setup_driver()
  source = Path(__file__).resolve().parents[2] / "controls/controlsd.py"
  node = next(node for node in ast.parse(source.read_text(encoding="utf-8")).body
              if isinstance(node, ast.FunctionDef) and node.name == "lateral_control_allowed")
  scope = {}
  exec(compile(ast.Module(body=[node], type_ignores=[]), str(source), "exec"), scope)
  for main in (False, True, True, False, True):
    cs = tick(main)
    assert not scope["lateral_control_allowed"](False, always_lateral, cs.latEnabled,
                                                False, False, False, False, False)
