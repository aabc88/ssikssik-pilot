from __future__ import annotations

import asyncio
import json
import os
import time
import urllib.parse
from collections.abc import Callable, Mapping, Sequence
from contextlib import ExitStack
from typing import Any

ClientSession: Any = None
ClientTimeout: Any = None


def _aiohttp_client() -> tuple[Any, Any]:
  session_cls = ClientSession
  timeout_cls = ClientTimeout
  if session_cls is None or timeout_cls is None:
    from aiohttp import ClientSession as _ClientSession, ClientTimeout as _ClientTimeout
    if session_cls is None:
      session_cls = _ClientSession
    if timeout_cls is None:
      timeout_cls = _ClientTimeout
  return session_cls, timeout_cls


DEFAULT_WEB_UPLOAD_URL = "https://logs.ssikssik.synology.me"


def normalize_base_url(value: Any, default: str = "") -> str:
  url = str(value or "").strip().rstrip("/")
  if not url:
    url = str(default or "").strip().rstrip("/")
  if url and not url.startswith(("http://", "https://")):
    raise ValueError("web upload URL must start with http:// or https://")
  return url


def api_url(base_url: str, *parts: str) -> str:
  base_url = normalize_base_url(base_url)
  if not base_url:
    raise ValueError("web upload URL is not configured")
  quoted = "/".join(urllib.parse.quote(str(part), safe="") for part in parts)
  return f"{base_url}/api/v1/{quoted}"


def tmux_upload_payload(params: Any, reason: str) -> dict[str, str]:
  payload = {"tmux_why": reason}
  for field, key in (("car_name", "CarName"), ("git_branch", "GitBranch"), ("github_id", "GithubUsername"),
                     ("git_remote", "GitRemote"), ("git_commit", "GitCommit"), ("git_commit_date", "GitCommitDate"),
                     ("dongle_id", "DongleId"), ("device_serial", "HardwareSerial")):
    try:
      value = params.get(key) or ""
    except (KeyError, OSError):
      value = ""
    payload[field] = value.decode("utf-8", errors="replace") if isinstance(value, bytes) else str(value)
  return payload


def tmux_upload_accepted(response: Any) -> bool:
  if response is None or not 200 <= response.status_code < 300:
    return False
  try:
    receipt = response.json()
  except ValueError:
    return False
  return isinstance(receipt, dict) and receipt.get("ok") is True


def tmux_web_target(session_token: str) -> tuple[str, dict[str, str]]:
  if not session_token:
    raise ValueError("NAS upload session is required")
  return api_url(DEFAULT_WEB_UPLOAD_URL, "tmux", "upload"), {"Authorization": f"Bearer {session_token}"}


def upload_device_id(metadata: Mapping[str, Any]) -> str:
  for key in ("dongleId", "dongle_id", "deviceId", "device_id", "serial", "device_serial"):
    value = str(metadata.get(key) or "").strip()
    if value and value.lower() not in {"unknown", "none"}:
      return value
  return "unknown"


def _session_payload(metadata: Mapping[str, Any], purpose: str, base_url: str) -> dict[str, str]:
  payload = {str(key): str(value or "")[:160] for key, value in metadata.items()}
  payload["deviceId"] = upload_device_id(metadata)
  payload["purpose"] = purpose
  payload.pop("archiveTag", None)
  if base_url == DEFAULT_WEB_UPLOAD_URL:
    try:
      from tools.ssikssik_private_archive.settings import session_tag  # noqa: TID251
    except ImportError:
      return payload
    if tag := session_tag():
      payload["archiveTag"] = tag
  return payload


def _session_token(body: Any) -> str:
  token = body.get("token") if isinstance(body, Mapping) else None
  if not isinstance(token, str) or not token.strip():
    raise RuntimeError("upload server did not issue a session")
  return token.strip()


async def create_web_upload_session(
  base_url: str,
  metadata: Mapping[str, Any],
  purpose: str = "dashcam",
) -> str:
  session_cls, timeout_cls = _aiohttp_client()
  timeout = timeout_cls(total=12)
  async with session_cls(timeout=timeout) as session:
    async with session.post(api_url(base_url, "session"), json=_session_payload(metadata, purpose, base_url), allow_redirects=False) as resp:
      text = await resp.text()
      try:
        body = json.loads(text)
      except Exception:
        body = None
      if not 200 <= resp.status < 300 or not (body or {}).get("ok"):
        error = str((body or {}).get("error") or text or "")[:300]
        raise RuntimeError(f"upload session HTTP {resp.status}: {error}")
      return _session_token(body)


def create_web_upload_session_sync(
  base_url: str,
  metadata: Mapping[str, Any],
  post: Callable[..., Any],
  purpose: str = "tmux",
) -> str:
  response = post(
    api_url(base_url, "session"),
    json=_session_payload(metadata, purpose, base_url),
    allow_redirects=False,
    timeout=12,
  )
  try:
    body = response.json()
  except Exception:
    body = None
  status = int(getattr(response, "status_code", 0) or 0)
  if not 200 <= status < 300 or not isinstance(body, Mapping) or body.get("ok") is not True:
    raise RuntimeError(f"upload session HTTP {status}: invalid session response")
  return _session_token(body)


def post_tmux_web(
  url: str,
  headers: Mapping[str, str],
  payload: Mapping[str, Any],
  tmux_path: str,
  settings_path: str | None = None,
  post: Callable[..., Any] | None = None,
):
  if post is None:
    raise ValueError("web POST function is required")
  with ExitStack() as stack:
    tmux_file = stack.enter_context(open(tmux_path, "rb"))
    files = [("files[0]", ("tmux.log", tmux_file, "text/plain"))]
    if settings_path and os.path.isfile(settings_path):
      settings_file = stack.enter_context(open(settings_path, "rb"))
      files.append(("files[1]", ("toggle_values.json", settings_file, "application/json")))
    return post(
      url,
      headers=dict(headers),
      data=dict(payload),
      files=files,
      allow_redirects=False,
      timeout=30,
    )


