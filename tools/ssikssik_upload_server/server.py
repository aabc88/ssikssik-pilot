from __future__ import annotations

import asyncio
import errno
import hashlib
import ipaddress
import json
import logging
import os
import re
import secrets
import shutil
import sqlite3
import stat
import time
from collections import OrderedDict, defaultdict, deque
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta, timezone
from pathlib import Path
from typing import Any

from aiohttp import web

if __package__:
  from .clips import ClipService
else:
  from clips import ClipService


SHARE_TTL = 7 * 24 * 60 * 60
ARCHIVE_OWNER = "ssikssik-archive-owner.sha256"
ARCHIVE_FILES = frozenset({"rlog.zst", "qlog.zst", "qcamera.ts", "fcamera.hevc", "ecamera.hevc", "dcamera.hevc"})
ARCHIVE_SEGMENT = re.compile(r"[0-9a-f]{8}--[0-9a-f]{10}--(?:0|[1-9][0-9]{0,9})")
SHARE_FILES = ("rlog.zst", "rlog.bz2", "rlog", "qcamera.ts", "qcamera.mp4")
PRIVATE_HEADERS = {
  "Cache-Control": "no-store",
  "X-Content-Type-Options": "nosniff",
  "Referrer-Policy": "no-referrer",
  "X-Robots-Tag": "noindex, nofollow",
}
GIB = 1024 * 1024 * 1024
MIB = 1024 * 1024
DEVICE_RE = re.compile(r"^[A-Za-z0-9_-]{8,64}$")
SEGMENT_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.|-]{0,127}$")
FILENAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$")
BLOCKED_EXTENSIONS = {
  ".apk", ".bat", ".cgi", ".cmd", ".com", ".dll", ".exe", ".html",
  ".htm", ".jar", ".js", ".php", ".ps1", ".py", ".sh", ".so",
}
KST = timezone(timedelta(hours=9))


def _env_int(name: str, default: int, minimum: int = 0) -> int:
  try:
    return max(minimum, int(os.environ.get(name, str(default))))
  except Exception:
    return default


@dataclass(frozen=True)
class Config:
  storage_root: Path
  db_path: Path
  daily_device_quota: int = GIB
  daily_ip_quota: int = 8 * GIB
  max_file_bytes: int = 512 * MIB
  max_tmux_bytes: int = 16 * MIB
  min_free_bytes: int = 10 * GIB
  session_ttl_seconds: int = 4 * 60 * 60
  concurrent_per_device: int = 3
  concurrent_global: int = 16
  session_issue_limit: int = 30
  session_issue_window_seconds: int = 10 * 60
  max_tracked_rate_ips: int = 10_000
  trusted_proxy_networks: tuple[str, ...] = ("127.0.0.0/8", "::1/128", "172.16.0.0/12")

  @classmethod
  def from_env(cls) -> Config:
    root = Path(os.environ.get("CARROT_UPLOAD_ROOT", "/data/uploads"))
    return cls(
      storage_root=root,
      db_path=Path(os.environ.get("CARROT_UPLOAD_DB", "/data/state/uploads.sqlite3")),
      daily_device_quota=_env_int("CARROT_DAILY_DEVICE_QUOTA_BYTES", GIB, MIB),
      daily_ip_quota=_env_int("CARROT_DAILY_IP_QUOTA_BYTES", 8 * GIB, MIB),
      max_file_bytes=_env_int("CARROT_MAX_FILE_BYTES", 512 * MIB, MIB),
      max_tmux_bytes=_env_int("CARROT_MAX_TMUX_BYTES", 16 * MIB, MIB),
      min_free_bytes=_env_int("CARROT_MIN_FREE_BYTES", 10 * GIB),
      session_ttl_seconds=_env_int("CARROT_SESSION_TTL_SECONDS", 4 * 60 * 60, 60),
      concurrent_per_device=_env_int("CARROT_CONCURRENT_PER_DEVICE", 3, 1),
      concurrent_global=_env_int("CARROT_CONCURRENT_GLOBAL", 16, 1),
    )


