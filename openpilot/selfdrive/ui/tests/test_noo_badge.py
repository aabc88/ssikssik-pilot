from types import SimpleNamespace as NS

import numpy as np
import pytest

from openpilot.cereal import log
from openpilot.selfdrive.navigation import map_client, preview
from openpilot.selfdrive.ui.noo_badge import NooBadge


class Messages(dict):
  def __init__(self):
    super().__init__(carrotMan=NS(nGoPosDist=0), modelV2=log.ModelDataV2.new_message(nooModel=True))
    self.alive = dict.fromkeys(self, True)
    self.valid = dict.fromkeys(self, True)
    self.recv_frame = dict.fromkeys(self, 15)
    self.recv_time = dict.fromkeys(self, 10.)


@pytest.mark.parametrize("backend", ["input_shapes", "views"])
@pytest.mark.parametrize("case", ["route", "blank", "wrong_route", "expired", "fallback", "unsupported"])
def test_noo_status_reports_only_live_inputs_on_the_running_model(monkeypatch, backend, case):
  monkeypatch.setattr(map_client.time, "monotonic", lambda: 10.)
  client = map_client.MapInput(nav_command_enabled=False)
  client.client = NS(is_connected=lambda: True, recv=lambda _: None)
  client.blank = case == "blank"
  client.image = np.full((256, 256), 0 if client.blank else 255, np.uint8)
  client.image_time = 9.5 if case == "expired" else 9.9
  client.route_time = 123
  sm = Messages()
  sm.update(navRoute=NS(carrotRouteId=456 if case == "wrong_route" else 123), navInstructionCarrot=NS())
  sm.valid.update(navRoute=True, navInstructionCarrot=True)
  sm.recv_time["navInstructionCarrot"] = 10.
  model = NS(**{backend: {} if case == "unsupported" else {"nav_map": None}})
  inputs = client.update(model, sm, 0.)
  msg = log.ModelDataV2.new_message()
  client.fill_noo_status(msg, model, case != "fallback", inputs)
  with log.ModelDataV2.from_bytes(msg.to_bytes()) as frame:
    assert frame.nooModel == (case not in ("fallback", "unsupported"))
    assert frame.nooMapValid == (case == "route")


def test_noo_waits_for_a_route_and_holds_the_last_map_for_two_seconds(monkeypatch):
  sm = Messages()
  badge = NooBadge()
  monkeypatch.setattr(preview, "preview_fresh", lambda _: True)
  monkeypatch.setattr(preview, "preview_reason", lambda: "route")
  assert badge.update(sm, 10, True, 10.) == "waiting"
  sm["carrotMan"].nGoPosDist = 1000
  assert badge.update(sm, 10, True, 10.1) == "no_map"
  sm["modelV2"].nooMapValid = True
  assert badge.update(sm, 10, True, 10.2) == "active"
  sm["modelV2"].nooMapValid = False
  sm.recv_time["modelV2"] = 11.9
  assert badge.update(sm, 10, True, 11.99) == "active"
  assert badge.update(sm, 10, True, 12.) == "no_map"
  sm["carrotMan"].nGoPosDist = 0
  monkeypatch.setattr(preview, "preview_fresh", lambda _: False)
  assert badge.update(sm, 10, True, 12.3) == "no_map"


@pytest.mark.parametrize("case", ["invalid", "dead", "expired", "previous_drive", "internal", "offroad"])
def test_noo_hides_and_clears_hold_on_lost_or_switched_model(monkeypatch, case):
  sm = Messages()
  badge = NooBadge()
  sm["modelV2"].nooMapValid = True
  assert badge.update(sm, 10, True, 10.) == "active"
  sm.valid["modelV2"] = case != "invalid"
  sm.alive["modelV2"] = case != "dead"
  sm["modelV2"].nooModel = case != "internal"
  assert badge.update(sm, 16 if case == "previous_drive" else 10, case != "offroad", 10.5 if case == "expired" else 10.1) is None
  sm = Messages()
  sm.recv_time["modelV2"] = 10.6
  monkeypatch.setattr(preview, "preview_fresh", lambda _: False)
  assert badge.update(sm, 10, True, 10.6) == "no_map"


def test_noo_invalid_map_status_cannot_break_the_hud(monkeypatch, tmp_path):
  path = tmp_path / "status.json"
  path.write_text("null")
  monkeypatch.setattr(preview, "STATUS_PATH", path)
  assert NooBadge().update(Messages(), 10, True, 10.) == "no_map"
