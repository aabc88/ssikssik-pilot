"""Compact on-road NOO indication for the current external model."""
from openpilot.selfdrive.navigation import preview


class NooBadge:
  def __init__(self):
    self._mapped_at = None
    self._next_check = 0.
    self._reason = None

  def update(self, sm, started_frame: int, started: bool, now: float) -> str | None:
    if not (started and sm.alive["modelV2"] and sm.valid["modelV2"] and sm.recv_frame["modelV2"] >= started_frame
            and 0 <= now - sm.recv_time["modelV2"] < .5 and sm["modelV2"].nooModel):
      self._mapped_at = None
      self._next_check = 0.
      return None

    if sm["modelV2"].nooMapValid:
      self._mapped_at = sm.recv_time["modelV2"]
    # Match the Rust HUD's two-second hold across short gaps in tile rendering.
    if self._mapped_at is not None and 0 <= now - self._mapped_at < 2.:
      return "active"

    if now >= self._next_check:
      self._next_check = now + .25
      self._reason = preview.preview_reason() if preview.preview_fresh(preview.STATUS_PATH) else None
    guided = sm.alive["carrotMan"] and sm.valid["carrotMan"] and sm["carrotMan"].nGoPosDist > 0
    return "waiting" if self._reason in ("idle", "route") and not guided else "no_map"