class UploadService:
  def __init__(self, config: Config):
    self.config = config
    self.config.storage_root.mkdir(parents=True, exist_ok=True)
    self.config.db_path.parent.mkdir(parents=True, exist_ok=True)
    self._db_lock = asyncio.Lock()
    self._active_lock = asyncio.Lock()
    self._active_global = 0
    self._active_by_device: dict[str, int] = defaultdict(int)
    self._session_issues: OrderedDict[str, deque[float]] = OrderedDict()
    self._trusted_proxies = tuple(ipaddress.ip_network(value) for value in config.trusted_proxy_networks)
    self._init_db()
    self.clips = ClipService(self, SHARE_TTL)

  def _connect(self) -> sqlite3.Connection:
    connection = sqlite3.connect(self.config.db_path, timeout=30)
    connection.row_factory = sqlite3.Row
    connection.execute("PRAGMA journal_mode=WAL")
    connection.execute("PRAGMA foreign_keys=ON")
    return connection

  def _init_db(self) -> None:
    with self._connect() as connection:
      connection.executescript(
        """
        CREATE TABLE IF NOT EXISTS sessions (
          token_hash TEXT PRIMARY KEY,
          device_id TEXT NOT NULL,
          source_ip TEXT NOT NULL,
          purpose TEXT NOT NULL,
          car_name TEXT NOT NULL DEFAULT 'none',
          git_branch TEXT NOT NULL DEFAULT 'unknown',
          tmux_reason TEXT NOT NULL DEFAULT 'tmux',
          quota_binding BLOB,
          created_at INTEGER NOT NULL,
          expires_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS sessions_expiry ON sessions(expires_at);
        CREATE TABLE IF NOT EXISTS receipts (
          session_hash TEXT REFERENCES sessions(token_hash) ON DELETE CASCADE,
          segment TEXT NOT NULL,
          filename TEXT NOT NULL,
          identity TEXT NOT NULL,
          PRIMARY KEY (session_hash, segment, filename)
        );
        CREATE TABLE IF NOT EXISTS shares (
          token_hash TEXT PRIMARY KEY,
          folder TEXT NOT NULL,
          segment TEXT NOT NULL,
          files TEXT NOT NULL,
          expires_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS shares_expiry ON shares(expires_at);
        CREATE TABLE IF NOT EXISTS daily_usage (
          usage_day TEXT NOT NULL,
          scope TEXT NOT NULL,
          scope_id TEXT NOT NULL,
          committed_bytes INTEGER NOT NULL DEFAULT 0,
          reserved_bytes INTEGER NOT NULL DEFAULT 0,
          PRIMARY KEY (usage_day, scope, scope_id)
        );
        """
      )
      columns = {str(row[1]) for row in connection.execute("PRAGMA table_info(sessions)")}
      for name, definition in (
        ("car_name", "TEXT NOT NULL DEFAULT 'none'"),
        ("git_branch", "TEXT NOT NULL DEFAULT 'unknown'"),
        ("tmux_reason", "TEXT NOT NULL DEFAULT 'tmux'"),
        ("quota_binding", "BLOB"),
      ):
        if name not in columns:
          connection.execute(f"ALTER TABLE sessions ADD COLUMN {name} {definition}")

  @staticmethod
  def _token_hash(token: str) -> str:
    return hashlib.sha256(token.encode("utf-8")).hexdigest()

  @staticmethod
  def _usage_day() -> str:
    return datetime.now(UTC).strftime("%Y-%m-%d")

  @staticmethod
  def _clean_metadata(value: Any) -> str:
    text = str(value or "").strip().replace("\r", " ").replace("\n", " ")
    return text[:160]

  @classmethod
  def _storage_component(cls, value: Any, default: str, *, branch: bool = False) -> str:
    text = cls._clean_metadata(value)
    if branch:
      text = text.replace("/", "__").replace("\\", "__")
    text = re.sub(r"[^A-Za-z0-9_. -]+", "_", text).strip(" .")[:96]
    return text if text and text not in {".", ".."} else default

  @staticmethod
  def _storage_directory(session: sqlite3.Row) -> str:
    return f"{session['car_name']} {session['device_id']}"

  def _registration(self, folder: str | None = None) -> bytes:
    # This marker is provisioned locally on the NAS, never through the upload API.
    # Re-read it for each request so revocation also applies to existing sessions.
    path = self.config.storage_root / ARCHIVE_OWNER
    try:
      info = path.lstat()
      if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size not in (64, 65, 66):
        return b""
      with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as marker:
        if self._identity(info) != self._identity(os.fstat(marker.fileno())):
          return b""
        value = marker.read(67)
        if self._identity(info) != self._identity(path.lstat()):
          return b""
    except OSError:
      return b""
    if not re.fullmatch(rb"[0-9a-f]{64}(?:\r?\n)?", value):
      return b""
    if folder is not None:
      expected = hashlib.sha256(folder.encode("utf-8")).hexdigest().encode("ascii")
      if not secrets.compare_digest(value[:64], expected):
        return b""
    return value[:64]

  def _archive_owner(self, folder: str) -> bool:
    return bool(self._registration(folder))

  def _quota_binding(self, token_hash: str, folder: str | None = None) -> bytes | None:
    # A session gets the exception only when its distinct hardware tag and
    # device ID both match at issuance. Bind the approval to just this token.
    current = self._registration(folder)
    return hashlib.sha256(current + token_hash.encode("ascii")).digest() if current else None

  def source_ip(self, request: web.Request) -> str:
    remote = str(request.remote or "unknown")
    try:
      remote_ip = ipaddress.ip_address(remote)
      trusted = any(remote_ip in network for network in self._trusted_proxies)
    except ValueError:
      trusted = False
    if trusted:
      # DSM/nginx appends the real client to any inbound X-Forwarded-For
      # values. Walk from the proxy-facing end so a caller cannot spoof the
      # first value to evade IP quotas or session binding.
      forwarded = request.headers.get("X-Forwarded-For", "")
      for value in reversed(forwarded.split(",")):
        try:
          candidate = ipaddress.ip_address(value.strip())
        except ValueError:
          continue
        if not any(candidate in network for network in self._trusted_proxies):
          return str(candidate)
    return remote[:64]

  def _validate_device(self, value: Any) -> str:
    device = str(value or "").strip()
    if not DEVICE_RE.fullmatch(device) or device.lower() in {"unknown", "none"}:
      raise web.HTTPBadRequest(text="invalid device id")
    return device

  @staticmethod
  def _validate_segment(value: Any) -> str:
    segment = str(value or "").strip()
    if not SEGMENT_RE.fullmatch(segment) or segment in {".", ".."}:
      raise web.HTTPBadRequest(text="invalid segment")
    return segment

  @staticmethod
  def _validate_filename(value: Any) -> str:
    filename = str(value or "").strip()
    if not FILENAME_RE.fullmatch(filename) or filename in {".", ".."}:
      raise web.HTTPBadRequest(text="invalid filename")
    if Path(filename).suffix.lower() in BLOCKED_EXTENSIONS:
      raise web.HTTPBadRequest(text="file type is not allowed")
    return filename

  def _path(self, *parts: str) -> Path:
    root = self.config.storage_root.resolve()
    path = root.joinpath(*parts)
    # Ordinary uploads cannot address either reserved location, even via a link.
    if parts[0].casefold() in ("archive", ARCHIVE_OWNER) or root not in path.parents or path.resolve() != path:
      raise web.HTTPBadRequest(text="invalid upload path")
    return path

  def _has_disk_space(self, expected: int = 0) -> bool:
    free = shutil.disk_usage(self.config.storage_root).free
    return free - max(0, expected) >= self.config.min_free_bytes

  def _prune_session_issues(self, now: float) -> None:
    cutoff = now - self.config.session_issue_window_seconds
    stale_keys: list[str] = []
    for ip, bucket in self._session_issues.items():
      while bucket and bucket[0] < cutoff:
        bucket.popleft()
      if not bucket:
        stale_keys.append(ip)
    for ip in stale_keys:
      del self._session_issues[ip]
    limit = max(1, int(self.config.max_tracked_rate_ips))
    while len(self._session_issues) >= limit:
      self._session_issues.popitem(last=False)

  def _check_session_rate(self, source_ip: str) -> None:
    now = time.monotonic()
    cutoff = now - self.config.session_issue_window_seconds
    bucket = self._session_issues.get(source_ip)
    if bucket is None:
      if len(self._session_issues) >= max(1, int(self.config.max_tracked_rate_ips)):
        self._prune_session_issues(now)
      bucket = deque()
      self._session_issues[source_ip] = bucket
    else:
      while bucket and bucket[0] < cutoff:
        bucket.popleft()
      self._session_issues.move_to_end(source_ip)
    if len(bucket) >= self.config.session_issue_limit:
      raise web.HTTPTooManyRequests(text="too many session requests")
    bucket.append(now)

  @staticmethod
  async def _json_body(request: web.Request, limit: int) -> Any:
    content_length = request.content_length
    if content_length is not None and content_length > limit:
      raise web.HTTPRequestEntityTooLarge(max_size=limit, actual_size=content_length)
    data = bytearray()
    async for chunk in request.content.iter_chunked(64 * 1024):
      data.extend(chunk)
      if len(data) > limit:
        raise web.HTTPRequestEntityTooLarge(max_size=limit, actual_size=len(data))
    try:
      return json.loads(data.decode("utf-8"))
    except Exception as exc:
      raise web.HTTPBadRequest(text="invalid JSON") from exc

  async def create_session(self, request: web.Request) -> web.Response:
    body = await self._json_body(request, 16 * 1024)
    if not isinstance(body, dict):
      raise web.HTTPBadRequest(text="JSON object is required")
    device = self._validate_device(body.get("deviceId") or body.get("dongleId"))
    purpose = str(body.get("purpose") or "upload").strip().lower()
    if purpose not in {"dashcam", "tmux", "test"}:
      raise web.HTTPBadRequest(text="invalid purpose")
    car_name = self._storage_component(body.get("carName") or body.get("car_name"), "none")
    git_branch = self._storage_component(
      body.get("branch") or body.get("gitBranch") or body.get("git_branch"), "unknown", branch=True,
    )
    tmux_reason = self._storage_component(body.get("tmux_why") or body.get("reason"), "tmux")
    source_ip = self.source_ip(request)
    self._check_session_rate(source_ip)
    token = secrets.token_urlsafe(32)
    token_hash = self._token_hash(token)
    tag = body.get("archiveTag")
    binding = None
    if (isinstance(tag, str) and re.fullmatch(r"private-[0-9a-f]{24}", tag) and device.lower() != "unregistereddevice"
        and all(body[key] == device for key in ("deviceId", "device_id", "dongleId", "dongle_id") if key in body)):
      binding = await asyncio.to_thread(self._quota_binding, token_hash, f"{tag} {device}")
    now = int(datetime.now(UTC).timestamp())
    expires = now + self.config.session_ttl_seconds
    async with self._db_lock:
      with self._connect() as connection:
        connection.execute("DELETE FROM sessions WHERE expires_at < ?", (now,))
        connection.execute(
          """INSERT INTO sessions(
               token_hash, device_id, source_ip, purpose, car_name, git_branch, tmux_reason, quota_binding, created_at, expires_at
             ) VALUES(?,?,?,?,?,?,?,?,?,?)""",
          (token_hash, device, source_ip, purpose, car_name, git_branch, tmux_reason, binding, now, expires),
        )
    response = {
      "ok": True,
      "token": token,
      "expiresAt": expires,
      "expiresIn": self.config.session_ttl_seconds,
      "dailyQuotaBytes": None if binding is not None else self.config.daily_device_quota,
      "maxFileBytes": self.config.max_file_bytes,
    }
    if purpose == "dashcam" and await asyncio.to_thread(self._archive_owner, f"{car_name} {device}"):
      response["archiveVersion"] = 1
    return web.json_response(response)

  async def authenticate(
    self,
    request: web.Request,
    *,
    device: str | None = None,
    purposes: set[str] | None = None,
  ) -> sqlite3.Row:
    authorization = request.headers.get("Authorization", "")
    if not authorization.startswith("Bearer "):
      raise web.HTTPUnauthorized(text="missing upload session")
    token = authorization[7:].strip()
    if not token:
      raise web.HTTPUnauthorized(text="missing upload session")
    async with self._db_lock:
      with self._connect() as connection:
        row = connection.execute(
          "SELECT * FROM sessions WHERE token_hash = ?", (self._token_hash(token),),
        ).fetchone()
    if row is None or int(row["expires_at"]) < int(datetime.now(UTC).timestamp()):
      raise web.HTTPUnauthorized(text="expired upload session")
    if row["source_ip"] != self.source_ip(request):
      raise web.HTTPForbidden(text="upload session IP mismatch")
    if device is not None and row["device_id"] != device:
      raise web.HTTPForbidden(text="upload session device mismatch")
    if purposes is not None and row["purpose"] not in purposes:
      raise web.HTTPForbidden(text="upload session purpose mismatch")
    return row

  async def _reserve(self, device: str, source_ip: str, amount: int, *, session: sqlite3.Row | None = None) -> str:
    # Keep charging usage even for the owner, both for the shared IP limit
    # and for immediate return to the ordinary device cap after revocation.
    device_quota: int | None = self.config.daily_device_quota
    if session is not None and session["device_id"] == device and session["source_ip"] == source_ip and isinstance(session["quota_binding"], bytes):
      current = await asyncio.to_thread(self._quota_binding, session["token_hash"])
      if current and secrets.compare_digest(session["quota_binding"], current):
        device_quota = None
    day = self._usage_day()
    amount = max(0, int(amount))
    async with self._db_lock:
      with self._connect() as connection:
        connection.execute("BEGIN IMMEDIATE")
        for scope, scope_id, quota in (
          ("device", device, device_quota),
          ("ip", source_ip, self.config.daily_ip_quota),
        ):
          connection.execute(
            "INSERT OR IGNORE INTO daily_usage(usage_day, scope, scope_id) VALUES(?,?,?)",
            (day, scope, scope_id),
          )
          row = connection.execute(
            "SELECT committed_bytes, reserved_bytes FROM daily_usage WHERE usage_day=? AND scope=? AND scope_id=?",
            (day, scope, scope_id),
          ).fetchone()
          if quota is not None and int(row["committed_bytes"]) + int(row["reserved_bytes"]) + amount > quota:
            raise web.HTTPRequestEntityTooLarge(max_size=quota, actual_size=int(row["committed_bytes"]) + amount,
                                                headers={"X-Archive-Quota": "daily"})
        for scope, scope_id, _quota in (("device", device, 0), ("ip", source_ip, 0)):
          connection.execute(
            "UPDATE daily_usage SET reserved_bytes=reserved_bytes+? WHERE usage_day=? AND scope=? AND scope_id=?",
            (amount, day, scope, scope_id),
          )
    return day

  async def _finish_reservation(
    self, device: str, source_ip: str, day: str, reserved: int, committed_delta: int,
  ) -> None:
    async with self._db_lock:
      with self._connect() as connection:
        for scope, scope_id in (("device", device), ("ip", source_ip)):
          connection.execute(
            """UPDATE daily_usage
               SET reserved_bytes=MAX(0, reserved_bytes-?),
                   committed_bytes=MAX(0, committed_bytes+?)
               WHERE usage_day=? AND scope=? AND scope_id=?""",
            (reserved, committed_delta, day, scope, scope_id),
          )

  async def _enter_upload(self, device: str) -> None:
    async with self._active_lock:
      if self._active_global >= self.config.concurrent_global:
        raise web.HTTPServiceUnavailable(text="upload server is busy")
      if self._active_by_device[device] >= self.config.concurrent_per_device:
        raise web.HTTPTooManyRequests(text="too many concurrent uploads for device")
      self._active_global += 1
      self._active_by_device[device] += 1

  async def _leave_upload(self, device: str) -> None:
    async with self._active_lock:
      self._active_global = max(0, self._active_global - 1)
      self._active_by_device[device] = max(0, self._active_by_device[device] - 1)
      if not self._active_by_device[device]:
        self._active_by_device.pop(device, None)

  async def health(self, _request: web.Request) -> web.Response:
    ready = self._has_disk_space()
    return web.json_response({
      "ok": ready,
      "service": "carrot-upload",
      "clipSharing": True,
      "dailyQuotaBytes": self.config.daily_device_quota,
      "maxFileBytes": self.config.max_file_bytes,
      "bandwidthLimit": None,
    }, status=200 if ready else 507)

  async def upload_file(self, request: web.Request) -> web.Response:
    device = self._validate_device(request.match_info.get("device"))
    segment = self._validate_segment(request.match_info.get("segment"))
    filename = self._validate_filename(request.match_info.get("filename"))
    session = await self.authenticate(request, device=device, purposes={"dashcam"})
    try:
      expected = int(request.headers.get("X-File-Size", ""))
    except ValueError as exc:
      raise web.HTTPLengthRequired(text="X-File-Size is required") from exc
    if expected < 0 or expected > self.config.max_file_bytes:
      raise web.HTTPRequestEntityTooLarge(max_size=self.config.max_file_bytes, actual_size=expected)
    if "X-Archive-SHA256" in request.headers or "X-Archive-Check" in request.headers:
      return await self._archive(request, session, segment, filename, expected)
    if not self._has_disk_space(expected):
      raise web.HTTPInsufficientStorage(text="not enough free storage")

    target = self._path("routes", self._storage_directory(session), segment, filename)
    target.parent.mkdir(parents=True, exist_ok=True)
    # The daily quota measures network usage, not the final storage delta.
    # Re-uploading the same path must therefore consume the full request size
    # again instead of allowing repeated overwrites to bypass the limit.
    reserved = expected
    await self._enter_upload(device)
    reservation_created = False
    reservation_day = self._usage_day()
    temp = target.with_name(f".{filename}.{secrets.token_hex(8)}.part")
    try:
      reservation_day = await self._reserve(device, session["source_ip"], reserved, session=session)
      reservation_created = True
      written = 0
      with temp.open("xb") as output:
        async for chunk in request.content.iter_chunked(MIB):
          written += len(chunk)
          if written > expected or written > self.config.max_file_bytes:
            raise web.HTTPRequestEntityTooLarge(max_size=expected, actual_size=written)
          output.write(chunk)
        output.flush()
        os.fsync(output.fileno())
        if written != expected:
          raise web.HTTPBadRequest(text=f"file size mismatch: expected {expected}, received {written}")
        os.replace(temp, target)
        if written and filename in SHARE_FILES:
          # Bind the receipt to our open descriptor, never a client-supplied path or existing sibling.
          identity = self._identity(os.fstat(output.fileno()))
          with self._connect() as connection:
            connection.execute("INSERT OR REPLACE INTO receipts VALUES (?, ?, ?, ?)",
                               (session["token_hash"], segment, filename, identity))
      await self._finish_reservation(device, session["source_ip"], reservation_day, reserved, written)
      reservation_created = False
      return web.json_response({"ok": True, "size": written})
    finally:
      if temp.exists():
        temp.unlink(missing_ok=True)
      if reservation_created:
        await self._finish_reservation(device, session["source_ip"], reservation_day, reserved, 0)
      await self._leave_upload(device)

  @contextmanager
  def _segment_directory(self, tree: str, folder: str, segment: str, *, create: bool):
    # Open every component relative to the last pinned directory. The tree is
    # selected by the endpoint, never by a request parameter or share token.
    flags = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY
    with ExitStack() as stack:
      directory = os.open(self.config.storage_root, flags)
      stack.callback(os.close, directory)
      chain = [directory]
      for part in (tree, folder, segment):
        if part in {"", ".", ".."} or Path(part).name != part:
          raise OSError(errno.EINVAL, "invalid path component")
        if create:
          try:
            os.mkdir(part, 0o700, dir_fd=directory)
          except FileExistsError:
            pass
        directory = os.open(part, flags, dir_fd=directory)
        stack.callback(os.close, directory)
        chain.append(directory)
      yield chain

  def _verify_archive(self, folder: str, segment: str, filename: str, size: int, digest: str) -> None:
    # The caller must supply the expected digest. No endpoint exposes stored
    # contents, the computed hash or a public share receipt for this namespace.
    with self._segment_directory("archive", folder, segment, create=False) as chain:
      directory = chain[-1]
      info = os.stat(filename, dir_fd=directory, follow_symlinks=False)
      if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size != size:
        raise web.HTTPConflict(text="archive verification failed")
      fd = os.open(filename, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
      with os.fdopen(fd, "rb") as source:
        if self._identity(info) != self._identity(os.fstat(fd)):
          raise web.HTTPConflict(text="archive verification failed")
        for parent in reversed(chain):
          os.fsync(parent)
        actual = hashlib.file_digest(source, "sha256").hexdigest()
        with self._segment_directory("archive", folder, segment, create=False) as current:
          latest = os.stat(filename, dir_fd=current[-1], follow_symlinks=False)
        if self._identity(info) != self._identity(latest) or not secrets.compare_digest(actual, digest):
          raise web.HTTPConflict(text="archive verification failed")

  async def _store_archive(self, request: web.Request, folder: str, segment: str, filename: str, size: int, digest: str) -> None:
    with self._segment_directory("archive", folder, segment, create=True) as chain:
      directory = chain[-1]
      temp = f".{secrets.token_hex(16)}.part"
      fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=directory)
      try:
        with os.fdopen(fd, "wb") as output:
          received = hashlib.sha256()
          written = 0
          async for chunk in request.content.iter_chunked(MIB):
            written += len(chunk)
            if written > size:
              raise web.HTTPRequestEntityTooLarge(max_size=size, actual_size=written)
            received.update(chunk)
            await asyncio.to_thread(output.write, chunk)
          if written != size:
            raise web.HTTPBadRequest(text="file size mismatch")
          if not secrets.compare_digest(received.hexdigest(), digest):
            raise web.HTTPConflict(text="archive verification failed")
          await asyncio.to_thread(output.flush)
          await asyncio.to_thread(os.fsync, fd)
          # Atomic create-if-absent, including parallel sessions. Never replace
          # the winner. A retry still has to pass the same fresh disk read.
          try:
            os.link(temp, filename, src_dir_fd=directory, dst_dir_fd=directory, follow_symlinks=False)
          except FileExistsError:
            pass
      finally:
        os.unlink(temp, dir_fd=directory)

  async def _archive(self, request: web.Request, session: sqlite3.Row, segment: str, filename: str, size: int) -> web.Response:
    digests = request.headers.getall("X-Archive-SHA256", [])
    checks = request.headers.getall("X-Archive-Check", [])
    if (len(digests) != 1 or not re.fullmatch(r"[0-9a-f]{64}", digests[0]) or checks not in ([], ["1"])
        or not ARCHIVE_SEGMENT.fullmatch(segment) or filename not in ARCHIVE_FILES
        or request.match_info["segment"] != segment or request.match_info["filename"] != filename
        or size <= 0 or request.headers.getall("X-File-Size") != [str(size)] or "Content-Encoding" in request.headers):
      raise web.HTTPBadRequest(text="invalid archive request")
    device, ip = session["device_id"], session["source_ip"]
    folder = self._storage_directory(session)
    if not await asyncio.to_thread(self._archive_owner, folder):
      raise web.HTTPForbidden(text="archive not enabled")
    await self._enter_upload(device)
    day = None
    committed = 0
    try:
      if checks:
        if request.content_length or await request.content.read(1):
          raise web.HTTPBadRequest(text="archive check requires an empty body")
      else:
        if not await asyncio.to_thread(self._has_disk_space, size):
          raise web.HTTPInsufficientStorage(text="not enough free storage")
        day = await self._reserve(device, ip, size, session=session)
        await self._store_archive(request, folder, segment, filename, size, digests[0])
        committed = size
      await asyncio.to_thread(self._verify_archive, folder, segment, filename, size, digests[0])
      if not await asyncio.to_thread(self._archive_owner, folder):
        raise web.HTTPForbidden(text="archive not enabled")
      return web.json_response({"ok": True, "size": size, "sha256": digests[0], "segment": segment, "filename": filename})
    except FileNotFoundError as exc:
      raise web.HTTPNotFound(text="archive file unavailable") from exc
    except OSError as exc:
      if exc.errno in (errno.ELOOP, errno.ENOTDIR, errno.EISDIR):
        raise web.HTTPConflict(text="invalid archive path") from exc
      if exc.errno in (errno.ENOSPC, errno.EDQUOT):
        raise web.HTTPInsufficientStorage(text="not enough free storage") from exc
      raise
    finally:
      try:
        if day is not None:
          await self._finish_reservation(device, ip, day, size, committed)
      finally:
        await self._leave_upload(device)

  @staticmethod
  def _identity(info: os.stat_result) -> str:
    return f"{info.st_dev}:{info.st_ino}:{info.st_size}:{info.st_mtime_ns}:{info.st_ctime_ns}"

  def _issue_shares(self, session: sqlite3.Row, results: list) -> dict[str, Any]:
    segments = {r["segment"] for r in results if isinstance(r, dict) and r.get("ok") is True and isinstance(r.get("segment"), str)}
    folder = self._storage_directory(session)
    expires = int(datetime.now(UTC).timestamp()) + SHARE_TTL
    tokens = {}
    with self._connect() as connection:
      connection.execute("BEGIN IMMEDIATE")
      receipts: dict[str, dict[str, str]] = defaultdict(dict)
      for row in connection.execute("SELECT * FROM receipts WHERE session_hash = ?", (session["token_hash"],)):
        if row["segment"] in segments:
          receipts[row["segment"]][row["filename"]] = row["identity"]
      for segment, files in receipts.items():
        if not any(name.startswith("rlog") for name in files):
          continue
        token = secrets.token_urlsafe(32)
        connection.execute("INSERT INTO shares VALUES (?, ?, ?, ?, ?)",
                           (self._token_hash(token), folder, segment, json.dumps(files), expires))
        tokens[segment] = token
      connection.execute("DELETE FROM receipts WHERE session_hash = ?", (session["token_hash"],))
    return {"ok": True, "shares": tokens, "expiresAt": expires}

  def _open_shared_file(self, folder: str, segment: str, name: str):
    with self._segment_directory("routes", folder, segment, create=False) as chain:
      return os.fdopen(os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=chain[-1]), "rb")

  async def shared_segment(self, request: web.Request) -> web.StreamResponse:
    token = request.match_info["token"]
    if not re.fullmatch(r"[A-Za-z0-9_-]{43}", token):
      raise web.HTTPNotFound()
    with self._connect() as connection:
      row = connection.execute("SELECT * FROM shares WHERE token_hash = ? AND expires_at > ?",
                               (self._token_hash(token), int(datetime.now(UTC).timestamp()))).fetchone()
    if not row:
      raise web.HTTPNotFound(text="만료되었거나 유효하지 않은 공유 링크입니다.")
    files = json.loads(row["files"])
    segment = row["segment"]
    name = request.match_info.get("filename")
    if name is None:
      expires = datetime.fromtimestamp(row["expires_at"], KST).strftime("%Y-%m-%d %H:%M:%S")
      links = "".join(
        f'<a href="/s/{token}/{file}" download>{"주행 로그" if file.startswith("rlog") else "전방 영상"} · {file} ↓</a>'
        for file in SHARE_FILES if file in files
      )
      # Segment names are restricted to SEGMENT_RE at upload.
      page = f"""<!doctype html><html lang="ko"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>ssikssik pilot · 주행 구간</title><style>
body{{background:#10151c;color:#eef5ff;font:16px/1.6 system-ui;margin:10vh auto;padding:24px;max-width:30rem}}
b{{color:#79dbce}}h1{{font-size:1.4rem;overflow-wrap:anywhere}}p{{color:#afbed0;font-size:.9rem}}
a{{display:block;background:#243449;padding:16px 20px;margin:12px 0;border-radius:12px;color:white;text-decoration:none}}
a:hover,a:focus{{background:#305477}}</style>
<main><b>ssikssik pilot</b><h1>{segment}</h1>{links}<p>{expires} (한국 시간)까지 다운로드할 수 있습니다.</p></main></html>"""
      return web.Response(text=page, content_type="text/html",
                          headers={"Content-Security-Policy": "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'"})

    if name not in SHARE_FILES or name not in files:
      raise web.HTTPNotFound()
    try:
      source = await asyncio.to_thread(self._open_shared_file, row["folder"], segment, name)
    except OSError as exc:
      raise web.HTTPNotFound() from exc
    with source:
      info = os.fstat(source.fileno())
      if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or self._identity(info) != files[name]:
        raise web.HTTPNotFound(text="공유한 원본 파일이 변경되었습니다.")
      response = web.StreamResponse(headers={
        **PRIVATE_HEADERS, "Content-Type": "application/octet-stream",
        "Content-Disposition": f'attachment; filename="{name}"', "Content-Length": str(info.st_size),
      })
      await response.prepare(request)
      if request.method != "HEAD":
        while chunk := await asyncio.to_thread(source.read, MIB):
          await response.write(chunk)
      await response.write_eof()
      return response

  def _write_report(self, session: sqlite3.Row, stamp: str, meta: dict) -> None:
    # A private File Station note for this batch. Only include segments received in this upload.
    with self._connect() as db:
      segments = [r[0] for r in db.execute("SELECT DISTINCT segment FROM receipts WHERE session_hash=? ORDER BY segment",
                                         (session["token_hash"],))]
    if not segments:
      return
    report = {"segments": segments, "branch": session["git_branch"]}
    for key in ("reason", "reasonTags", "reasonSegment", "reasonOffset", "reasonEpoch", "commit"):
      if isinstance(meta.get(key), str):
        report[key] = meta[key][:500]
    directory = self._path("reports", self._storage_directory(session))
    directory.mkdir(parents=True, exist_ok=True)
    with (directory / f"{stamp}.json").open("x", encoding="utf-8") as output:
      json.dump(report, output, ensure_ascii=False, indent=2)

  async def complete(self, request: web.Request) -> web.Response:
    session = await self.authenticate(request, purposes={"dashcam"})
    body = await self._json_body(request, 512 * 1024)
    if not isinstance(body, dict):
      raise web.HTTPBadRequest(text="JSON object is required")
    meta = body.get("meta") or {}
    if not isinstance(meta, dict):
      raise web.HTTPBadRequest(text="invalid upload metadata")
    meta_device = str((meta or {}).get("dongleId") or "").strip()
    if meta_device.lower() in {"", "unknown", "none"}:
      meta_device = ""
    body_device = meta_device or str(body.get("deviceId") or "").strip()
    if body_device and body_device != session["device_id"]:
      raise web.HTTPForbidden(text="completion device mismatch")
    state_root = self.config.db_path.parent.resolve()
    directory = state_root / "manifests" / session["device_id"]
    if state_root not in directory.resolve().parents:
      raise web.HTTPBadRequest(text="invalid manifest path")
    directory.mkdir(parents=True, exist_ok=True)
    stamp = datetime.now(UTC).strftime("%Y%m%dT%H%M%S.%fZ")
    path = directory / f"{stamp}.json"
    safe_body = dict(body) if isinstance(body, dict) else {}
    safe_body["receivedAt"] = datetime.now(UTC).isoformat()
    encoded = json.dumps(safe_body, ensure_ascii=False, indent=2).encode("utf-8")
    reservation_day = await self._reserve(session["device_id"], session["source_ip"], len(encoded), session=session)
    reserved = True
    temp = path.with_suffix(".json.part")
    try:
      with temp.open("xb") as output:
        output.write(encoded)
        output.flush()
        os.fsync(output.fileno())
      os.replace(temp, path)
      await self._finish_reservation(
        session["device_id"], session["source_ip"], reservation_day, len(encoded), len(encoded),
      )
      reserved = False
      if any(meta.get(k) for k in ("reason", "reasonTags", "reasonSegment")):
        self._write_report(session, stamp, meta)
      if body.get("share") is True and isinstance(body.get("results"), list):
        return web.json_response(self._issue_shares(session, body["results"]))
      with self._connect() as connection:
        connection.execute("DELETE FROM receipts WHERE session_hash = ?", (session["token_hash"],))
      return web.json_response({"ok": True})
    finally:
      temp.unlink(missing_ok=True)
      if reserved:
        await self._finish_reservation(
          session["device_id"], session["source_ip"], reservation_day, len(encoded), 0,
        )

  async def tmux_upload(self, request: web.Request) -> web.Response:
    session = await self.authenticate(request, purposes={"tmux"})
    device = session["device_id"]
    if not self._has_disk_space(self.config.max_tmux_bytes):
      raise web.HTTPInsufficientStorage(text="not enough free storage")
    # Keep the legacy branch layout unless it collides with a service directory.
    branch = session["git_branch"]
    parts = ("tmux", "branches", branch) if branch.casefold() in {"archive", "routes", "clips", "reports"} else (branch,)
    destination = self._path(*parts, self._storage_directory(session))
    await self._enter_upload(device)
    destination.mkdir(parents=True, exist_ok=True)
    temp_dir = destination / f".carrot-incoming-{secrets.token_hex(12)}"
    temp_dir.mkdir(parents=True, exist_ok=False)
    total = 0
    metadata: dict[str, str] = {}
    files: list[tuple[str, Path, int]] = []
    reserved = 0
    reservation_created = False
    reservation_day = self._usage_day()
    try:
      reader = await request.multipart()
      async for part in reader:
        if part.filename:
          filename = "tmux.log" if part.name == "files[0]" else "toggle_values.json" if part.name == "files[1]" else ""
          if not filename:
            raise web.HTTPBadRequest(text="unexpected upload file")
          path = temp_dir / filename
          size = 0
          with path.open("xb") as output:
            while chunk := await part.read_chunk(MIB):
              size += len(chunk)
              total += len(chunk)
              if total > self.config.max_tmux_bytes:
                raise web.HTTPRequestEntityTooLarge(max_size=self.config.max_tmux_bytes, actual_size=total)
              output.write(chunk)
          files.append((filename, path, size))
        else:
          value = bytearray()
          while chunk := await part.read_chunk(4096):
            value.extend(chunk)
            total += len(chunk)
            if len(value) > 4096 or total > self.config.max_tmux_bytes:
              raise web.HTTPRequestEntityTooLarge(max_size=self.config.max_tmux_bytes, actual_size=total)
          metadata[str(part.name or "")[:64]] = self._clean_metadata(value.decode("utf-8", errors="replace"))
      if not files or files[0][0] != "tmux.log":
        raise web.HTTPBadRequest(text="tmux.log is required")
      reservation_day = await self._reserve(device, session["source_ip"], total, session=session)
      reserved = total
      reservation_created = True
      stamp = datetime.now(KST).strftime("%Y%m%d-%H%M%S")
      reason = session["tmux_reason"]
      for filename, path, _size in files:
        target_name = (
          f"{reason}-{stamp}-{branch}.txt" if filename == "tmux.log" else f"toggles-{stamp}.json"
        )
        os.replace(path, destination / target_name)
      await self._finish_reservation(device, session["source_ip"], reservation_day, reserved, total)
      reservation_created = False
      return web.json_response({"ok": True, "size": total, "files": len(files)})
    finally:
      if reservation_created:
        await self._finish_reservation(device, session["source_ip"], reservation_day, reserved, 0)
      if temp_dir.exists():
        shutil.rmtree(temp_dir, ignore_errors=True)
      await self._leave_upload(device)

  async def cleanup(self) -> dict[str, int]:
    self.clips.cleanup()
    self._prune_session_issues(time.monotonic())
    # The DSM root already contains historical FTP uploads and source folders.
    # Never scan or delete that tree. Only discard expired session/quota state.
    now = int(datetime.now(UTC).timestamp())
    oldest_usage_day = (datetime.now(UTC) - timedelta(days=2)).strftime("%Y-%m-%d")
    async with self._db_lock:
      with self._connect() as connection:
        connection.execute("DELETE FROM shares WHERE expires_at <= ?", (now,))
        expired = connection.execute("DELETE FROM sessions WHERE expires_at < ?", (now,)).rowcount
        usage = connection.execute("DELETE FROM daily_usage WHERE usage_day < ?", (oldest_usage_day,)).rowcount
    return {"sessions": expired, "usageRows": usage}


