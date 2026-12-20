from types import SimpleNamespace

import pytest

from openpilot.selfdrive.controls.lib.ev4_recovery import Ev4Recovery


@pytest.mark.parametrize("angle,pressed,ticks", [(0, False, 20), (11, False, 35), (-170, False, 35), (0, True, 35)])
def test_reentry(angle, pressed, ticks):
  gate = Ev4Recovery()
  cs = SimpleNamespace(steerFaultTemporary=True, steerFaultPermanent=False, vEgo=10., steeringAngleDeg=0.,
                       canValid=True, canTimeout=False, steeringPressed=pressed)
  assert gate.update(cs, 1)  # high speed leaves the ordinary fault gate in control
  cs.vEgo = 5.
  assert not gate.update(cs, 2)
  cs.steerFaultTemporary = False
  for i in range(ticks + 1):
    cs.steeringAngleDeg = angle if i else 0.
    assert gate.update(cs, (i + 1) * 10_000_000) == (i == ticks)


@pytest.mark.parametrize('fault', ['canTimeout', 'steerFaultTemporary', 'steerFaultPermanent'])
def test_recovery_requires_continuous_data(fault):
  gate = Ev4Recovery()
  cs = SimpleNamespace(steerFaultTemporary=True, steerFaultPermanent=False, vEgo=5., steeringAngleDeg=0.,
                       canValid=True, canTimeout=False, steeringPressed=False)
  assert not gate.update(cs, 1)
  cs.steerFaultTemporary = False
  for i in range(1, 21):
    assert not gate.update(cs, i * 10_000_000)
  setattr(cs, fault, True)
  assert not gate.update(cs, 210_000_000)
  setattr(cs, fault, False)
  for i in range(22, 42):
    assert not gate.update(cs, i * 10_000_000)
  assert not gate.update(cs, 500_000_000)
  assert not gate.update(cs, 499_000_000)
