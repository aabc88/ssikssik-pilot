import asyncio
import json
import subprocess
from pathlib import Path
from types import SimpleNamespace

import pytest
import requests
from aiohttp.test_utils import TestServer

from openpilot.selfdrive.ssikssik.server.features.tools import dispatcher
from tools.ssikssik_upload_server.server import Config, create_app  # noqa: TID251 - standalone NAS receiver


NAS = "https://logs.ssikssik.synology.me/api/v1/"
PANE = b"synthetic C3X pane\xff\n"


@pytest.fixture
def capture(monkeypatch, tmp_path):
  params = {"CarName": "TEST", "GitBranch": b"main", "HardwareSerial": b"testserial", "SsikssikException": "spi_error"}
  monkeypatch.setattr(dispatcher, "Params", lambda: params)
  monkeypatch.setattr(dispatcher, "TMUX_LOG_PATH", str(tmp_path / "automatic.log"))
  monkeypatch.setattr(dispatcher.jobs, "persist_now", lambda: None)
  monkeypatch.setenv("CARROT_WEB_UPLOAD_URL", "https://legacy.invalid")
  monkeypatch.setenv("CARROT_WEB_UPLOAD_TOKEN", "unused")
  snapshots = []

  def run(argv, **kwargs):
    assert argv[0:2] == ["tmux", "capture-pane"]
    assert 0 < kwargs["timeout"] <= 5
    return subprocess.CompletedProcess(argv, 0, PANE, b"")

  def report(path):
    snapshots.append(Path(path))
    assert Path(path).read_bytes() == PANE

  monkeypatch.setattr(dispatcher, "subprocess", SimpleNamespace(run=run, TimeoutExpired=subprocess.TimeoutExpired))
  monkeypatch.setattr(dispatcher, "append_report", report)
  yield snapshots
  assert params["SsikssikException"] == "spi_error"
  assert all(not p.exists() for p in snapshots)


def test_manual_job_waits_for_nas_and_leaves_automatic_capture_alone(capture, monkeypatch, tmp_path):
  automatic = Path(dispatcher.TMUX_LOG_PATH)
  automatic.write_bytes(b"pending automatic report")
  config = Config(storage_root=tmp_path / "uploads", db_path=tmp_path / "test.db", min_free_bytes=0)
  calls = []
  original = requests.Session.post
  job = {"action": "server_tmux_log", "status": "running"}

  async def scenario():
    async with TestServer(create_app(config, start_cleanup=False)) as server:
      def loopback(client, url, **kwargs):
        assert job["status"] == "running"
        assert not client.trust_env and not kwargs["allow_redirects"]
        assert url.startswith(NAS)
        calls.append(url)
        if url.endswith("/session"):
          assert kwargs["json"]["deviceId"] == "testserial"
          assert kwargs["json"]["tmux_why"] == "tmux_send"
        else:
          assert kwargs["headers"]["Authorization"] != "Bearer unused"
        return original(client, str(server.make_url("/api/v1/" + url.removeprefix(NAS))), **kwargs)

      monkeypatch.setattr(requests.Session, "post", loopback)
      await dispatcher.run_tool_job(job)

  asyncio.run(scenario())
  assert calls == [NAS + "session", NAS + "tmux/upload"]
  assert job["status"] == "done" and job["result"]["ok"]
  assert automatic.read_bytes() == b"pending automatic report"
  assert len(capture) == 1
  saved, = config.storage_root.rglob("tmux_send-*-main.txt")
  assert saved.read_bytes() == PANE


@pytest.mark.parametrize("status,body", [(503, {"ok": True}), (302, {"ok": True}), (200, {"ok": False}),
                                         (200, {"ok": 1}), (200, None), (200, []), (200, "html")])
def test_missing_or_invalid_receipt_fails_sync_action(capture, monkeypatch, status, body):
  def post(client, url, **kwargs):
    assert kwargs["allow_redirects"] is False
    if url == NAS + "session":
      return SimpleNamespace(status_code=200, json=lambda: {"ok": True, "token": "temporary"})
    assert url == NAS + "tmux/upload"
    response = requests.Response()
    response.status_code = status
    response._content = b"<html>" if body == "html" else json.dumps(body).encode()
    return response

  monkeypatch.setattr(requests.Session, "post", post)
  response = asyncio.run(dispatcher.dispatch_sync(None, {"action": "server_tmux_log"}))
  result = json.loads(response.text)
  assert result["ok"] is False and result["error_code"] == "TMUX_UPLOAD_FAILED"
  assert "temporary" not in response.text


@pytest.mark.parametrize("problem", [requests.ConnectionError, requests.Timeout])
def test_network_failure_is_reported_without_fallback(capture, monkeypatch, problem):
  calls = []

  def offline(client, url, **kwargs):
    calls.append(url)
    raise problem("sensitive details")

  monkeypatch.setattr(requests.Session, "post", offline)
  job = {"action": "server_tmux_log"}
  asyncio.run(dispatcher.run_tool_job(job))
  assert job["status"] == "failed" and job["error_code"] == "TMUX_SESSION_FAILED"
  assert "sensitive details" not in job["error"]
  assert calls == [NAS + "session"]


@pytest.mark.parametrize("rc,output", [(0, b"  \n"), (1, b"failed")])
def test_invalid_capture_cannot_upload_stale_file(capture, monkeypatch, rc, output):
  Path(dispatcher.TMUX_LOG_PATH).write_bytes(b"previous report")
  monkeypatch.setattr(dispatcher.subprocess, "run", lambda *a, **kw: subprocess.CompletedProcess([], rc, output, b""))
  monkeypatch.setattr(requests.Session, "post", lambda *a, **kw: pytest.fail("no upload expected"))
  assert dispatcher.send_tmux_log_sync()["error_code"] == "TMUX_CAPTURE_FAIL"
  assert not capture


@pytest.mark.parametrize("body", [[], ["invalid"], {"ok": True}, {"ok": 1, "token": "unused"}, {"ok": True, "token": 12}])
def test_invalid_session_never_posts_log(capture, monkeypatch, body):
  calls = []

  def post(client, url, **kwargs):
    calls.append(url)
    return SimpleNamespace(status_code=200, json=lambda: body)

  monkeypatch.setattr(requests.Session, "post", post)
  assert dispatcher.send_tmux_log_sync()["error_code"] == "TMUX_SESSION_FAILED"
  assert calls == [NAS + "session"]
