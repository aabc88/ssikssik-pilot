import subprocess
import sys

import pytest

from openpilot.system.updated import updated
from openpilot.system.updated.process import run


class StopLoop(BaseException):
  pass


@pytest.fixture
def loop(tmp_path, monkeypatch, mocker):
  values = {"IsOffroad": True, "IsOnroad": False, "UpdaterTargetBranch": "main"}
  params = mocker.Mock(get_bool=lambda key: values.get(key, False), get=values.get, put=values.__setitem__)
  monkeypatch.setattr(updated, "Params", lambda: params)
  monkeypatch.setattr(updated.os, "setpgrp", lambda: None)
  monkeypatch.setattr(updated.psutil, "Process", mocker.Mock())
  monkeypatch.setattr(updated, "LOCK_FILE", tmp_path / "lock")
  monkeypatch.setattr(updated, "STAGING_ROOT", tmp_path)
  monkeypatch.setattr(updated, "OVERLAY_INIT", tmp_path / ".overlay_init")
  monkeypatch.setattr(updated, "set_consistent_flag", mocker.Mock())
  monkeypatch.setattr(updated, "init_overlay", mocker.Mock())
  monkeypatch.setattr(updated, "system_time_valid", lambda: True)
  monkeypatch.setattr(updated.signal, "signal", mocker.Mock())
  monkeypatch.setattr(updated, "cloudlog", mocker.Mock())
  wake = updated.WaitTimeHelper()
  monkeypatch.setattr(updated, "WaitTimeHelper", lambda: wake)
  updater = mocker.Mock()
  monkeypatch.setattr(updated, "Updater", lambda: updater)

  def execute(*requests):
    delays = []
    steps = iter(requests)

    def sleep(seconds):
      delays.append(seconds)
      try:
        request = next(steps)
      except StopIteration:
        raise StopLoop from None
      if request is not None:
        request()

    wake.sleep = sleep
    with pytest.raises(StopLoop):
      updated.main()
    return delays

  return values, updater, execute, lambda: wake.update_now(0, None), lambda: wake.check_now(0, None)


@pytest.mark.parametrize("metered", [True, False])
def test_automatic_and_manual_checks_do_not_fetch(loop, metered):
  values, updater, execute, _, check = loop
  values["NetworkMetered"] = metered
  assert execute(None, check) == [60, 5400, 5400]
  assert updater.check_for_update.call_count == 2
  updater.fetch_update.assert_not_called()
  assert "UpdaterLastFetchTime" not in values


def test_mid_check_download_runs_once_in_next_cycle(loop):
  values, updater, execute, download, check = loop

  def request_during_check():
    if updater.check_for_update.call_count == 1:
      download()
    else:
      updater.fetch_update.assert_not_called()

  updater.check_for_update.side_effect = request_during_check
  execute(check, None)
  updater.fetch_update.assert_called_once()
  assert "UpdaterLastFetchTime" in values


@pytest.mark.parametrize("key, value", [("IsOnroad", True), ("IsOffroad", False), ("DisableUpdates", True)])
def test_forbidden_request_is_not_replayed_when_parked(loop, key, value):
  values, updater, execute, download, _ = loop

  def forbidden():
    values[key] = value
    download()

  execute(forbidden, lambda: values.update({key: not value}))
  updater.check_for_update.assert_called_once()
  updater.fetch_update.assert_not_called()


def test_missing_onroad_state_discards_request(loop):
  values, updater, execute, download, _ = loop

  def unknown():
    values.pop("IsOnroad")
    download()

  execute(unknown, lambda: values.update(IsOnroad=False))
  updater.check_for_update.assert_called_once()
  updater.fetch_update.assert_not_called()


def test_no_fetch_when_vehicle_starts_during_check(loop):
  values, updater, execute, download, _ = loop
  updater.check_for_update.side_effect = lambda: values.update(IsOnroad=True)
  execute(download)
  updater.fetch_update.assert_not_called()
  assert "UpdaterLastFetchTime" not in values


def test_failed_download_invalidates_overlay_and_retries_only_checks(loop):
  values, updater, execute, download, _ = loop
  updated.OVERLAY_INIT.touch()
  updater.fetch_update.side_effect = subprocess.CalledProcessError(1, ["git", "fetch"])
  updater.check_for_update.side_effect = [None, RuntimeError("offline"), None]
  assert execute(download, None, None) == [60, 300, 600, 5400]
  updater.fetch_update.assert_called_once()
  assert not updated.OVERLAY_INIT.exists()
  assert "UpdaterLastFetchTime" not in values
  assert updated.check_delay(100000) == 5400


def test_overlay_failure_does_not_replay_request(loop):
  _, updater, execute, download, _ = loop
  updated.init_overlay.side_effect = [None, RuntimeError("unavailable"), None]
  assert execute(download, None) == [60, 300, 5400]
  updater.fetch_update.assert_not_called()


def test_stop_running_transfer_on_policy_change(tmp_path):
  started = tmp_path / "started"
  cmd = [sys.executable, "-c", "import time; open('started', 'w').close(); time.sleep(10)"]
  with pytest.raises(RuntimeError, match="not offroad"):
    run(cmd, str(tmp_path), allowed=lambda: not started.exists())
  assert started.exists()