async def check_web_upload_health(base_url: str, token: str) -> dict[str, Any]:
  started = time.monotonic()

  def elapsed_ms() -> int:
    return int((time.monotonic() - started) * 1000)

  try:
    session_cls, timeout_cls = _aiohttp_client()
    timeout = timeout_cls(total=12)
    async with session_cls(timeout=timeout) as session:
      headers = {"Authorization": f"Bearer {token}"} if token else {}
      async with session.get(
        api_url(base_url, "health"),
        headers=headers,
        allow_redirects=False,
      ) as resp:
        text = await resp.text()
        if resp.status == 200 and json.loads(text).get("ok") is True:
          return {"ok": True, "status": resp.status, "elapsed_ms": elapsed_ms()}
        return {"ok": False, "status": resp.status, "error": text[:300], "elapsed_ms": elapsed_ms()}
  except Exception as e:
    return {"ok": False, "error": str(e), "elapsed_ms": elapsed_ms()}


async def upload_folder_to_web(
  local_folder: str,
  directory: str,
  remote_path: str,
  base_url: str,
  token: str,
  should_cancel: Callable[[], bool] | None = None,
  filenames: Sequence[str] | None = None,
  on_progress: Callable[[str, int, int, int], None] | None = None,
) -> bool:
  def check_cancel() -> None:
    if should_cancel and should_cancel():
      raise RuntimeError("upload canceled")

  check_cancel()
  if filenames is None:
    try:
      entries = sorted(entry.name for entry in os.scandir(local_folder) if entry.is_file(follow_symlinks=False))
    except OSError as e:
      raise RuntimeError(f"cannot read segment folder: {e}") from e
  else:
    entries = []
    seen: set[str] = set()
    for raw_name in filenames:
      filename = str(raw_name or "")
      if not filename or filename in (".", "..") or "/" in filename or "\\" in filename:
        raise RuntimeError("invalid upload filename")
      if filename in seen:
        continue
      local_path = os.path.join(local_folder, filename)
      if not await asyncio.to_thread(os.path.isfile, local_path):
        raise RuntimeError(f"upload file not found: {filename}")
      seen.add(filename)
      entries.append(filename)
  if not token:
    raise RuntimeError("upload session is not configured")

  headers = {"Authorization": f"Bearer {token}", "Content-Type": "application/octet-stream"}
  session_cls, timeout_cls = _aiohttp_client()
  timeout = timeout_cls(total=None, connect=20, sock_read=180)
  async with session_cls(timeout=timeout, headers=headers) as session:
    for filename in entries:
      local_path = os.path.join(local_folder, filename)
      url = api_url(base_url, "upload", directory, remote_path, filename)
      file_size = await asyncio.to_thread(os.path.getsize, local_path)
      sent = 0

      async def send_file(
        path: str = local_path,
        upload_name: str = filename,
        upload_size: int = file_size,
      ):
        nonlocal sent
        sent = 0
        if on_progress:
          on_progress(upload_name, sent, upload_size, 0)
        check_cancel()
        with await asyncio.to_thread(open, path, "rb") as f:
          while True:
            check_cancel()
            chunk = await asyncio.to_thread(f.read, 1024 * 1024)
            if not chunk:
              break
            sent += len(chunk)
            if on_progress:
              on_progress(upload_name, sent, upload_size, len(chunk))
            yield chunk

      last_error: Exception | None = None
      for _attempt in range(2):
        check_cancel()
        try:
          async with session.put(url, data=send_file(), allow_redirects=False, headers={"X-File-Size": str(file_size)}) as resp:
            text = await resp.text()
            try:
              body = json.loads(text)
            except Exception:
              body = None
            if not 200 <= resp.status < 300 or not (body or {}).get("ok"):
              error = str((body or {}).get("error") or text or "")[:200]
              raise RuntimeError(f"HTTP {resp.status}: {error}")
            raw_size = (body or {}).get("size")
            remote_size = int(raw_size) if raw_size is not None else -1
            if remote_size != sent:
              raise RuntimeError(f"size mismatch for {filename}: sent {sent}, remote {remote_size}")
          last_error = None
          break
        except Exception as e:
          check_cancel()
          last_error = e
      if last_error is not None:
        raise RuntimeError(f"{filename}: {last_error}") from last_error
      check_cancel()
  return True


async def send_web_upload_complete(base_url: str, token: str, payload: dict[str, Any]) -> dict[str, Any]:
  if not token:
    return {"ok": False, "error": "upload session is not configured"}
  try:
    session_cls, timeout_cls = _aiohttp_client()
    timeout = timeout_cls(total=12)
    async with session_cls(timeout=timeout) as session:
      async with session.post(
        api_url(base_url, "complete"),
        json=payload,
        allow_redirects=False,
        headers={"Authorization": f"Bearer {token}"},
      ) as resp:
        text = await resp.text()
        if 200 <= resp.status < 300:
          body = json.loads(text)
          if not isinstance(body, dict) or body.get("ok") is not True:
            return {"ok": False, "status": resp.status, "error": "invalid upload completion"}
          result = {"ok": True, "status": resp.status}
          if payload.get("share") and isinstance(body.get("shares"), dict):
            result.update(shares=body["shares"], expiresAt=body.get("expiresAt"))
          return result
        return {"ok": False, "status": resp.status, "error": text[:300]}
  except Exception as e:
    return {"ok": False, "error": str(e)}
