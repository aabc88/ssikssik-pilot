from types import SimpleNamespace as NS

import pytest

from opendbc.can import CANParser
from opendbc.car import Bus, structs
from opendbc.car.hyundai import carcontroller, hyundaicanfd
from opendbc.car.hyundai.values import CAR, HyundaiFlags

EV4_FLAGS = int(
  HyundaiFlags.CANFD | HyundaiFlags.CANFD_HDA2 | HyundaiFlags.CAMERA_SCC |
  HyundaiFlags.ANGLE_CONTROL | HyundaiFlags.CANFD_ALT_BUTTONS | HyundaiFlags.EV
)
EV4_SAFETY_PARAM = 189


def make_ev4_controller(monkeypatch, *, safety_param=EV4_SAFETY_PARAM, alternative_experience=1):
  settings = {"MaxAngleFrames": 89, "SpasSteerAssist": 10, "HyundaiCameraSCC": 1}
  params = NS(
    get_int=lambda key: int(settings.get(key, 0)),
    get_bool=lambda key: bool(settings.get(key, False)),
    get_float=lambda key: float(settings.get(key, 0.0)),
  )
  monkeypatch.setattr(carcontroller, "Params", lambda: params)
  monkeypatch.setattr(hyundaicanfd, "Params", lambda: params)
  monkeypatch.setattr(hyundaicanfd, "create_ccnc_messages", lambda *a, **kw: [])
  monkeypatch.setattr(hyundaicanfd, "create_adrv_messages", lambda *a, **kw: [])
  monkeypatch.setattr(hyundaicanfd, "create_lfahda_cluster", lambda *a, **kw: [])
  monkeypatch.setattr(hyundaicanfd, "create_tcs_messages", lambda *a, **kw: [])

  cp = structs.CarParams(
    carFingerprint=CAR.KIA_EV4,
    flags=EV4_FLAGS,
    wheelbase=2.82,
    steerRatio=14.3,
    openpilotLongitudinalControl=True,
    alternativeExperience=alternative_experience,
    safetyConfigs=[structs.CarParams.SafetyConfig(
      safetyModel=structs.CarParams.SafetyModel.hyundaiCanfd,
      safetyParam=safety_param,
    )],
  )
  ctrl = carcontroller.CarController({Bus.pt: "hyundai_canfd_generated"}, cp)
  cs = NS(
    out=structs.CarState(
      canValid=True,
      canTimeout=False,
      gearShifter=structs.CarState.GearShifter.drive,
      vEgo=10.0,
      vEgoRaw=10.0,
      standstill=False,
      wheelSpeeds=structs.CarState.WheelSpeeds(fl=10.0, fr=10.0, rl=10.0, rr=10.0),
      cruiseState=structs.CarState.CruiseState(available=True, enabled=True, standstill=False),
      steeringAngleDeg=0.0,
      steeringTorque=0.0,
      steeringPressed=False,
      gasPressed=False,
      brakePressed=False,
      regenBraking=False,
    ),
    modelV2=NS(frameId=1, position=NS(yStd=[0.1] * 33), meta=None, laneLines=(), laneLineProbs=()),
    radarState=None,
    is_metric=True,
    softHoldActive=0,
    paddle_button_prev=0,
    paddle_hold_frames=0,
    canfdSccHoldActive=False,
    scc_control={"ACC_ObjRelSpd": 0.0, "InfoDisplay": 0, "ZEROS_7": 0, "AccelLimitBandLower": 0.0},
    lfa_alt={"LKAS_ANGLE_ACTIVE": 1, "LKAS_ANGLE_CMD": 0.0, "LKAS_ANGLE_MAX_TORQUE": 0},
    lfa={},
    mdps=None,
    steer_touch_2af=None,
    adrv_0x161=None,
    blinker_stalks=None,
    panda_controls_allowed=True,
    can_nanos=0,
    aprk_stock_nanos=0,
    aprk_ack_nanos=0,
  )
  cc = structs.CarControl(enabled=True, latActive=True, longActive=True)
  cc.actuators.accel = 0.4
  cc.actuators.steeringAngleDeg = 5.0
  return ctrl, cs, cc


def decode_scc(msgs):
  scc_msgs = [m for m in msgs if m[0] == 0x1A0]
  assert len(scc_msgs) == 1
  parser = CANParser("hyundai_canfd_generated", [("SCC_CONTROL", 50)], 0)
  parser.update([1_000_000_000, scc_msgs])
  return parser.vl["SCC_CONTROL"]


