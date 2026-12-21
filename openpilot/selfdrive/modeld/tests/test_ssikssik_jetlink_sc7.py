import json
import os
import socket
import struct
import time
from unittest.mock import Mock

import pytest

from jetlink import protocol as P
from jetlink.comma import gadget, root
from jetlink.comma.owner import Owner
from jetlink.openpilot.settings import FileParams, Settings
from jetlink.transport.base import Message
from openpilot import jetlink_sc7 as sc7
from openpilot.jetlink_adapter import USB_KEY, _adapter_class

CHALLENGE = "a" * 64
PROOF = "proof " + "b" * 64


@pytest.fixture
def parked(tmp_path, monkeypatch):
  for name in ("OPT_IN", "ALLOW", "WAKE"):
    monkeypatch.setattr(sc7, name, tmp_path / name)
  sc7.OPT_IN.touch()
  sc7.ALLOW.write_text(str(time.monotonic_ns()))
  for key, val in ((USB_KEY, "1"), ("IsOffroad", "1"), ("IsOnroad", "0"), ("IsEngaged", "0")):
    (tmp_path / key).write_text(val)
  monkeypatch.setattr(root, "AGNOS", True)
  monkeypatch.setattr(gadget, "DORMANT", tmp_path / "pid")
  monkeypatch.setattr(gadget, "pending_shutdown", lambda: None)
  monkeypatch.setattr(gadget, "host_attached", lambda: True)
  monkeypatch.setattr(gadget, "usb_speed", lambda: "super-speed")
  monkeypatch.setattr(gadget, "note_link", Mock())
  monkeypatch.setattr(sc7, "_sign", Mock(return_value=PROOF))
  settings = Settings(FileParams(tmp_path), _adapter_class().KEYS)
  owner = Owner([], settings=settings, chestnut_ids=frozenset())
  owner.server = dict(device="Orin-sm87", backend="trt", protocol=3, sleep_after=300)
  owner.port = Mock()
  owner.port.take_jetson_wake.return_value = False
  owner.built_ios = False
  owner.lender = Mock(lent=False)
  owner.lender.listening = True
  owner.seen = settings.marks()
  owner.attached = owner.configured = owner.had_host = True
  owner.idle_since -= 301
  wire = owner.transport = Mock(lendable=True)
  replies = iter(["challenge " + CHALLENGE, "armed " + CHALLENGE])

  def respond(timeout):
    assert 0 < timeout <= 2. and not owner.lendable()
    seq = wire.send_json.call_args.args[1]
    return Message(P.Msg.HELLO_RESP, seq, 0, memoryview(json.dumps({"ssikssik_update": next(replies)}).encode()))

  wire.recv.side_effect = respond
  return owner


def test_park_then_wake(parked, monkeypatch):
  owner = parked
  wire = owner.transport
  owner.idle_since += 3
  owner.link_step(False)
  wire.send_json.assert_not_called()
  owner.idle_since -= 3
  owner.link_step(False)
  assert owner.dormant and gadget.DORMANT.read_text() == str(os.getpid())
  assert len(wire.send_json.call_args_list) == 2
  nonce = wire.send_json.call_args_list[0].args[2]["client"]["nonce"]
  for call, command in zip(wire.send_json.call_args_list, ("start ssikssik-sc7-v1", PROOF), strict=True):
    assert call.args[0] == P.Msg.HELLO_REQ
    assert call.args[2] == {"client": {"name": "provision", "nonce": nonce, "ssikssik_update": command}}
  assert sc7._sign.call_args.args[0] == CHALLENGE
  wire.close.assert_called_once()
  monkeypatch.setattr(gadget, "host_attached", lambda: False)
  owner.open_link = Mock()
  owner.ensure_gadget = Mock(return_value=True)
  sc7.WAKE.write_text(str(time.monotonic_ns() - 900_000_000))
  owner.link_step(False)
  assert owner.dormant
  sc7.WAKE.write_text(str(time.monotonic_ns()))
  owner.link_step(False)
  assert not owner.dormant and not gadget.DORMANT.exists()
  owner.open_link.assert_called_once()
  owner.port.on_wake.assert_called_once()


@pytest.mark.parametrize("condition", ["engaged", "onroad", "unknown", "shutdown", "busy", "worker", "missing", "stale",
                                       "future", "symlink", "v2", "peer", "backend", "480", "noo", "door"])
def test_refuse_before_first_hello(parked, condition, monkeypatch):
  owner = parked
  path = owner.settings.params.path
  if condition == "engaged":
    path("IsEngaged").write_text("1")
  elif condition == "onroad":
    path("IsOnroad").write_text("1")
  elif condition == "unknown":
    path("IsOffroad").unlink()
  elif condition == "shutdown":
    owner.shutting_down = True
  elif condition == "busy":
    owner.lender.lent = True
  elif condition == "worker":
    owner.unfinished = True
  elif condition == "missing":
    sc7.ALLOW.unlink()
  elif condition == "stale":
    sc7.ALLOW.write_text(str(time.monotonic_ns() - 900_000_000))
  elif condition == "future":
    sc7.ALLOW.write_text(str(time.monotonic_ns() + 900_000_000))
  elif condition == "symlink":
    sc7.ALLOW.rename(path("real"))
    sc7.ALLOW.symlink_to(path("real"))
  elif condition == "v2":
    owner.server["protocol"] = 2
  elif condition == "peer":
    owner.server["device"] = "Mac"
  elif condition == "backend":
    owner.server["backend"] = "tinygrad"
  elif condition == "480":
    monkeypatch.setattr(gadget, "usb_speed", lambda: "high-speed")
  elif condition == "noo":
    path("JetlinkOrinNooV8").write_text("1")
  elif condition == "door":
    sc7.WAKE.write_text(str(time.monotonic_ns()))
  owner.park_usb()
  owner.transport.send_json.assert_not_called()
  owner.transport.close.assert_not_called()
  assert not owner.dormant and not gadget.DORMANT.exists()


