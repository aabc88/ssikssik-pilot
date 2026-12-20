"""Regression tests for #119 Track 3 Jetlink comma fixes (stdlib unittest only)."""
from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

JETLINK_ROOT = Path(__file__).resolve().parents[1]
if str(JETLINK_ROOT) not in sys.path:
  sys.path.insert(0, str(JETLINK_ROOT))

from jetlink.comma import gadget, owner, port  # noqa: E402


class TestPortRelease(unittest.TestCase):
  def test_release_resets_recovery_settled_and_asks_for_fast_reconnect(self) -> None:
    p = port.Port(chestnut_ids=())
    calls: list[str] = []
    role_state = {'pr': 'source', 'dr': 'dfp'}

    with (
      mock.patch.object(port, 'power_role', side_effect=lambda: role_state['pr']),
      mock.patch.object(port, 'data_role', side_effect=lambda: role_state['dr']),
      mock.patch.object(port, 'chestnut_attached', return_value=False),
      mock.patch.object(port, '_usb_present', return_value=False),
      mock.patch.object(port, 'run_script', side_effect=lambda cmd: calls.append(cmd) or True),
      mock.patch.object(gadget, 'host_attached', return_value=False),
      mock.patch.object(gadget, 'read', return_value=''),
    ):
      p.cleared = True
      # Initial host as source held at t=3.0.
      p.update(now=0.0, configured=False)
      p.update(now=3.0, configured=False)
      self.assertTrue(p.held)
      self.assertTrue(p.settled)
      self.assertEqual(calls, ['hold'])

      # Simulate stale recovery state and prior asks.
      p.asks = 2
      p.woke_for_jetson = True
      p.stale_hold_pending = True
      p.retried_role = True
      p.retried_udc = True
      p.jetson_since = 4.0
      p.next_probe = 99.0
      p.unattached_since = 5.0

      # Disconnect for RELEASE_AFTER (5.0 s) triggers _release().
      role_state['pr'], role_state['dr'] = 'none', None
      p.update(now=10.0, configured=False)
      p.update(now=15.0, configured=False)
      self.assertEqual(calls, ['hold', 'off'])
      self.assertFalse(p.held)
      self.assertFalse(p.settled)
      self.assertEqual(p.asks, 0)
      self.assertFalse(p.woke_for_jetson)
      self.assertFalse(p.stale_hold_pending)
      self.assertFalse(p.retried_role)
      self.assertFalse(p.retried_udc)
      self.assertIsNone(p.jetson_since)
      self.assertEqual(p.next_probe, 0.0)
      self.assertIsNone(p.unattached_since)

      # Reconnect within UNPLUGGED (1.5 s) must judge the new host instead of sticking source.
      role_state['pr'], role_state['dr'] = 'source', 'dfp'
      p.update(now=15.5, configured=False)
      p.update(now=18.5, configured=False)
      self.assertTrue(p.held)
      self.assertEqual(calls, ['hold', 'off', 'hold'])


class TestOwnerAwakeRecovery(unittest.TestCase):
  def _make_owner(self, *, lent: bool) -> owner.Owner:
    settings = SimpleNamespace(
      keys=SimpleNamespace(usb_recovery=lambda _params: True, usb_updates=False, park_service=None, wifi_sync=None),
      params=object(),
      charge_phone=lambda: False,
      offroad=lambda: True,
      marks=lambda: {'m': 1},
    )
    inst = owner.Owner(worker=('true',), settings=settings, chestnut_ids=())
    inst.dormant = False
    inst.attached = False
    inst.configured = False
    inst.shutting_down = False
    inst.built_ios = False
    inst.lender = SimpleNamespace(listening=True, lent=lent)
    inst.port = SimpleNamespace(
      update=mock.Mock(),
      recover_jetson=mock.Mock(),
      take_jetson_wake=mock.Mock(return_value=False),
    )
    return inst

  def test_awake_recover_jetson_skipped_while_lender_lent(self) -> None:
    inst = self._make_owner(lent=True)
    with (
      mock.patch.object(inst, 'ensure_lender'),
      mock.patch.object(inst, 'switch_mode', return_value=False),
      mock.patch.object(inst, 'watch_the_port'),
      mock.patch.object(inst, 'ensure_steered'),
      mock.patch.object(inst, 'hold'),
      mock.patch.object(gadget, 'host_attached', return_value=False),
      mock.patch.object(gadget, 'pending_shutdown', return_value=None),
    ):
      inst.link_step(ios=False)
    inst.port.recover_jetson.assert_not_called()

    free = self._make_owner(lent=False)
    with (
      mock.patch.object(free, 'ensure_lender'),
      mock.patch.object(free, 'switch_mode', return_value=False),
      mock.patch.object(free, 'watch_the_port'),
      mock.patch.object(free, 'ensure_steered'),
      mock.patch.object(free, 'hold'),
      mock.patch.object(free, 'wanted', return_value=None),
      mock.patch.object(free, 'far_end_sleeps', return_value=False),
      mock.patch.object(gadget, 'host_attached', return_value=False),
      mock.patch.object(gadget, 'pending_shutdown', return_value=None),
    ):
      free.link_step(ios=False)
    free.port.recover_jetson.assert_called_once()


class TestVmRestoreScript(unittest.TestCase):
  def test_vm_restore_preserves_backup_on_failure_and_deletes_on_success(self) -> None:
    script = JETLINK_ROOT / 'jetlink' / 'comma' / 'jetlink-root.sh'
    with tempfile.TemporaryDirectory() as tmp:
      tmp_path = Path(tmp)
      proc_sys = tmp_path / 'proc_sys'
      (proc_sys / 'vm').mkdir(parents=True)
      target = proc_sys / 'vm' / 'dirty_bytes'
      target.write_text('0\n')
      backup = tmp_path / 'prev'

      env = {
        **os.environ,
        'JETLINK_PROC_SYS': str(proc_sys),
        'JETLINK_SYSCTL_PREV': str(backup),
      }

      # Unwritable target (directory) fails restore -> must NOT remove backup file.
      (proc_sys / 'vm' / 'locked_key').mkdir()
      backup.write_text('vm.locked_key=123\n')
      fail = subprocess.run(['bash', str(script), 'vm', 'restore'], env=env, capture_output=True, text=True)
      self.assertNotEqual(fail.returncode, 0)
      self.assertTrue(backup.exists(), 'backup must be kept when vm_restore fails')

      # Invalid line fails restore -> must NOT remove backup file.
      backup.write_text('bad.key=abc\n')
      bad = subprocess.run(['bash', str(script), 'vm', 'restore'], env=env, capture_output=True, text=True)
      self.assertNotEqual(bad.returncode, 0)
      self.assertTrue(backup.exists(), 'backup must be kept on invalid entry')

      # Writable valid key succeeds -> restores value and removes backup file.
      backup.write_text('vm.dirty_bytes=16777216\n')
      ok = subprocess.run(['bash', str(script), 'vm', 'restore'], env=env, capture_output=True, text=True)
      self.assertEqual(ok.returncode, 0, ok.stderr)
      self.assertEqual(target.read_text().strip(), '16777216')
      self.assertFalse(backup.exists(), 'backup should be deleted once restore succeeds')


if __name__ == '__main__':
  unittest.main()
