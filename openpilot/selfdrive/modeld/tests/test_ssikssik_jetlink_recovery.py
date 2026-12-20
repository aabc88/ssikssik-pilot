"""C-to-C boot and camera timing regressions. No device or root access."""
from threading import Event, Lock
from unittest.mock import Mock, call, patch

import pytest

from jetlink.comma import gadget, port
from jetlink.openpilot import joining
from openpilot import jetlink_adapter, jetlink_park


@pytest.fixture
def cable(monkeypatch, tmp_path):
  for name, value in [('USB_DEVICES', tmp_path), ('POWER_ROLE', tmp_path / 'pr'),
                      ('DATA_ROLE', tmp_path / 'dr'), ('UDC_MODE', tmp_path / 'mode')]:
    monkeypatch.setattr(port, name, value)
  port.UDC_MODE.write_text('peripheral')
  monkeypatch.setattr(gadget, 'cc_orientation', lambda: 1)
  monkeypatch.setattr(gadget, 'udc_state', lambda: 'not attached')
  monkeypatch.setattr(port, 'run_script', Mock(return_value=True))
  monkeypatch.setattr(port, 'run_udc', Mock(return_value=True))
  controller = port.Port({(0xadd1, 1)})

  def step(now, pr='source', dr='dfp', parked=True, configured=False):
    port.POWER_ROLE.write_text(pr)
    port.DATA_ROLE.write_text(dr)
    monkeypatch.setattr(port.time, 'monotonic', lambda: now)
    controller.update(configured=configured)
    if not configured:
      controller.recover_jetson(lambda: parked)

  step.controller = controller
  return step


def attach(name, vendor, product):
  device = port.USB_DEVICES / name
  device.mkdir()
  (device / 'idVendor').write_text(vendor)
  (device / 'idProduct').write_text(product)


def test_reverse_boot_wakes_before_settling_and_rearms_only_after_a_session(cable):
  controller = cable.controller
  attach('4-1', '0955', '7020')
  cable(0)
  assert controller.take_jetson_wake()
  controller.on_wake()
  cable(1, 'sink', 'ufp')
  cable(2)
  assert not controller.take_jetson_wake()
  cable(3, 'sink', 'ufp', configured=True)
  cable(340)
  assert controller.take_jetson_wake()
  assert not controller.take_jetson_wake()
  assert port.run_script.call_args_list == [call('off')]


def test_reverse_boot_releases_stale_hold_then_waits_for_fresh_evidence(cable):
  cable(0)
  cable(3)
  attach('4-1', '0955', '7020')
  assert cable.controller.take_jetson_wake()
  cable.controller.on_wake()
  cable(10)
  cable(12, parked=False)
  cable(13)
  cable(15)
  assert port.run_script.call_args_list == [call('off'), call('hold')]
  cable(16)
  cable(18)
  cable(20)
  assert port.run_script.call_args_list == [call('off'), call('hold'), call('off')]
  cable(21)
  cable(60)
  assert port.run_script.call_args_list == [call('off'), call('hold'), call('off'), call('hold')]
  assert not cable.controller.take_jetson_wake()


def test_stale_hold_rechecks_identity_and_does_not_loop_on_failure(cable):
  cable(0)
  cable(3)
  attach('4-1', '0955', '7020')
  assert cable.controller.take_jetson_wake()
  cable.controller.on_wake()
  cable(10)
  vendor = port.USB_DEVICES / '4-1' / 'idVendor'

  def park_check():
    vendor.unlink()
    return True

  with patch.object(port.time, 'monotonic', return_value=13):
    cable.controller.recover_jetson(park_check)
  assert port.run_script.call_count == 2
  vendor.write_text('0955')
  port.run_script.return_value = False
  for t in (15, 18, 23, 30, 60):
    cable(t)
  assert port.run_script.call_args_list == [call('off'), call('hold'), call('off')]
  assert cable.controller.held


