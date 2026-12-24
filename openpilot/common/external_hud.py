"""Master switch for every external HUD (device USB and Jetson USB)."""

EXTERNAL_HUD_PARAM = "ExternalHudEnabled"


def external_hud_enabled(params) -> bool:
  """Only an explicit off disables the HUD; a missing or unreadable value keeps the earlier behavior."""
  try:
    return params.get(EXTERNAL_HUD_PARAM) not in (False, b"0", "0")
  except Exception:
    return True
