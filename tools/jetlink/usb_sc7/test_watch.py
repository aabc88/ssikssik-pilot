"""Synthetic regression tests only. No actual device, network, or process calls."""

import binascii
import hmac
import importlib.util
import io
import json
import struct
import sys
import unittest
from contextlib import nullcontext
from pathlib import Path, PurePosixPath
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location('watch', Path(__file__).with_name('watch.py'))
w = importlib.util.module_from_spec(spec)
with patch.dict(sys.modules, {'openpilot': NS(), 'openpilot.cereal': NS(log=None)}):
  spec.loader.exec_module(w)


def raw(bits):
  b = bytearray(16)
  b[8] = bits
  struct.pack_into('<H', b, 0, binascii.crc_hqx(b[2:] + b'\xe2\x03', 0) ^ 0x041D)
  return bytes(b)


class Done(BaseException):
  pass


class Watch(unittest.TestCase):
  def replace(self, obj, attr, value):
    p = patch.object(obj, attr, value)
    p.start()
    self.addCleanup(p.stop)
    return value

  def setUp(self):
    self.since = 300.0
    self.t = 600.0
    self.can = bytearray(8192)
    self.events = {}
    self.params = {'IsOffroad': '1', 'IsOnroad': '0', 'IsEngaged': '0', 'SsikssikJetlinkUSB': '1'}
    self.replace(w, 'read', lambda path: self.params.get(Path(path).name, ''))
    self.replace(w, 'stopfile', NS(exists=lambda: False))
    self.replace(w, 'now', lambda: self.t)
    self.replace(w, 'say', Mock())
    self.replace(w, 'queue', lambda k: self.can)
    self.replace(w, 'log', NS(Event=NS(from_bytes=lambda k: nullcontext(self.events[bytes(k)]))))
    self.replace(w, 'data', lambda k: k.encode())
    self.replace(w, 'os', NS(geteuid=lambda: 1000, umask=Mock()))
    self.replace(w, 'socket', NS(SOL_SOCKET=1, SO_PEERCRED=17, AF_UNIX=1, SOCK_STREAM=1))
    self.replace(w, 'owner', Mock(return_value=True))
    self.key = bytes(range(32))
    self.dr = w.Doors()
    self.panda = NS(ignitionLine=False, ignitionCan=False, controlsAllowed=False)
    self.vehicle = {
      'pandaStates': [self.panda],
      'deviceState': NS(started=False),
      'carState': NS(gearShifter='park', standstill=True, vEgo=0.0),
      'carControl': NS(enabled=False, latActive=False, longActive=False),
      'selfdriveState': NS(enabled=False, active=False),
      'modelV2': NS(),
    }
    for k, v in self.vehicle.items():
      self.events[k.encode()] = self.event(k, v, self.t - (4 if k == 'modelV2' else 0.05))

    self.params.update(
      UDC='a600000.dwc3', state='configured', current_speed='super-speed', **{'server.json': json.dumps(dict(device='Orin-sm87', protocol=3, sleep_after=300))}
    )
    self.peer = dict(state='ready', transport='usb', peer=dict(device='Orin-sm87', protocol=3), updated=self.t)
    self.replace(w, 'device', lambda: self.peer)
    self.dormant = False
    self.replace(w, 'dorm', NS(exists=lambda: self.dormant))
    self.replace(w, 'pair_key', lambda: self.key)
    self.cmd = b'/data/openpilot/rust/bin/jetlinkd-rs\0--run\0'
    test = self

    class Node(PurePosixPath):
      def samefile(self, other):
        return self == Node('/proc/550/exe') and other in ('/data/openpilot/rust/bin/jetlinkd-rs', '/usr/local/venv/bin/python')

      def read_bytes(self):
        if self == Node('/proc/550/cmdline'):
          return test.cmd
        raise AssertionError(self)

      def unlink(self, missing_ok=False):
        pass

      def stat(self):
        return NS(st_mtime_ns=11)

    self.replace(w, 'P', Node)

  def sign(self, uid=1000, req=b'sign ' + b'f' * 64 + b'\n'):
    conn = Mock()
    conn.getsockopt.return_value = struct.pack('3i', 550, uid, 1000)
    conn.makefile.return_value = io.BytesIO(req)
    w.sign(conn, self.key, self.dr, 300)
    return conn.sendall.call_args.args[0] if conn.sendall.called else None

  def test_sign(self):
    self.pair(0)
    self.assertEqual(self.sign(), b'proof ' + hmac.digest(self.key, b'ssikssik-sc7-usb-v1/' + b'f' * 64, 'sha256').hex().encode() + b'\n')
    self.assertIsNone(self.sign(uid=99))
    self.assertIsNone(self.sign(req=b'sign abc\n'))
    self.cmd = b'/data/openpilot/rust/bin/jetlinkd-rs\0--other\0'
    self.assertIsNone(self.sign())

  def test_python_owner(self):
    self.pair(0)
    py = dict(
      pid=550,
      at=600.0,
      link='usb',
      udc='configured',
      speed='super-speed',
      worker=False,
      unfinished=False,
      stopping=False,
      dormant=False,
      server=dict(protocol=3, device='Orin-sm87', backend='trt', sleep_after=300),
    )
    self.params['status.json'] = json.dumps(py)
    self.assertIsNone(self.sign())
    self.cmd = b'/usr/local/venv/bin/python3\0-m\0openpilot.jetlink_adapter\0'
    self.assertTrue(self.sign())
    for key, val in [('pid', 1), ('pid', 551), ('worker', True), ('error', 'busy'), ('unfinished', True), ('at', 595), ('speed', 'high-speed'), ('server', {})]:
      self.params['status.json'] = json.dumps({**py, key: val})
      self.assertIsNone(self.sign(), key)

  def test_last_minute_change(self):
    self.pair(0)
    self.panda.ignitionCan = True
    self.assertIsNone(self.sign())
    self.panda.ignitionCan = False
    self.push(4, 599.96)
    self.assertIsNone(self.sign())

  def event(self, k, v, t):
    return NS(valid=True, which=lambda: k, logMonoTime=round(t * 1e9), **{k: v})

  def push(self, bits, t, valid=True):
    key = struct.pack('<Q', len(self.events))
    e = self.event('can', [NS(src=0, address=0x3E2, dat=raw(bits))], t)
    e.valid = valid
    self.events[key] = e
    pos = w.pointer(self.can)
    struct.pack_into('<q8s', self.can, pos, 8, key)
    struct.pack_into('<I', self.can, 8, pos + 16 - 984)

  def pair(self, bits):
    self.push(bits, self.t - 0.2)
    self.push(bits, self.t - 0.1)
    return self.dr.read()

  def test_decode(self):
    for v in (0, 1, 4, 16, 64, 85, 170, 255):
      self.assertEqual(w.doorbits(0, 0x3E2, raw(v)), v & 85)
    for args in [(1, 994, raw(1)), (0, 993, raw(1)), (0, 994, raw(1)[:15]), (0, 994, raw(1)[:-1] + b'\1')]:
      self.assertIsNone(w.doorbits(*args))

  def test_edges(self):
    self.assertFalse(self.dr.closed())
    self.assertFalse(self.pair(0))
    self.assertTrue(self.dr.closed())
    self.assertEqual(self.dr.changed, 0)
    for v in (1, 5, 21, 85):
      self.t += 1
      self.assertTrue(self.pair(v))
      self.assertFalse(self.dr.closed())
      self.t += 1
      self.assertFalse(self.pair(v))
    self.t += 1
    self.assertFalse(self.pair(0))
    self.assertTrue(self.dr.closed())
    self.assertAlmostEqual(self.dr.changed, self.t - 0.1)

  def test_door_debounce(self):
    for t in (598, 599, 601):
      self.push(1, t)
    self.push(1, 599.6, False)
    self.push(1, 599.7)
    self.push(1, 599.7)
    self.push(1, 599.65)
    self.assertFalse(self.dr.read())
    self.assertIsNone(self.dr.confirmed)
    self.t += 1
    self.push(1, 600.9)
    self.assertFalse(self.dr.read())
    self.push(1, 601)
    self.assertTrue(self.dr.read())

  def test_park(self):
    self.assertTrue(w.parked())
    for k in ('IsOffroad', 'IsOnroad', 'IsEngaged', 'SsikssikJetlinkUSB', 'DoReboot', 'DoShutdown', 'DoUninstall'):
      with patch.dict(self.params, {k: '0' if self.params.get(k) == '1' else '1'}):
        self.assertFalse(w.parked(), k)
    for k, v in self.vehicle.items():
      target = self.panda if k == 'pandaStates' else v
      for a in vars(target):
        alt = {'gearShifter': 'drive', 'vEgo': 0.01}.get(a, not getattr(target, a))
        with patch.object(target, a, alt):
          self.assertFalse(w.parked(), a)
      with patch.object(self.events[k.encode()], 'valid', False):
        self.assertFalse(w.parked(), k)
    for k, age in [('pandaStates', 1), ('deviceState', 2.5), ('modelV2', 3), ('pandaStates', -0.01)]:
      with patch.object(self.events[k.encode()], 'logMonoTime', (self.t - age) * 1e9):
        self.assertFalse(w.parked(), k)

  def test_door_timer(self):
    self.pair(0)
    for attr in ['changed', 'since']:
      target = self.dr if attr == 'changed' else self
      for timestamp, ok in [(300.0, True), (300.0001, False), (301.0, False), (1, True)]:
        with self.subTest(timer=attr, t=timestamp), patch.object(target, attr, timestamp):
          self.assertEqual(w.due(self.dr, self.since), ok)
    self.dr.changed = 300.1
    self.assertIsNone(self.sign())

  def test_dormant(self):
    self.pair(0)
    self.dormant = True
    self.assertIsNone(self.sign())

  def test_parked_signal_missing(self):
    self.assertIsNone(self.sign())

  def test_wrong_transport(self):
    self.pair(0)
    for obj, k, v in [
      (self.params, 'current_speed', 'high-speed'),
      (self.params, 'UDC', ''),
      (self.params, 'state', 'not attached'),
      (self.params, 'server.json', '{}'),
      (self.peer, 'state', 'loading'),
      (self.peer, 'updated', 596.0),
      (self.peer, 'transport', 'tcp'),
      (self.peer['peer'], 'device', 'Other'),
      (self.peer['peer'], 'protocol', 2),
    ]:
      with self.subTest(k=k), patch.dict(obj, {k: v}):
        self.assertIsNone(self.sign())

  def simulate(self, steps):
    updates = []
    steps = iter(steps)

    def sleep(dt):
      try:
        self.t, self.dormant, bits = next(steps)
      except StopIteration:
        raise Done
      self.peer['updated'] = self.t
      if bits is not None:
        self.push(bits, self.t - 0.04)
        self.push(bits, self.t - 0.01)
      for k, v in self.vehicle.items():
        self.events[k.encode()] = self.event(k, v, self.t - (4 if k == 'modelV2' else 0.05))

    base_read = w.read
    self.replace(w, 'read', lambda p: ('550' if self.dormant else '') if p is w.dorm else base_read(p))
    self.replace(w, 'base', w.P('/mock'))
    self.replace(w, 'SOCK', w.P('/mock.socket'))
    self.replace(w, 'time', NS(sleep=sleep))
    self.replace(w, 'stamp', lambda p, v: updates.append((self.t, p, v)))
    sock = Mock()
    sock.accept.side_effect = BlockingIOError
    w.socket.socket = Mock(return_value=sock)
    with self.assertRaises(Done):
      w.watch()
    w.socket.socket.assert_called_once_with(w.socket.AF_UNIX, w.socket.SOCK_STREAM)
    return [(t, p) for t, p, active in updates if active]

  def test_full_timer(self):
    steps = [(600, False, None), (605, False, 0), (899.99, False, None), (900, False, None)]
    self.assertEqual(self.simulate(steps), [(900, w.ALLOW)])

  def test_timer_resets_after_door(self):
    steps = [(600, False, None), (605, False, 0), (890, False, 1), (892, False, 0), (900, False, None), (1191.98, False, None), (1192, False, None)]
    self.assertEqual(self.simulate(steps), [(1192, w.ALLOW)])

  def test_dormant_wakes_all_doors(self):
    steps = [(600, False, None), (605, False, 0), (900, True, None)]
    expected = []
    for t, bit in zip([1200, 1800, 2100, 9000], [1, 4, 16, 64]):
      steps.extend([(t, True, bit), (t + 1, True, 0), (t + 9, True, None)])
      expected.extend([(t, w.WAKE), (t + 1, w.WAKE)])
    self.assertEqual(self.simulate(steps), expected)

  def test_dormant_wrong_pid(self):
    self.replace(w, 'owner', lambda pid: False)
    self.assertFalse(self.simulate([(600, False, None), (610, False, 0), (999, True, 4)]))


if __name__ == '__main__':
  unittest.main(verbosity=2)
