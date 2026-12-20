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
