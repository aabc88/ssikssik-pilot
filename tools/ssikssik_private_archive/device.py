"""Identify and revalidate closed drive segments on the enrolled device."""

import hashlib
import math
import os
import re
import stat
import time
from contextlib import contextmanager, nullcontext
from pathlib import Path


_SEGMENT = re.compile(r"[0-9a-f]{8}--[0-9a-f]{10}--(?:0|[1-9][0-9]{0,9})")
_REQUIRED = {"rlog.zst", "qlog.zst"}
_ALLOWED = _REQUIRED | {"fcamera.hevc", "ecamera.hevc", "dcamera.hevc", "qcamera.ts"}
_LOCK_ALLOWED = {f"{name.removesuffix('.zst')}.lock" for name in _ALLOWED}
_STALE_LOCK_MIN_AGE_S = 3600
_READ = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
_BLOCK = 256 * 1024


def _metadata(info):
  return [info.st_size, info.st_mtime_ns, info.st_dev, info.st_ino]


def _check(condition, reason):
  if not condition:
    raise ValueError(reason)


@contextmanager
def _directory(path, parent=None):
  fd = os.open(path, _READ | os.O_DIRECTORY, dir_fd=parent)
  try:
    yield fd
  finally:
    os.close(fd)


class Device:
  def __init__(self, data=Path("/data"), proc=Path("/proc")):
    self.data = Path(data)
    self.proc = Path(proc)
    self.root = self.data / "media/0/realdata"

  def identity(self) -> str:
    keys = [word.partition(b"=")[2] for word in (self.proc / "cmdline").read_bytes().split() if word.startswith(b"androidboot.serialno=")]
    _check(len(keys) == 1 and keys[0].lower() not in (b"", b"none", b"unknown") and b"=" not in keys[0], "missing or ambiguous serial")
    return hashlib.sha256(keys[0]).hexdigest()

  def _uptime(self) -> float:
    uptime = float((self.proc / "uptime").read_bytes().split()[0])
    _check(math.isfinite(uptime) and uptime >= 90, "device starting")
    return uptime

  def session(self, owner: str) -> str:
    _check(owner == self.identity(), "wrong device")
    uptime = self._uptime()
    boot = (self.proc / "sys/kernel/random/boot_id").read_bytes().strip()
    _check(boot, "missing boot ID")
    token = hashlib.sha256(boot + owner.encode())
    # The manager publishes both flags before it finishes stopping loggerd.
    # A replacement of either flag invalidates all outstanding operations.
    for name, value in (("IsOnroad", b"0"), ("IsOffroad", b"1")):
      path = self.data / "params/d" / name
      with os.fdopen(os.open(path, _READ), "rb") as f:
        info = os.fstat(f.fileno())
        _check(stat.S_ISREG(info.st_mode) and f.read(2) == value, "not offroad")
        age = (time.time_ns() - info.st_mtime_ns) / 1_000_000_000
        _check(60 <= age <= uptime, "offroad transition or stale boot state")
        _check(os.path.samestat(info, path.lstat()), "state changed")
        token.update(repr((_metadata(info), info.st_ctime_ns)).encode())
    return token.hexdigest()

  def _guard(self, owner, session):
    _check(self.session(owner) == session, "offroad session changed")

  @contextmanager
  def _root(self):
    # Anchor every operation below the log root, without following directory links.
    with _directory(self.data) as data, _directory("media", data) as media, _directory("0", media) as zero, _directory("realdata", zero) as root:
      yield root

  @staticmethod
  def _cap_prm(process: Path) -> int | None:
    try:
      for line in (process / "status").read_text().splitlines():
        if line.startswith("CapPrm:"):
          return int(line.split(":", 1)[1].strip(), 16)
    except (FileNotFoundError, ProcessLookupError, PermissionError, ValueError):
      return None
    return None

  def _unreadable_process_allowed(self, process: Path) -> bool:
    me = os.geteuid()
    if process.lstat().st_uid != me:
      return True
    if (process / "fd").lstat().st_uid != me:
      return True
    my_caps = self._cap_prm(self.proc / "self")
    proc_caps = self._cap_prm(process)
    return my_caps is not None and proc_caps is not None and bool(proc_caps & ~my_caps)

  def _busy(self):
    """Collect open route paths once per inspection, never per transfer block."""
    busy = set()
    prefix = str(self.root.resolve(strict=True)) + "/"
    for process in self.proc.iterdir():
      if not process.name.isdecimal():
        continue
      try:
        for fd in (process / "fd").iterdir():
          try:
            target = os.readlink(fd)
          except FileNotFoundError:
            continue
          # The verifier itself holds an open directory descriptor.
          if target.startswith(prefix):
            segment, slash, _ = target[len(prefix):].partition("/")
            if slash:
              busy.add(segment)
      except (FileNotFoundError, ProcessLookupError):
        continue
      except PermissionError:
        # Other users' descriptors and non-dumpable or elevated-capability
        # login/session helpers (e.g. sshd, sd-pam, systemd --user) cannot be
        # inspected by the unprivileged worker; still fail closed on ordinary
        # same-UID processes such as openpilot/loggerd.
        try:
          if not self._unreadable_process_allowed(process):
            raise
        except (FileNotFoundError, ProcessLookupError):
          continue
    return busy

  @staticmethod
  def _stale_lock_info(directory, name, uptime, now_ns):
    _check(name in _LOCK_ALLOWED, "unknown lock file")
    info = os.stat(name, dir_fd=directory, follow_symlinks=False)
    _check(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_size == 0, "active or unsafe lock file")
    age_s = (now_ns - info.st_mtime_ns) / 1_000_000_000
    _check(age_s > uptime and age_s >= _STALE_LOCK_MIN_AGE_S, "current-boot or recent lock file")
    return info

  def _files(self, root, segment, directory):
    _check(os.path.samestat(os.fstat(root), self.root.lstat()), "log root replaced")
    _check(os.path.samestat(os.fstat(directory), os.stat(segment, dir_fd=root, follow_symlinks=False)), "segment replaced")
    names = set(os.listdir(directory))
    _check(_REQUIRED <= names <= _ALLOWED | _LOCK_ALLOWED, "locked, incomplete or unknown segment")
    data_names = names & _ALLOWED
    lock_names = names - _ALLOWED
    if lock_names:
      uptime = self._uptime()
      now_ns = time.time_ns()
      for lock_name in sorted(lock_names):
        self._stale_lock_info(directory, lock_name, uptime, now_ns)
    result = {}
    for name in sorted(data_names):
      info = os.stat(name, dir_fd=directory, follow_symlinks=False)
      _check(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_size > 0, "unsafe or empty file")
      _check(time.time_ns() - info.st_mtime_ns >= 10_000_000_000, "file still settling")
      result[name] = _metadata(info)
    return result

  def listing(self, owner, session) -> list[str]:
    self._guard(owner, session)
    ready = []
    with self._root() as root:
      busy = self._busy()
      for segment in os.listdir(root):
        if not _SEGMENT.fullmatch(segment) or segment in busy:
          continue
        try:
          with _directory(segment, root) as directory:
            self._files(root, segment, directory)
        except (OSError, ValueError):
          continue
        ready.append(segment)
    self._guard(owner, session)
    return sorted(ready, key=lambda name: (name[:20], int(name[22:])))

  def snapshot(self, owner, session, segment) -> dict[str, list[int]]:
    self._guard(owner, session)
    _check(_SEGMENT.fullmatch(segment), "invalid segment name")
    with self._root() as root, _directory(segment, root) as directory:
      _check(segment not in self._busy(), "segment in use")
      files = self._files(root, segment, directory)
    self._guard(owner, session)
    return files

  def chunks(self, owner, session, segment, snapshot, name):
    self._guard(owner, session)
    _check(_SEGMENT.fullmatch(segment) and name in snapshot and name in _ALLOWED, "invalid path")
    with self._root() as root, _directory(segment, root) as directory:
      _check(self._files(root, segment, directory) == snapshot, "segment changed")
      with os.fdopen(os.open(name, _READ, dir_fd=directory), "rb") as f:
        info = os.fstat(f.fileno())
        _check(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and _metadata(info) == snapshot[name], "file replaced")
        remaining = info.st_size
        while remaining:
          self._guard(owner, session)
          chunk = f.read(min(remaining, _BLOCK))
          _check(chunk, "short read")
          remaining -= len(chunk)
          yield chunk
        _check(_metadata(os.fstat(f.fileno())) == snapshot[name], "file changed")
      _check(self._files(root, segment, directory) == snapshot, "segment changed")
      self._guard(owner, session)

  def hashes(self, owner, session, segment, snapshot) -> dict[str, str]:
    digests = {}
    for name in sorted(snapshot):
      digest = hashlib.sha256()
      for block in self.chunks(owner, session, segment, snapshot, name):
        digest.update(block)
      digests[name] = digest.hexdigest()
    _check(self.snapshot(owner, session, segment) == snapshot, "segment changed")
    return digests

  def cleanup_lock(self):
    return nullcontext()

  def remove(self, owner, session, segment, snapshot, digests) -> None:
    self._guard(owner, session)
    _check(_SEGMENT.fullmatch(segment), "invalid segment name")
    _check(isinstance(digests, dict) and digests and digests.keys() == snapshot.keys(), "missing verification")
    with self._root() as root, _directory(segment, root) as directory:
      current = self.hashes(owner, session, segment, snapshot)
      _check(self._files(root, segment, directory) == snapshot, "segment changed")
      _check(current == digests, "archive digest mismatch")
      with self.cleanup_lock():
        _check(segment not in self._busy(), "segment in use")
        self._guard(owner, session)
        names = set(os.listdir(directory))
        _check(set(snapshot) <= names, "segment changed during cleanup")
        stale_locks = sorted(names - set(snapshot))
        remaining_locks = set(stale_locks)
        for lock_name in stale_locks:
          self._guard(owner, session)
          _check(os.path.samestat(os.fstat(directory), os.stat(segment, dir_fd=root, follow_symlinks=False)), "segment moved")
          _check(segment not in self._busy(), "segment in use")
          _check(set(os.listdir(directory)) == set(snapshot) | remaining_locks, "segment changed during cleanup")
          self._stale_lock_info(directory, lock_name, self._uptime(), time.time_ns())
          os.unlink(lock_name, dir_fd=directory)
          remaining_locks.remove(lock_name)
        # Keep the route data until the videos are removed. No recursive removal.
        remaining = set(snapshot)
        for name in sorted(snapshot, key=lambda item: (item in _REQUIRED, item)):
          self._guard(owner, session)
          _check(os.path.samestat(os.fstat(directory), os.stat(segment, dir_fd=root, follow_symlinks=False)), "segment moved")
          _check(set(os.listdir(directory)) == remaining, "segment changed during cleanup")
          info = os.stat(name, dir_fd=directory, follow_symlinks=False)
          _check(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and _metadata(info) == snapshot[name], "file changed during cleanup")
          os.unlink(name, dir_fd=directory)
          remaining.remove(name)
        self._guard(owner, session)
        _check(os.path.samestat(os.fstat(directory), os.stat(segment, dir_fd=root, follow_symlinks=False)), "segment replaced")
        os.rmdir(segment, dir_fd=root)
