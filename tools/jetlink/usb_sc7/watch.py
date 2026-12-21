"""EV4 owner device only. Reads msgq without creating a CAN publisher."""

import binascii
import hmac
import json
import mmap
import os
import re
import socket
import stat
import struct
import sys
import time
from pathlib import Path as P

from openpilot.cereal import log

now = time.monotonic
base = P('/data/params/d')
udc = P('/sys/kernel/config/usb_gadget/jetlink/UDC')
ud = P('/sys/class/udc/a600000.dwc3')
dorm = P('/dev/shm/jetlink-dormant')
stopfile = P('/dev/shm/jetlink-shutdown')
js = P('/dev/shm/carrot-jetlink.json')


def read(p):
  try:
    return P(p).read_text().strip()
  except OSError:
    return ''


def say(*a):
  print(round(now(), 3), *a, flush=True)


def queue(k):
  fd = open('/dev/shm/msgq_' + k, 'rb')
  try:
    return mmap.mmap(fd.fileno(), 0, access=mmap.ACCESS_READ)
  finally:
    fd.close()


# AGNOS msgq ring, 64-bit header. Attach read-only and never register as
# a subscriber. Read only committed messages in the current ring generation.
def pointer(b):
  end = 984 + struct.unpack_from('<I', b, 8)[0]
  if not 984 <= end <= len(b):
    raise ValueError('range')
  return end


def frames(b, i):
  end = pointer(b)
  if not 984 <= i <= end:
    i = 984
  while i < end:
    n = struct.unpack_from('<q', b, i)[0]
    if n <= 0 or i + 8 + n > end:
      raise ValueError('msg')
    a = i + 8
    i += (n + 15) & ~7
    yield i, a, a + n


def data(k):
  with queue(k) as b:
    last = None
    for _, a, z in frames(b, 984):
      last = (a, z)
    if not last:
      raise ValueError('empty ' + k)
    return b[last[0] : last[1]]


def fresh(k):
  with log.Event.from_bytes(data(k)) as m:
    age = now() - m.logMonoTime / 1e9
    if m.which() != k or not m.valid or age < 0:
      return False
    if k == 'pandaStates':
      return age < 1 and len(m.pandaStates) > 0 and not any(p.ignitionLine or p.ignitionCan or p.controlsAllowed for p in m.pandaStates)
    if k == 'deviceState':
      return age < 2.5 and not m.deviceState.started
    if k == 'carState':
      return m.logMonoTime > 0 and str(m.carState.gearShifter) == 'park' and m.carState.standstill and abs(m.carState.vEgo) < 0.01
    if k == 'carControl':
      return not (m.carControl.enabled or m.carControl.latActive or m.carControl.longActive)
    if k == 'selfdriveState':
      return not (m.selfdriveState.enabled or m.selfdriveState.active)
    if k == 'modelV2':
      return age > 3
  return False


def off():
  return (
    not stopfile.exists()
    and [read(base / k) for k in ['IsOffroad', 'IsOnroad', 'IsEngaged', 'SsikssikJetlinkUSB']] == ['1', '0', '0', '1']
    and all(read(base / k) != '1' for k in ('DoReboot', 'DoShutdown', 'DoUninstall'))
  )


def parked():
  return off() and all(fresh(k) for k in ('pandaStates', 'deviceState', 'carState', 'selfdriveState', 'carControl', 'modelV2'))


def record(path):
  try:
    j = json.loads(read(path))
    return j if isinstance(j, dict) else {}
  except ValueError:
    return {}


def device():
  return record(js)


def program(pid):
  if pid <= 1:
    return None
  p = P('/proc') / str(pid)
  try:
    cmd = (p / 'cmdline').read_bytes().rstrip(bytes(1)).split(bytes(1))
    if cmd == [b'/data/openpilot/rust/bin/jetlinkd-rs', b'--run'] and (p / 'exe').samefile('/data/openpilot/rust/bin/jetlinkd-rs'):
      return 'rust'
    if (
      len(cmd) == 3
      and cmd[1:] == [b'-m', b'openpilot.jetlink_adapter']
      and cmd[0].startswith(b'/usr/local/venv/bin/python')
      and (p / 'exe').samefile('/usr/local/venv/bin/python')
    ):
      return 'python'
  except OSError:
    pass
  return None


def owner(pid):
  return program(pid) is not None and read(dorm) == str(pid) and not read(udc) and read(ud / 'state') == 'not attached'


def doorbits(src, addr, raw):
  if src != 0 or addr != 0x3E2 or len(raw) != 16:
    return None
  if binascii.crc_hqx(raw[2:] + bytes((226, 3)), 0) ^ 0x41D != int.from_bytes(raw[:2], 'little'):
    return None
  return raw[8] & 0x55


class Doors:
  def __init__(self):
    self.b = queue('can')
    self.pos = pointer(self.b)
    self.candidate = None
    self.confirmed = None
    self.last = -100
    self.changed = 0

  def read(self):
    edge = False
    for self.pos, a, z in frames(self.b, self.pos):
      with log.Event.from_bytes(self.b[a:z]) as e:
        ts = e.logMonoTime / 1e9
        if e.which() != 'can' or not e.valid or not 0 <= now() - ts < 1:
          continue
        for x in e.can:
          if x.address != 0x3E2 or x.src != 0:
            continue
          v = doorbits(x.src, x.address, x.dat)
          if v is None or ts <= self.last:
            continue
          if v == self.candidate and ts - self.last <= 0.9 and v != self.confirmed:
            edge |= bool(v and (v & ~(self.confirmed or 0)))
            if self.confirmed is not None or v:
              self.changed = ts
            say('door', hex(v))
            self.confirmed = v
          self.last = ts
          self.candidate = v
    return edge

  def closed(self):
    return self.confirmed == 0 and self.candidate == 0