def test_reversed_jetson_wakes_once_and_retries_with_fresh_evidence(cable):
  controller = cable.controller
  cable(0)
  cable(3)
  cable(4, 'none', 'none')
  cable(9, 'none', 'none')
  cable(10)
  assert not controller.take_jetson_wake()
  assert port.run_script.call_args_list == [call('off'), call('hold'), call('off')]
  port.run_script.reset_mock()
  attach('4-1', '0955', '7020')
  port.run_script.return_value = False
  # Replug after release gets its own ordinary hold before the late Jetson retry.
  cable(20)
  port.run_script.assert_called_once_with('hold')
  assert not controller.retried_role
  cable(24)
  assert port.run_script.call_args_list == [call('hold'), call('hold')]
  assert controller.retried_role
  assert controller.take_jetson_wake()
  controller.on_wake()
  assert not controller.take_jetson_wake()
  cable(400)
  cable(402)
  assert port.run_script.call_args_list.count(call('hold')) == 2
  cable(404)
  cable(500)
  assert port.run_script.call_args_list.count(call('hold')) == 3
  assert not controller.take_jetson_wake()
  cable(501, 'none', 'none')
  cable(503, 'none', 'none')
  cable(504)
  cable(507)
  assert controller.take_jetson_wake()


def test_jetson_removed_during_park_check(cable):
  port.run_script.return_value = False
  cable(0)
  cable(3)
  attach('4-1', '0955', '7020')
  cable(4)
  cable(6)

  def park_check():
    (port.USB_DEVICES / '4-1' / 'idVendor').unlink()
    return True

  with patch.object(port.time, 'monotonic', return_value=10):
    cable.controller.recover_jetson(park_check)
  assert port.run_script.call_args_list.count(call('hold')) == 1


def test_wake_excludes_chestnut_and_busy_port(cable, monkeypatch):
  port.run_script.return_value = False
  cable(0)
  cable(3)
  attach('4-1', '0955', '7020')
  monkeypatch.setattr(gadget, 'host_attached', lambda: True)
  assert not cable.controller.take_jetson_wake()
  monkeypatch.setattr(gadget, 'host_attached', lambda: False)
  attach('3-1', 'add1', '0001')
  assert not cable.controller.take_jetson_wake()


def test_late_jetson_after_first_hold_expires(cable):
  cable(0)
  cable(3)
  cable(4, 'none', 'none')
  cable(9, 'none', 'none')
  cable(10)
  # The new plug gets a fresh hold. Simulate a failed negotiation before
  # the Jetson is identifiable so this exercises the parked-only retry.
  port.run_script.return_value = False
  cable(39)
  assert port.run_script.call_args_list == [call('off'), call('hold'), call('off'), call('hold')]
  assert not cable.controller.held
  port.run_script.reset_mock()
  port.run_script.return_value = True
  attach('4-1', '0955', '7020')
  cable(40, parked=False)
  cable(42, parked=False)
  cable(46, parked=False)
  port.run_script.assert_not_called()
  cable(48)
  port.run_script.assert_called_once_with('hold')
  assert cable.controller.held and cable.controller.retried_role
  cable(49, 'none', 'none')
  cable(54, 'none', 'none')
  assert not cable.controller.retried_role
  for now in (55, 60, 90, 150):
    cable(now)
  assert port.run_script.call_args_list == [call('hold'), call('off'), call('hold')]


def test_leave_chestnut_and_other_hosts_alone(cable):
  attach('3-1', 'add1', '0001')
  attach('4-1', '0955', '7020')
  for now in (0, 3, 6, 10, 20):
    cable(now)
  assert port.run_script.call_args_list == [call('off')]
  cable(22, 'sink', 'ufp')
  cable(40, 'sink', 'ufp')
  port.run_udc.assert_not_called()


@pytest.mark.parametrize('state', [None, 'configured', 'suspended', 'default', 'addressed', 'not attached'])
def test_restart_only_a_stalled_device_after_hold(cable, monkeypatch, state):
  cable(0)
  cable(3)
  cable(5, 'sink', 'ufp')
  cable(16, 'sink', 'ufp')
  cable(20, 'sink', 'ufp', parked=False)
  port.run_udc.assert_not_called()
  monkeypatch.setattr(gadget, 'udc_state', lambda: state)
  for now in (25, 30, 50):
    cable(now, 'sink', 'ufp')
  assert port.run_udc.call_args_list == ([call('stop'), call('start')] if state == 'not attached' else [])


