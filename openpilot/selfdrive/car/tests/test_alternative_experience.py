from opendbc.safety import ALTERNATIVE_EXPERIENCE
from openpilot.selfdrive.car.alternative_experience import get_alternative_experience


def test_disengage_on_accelerator_enabled_uses_default_safety_behavior():
  assert get_alternative_experience(True) == ALTERNATIVE_EXPERIENCE.DEFAULT


def test_disengage_on_accelerator_disabled_keeps_lateral_controls_allowed():
  assert get_alternative_experience(False) == ALTERNATIVE_EXPERIENCE.DISABLE_DISENGAGE_ON_GAS


def test_always_on_lateral_opt_in_excludes_ev4_dedicated_safety():
  from openpilot.cereal import car
  from openpilot.selfdrive.car.alternative_experience import always_on_lateral_enabled

  def make_cp(fingerprint="HYUNDAI_IONIQ_5", model="hyundaiCanfd", param=189):
    return car.CarParams(carFingerprint=fingerprint, safetyConfigs=[{"safetyModel": model, "safetyParam": param}])

  non_ev4 = make_cp()
  for setting in (False, 0, -1, None, "", "0", "1abc", "true"):
    assert not always_on_lateral_enabled(non_ev4, setting)
    assert get_alternative_experience(True, setting, non_ev4) == ALTERNATIVE_EXPERIENCE.DEFAULT

  for setting in (True, 1, 2, "1", " 1 ", b"1"):
    assert always_on_lateral_enabled(non_ev4, setting)
    assert get_alternative_experience(True, setting, non_ev4) == ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL
    assert get_alternative_experience(False, setting, non_ev4) == (
      ALTERNATIVE_EXPERIENCE.DISABLE_DISENGAGE_ON_GAS | ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL
    )

  # EV4-dedicated safety (CANFD_EV4_ALT2 / CANFD_EV4_ALWAYS_LATERAL) does not use ALWAYS_ON_LATERAL.
  for ev4_param in (189 | 8192, 189 | 8192 | 16384):
    ev4_cp = make_cp(fingerprint="KIA_EV4", model="hyundaiCanfd", param=ev4_param)
    assert not always_on_lateral_enabled(ev4_cp, True)
    assert get_alternative_experience(False, True, ev4_cp) == ALTERNATIVE_EXPERIENCE.DISABLE_DISENGAGE_ON_GAS

  # Classic Hyundai CAN reuses bits 8192|16384 for Ray EV pedal interceptor; must NOT be excluded.
  ray_cp = make_cp(fingerprint="KIA_RAY_EV", model="hyundai", param=8192 | 16384 | 4 | 1)
  assert always_on_lateral_enabled(ray_cp, True)
  assert get_alternative_experience(True, True, ray_cp) == ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL
