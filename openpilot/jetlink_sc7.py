"""Paired USB parking. Only the idle FunctionFS owner may use this exchange.

The monitor owns the pairing key and verifies the car and doors. Hints alone
never authorize a disconnect. No model client, networking or CAN is used here.
"""
import json
import os
from pathlib import Path
import re
import socket
import stat
import struct
import time

from jetlink import protocol as P
from jetlink.comma import gadget

OPT_IN = Path("/data/etc/ssikssik-sc7/usb-v1")
ALLOW = Path("/dev/shm/ssikssik-sc7-allow")
WAKE = Path("/dev/shm/ssikssik-sc7-wake")
SOCKET = "/dev/shm/ssikssik-sc7.sock"


def fresh(path):
  try:
    with open(path, "rb", opener=lambda name, flags: os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK)) as f:
      info = os.fstat(f.fileno())
      if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or not 0 < info.st_size <= 20:
        return False
      value = f.read(21)
    return value.isdigit() and 0 <= time.monotonic_ns() - int(value) < 900_000_000
  except OSError:
    return False


def wake():
  return fresh(WAKE)


def allowed(params, server):
  return (fresh(ALLOW) and not wake() and OPT_IN.is_file()
          and isinstance(server, dict) and server.get("protocol") == P.VERSION == 3
          and server.get("device") == "Orin-sm87" and server.get("backend") == "trt" and server.get("sleep_after") == 300
          and params.raw("IsOffroad") == b"1" and params.raw("IsOnroad") == b"0" and params.raw("IsEngaged") == b"0"
          and params.raw("SsikssikJetlinkUSB") == b"1" and gadget.host_attached() and gadget.usb_speed() == "super-speed")


def _remaining(deadline):
  left = deadline - time.monotonic()
  if left <= 0:
    raise TimeoutError
  return left


def _sign(challenge, deadline):
  deadline = min(deadline, time.monotonic() + .4)
  with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
    sock.settimeout(_remaining(deadline))
    sock.connect(SOCKET)
    _, uid, _ = struct.unpack("3i", sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    if uid != os.geteuid():
      raise PermissionError
    sock.settimeout(_remaining(deadline))
    sock.sendall(f"sign {challenge}\n".encode())
    result = b""
    while len(result) < 72 and b"\n" not in result:
      sock.settimeout(_remaining(deadline))
      chunk = sock.recv(72 - len(result))
      if not chunk:
        raise EOFError
      result += chunk
    _remaining(deadline)
    if not re.fullmatch(b"proof [0-9a-f]{64}\n", result):
      raise ValueError
    return result[:-1].decode()


def approve(transport, eligible):
  """A fresh provision nonce, two HELLOs and one deadline. Every subsequent
  borrower opens its own client and negotiates its model/NOO contract anew."""
  deadline = time.monotonic() + 2.
  nonce = os.urandom(4).hex()

  def hello(seq, command):
    if not eligible() or _remaining(deadline) < .3:
      raise PermissionError
    fields = {"name": "provision", "nonce": nonce, "ssikssik_update": command}
    transport.send_json(P.Msg.HELLO_REQ, seq, {"client": fields}, timeout=_remaining(deadline))
    # A previous timeout can leave its reply in the same FunctionFS reader.
    # Never accept it or allow the stream to stay one response behind.
    for _ in range(4):
      msg = transport.recv(timeout=_remaining(deadline))
      if msg.msg_type != P.Msg.HELLO_RESP or len(msg.payload) > 65536:
        raise ValueError
      if msg.seq == seq:
        break
    else:
      raise ValueError
    body = json.loads(bytes(msg.payload))
    result = body.get("ssikssik_update") if isinstance(body, dict) else None
    if not isinstance(result, str) or len(result) > 80:
      raise ValueError
    return result

  try:
    if not eligible():
      return False
    transport.prepare_park(deadline)
    seq = int.from_bytes(os.urandom(3), "big") + 1
    challenge = re.fullmatch("challenge ([0-9a-f]{64})", hello(seq, "start ssikssik-sc7-v1"))
    if not challenge or not eligible():
      return False
    proof = _sign(challenge[1], deadline)
    return hello(seq + 1, proof) == "armed " + challenge[1] and eligible() and time.monotonic() < deadline
  except (OSError, EOFError, ValueError, RecursionError) as e:
    gadget.log.warning("jetlink: paired USB park deferred (%s)", type(e).__name__)
    return False