def test_recovery_waits_again_after_usb_was_configured(cable):
  cable(0)
  cable(3)
  cable(5, 'sink', 'ufp')
  cable(15, 'sink', 'ufp', configured=True)
  cable(30, 'sink', 'ufp')
  cable(40, 'sink', 'ufp')
  port.run_udc.assert_not_called()
  cable(42, 'sink', 'ufp')
  assert port.run_udc.call_args_list == [call('stop'), call('start')]


def test_park_permission_requires_fresh_confirmation(monkeypatch):
  check = jetlink_adapter.owner_config().keys.usb_recovery
  params = Mock()
  values = {}
  params.raw.side_effect = values.get
  monkeypatch.setattr(jetlink_park, 'in_park', lambda: False)
  assert not check(params)
  values.update(IsOnroad=b'0', IsOffroad=b'1')
  assert check(params)
  values.update(IsOnroad=b'1', IsOffroad=b'0')
  assert not check(params)
  monkeypatch.setattr(jetlink_park, 'in_park', lambda: True)
  assert check(params)


def test_camera_burst_waits_on_one_ready_link():
  s = joining.JoiningModelState.__new__(joining.JoiningModelState)
  s._small = s._active = Mock()
  s._joined = (Mock(), Mock())
  s._lock, s._paused = Lock(), Event()
  s._handovers, s._small_frames, s._join_wait = 0, 20, 0
  s._in_control = False
  s._log, s._build = Mock(), Mock()

  def frame(ratio):
    s.frame_drop_ratio = ratio
    s._maybe_swap()

  for ratio in (0.0344, 0.021, 0.0078, 0.004, float('nan')):
    frame(ratio)
  for _ in range(9):
    frame(0.001)
  frame(0.005)
  for _ in range(9):
    frame(0.0025)
  s._build.assert_not_called()
  assert s._joined and s._handovers == 0
  s.in_control = True
  frame(0.001)
  s._build.assert_not_called()
  s.in_control = False
  frame(0.001)
  assert s._active is s._build.return_value and s._handovers == 1
  s._build.assert_called_once()
  assert joining.DROP_LIMIT == 0.0075


def test_link_loss_retries_same_inputs_before_traceback_processing(monkeypatch):
  state = joining.JoiningModelState.__new__(joining.JoiningModelState)
  state._big, state._small, state._log = Mock(), Mock(), Mock()
  failure = OSError('link lost')
  state._big.run.side_effect = failure
  state._lock, state._stop, state._rejoin = Lock(), Event(), Event()
  state._announce = False
  state._drops = state._handovers = 0
  state._record = Event()
  state._back_off = state._rejoin.set
  state._reset_small = Mock()
  state._note_link_loss = Mock()
  state._close_retired = Mock(side_effect=lambda *_: state._stop.set())
  args = (object(), object(), object())
  state._small.run.side_effect = lambda *_: state._reset_small.assert_called_once_with()
  state._run_big(*args, Mock())
  state._small.run.assert_called_once_with(*args, None)
  state._log.error.assert_not_called()
  state._log.exception.assert_not_called()
  assert state._drops == 1 and state._rejoin.is_set()
  monkeypatch.setattr(joining, 'background_thread', lambda: None)
  state._join_loop()
  state._note_link_loss.assert_called_once_with(joining.LOST)
  assert state._retired is None
  assert state._log.error.call_args.kwargs['exc_info'] is failure


@pytest.mark.parametrize('held,behind,broken', [(False, False, False), (True, False, False), (False, True, False), (False, False, True)])
def test_only_first_healthy_peer_output_prepares_standby(held, behind, broken):
  state = joining.JoiningModelState.__new__(joining.JoiningModelState)
  state._small, state._log, state._reset_small = Mock(), Mock(), Mock()
  state._rejoin, state._record = Event(), Event()
  state._big = Mock(held=held, behind=behind)
  state._loading = True
  state._handovers = 1
  if broken:
    state._small.prepare_standby_reset.side_effect = BrokenPipeError()
  for _ in range(2):
    assert state._run_big(None, None, None, None) is state._big.run.return_value
  assert state._small.prepare_standby_reset.call_count == int(not held and not behind)
  state._reset_small.assert_not_called()
  state._small.run.assert_not_called()
