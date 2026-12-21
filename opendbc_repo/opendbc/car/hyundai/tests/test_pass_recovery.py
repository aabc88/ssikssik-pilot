from types import SimpleNamespace as NS

import pytest

from opendbc.car.hyundai.pass_recovery import PassRecovery


@pytest.mark.parametrize("side,sign", [("left", 1), ("right", -1)])
def test_early_cancel_and_driver_priority(side, sign):
  g = PassRecovery()
  cs = NS(steeringTorque=0., steeringPressed=False, steeringAngleDeg=0.)
  meta = NS(laneChangeState="laneChangeStarting", laneChangeDirection=side, autoOvertakeDirection=side)
  target = 4. * sign
  assert g.update(0, True, meta, cs, target) == (target, 250.)
  meta.laneChangeState = "off"
  assert g.update(50_000_000, True, meta, cs, target) == (0., 250.)
  assert g.update(60_000_000, True, meta, cs, -target) == (-target, 250.)
  cs.steeringPressed, cs.steeringTorque = True, -400 * sign
  cs.steeringAngleDeg = -target
  assert g.update(1_000_000_000, True, meta, cs, target) == (-target, 25.)
  cs.steeringPressed = False
  assert g.update(1_800_000_000, True, meta, cs, target) == (-target, 25.)
  assert g.update(2_500_000_000, True, meta, cs, target) == (0., 137.5)
  assert g.update(3_000_000_000, True, meta, cs, target) == (target, 250.)


@pytest.mark.parametrize("case", ["manual", "completed", "inactive", "stale"])
def test_no_spurious_cancel(case):
  g = PassRecovery()
  cs = NS(steeringTorque=0., steeringPressed=False, steeringAngleDeg=0.)
  meta = NS(laneChangeState="laneChangeStarting", laneChangeDirection="left",
            autoOvertakeDirection="none" if case == "manual" else "left")
  g.update(0, True, meta, cs, 3.)
  if case == "completed":
    meta.laneChangeState = "laneChangeFinishing"
    g.update(10, True, meta, cs, 3.)
  elif case == "inactive":
    g.update(10, False, None, cs, 3.)
  meta.laneChangeState = "off"
  assert g.update(200_000_000 if case == "stale" else 20, True, meta, cs, 3.) == (3., 250.)


def test_ev4_abort_reaches_angle_frame(monkeypatch):
  from opendbc.car.hyundai.tests.test_ev4_safety_boundaries import make_ev4_controller, decode_lfa_alt
  from openpilot.cereal import log
  ctrl, cs, cc = make_ev4_controller(monkeypatch, spas_assist_kph=0)
  cs.out.vEgo = cs.out.vEgoRaw = 26.
  model = log.ModelDataV2.new_message()
  model.meta.laneChangeState = "laneChangeStarting"
  model.meta.laneChangeDirection = model.meta.autoOvertakeDirection = "left"
  cs.modelV2.meta = model.meta
  cc.actuators.steeringAngleDeg = 0.
  ctrl.update(cc.as_reader(), cs, 10_000_000)
  model.meta.laneChangeState = "off"
  model.meta.laneChangeDirection = model.meta.autoOvertakeDirection = "none"
  cc.actuators.steeringAngleDeg = 4.
  for i in range(2, 90):
    cs.modelV2.frameId = i // 5
    cs.out.steeringPressed = i < 12
    cs.out.steeringTorque = -400. if i < 12 else 0.
    _, msgs = ctrl.update(cc.as_reader(), cs, i * 10_000_000)
    active, cap = decode_lfa_alt(msgs)
    assert active == 2 and cap <= 25
    data = next(data for address, data, _ in msgs if address == 0xCB)
    assert int.from_bytes(data[4:6], 'little') & 0x3fff == 0