def was_orin():
  try:
    j = json.loads(read('/dev/shm/jetlink/server.json'))
    return j.get('device') == 'Orin-sm87' and j.get('protocol') == 3 and j.get('sleep_after') == 300
  except (ValueError, AttributeError):
    return False


SOCK = P('/dev/shm/ssikssik-sc7.sock')
ALLOW = P('/dev/shm/ssikssik-sc7-allow')
WAKE = P('/dev/shm/ssikssik-sc7-wake')
PAIR = P('/data/etc/ssikssik-sc7/pair')


def stamp(path, active):
  if not active:
    path.unlink(missing_ok=True)
    return
  temp = path.with_suffix('.' + os.urandom(10).hex())
  with temp.open('x') as f:
    f.write(str(time.monotonic_ns()))
  os.replace(temp, path)


def age_ok(at):
  return type(at) in (int, float) and 0 <= now() - at < 4


def ready(kind=None, pid=None):
  if not (read(ud / 'state') == 'configured' and read(ud / 'current_speed') == 'super-speed' and read(udc) == ud.name and was_orin()):
    return False
  py = record('/dev/shm/jetlink/status.json')
  j = device()
  if age_ok(py.get('at')) and (not age_ok(j.get('updated')) or py['at'] >= j['updated']):
    server = py.get('server')
    return (
      kind in (None, 'python')
      and type(py.get('pid')) is int
      and py['pid'] > 1
      and pid in (None, py['pid'])
      and py.get('link') == 'usb'
      and py.get('udc') == 'configured'
      and py.get('speed') == 'super-speed'
      and not py.get('error')
      and all(py.get(k) is False for k in ('worker', 'unfinished', 'stopping', 'dormant'))
      and isinstance(server, dict)
      and server.get('device') == 'Orin-sm87'
      and server.get('backend') == 'trt'
      and server.get('protocol') == 3
      and server.get('sleep_after') == 300
    )
  peer = j.get('peer')
  return (
    kind in (None, 'rust')
    and j.get('state') == 'ready'
    and j.get('transport') == 'usb'
    and isinstance(peer, dict)
    and peer.get('device') == 'Orin-sm87'
    and peer.get('protocol') == 3
    and age_ok(j.get('updated'))
  )


def due(dr, since, kind=None, pid=None):
  return now() - max(dr.changed, since) >= 300 and dr.closed() and not dorm.exists() and ready(kind, pid) and parked()


def sign(conn, key, dr, since):
  pid, uid, _ = struct.unpack('3i', conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
  kind = program(pid)
  if uid != os.geteuid() or kind is None:
    return
  conn.settimeout(0.08)
  req = conn.makefile('rb').readline(72)
  if not re.fullmatch(b'sign [0-9a-f]{64}\n', req):
    return
  if dr.read() or not due(dr, since, kind, pid):
    return
  proof = hmac.digest(key, b'ssikssik-sc7-usb-v1/' + req[5:-1], 'sha256').hex()
  conn.sendall(b'proof ' + proof.encode() + b'\n')
  say('USB proof sent', pid, 'offroad seconds', round(now() - since, 2))


def pair_key():
  with open(PAIR, 'rb', opener=lambda path, flags: os.open(path, flags | os.O_NOFOLLOW | os.O_NONBLOCK)) as f:
    st = os.fstat(f.fileno())
    if not stat.S_ISREG(st.st_mode) or st.st_uid != os.geteuid() or stat.S_IMODE(st.st_mode) not in (0o400, 0o600) or st.st_nlink != 1:
      raise ValueError('pair')
    return f.read(33)


def watch():
  os.umask(0o077)
  key = pair_key()
  if len(key) != 32:
    raise ValueError('pair')
  SOCK.unlink(missing_ok=True)
  sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
  sock.bind(str(SOCK))
  sock.listen(3)
  sock.setblocking(False)
  since = now()
  prev = None
  dr = None
  last = None
  hold = 0
  stamp(ALLOW, False)
  stamp(WAKE, False)
  while True:
    time.sleep(0.1)
    if not off():
      stamp(ALLOW, False)
      stamp(WAKE, False)
      dr = None
      prev = None
      hold = 0
      since = now()
      time.sleep(0.4)
      continue
    if dr is None:
      dr = Doors()
    m = (base / 'IsOffroad').stat().st_mtime_ns
    if m != prev:
      since = now()
      prev = m
      say('offroad')
    if dr.read():
      hold = now() + 6
    text = read(dorm)
    if text.isdecimal():
      stamp(ALLOW, False)
      if dr.confirmed and now() - dr.last < 2:
        hold = now() + 6
      request = now() < hold and owner(int(text)) and was_orin()
      stamp(WAKE, request)
      phase = 'wake' if request else 'dormant'
    else:
      stamp(WAKE, False)
      phase = 'ready' if ready() else 'waiting'
      try:
        allowed = due(dr, since)
        stamp(ALLOW, allowed)
        if allowed:
          phase = 'allow'
        try:
          conn, _ = sock.accept()
        except BlockingIOError:
          conn = None
        if conn:
          with conn:
            if allowed:
              sign(conn, key, dr, since)
      except (OSError, ValueError) as e:
        stamp(ALLOW, False)
        say('held', type(e).__name__)
    if last != phase:
      say('stage', phase, read(ud / 'state'), read(ud / 'current_speed'))
      last = phase


if __name__ == '__main__':
  if sys.argv[1:] == ['check']:
    if not parked():
      sys.exit('주차 확인 실패')
    say('주차 확인')
  elif not sys.argv[1:]:
    try:
      watch()
    finally:
      for path in (ALLOW, WAKE, SOCK):
        path.unlink(missing_ok=True)
  else:
    sys.exit('usage: watch.py [check]')
