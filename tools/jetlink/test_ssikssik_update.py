import base64
import hashlib
from unittest.mock import patch

import pytest

import ssikssik_update as receiver


@pytest.fixture
def root(tmp_path, monkeypatch):
  monkeypatch.setattr(receiver, "ROOT", tmp_path)
  (tmp_path / "current/bin").mkdir(parents=True)
  (tmp_path / "current/VERSION").write_text(receiver.BRIDGE)
  (tmp_path / "current/bin/usb-install.sh").write_text(f"version={receiver.PREFIX}3\nsha256={'0'*64}\n")
  monkeypatch.setattr(receiver.signal, "signal", lambda *args: None)
  return tmp_path


@pytest.mark.parametrize("reason", ["valid", "corrupt", "cancel", "older", "unknown", "untrusted", "oversized"])
def test_receiver(root, reason, monkeypatch):
  version = receiver.PREFIX + ("3" if reason == "older" else "5")
  digest = hashlib.sha256(b"test").hexdigest()
  packets = ["start " + version, "data " + base64.b64encode(b"bad" if reason == "corrupt" else b"test").decode(),
             "data ", "cancel" if reason == "cancel" else "apply " + version]
  if reason == "oversized":
    monkeypatch.setattr(receiver, "MAX_BYTES", 3)
  with patch("builtins.input", side_effect=packets), patch.object(receiver, "queue") as queue, \
       patch.object(receiver, "trusted_release", return_value=("different" if reason == "unknown" else version, digest)) as verify:
    if reason == "untrusted":
      verify.side_effect = receiver.ssl.SSLError()
    if reason == "valid":
      receiver.main()
      queue.assert_called_once()
      folder = queue.call_args.args[0]
      assert (folder / "install.sh").read_text() == f"version={version}\nsha256={digest}\n"
      assert next(folder.glob("*.tar.gz")).read_bytes() == b"test"
    else:
      with pytest.raises((ValueError, receiver.ssl.SSLError)):
        receiver.main()
      queue.assert_not_called()
      assert not list(root.glob(".usb-update-*"))

def test_version_order():
  assert receiver.revision(receiver.BRIDGE) < receiver.revision(receiver.PREFIX + "5")
  assert receiver.revision(receiver.PREFIX + "10") > receiver.revision(receiver.PREFIX + "9")
  for invalid in ("0.10.4-ssikssik-n16.6", receiver.PREFIX + "05", receiver.PREFIX + "4", receiver.PREFIX + "6/"):
    with pytest.raises(ValueError):
      receiver.revision(invalid)


@pytest.mark.parametrize("code,expected", [(0, "ready"), (75, "deferred"), (1, "fallback")])
def test_noo_parked_lease(root, code, expected, monkeypatch):
  # Model the installed symlink and run a real child without sudo or hardware.
  folder = root / (receiver.PREFIX + "9.1")
  (root / "current").rename(folder)
  (root / "current").symlink_to(folder)
  (folder / "VERSION").write_text(folder.name)
  helper = folder / "bin/noo-v8/auto-helper.sh"
  helper.parent.mkdir()
  helper.write_text(f'[[ $1 == --parked && $# == 1 ]] || exit 1\nexit {code}\n')
  replies = []
  monkeypatch.setattr(receiver, "receive", lambda _: "noo-v8-3")
  monkeypatch.setattr(receiver, "send", replies.append)
  monkeypatch.setattr(receiver, "poll_noo", lambda: receiver.time.sleep(.01) or "plain")
  with patch.object(receiver, "trusted_release") as network:
    receiver.main()
    network.assert_not_called()
  assert replies[0] == "pending" and replies[-1] == expected
  assert set(replies[:-1]) == {"pending"}


