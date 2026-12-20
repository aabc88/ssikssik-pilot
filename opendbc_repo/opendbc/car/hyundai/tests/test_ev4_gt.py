from unittest.mock import Mock

import numpy as np
import pytest

from opendbc.car import gen_empty_fingerprint
from opendbc.car.hyundai import hyundaicanfd, interface
from opendbc.car.hyundai.shudder_damping import AngleStepSmoother
from opendbc.car.hyundai.values import CAR, HyundaiExtFlags
from opendbc.car.selected_car import get_selected_car_platform


def test_gt_vehicle_profile(monkeypatch):
  params = Mock()
  params.get_bool.return_value = False
  params.get_int.return_value = 0
  for module in (interface, hyundaicanfd):
    monkeypatch.setattr(module, "Params", lambda: params)

  def profile(value, candidate=CAR.KIA_EV4):
    params.get.side_effect = lambda key: value if key == "CarSelected3" else None
    return interface.CarInterface.get_params(candidate, gen_empty_fingerprint(), [], False, False, False)

  standard, sport = "Kia EV4 2025", "Kia EV4 GT 2026"
  assert get_selected_car_platform(standard) == get_selected_car_platform(sport) == CAR.KIA_EV4
  stock, gt = profile(standard), profile(sport)
  assert (stock.mass, stock.wheelbase) == pytest.approx((1846., 2.83))
  assert (gt.mass, gt.wheelbase, gt.centerToFront) == pytest.approx((2126., 2.82, 1.128))
  assert gt.carFingerprint == stock.carFingerprint
  assert gt.extFlags ^ stock.extFlags == HyundaiExtFlags.EV4_GT
  assert gt.tireStiffnessFront > stock.tireStiffnessFront
  assert gt.rotationalInertia > stock.rotationalInertia
  assert [s.to_dict() for s in gt.safetyConfigs] == [s.to_dict() for s in stock.safetyConfigs]
  for choice in (standard, "MOCK", None, "Kia EV4 GT-Line 2026"):
    assert profile(choice).mass == stock.mass
  assert profile(sport, CAR.KIA_K8_HEV_1ST_GEN).mass == profile(standard, CAR.KIA_K8_HEV_1ST_GEN).mass


@pytest.mark.parametrize("freq", [9, 10])
def test_gt_shudder_command(freq):
  stock, gt = AngleStepSmoother(), AngleStepSmoother(gt=True)
  raw = np.sin(np.arange(300) * 2 * np.pi * freq / 100)
  a, b = [[s.update(x, 5., True) for x in raw] for s in (stock, gt)]
  assert np.std(b[100:]) < 0.72 * np.std(a[100:])
  for target in range(-175, 176):
    assert abs(stock.update(target, 5., True) - gt.update(target, 5., True)) <= 0.25
  assert gt.update(0., 12., True) == stock.update(0., 12., True)
  assert gt.update(100., 5., False) == 100.
  assert gt.update(100., 5., True) == 100.


def test_gt_constant_turn_and_step_do_not_extrapolate():
  stock, gt = AngleStepSmoother(), AngleStepSmoother(gt=True)
  for target in np.linspace(-90., 90., 361):
    a, b = stock.update(target, 5., True), gt.update(target, 5., True)
  assert a == pytest.approx(b)
  for _ in range(100):
    assert -90. <= gt.update(-90., 5., True) <= 90.
