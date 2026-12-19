"""Replay a synthetic USB response through the runtime record and web adapter."""
import json
import os
import time
from types import SimpleNamespace as NS
from unittest.mock import Mock

import pytest
from jetlink import protocol as P
from jetlink.client import JetlinkClient, Sent
from jetlink.comma import gadget
from jetlink.openpilot import status
from jetlink.openpilot.health import host_health
from jetlink.openpilot.joining import JoiningModelState
from openpilot import jetlink_adapter


def test_usb_health(tmp_path, monkeypatch):
  monkeypatch.setattr(gadget, "MODELD", tmp_path / "modeld.json")
  monkeypatch.setattr(gadget, "link_kind", lambda: "usb")
  client = JetlinkClient(Mock(), name="modeld")
  client.t.link_info.return_value = {}
  monkeypatch.setattr(client, "_expect", lambda *args: NS(payload=b"{}"))
  client.hello()
  assert client.t.send_json.call_args.args[2]["client"]["ssikssik_host_ip"] == 1
  client.spec = NS(sha256="a" * 64, hidden_range=None, reply_nelem=1)
  client._in_flight.append(Sent(1, 7, P.Flag.WANT_STATE, 0))
  data = {"temp_c": 55.5, "gpu_load_pct": 0, "power_w": 15.4, "fan_rpm": 2200, "addresses": ["192.168.1.3"], "extra": 123}
  payload = P.pack_infer_resp(7, P.Status.OK, 100, 100, 200) + bytes(4) + json.dumps(data).encode()
  assert client._take_reply(NS(seq=1, payload=memoryview(payload))).tolist() == [0.]
  assert "addresses" not in client.last_state
  assert client.last_state["temp_c"] == 55.5

  state = JoiningModelState.__new__(JoiningModelState)
  state._small = object()
  state._stop = NS(is_set=lambda: False)
  state._big = state._active = NS(spec=client.spec, client=client)
  state._drops = state._lags = state._handovers = 0
  state._joined_at, state._output_at = 1., time.monotonic()
  state._name = None
  record = state._runtime(os.getpid(), {}, {}, False)
  assert "extra" not in record["health"]
  gadget.write_record(gadget.MODELD, record)

  def snapshot():
    live = status.runtime()
    return NS(active=live.active, ready=True, reason=None, health=live.health, running_sha256=live.sha256)

  monkeypatch.setattr(jetlink_adapter, "adapter", lambda: NS(get=lambda key: True))
  monkeypatch.setattr(jetlink_adapter, "hooks", lambda: NS(status=snapshot))
  result = jetlink_adapter.diagnostics()
  assert result["fresh"] and result["reports_ip"]
  for key in data.keys() - {"extra"}:
    assert result[key] == data[key]

  for offset in (-4, 4):
    record["health"]["received"] = time.monotonic() + offset
    gadget.write_record(gadget.MODELD, record)
    stale = jetlink_adapter.diagnostics()
    assert stale["active"] and not stale["fresh"] and stale["temp_c"] is None and not stale["addresses"]
  record["health"]["received"] = time.monotonic()
  for change in ({"stopping": True}, {"active": False}, {"last_output_at": 0}):
    gadget.write_record(gadget.MODELD, {**record, **change})
    assert not jetlink_adapter.diagnostics()["fresh"]
  client.hello()
  assert host_health(client) is None


@pytest.mark.parametrize("data, expected", [
  ({"temp_c": 61.5}, {"temp_c": 61.5}),
  ({"temp_c": 0, "power_w": 0, "gpu_load_pct": 0, "fan_rpm": 0}, {"gpu_load_pct": 0, "fan_rpm": 0}),
  ({"temp_c": float("nan"), "gpu_load_pct": 101, "fan_rpm": -1, "power_w": True}, {}),
  ({"addresses": ["127.0.0.1", "169.254.1.2", "0.0.0.0", "<invalid>"]}, {"addresses": []}),
  ({"addresses": ["10.0.0.5", "10.0.0.5", None, "192.168.1.9"]}, {"addresses": ["10.0.0.5", "192.168.1.9"]}),
])
def test_host_readings(data, expected):
  health = host_health(NS(host_sample=(100., data)))
  assert health == ({"received": 100., **expected} if expected else None)


@pytest.mark.parametrize("health, expected", [
  ({"active": True}, ("jetSON", "active")),
  ({"active": False, "severity": "ok", "state": "ready"}, ("jetSON 준비됨", "ready")),
  ({"active": False, "severity": "error"}, ("jetSON 연결 오류", "error")),
  (None, None),
])
def test_jetlink_badge(monkeypatch, health, expected):
  monkeypatch.setattr(jetlink_adapter, "diagnostics", lambda: health)
  assert jetlink_adapter.badge() == expected