UPLOAD_SERVICE_KEY = web.AppKey("upload_service", UploadService)
CLEANUP_TASK_KEY = web.AppKey("cleanup_task", asyncio.Task[None])


async def _cleanup_loop(app: web.Application) -> None:
  service = app[UPLOAD_SERVICE_KEY]
  while True:
    try:
      await service.cleanup()
    except Exception:
      pass
    await asyncio.sleep(6 * 60 * 60)


async def _start_cleanup(app: web.Application) -> None:
  app[CLEANUP_TASK_KEY] = asyncio.create_task(_cleanup_loop(app))


async def _stop_cleanup(app: web.Application) -> None:
  task = app.get(CLEANUP_TASK_KEY)
  if task:
    task.cancel()
    try:
      await task
    except asyncio.CancelledError:
      pass


@web.middleware
async def security_headers(request: web.Request, handler):
  try:
    response = await handler(request)
  except web.HTTPException as exc:
    response = web.json_response({"ok": False, "error": exc.text or exc.reason}, status=exc.status)
    if exc.status == 413 and exc.headers.get("X-Archive-Quota") == "daily":
      response.headers["X-Archive-Quota"] = "daily"
  except Exception:
    logging.exception("unhandled upload request error")
    response = web.json_response({"ok": False, "error": "internal server error"}, status=500)
  if not response.prepared:
    response.headers.update(PRIVATE_HEADERS)
  return response