def test_ev4_brake_between_scc_frames(monkeypatch):
  ctrl, cs, cc = make_ev4_controller(monkeypatch)

  def tick(frame):
    return ctrl.update(cc.as_reader(), cs, frame * 10_000_000)[1]

  assert decode_scc(tick(1))["ACCMode"] == 1
  cs.out.brakePressed = True
  assert not any(m[0] == 0x1A0 for m in tick(2))
  cs.out.brakePressed = False
  idle = decode_scc(tick(3))
  assert [idle[k] for k in ("ACCMode", "StopReq", "aReqRaw", "aReqValue")] == pytest.approx([0] * 4)
  tick(4)
  assert decode_scc(tick(5))["ACCMode"] == 1


@pytest.mark.parametrize("target", [0.69, -0.29])
def test_ev4_gas_release_preserves_deceleration(monkeypatch, target):
  ctrl, cs, cc = make_ev4_controller(monkeypatch)
  cs.out.gasPressed = True
  cc.cruiseControl.override = True
  idle = decode_scc(ctrl.update(cc.as_reader(), cs, 10_000_000)[1])
  assert idle["aReqRaw"] == pytest.approx(0)
  cs.out.gasPressed = False
  cc.cruiseControl.override = False
  cc.actuators.accel = target
  ctrl.update(cc.as_reader(), cs, 20_000_000)
  active = decode_scc(ctrl.update(cc.as_reader(), cs, 30_000_000)[1])
  assert active["ACCMode"] == 1
  if target > 0:
    assert 0 < active["aReqValue"] < target
    assert active["aReqRaw"] == pytest.approx(active["aReqValue"])
  else:
    assert active["aReqRaw"] == pytest.approx(target)


def test_ev4_gas_tok_while_accelerating_restores_pre_tap_demand(monkeypatch):
  # Replays 00000494--11 (90->100): steady +1.16 m/s^2, 60 ms gas tap,
  # 1-frame delayed override after release, planner resumes at +1.04 m/s^2.
  ctrl, cs, cc = make_ev4_controller(monkeypatch)
  cs.out.vEgo = 15.5
  cs.out.vEgoRaw = 15.5
  cs.out.wheelSpeeds = structs.CarState.WheelSpeeds(fl=15.5, fr=15.5, rl=15.5, rr=15.5)
  ctrl.accel_value_last = 1.16
  cc.actuators.accel = 1.16
  cc.actuators.longControlState = structs.CarControl.Actuators.LongControlState.pid

  def tick(frame):
    return ctrl.update(cc.as_reader(), cs, frame * 10_000_000)[1]

  pre = decode_scc(tick(1))
  assert pre["ACCMode"] == 1
  assert pre["aReqValue"] == pytest.approx(1.16, abs=0.01)

  # 60 ms gas tap (6 ticks at 100 Hz) keeps ACCMode=2 and aReq=0 untouched.
  cs.out.gasPressed = True
  cc.cruiseControl.override = True
  for f in range(2, 8):
    msgs = tick(f)
    if any(m[0] == 0x1A0 for m in msgs):
      ov = decode_scc(msgs)
      assert ov["ACCMode"] == 2
      assert ov["aReqRaw"] == pytest.approx(0.0)
      assert ov["aReqValue"] == pytest.approx(0.0)

  # Release with 1-frame delayed override=True (matches seg11 t=1946.99).
  cs.out.gasPressed = False
  cc.actuators.accel = 1.04
  tick(8)
  delayed = decode_scc(tick(9))
  assert delayed["ACCMode"] == 2

  # First active frame after release restores min(pre_tap=1.16, accel=1.04).
  cc.cruiseControl.override = False
  tick(10)
  resumed = decode_scc(tick(11))
  assert resumed["ACCMode"] == 1
  assert resumed["aReqValue"] == pytest.approx(1.04, abs=0.01)
  assert resumed["aReqRaw"] == pytest.approx(1.04, abs=0.01)
  assert resumed["JerkUpperLimit"] == pytest.approx(5.0, abs=0.05)


def test_ev4_gas_tok_recovery_caps_at_pre_tap_and_does_not_fire_on_long_hold(monkeypatch):
  ctrl, cs, cc = make_ev4_controller(monkeypatch)
  cs.out.vEgo = 16.0
  cs.out.vEgoRaw = 16.0
  cs.out.wheelSpeeds = structs.CarState.WheelSpeeds(fl=16.0, fr=16.0, rl=16.0, rr=16.0)
  ctrl.accel_value_last = 1.00
  cc.actuators.accel = 1.00
  cc.actuators.longControlState = structs.CarControl.Actuators.LongControlState.pid

  def tick(frame):
    return ctrl.update(cc.as_reader(), cs, frame * 10_000_000)[1]

  assert decode_scc(tick(1))["aReqValue"] == pytest.approx(1.00, abs=0.01)

  # Short tap (40 ms), planner jumps higher to 1.20 -> capped at pre_tap 1.00.
  cs.out.gasPressed = True
  cc.cruiseControl.override = True
  for f in range(2, 6):
    tick(f)
  cs.out.gasPressed = False
  cc.cruiseControl.override = False
  cc.actuators.accel = 1.20
  tick(6)
  resumed = decode_scc(tick(7))
  assert resumed["ACCMode"] == 1
  assert resumed["aReqValue"] == pytest.approx(1.00, abs=0.01)
  assert resumed["aReqRaw"] == pytest.approx(1.00, abs=0.01)

  # Long gas hold (>0.40 s) must NOT restore; falls back to slow ramp from 0.
  ctrl.accel_value_last = 1.00
  cc.actuators.accel = 1.00
  tick(8)
  tick(9)
  cs.out.gasPressed = True
  cc.cruiseControl.override = True
  for f in range(10, 51):
    tick(f)
  cs.out.gasPressed = False
  cc.cruiseControl.override = False
  cc.actuators.accel = 1.00
  tick(51)
  tick(52)
  after_long = decode_scc(tick(53))
  assert after_long["ACCMode"] == 1
  assert 0.0 < after_long["aReqValue"] < 0.1
  assert after_long["aReqRaw"] == pytest.approx(after_long["aReqValue"])


@pytest.mark.parametrize("reason", ["brake", "decel", "disengage", "keep_on_gas_off", "soft_hold"])
def test_ev4_gas_tok_recovery_respects_safety_interlocks(monkeypatch, reason):
  kwargs = {"safety_param": EV4_SAFETY_PARAM | 8192, "alternative_experience": 0} if reason == "keep_on_gas_off" else {}
  ctrl, cs, cc = make_ev4_controller(monkeypatch, **kwargs)
  cs.out.vEgo = 15.0
  cs.out.vEgoRaw = 15.0
  cs.out.wheelSpeeds = structs.CarState.WheelSpeeds(fl=15.0, fr=15.0, rl=15.0, rr=15.0)
  ctrl.accel_value_last = 1.00
  cc.actuators.accel = 1.00
  cc.actuators.longControlState = structs.CarControl.Actuators.LongControlState.pid

  def tick(frame):
    return ctrl.update(cc.as_reader(), cs, frame * 10_000_000)[1]

  assert decode_scc(tick(1))["aReqValue"] == pytest.approx(1.00, abs=0.01)

  cs.out.gasPressed = True
  cc.cruiseControl.override = True
  for f in range(2, 6):
    tick(f)

  if reason == "brake":
    cs.out.brakePressed = True
    cs.out.gasPressed = False
    tick(6)
    cs.out.brakePressed = False
    cc.cruiseControl.override = False
    tick(7)
    tick(8)
    out = decode_scc(tick(9))
    assert out["ACCMode"] == 1
    assert out["aReqValue"] < 0.1
  elif reason == "decel":
    cs.out.gasPressed = False
    cc.cruiseControl.override = False
    cc.actuators.accel = -0.50
    tick(6)
    out = decode_scc(tick(7))
    assert out["ACCMode"] == 1
    assert out["aReqRaw"] == pytest.approx(-0.50, abs=0.01)
  elif reason == "disengage":
    cc.enabled = False
    tick(6)
    tick(7)
    cc.enabled = True
    cs.out.gasPressed = False
    cc.cruiseControl.override = False
    tick(8)
    out = decode_scc(tick(9))
    assert out["ACCMode"] == 1
    assert out["aReqValue"] < 0.1
  elif reason == "keep_on_gas_off":
    tick(6)
    tick(7)
    cs.out.gasPressed = False
    cc.cruiseControl.override = False
    tick(8)
    out = decode_scc(tick(9))
    assert out["ACCMode"] == 1
    assert out["aReqValue"] < 0.1
  elif reason == "soft_hold":
    cs.out.gasPressed = False
    cc.cruiseControl.override = False
    cs.softHoldActive = 1
    tick(6)
    tick(7)
    cs.softHoldActive = 0
    tick(8)
    out = decode_scc(tick(9))
    assert out["ACCMode"] == 1
    assert out["aReqValue"] < 0.1
