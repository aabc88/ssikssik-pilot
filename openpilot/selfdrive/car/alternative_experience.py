from opendbc.car import structs
from opendbc.car.hyundai.values import HyundaiSafetyFlags
from opendbc.safety import ALTERNATIVE_EXPERIENCE


def always_on_lateral_enabled(cp, always_lateral) -> bool:
  # Match Params AlwaysLateral (INT/bool, >0 enables); exclude EV4-dedicated CANFD_EV4_ALT2/ALWAYS_LATERAL safety.
  if isinstance(always_lateral, bool):
    enabled = always_lateral
  elif isinstance(always_lateral, int):
    enabled = always_lateral > 0
  elif isinstance(always_lateral, (str, bytes)):
    raw = always_lateral.decode("utf-8", errors="ignore") if isinstance(always_lateral, bytes) else always_lateral
    stripped = raw.strip()
    enabled = stripped.isdigit() and int(stripped) > 0
  else:
    enabled = False
  if not enabled:
    return False
  ev4_mask = HyundaiSafetyFlags.CANFD_EV4_ALT2 | HyundaiSafetyFlags.CANFD_EV4_ALWAYS_LATERAL
  return not (cp is not None and
              any(cfg.safetyModel == structs.CarParams.SafetyModel.hyundaiCanfd and
                  (cfg.safetyParam & ev4_mask) for cfg in cp.safetyConfigs))


def get_alternative_experience(disengage_on_accelerator: bool, always_lateral=False, cp=None) -> int:
  """Keep Panda and selfdrived accelerator-disengage and AlwaysLateral policies in sync."""
  alternative_experience = ALTERNATIVE_EXPERIENCE.DEFAULT
  if not disengage_on_accelerator:
    alternative_experience |= ALTERNATIVE_EXPERIENCE.DISABLE_DISENGAGE_ON_GAS
  if always_on_lateral_enabled(cp, always_lateral):
    alternative_experience |= ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL
  return alternative_experience