@pytest.mark.parametrize("condition", ["denied", "changed", "lease", "marker", "bad_challenge", "timeout", "wrong_seq", "sign"])
def test_no_detach_on_error_or_change(parked, condition):
  owner = parked
  wire = owner.transport
  respond = wire.recv.side_effect

  def answer(timeout):
    if condition == "wrong_seq" and wire.recv.call_count > 1:
      raise TimeoutError
    msg = respond(timeout)
    if condition == "denied" and wire.recv.call_count == 2:
      msg.payload = memoryview(json.dumps({"ssikssik_update": "armed " + "c" * 64}).encode())
    if condition == "bad_challenge":
      msg.payload = memoryview(json.dumps({"ssikssik_update": "challenge " + "X" * 64}).encode())
    if condition == "timeout":
      raise TimeoutError
    if condition == "wrong_seq":
      msg.seq += 1
    if condition == "lease" and wire.recv.call_count == 2:
      owner.lender.lent = True
    return msg

  if condition == "sign":
    sc7._sign.side_effect = PermissionError
  elif condition == "changed":
    def ignition(*args):
      owner.settings.params.path("IsOnroad").write_text("1")
      return PROOF
    sc7._sign.side_effect = ignition
  elif condition == "marker":
    gadget.DORMANT.mkdir()
  wire.recv.side_effect = answer
  owner.link_step(False)
  assert not owner.dormant and not owner.parking
  wire.close.assert_not_called()
  assert wire.send_json.call_count == (2 if condition in ("denied", "lease", "marker") else 1)
  owner.park_usb()
  assert wire.prepare_park.call_count == 1


def test_without_opt_in_keep_legacy_dormancy(parked):
  sc7.OPT_IN.unlink()
  parked.usb_park = parked.settings.keys.usb_park()
  parked.link_step(False)
  assert parked.dormant
  sc7._sign.assert_not_called()


@pytest.mark.parametrize("suffix", [b"", b"\n", b"0\n", b"\njunk"])
def test_sign_reply_exact_and_bounded(monkeypatch, suffix):
  sock = Mock()
  sock.getsockopt.return_value = struct.pack("3i", 100, os.geteuid(), 0)
  sock.recv.side_effect = [b"proof ", b"b" * 64 + suffix, b""]
  connector = Mock()
  connector.__enter__ = Mock(return_value=sock)
  connector.__exit__ = Mock(return_value=False)
  monkeypatch.setattr(socket, "SO_PEERCRED", 17, raising=False)
  monkeypatch.setattr(socket, "socket", Mock(return_value=connector))
  if suffix == b"\n":
    assert sc7._sign(CHALLENGE, time.monotonic() + 2.) == PROOF
  else:
    with pytest.raises((EOFError, ValueError)):
      sc7._sign(CHALLENGE, time.monotonic() + 2.)
  sock.connect.assert_called_once_with("/dev/shm/ssikssik-sc7.sock")
  sock.sendall.assert_called_once_with(f"sign {CHALLENGE}\n".encode())


def test_real_v3_framing_over_simulated_endpoints(parked):
  from jetlink.transport.ffs import FfsTransport

  wire = FfsTransport.borrowed("/unused", "fake.udc")
  wire._ensure_epfiles = Mock()
  responses = bytearray()
  commands = []
  reply = iter(["challenge " + CHALLENGE, "armed " + CHALLENGE])

  def submit(bufs, deadline, wait):
    raw = b"".join(bufs)
    _, version, msg, seq, flags, size, _ = P.unpack_header(raw)
    assert version == 3 and msg == P.Msg.HELLO_REQ and flags == 0
    assert len(raw) % P.GADGET_TX_ALIGN == 0 and wait
    commands.append(json.loads(raw[P.HEADER_SIZE:P.HEADER_SIZE + size])["client"]["ssikssik_update"])
    payload = json.dumps({"ssikssik_update": next(reply)}).encode()
    responses.extend(P.pack_header(P.Msg.HELLO_RESP, seq, len(payload), 0) + payload)
    return True

  def read(dest, timeout):
    n = min(len(dest), len(responses), 13)
    dest[:n] = responses[:n]
    del responses[:n]
    return n

  wire._queue = submit
  wire._read_into = read
  assert sc7.approve(wire, lambda: True)
  assert commands == ["start ssikssik-sc7-v1", PROOF]
  assert 0 < wire._ensure_epfiles.call_args_list[0].args[0] - time.monotonic() <= 2.


def test_reject_foreign_uid_and_expired_deadline(parked, monkeypatch):
  wire = parked.transport
  monkeypatch.setattr(os, "geteuid", lambda: sc7.ALLOW.stat().st_uid + 1)
  assert not sc7.fresh(sc7.ALLOW)
  wire.prepare_park.side_effect = lambda end: monkeypatch.setattr(time, "monotonic", lambda: end + 1)
  assert not sc7.approve(wire, lambda: True)
  wire.send_json.assert_not_called()


def test_late_hello_from_previous_attempt_is_discarded(parked):
  wire = parked.transport
  respond = wire.recv.side_effect

  def delayed(timeout):
    if wire.recv.call_count == 1:
      return Message(P.Msg.HELLO_RESP, 0, 0, memoryview(b'{"ssikssik_update": "failed"}'))
    return respond(timeout)

  wire.recv.side_effect = delayed
  parked.link_step(False)
  assert parked.dormant and wire.recv.call_count == 3
