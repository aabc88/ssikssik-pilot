"""The fork's real params and Jetlink USB owner, with a simulated clock and port."""
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from jetlink.comma import gadget, owner
from jetlink.openpilot.settings import FileParams, Settings
from openpilot import jetlink_adapter as bridge
from openpilot.common.params import Params


class TestJetlinkSleep(unittest.TestCase):
  def setUp(self):
    root = Path(self.enterContext(tempfile.TemporaryDirectory()))
    self.enterContext(patch.dict(os.environ, {"PARAMS_ROOT": str(root), "OPENPILOT_PREFIX": "d"}))
    for name in ("SHUTDOWN_REQUEST", "DORMANT", "STATUS", "LINK", "SERVER"):
      self.enterContext(patch.object(gadget, name, root / name))
    self.clock = self.enterContext(patch("time.monotonic", return_value=1000.))
    self.attached = self.enterContext(patch.object(gadget, "host_attached", return_value=True))
    self.enterContext(patch.object(owner.root, "run", side_effect=AssertionError("unexpected hardware access")))
    self.params = Params()
    self.params.put_bool(bridge.USB_KEY, True)
    self.params.put_bool("IsOffroad", True)
    config = bridge.owner_config()
    settings = Settings(FileParams(config.params_dir), config.keys)
    usb = self.usb = owner.Owner([], settings=settings, chestnut_ids=config.chestnut_ids)
    self.addCleanup(usb.cable.close)
    usb.port = Mock()
    usb.port.take_jetson_wake.return_value = False
    usb.lender = Mock(lent=False, listening=True)
    usb.transport = self.transport = Mock(lendable=True)
    usb.configured, usb.built_ios = True, False
    usb.tuned = "usb"  # The device has already been set up for a drive.
    usb.steer_draw = Mock()
    usb.ensure_gadget = Mock(return_value=True)
    usb.open_link = Mock(return_value=True)
    usb.spawn_worker = Mock()
    usb.note_marks()
    self.attached.reset_mock()
    usb.note_server("modeld", {"device": "orin", "sleep_after": 300})

  def test_release_after_idle_and_wake_on_next_drive(self):
    usb = self.usb
    self.clock.return_value += 299.5
    usb.step()
    self.transport.close.assert_not_called()
    self.clock.return_value += .5
    usb.step()
    self.transport.close.assert_called_once_with()
    self.assertTrue(gadget.dormant())
    usb.port.recover_jetson.assert_not_called()
    self.attached.return_value = False
    self.clock.return_value += 31 * 3600
    usb.step()
    usb.open_link.assert_not_called()
    usb.port.recover_jetson.assert_not_called()
    self.assertIsNone(gadget.pending_shutdown())
    self.params.put_bool("IsOffroad", False)
    usb.step()
    self.assertFalse(gadget.dormant())
    usb.open_link.assert_called_once_with()
    usb.spawn_worker.assert_not_called()

  def test_reversed_jetson_wakes_offroad_before_retry(self):
    usb = self.usb
    self.params.put_bool("IsOnroad", False)
    self.clock.return_value += 301
    usb.step()
    self.assertTrue(usb.dormant)
    self.attached.return_value = False
    usb.step()
    usb.port.take_jetson_wake.return_value = True
    usb.step()
    self.assertFalse(usb.dormant)
    usb.port.on_wake.assert_called_once_with()
    usb.port.recover_jetson.assert_not_called()
    usb.step()
    usb.port.recover_jetson.assert_called_once()

  def test_model_or_provisioning_keeps_usb_alive(self):
    usb = self.usb
    self.clock.return_value += 360
    usb.lender.lent = True
    usb.step()
    usb.lender.lent = False
    usb.worker = Mock()
    usb.worker.poll.return_value = None
    self.clock.return_value += 360
    usb.step()
    self.transport.close.assert_not_called()
    usb.worker.poll.return_value = usb.worker.returncode = 0
    usb.step()
    self.assertFalse(usb.dormant)
    self.clock.return_value += 299.5
    usb.step()
    self.transport.close.assert_not_called()
    self.clock.return_value += .5
    usb.step()
    self.assertTrue(usb.dormant)

  def test_short_restart_gets_a_fresh_hold_even_without_a_borrower(self):
    self.clock.return_value += 290
    self.usb.step()
    self.params.put_bool("IsOffroad", False)
    self.usb.step()
    self.clock.return_value += 600
    self.params.put_bool("IsOffroad", True)
    self.usb.step()
    # The offroad edge requests a server update check. Simulate that worker
    # finishing now so the mock does not report a new host on every poll.
    self.usb.spawn_worker.assert_called_once_with("a jetson turned up")
    self.usb.worker = Mock(returncode=0)
    self.usb.worker.poll.return_value = 0
    self.usb.step()
    self.clock.return_value += 299.5
    self.usb.step()
    self.transport.close.assert_not_called()
    self.clock.return_value += .5
    self.usb.step()
    self.transport.close.assert_called_once_with()

  def test_server_without_sleep_keeps_usb(self):
    self.usb.note_server("modeld", {"device": "orin", "sleep_after": 0})
    self.clock.return_value += 3600
    self.usb.step()
    self.transport.close.assert_not_called()
    self.assertFalse(gadget.dormant())

  def test_settings_only_show_live_offroad_status(self):
    record = {"mode": "usb", "at": self.clock(), "present": True, "dormant": True, "server": {"sleep_after": 300}}
    with patch.object(bridge, "hooks") as hooks:
      status = hooks.return_value.status.return_value
      status.phase, status.enabled, status.active, status.reason = "prepared", True, False, None
      gadget.write_record(gadget.STATUS, record)
      self.assertEqual(bridge.status_label(True), "USB idle")
      self.assertEqual(bridge.status_label(False), "prepared")
      self.clock.return_value += gadget.HEARTBEAT_TIMEOUT + 1
      self.assertEqual(bridge.status_label(True), "prepared")
      record.update(at=self.clock(), dormant=False, server={"sleep_after": 0})
      gadget.write_record(gadget.STATUS, record)
      self.assertEqual(bridge.status_label(True), "Sleep off")
      status.phase, status.reason = "unavailable", "no warp"
      self.assertEqual(bridge.status_label(True), "unavailable")
      self.attached.assert_not_called()

  def test_parked_job_waits_for_usb_and_never_sleeps_with_ignition_on(self):
    usb = self.usb
    self.params.put_bool("IsOffroad", False)
    self.params.put_bool("IsOnroad", True)
    with patch.object(bridge.park, 'in_park', return_value=True) as parked, patch.object(bridge.park, 'pending', return_value=0) as pending:
      self.clock.return_value += 3600
      usb.step()
      usb.spawn_worker.assert_not_called()
      pending.return_value = 123
      usb.lender.lent = True
      usb.step()
      usb.spawn_worker.assert_not_called()
      usb.lender.lent = False
      self.clock.return_value += owner.LEASE_SETTLE + 1
      usb.step()
      usb.spawn_worker.assert_called_once()
      worker = usb.worker = Mock()
      worker.poll.return_value = None
      worker.wait.return_value = 1
      usb.lender.lent = True
      usb.step()
      worker.terminate.assert_not_called()
      parked.return_value = False
      usb.step()
      worker.terminate.assert_called_once()
      self.assertFalse(usb.dormant)
      self.transport.close.assert_not_called()