def test_noo_only_allow_pinned_request_and_parked_heartbeat(root, monkeypatch):
  replies = []
  monkeypatch.setattr(receiver, "send", replies.append)
  with patch.object(receiver.subprocess, "Popen") as child:
    receiver.maintain_noo(receiver.PREFIX + "7")
    assert replies == ["deferred"]
    folder = root / (receiver.PREFIX + "9.1")
    (root / "current").rename(folder)
    (root / "current").symlink_to(folder)
    (folder / "VERSION").write_text(folder.name)
    with patch.object(receiver, "poll_noo", return_value=None):
      receiver.maintain_noo(folder.name)
    assert replies[-1] == "pending"
    for invalid in ("noo-v8-1", "noo-v8-2", "noo-v8-3 /tmp/other", "../noo-v8-3"):
      with patch.object(receiver, "receive", return_value=invalid), pytest.raises(ValueError):
        receiver.main()
    child.assert_not_called()


@pytest.mark.parametrize("packet,expected", [(b"poll noo-v8-3\n", "plain"), (b"poll noo-v8-3 progress\n", "progress"),
                                             (b"", None), (b"poll noo-v8-3", None), (b"poll noo-v8-2\n", None),
                                             (b"poll noo-v8-3 progress", None), (b"poll noo-v8-3 /tmp/other\n", None)])
def test_noo_poll_only_accepts_complete_heartbeat(packet, expected, monkeypatch):
  import os
  rd, wr = os.pipe()
  with os.fdopen(rd, "rb") as stream, os.fdopen(wr, "wb", buffering=0) as source:
    monkeypatch.setattr(receiver.sys, "stdin", stream)
    monkeypatch.setattr(receiver, "NOO_LEASE", .05)
    if packet:
      source.write(packet)
    else:
      source.close()
    assert receiver.poll_noo() == expected


@pytest.mark.parametrize("poll,expected", [("progress", "pending build 420"), ("plain", "pending")])
def test_noo_progress_only_when_requested(root, poll, expected, monkeypatch):
  folder = root / (receiver.PREFIX + "9.1")
  (root / "current").rename(folder)
  (root / "current").symlink_to(folder)
  helper = folder / "bin/noo-v8/auto-helper.sh"
  helper.parent.mkdir()
  # Ignore malformed or unfinished lines. Keep the last complete one.
  helper.write_text("""printf 'download 10\\nbuild 420\\nbuild 1001\\nother 5\\nchec' >&"$SSIKSSIK_NOO_PROGRESS_FD"\nsleep .3\n""")
  replies = []
  monkeypatch.setattr(receiver, "send", replies.append)
  monkeypatch.setattr(receiver, "poll_noo", lambda: receiver.time.sleep(.05) or poll)
  before = set(receiver.os.listdir("/dev/fd"))
  receiver.maintain_noo(folder.name)
  assert replies[0] == "pending" and replies[-2:] == [expected, "ready"]
  assert set(receiver.os.listdir("/dev/fd")) == before


def test_noo_disconnect_stops_running_worker(root, monkeypatch):
  current = receiver.PREFIX + "9"
  (root / "current").rename(root / current)
  (root / "current").symlink_to(root / current)
  with patch.object(receiver, "poll_noo", side_effect=["plain", None]), patch.object(receiver.subprocess, "Popen") as child:
    proc = child.return_value.__enter__.return_value
    proc.poll.return_value = None
    receiver.maintain_noo(current)
    proc.terminate.assert_called_once()
    proc.wait.assert_called_once_with(timeout=25)

def test_receiver_patch_release_order_and_legacy_pin():
  prefix = receiver.PREFIX
  versions = [prefix + v for v in ("8", "9", "9.1", "9.2", "9.2a", "9.2b", "9.3", "9.10", "10", "10.1")]
  assert sorted(reversed(versions), key=receiver.revision) == versions
  bridge = f"readonly version={prefix}9\nreadonly sha256={'a'*64}\n"
  latest = f"readonly latest_version={prefix}9.1\nreadonly latest_sha256={'b'*64}\n"
  assert receiver.parse_release(bridge + latest) == (prefix + "9.1", "b"*64)
  for text in (bridge, latest*2, latest.replace("9.1", "9.01"), latest.replace("b"*64, "a"*63)):
    with pytest.raises(ValueError):
      receiver.parse_release(text)
  for v in ("9a", "9.2aa", "9.2A", "9.0", "9.01", "9.1.2", "09.2", "9.", "9.-1", "9.1000000", "9.1/"):
    with pytest.raises(ValueError):
      receiver.revision(prefix + v)