def create_app(config: Config | None = None, *, start_cleanup: bool = True) -> web.Application:
  service = UploadService(config or Config.from_env())
  app = web.Application(client_max_size=service.config.max_file_bytes + MIB, middlewares=[security_headers])
  app[UPLOAD_SERVICE_KEY] = service
  service.clips.register(app)
  app.router.add_get("/s/{token}", service.shared_segment)
  app.router.add_get("/s/{token}/{filename}", service.shared_segment)
  app.router.add_get("/api/v1/health", service.health)
  app.router.add_post("/api/v1/session", service.create_session)
  app.router.add_put("/api/v1/upload/{device}/{segment}/{filename}", service.upload_file)
  app.router.add_post("/api/v1/complete", service.complete)
  app.router.add_post("/api/v1/tmux/upload", service.tmux_upload)
  if start_cleanup:
    app.on_startup.append(_start_cleanup)
    app.on_cleanup.append(_stop_cleanup)
  return app


def main() -> None:
  web.run_app(
    create_app(),
    host=os.environ.get("CARROT_UPLOAD_HOST", "0.0.0.0"),
    port=_env_int("CARROT_UPLOAD_PORT", 8080, 1),
    access_log_format='%a %t %s %b %Tf',
  )


if __name__ == "__main__":
  main()
