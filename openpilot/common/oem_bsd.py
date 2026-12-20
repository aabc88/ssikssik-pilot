"""Factory rear blind-spot capability from the active vehicle fingerprint."""


def requires_live_rear_bsm(cp) -> bool:
  return getattr(cp, "brand", "") == "hyundai" and bool(getattr(cp, "flags", 0) & (1 << 13))


def has_oem_rear_bsm(cp) -> bool:
  # Hyundai CAN-FD enableBsm also covers the front-only 0x1E5 frame.
  return bool(getattr(cp, "enableBsm", False)) and (
    not requires_live_rear_bsm(cp) or bool(getattr(cp, "extFlags", 0) & (1 << 25)))