def test_letter_pin_does_not_conflict_with_legacy_metadata():
  text = f"readonly latest_version={receiver.PREFIX}9.2\nreadonly latest_sha256={'a'*64}\n"
  letter = f"readonly letter_version={receiver.PREFIX}9.2a\nreadonly letter_sha256={'b'*64}\n"
  assert receiver.parse_release(text + letter) == (receiver.PREFIX + "9.2a", "b"*64)
  for bad in (letter*2, letter.splitlines()[0], letter.replace("9.2a", "9.1b")):
    with pytest.raises(ValueError):
      receiver.parse_release(text + bad)


@pytest.mark.parametrize("reason", ["valid", "missing", "link", "writable", "foreign"])
def test_optional_sc7_dispatch(root, reason):
  import stat
  from types import SimpleNamespace

  def metadata(path):
    if path == receiver.SC7_HELPER:
      if reason == "missing":
        raise FileNotFoundError
      return SimpleNamespace(st_mode=stat.S_IFREG | 0o644, st_uid=0)
    mode = stat.S_IFLNK if reason == "link" else stat.S_IFDIR
    return SimpleNamespace(st_mode=mode | (0o777 if reason == "writable" else 0o755), st_uid=int(reason == "foreign"))

  with patch("builtins.input", return_value="start ssikssik-sc7-v1"), patch.object(receiver.Path, "lstat", metadata), \
       patch.object(receiver.os, "execv") as run, patch.object(receiver, "trusted_release") as release:
    if reason == "valid":
      receiver.main()
      run.assert_called_once_with("/usr/bin/python3", ["/usr/bin/python3", "-I", "-u", str(receiver.SC7_HELPER)])
    else:
      with pytest.raises((ValueError, FileNotFoundError)):
        receiver.main()
      run.assert_not_called()
    release.assert_not_called()


def test_trt11_relay_installs_only_the_authenticated_trt11_bundle(root, monkeypatch):
  version = "0.11.2-ssikssik-0.9.4d"
  payload = b"TRT 11 server"
  digest = hashlib.sha256(payload).hexdigest()
  legacy = f"readonly next_prefix_version=0.11.2-ssikssik-0.9.4c\nreadonly next_prefix_sha256={'c'*64}\n"
  metadata = f"readonly trt11_version={version}\nreadonly trt11_sha256={digest}\n"
  assert receiver.parse_release(legacy + metadata, True) == (version, digest)
  assert receiver.parse_release(legacy + metadata) == ("0.11.2-ssikssik-0.9.4c", "c"*64)
  for bad in (legacy, metadata * 2, metadata.replace(digest, "0"*64)):
    with pytest.raises(ValueError):
      receiver.parse_release(bad, True)

  folder = root / "current/bin"
  (folder / "jetpack-7.2.2").touch()
  (folder / "usb-install.sh").write_text(legacy + metadata.replace(digest, "0"*64))
  packets = ["start " + version, "data " + base64.b64encode(payload).decode(), "data ", "apply " + version]
  with patch("builtins.input", side_effect=packets), patch.object(receiver, "queue") as queue, \
       patch.object(receiver, "trusted_release", return_value=(version, digest)) as trust:
    receiver.main()
  trust.assert_called_once_with(True)
  staged = queue.call_args.args[0]
  assert (staged / f"jetlink-server-{version}-linux-aarch64-trt11.tar.gz").read_bytes() == payload
  assert (staged / "install.sh").read_text() == legacy + metadata
