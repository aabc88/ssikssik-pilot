import asyncio
from types import SimpleNamespace

import pytest
from aiohttp import web

from openpilot.selfdrive.ssikssik.server.features import obd_diag


@pytest.mark.parametrize("headers", [{"Origin": "https://other.example"}, {"Sec-Fetch-Site": "cross-site"}])
def test_live_rejects_foreign_watch_before_touching_queue(monkeypatch, headers):
  monkeypatch.setattr(obd_diag, "state", lambda: pytest.fail("rejected request reached the queue"))
  request = SimpleNamespace(host="device.local", headers=headers, query={"watch": "7A0"})
  with pytest.raises(web.HTTPForbidden):
    asyncio.run(obd_diag.live(request))
