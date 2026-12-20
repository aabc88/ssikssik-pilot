"""Schedule one low-priority Rust build per checkout, only while parked."""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys

EXIT_LOCK_BUSY = 75
EXIT_TRANSIENT = 69
EXIT_DETERMINISTIC = 65
FAILED_STATE = Path("rust/.pull/failed.json")


class RustUpdate:
  def __init__(self, repo: Path, params=None):
    self.repo = repo
    self.params = params
    self.job: subprocess.Popen | None = None
    self.target: str | None = None
    self.done: str | None = None
    self.failed: str | None = None
    self.failed_code: int | None = None
    self._failed_mode: str | None = None
    self._failed_stamp: dict[str, list[int]] | None = None
    self._failed_persisted = False
    self._loaded_failed: tuple[str, str] | None = None
    self.since = 0.
    self.retry = 0.

  @property
  def _failed_path(self) -> Path:
    return self.repo / FAILED_STATE

  def _safe_failed_path(self) -> bool:
    rust_dir = self.repo / "rust"
    pull_dir = self._failed_path.parent
    return self.repo.is_dir() and not any(p.is_symlink() for p in (self.repo, rust_dir, pull_dir, self._failed_path))

  def _install_stamp(self) -> dict[str, list[int]]:
    bin_dir = self.repo / "rust/bin"
    if not bin_dir.is_dir() or bin_dir.is_symlink():
      return {}
    candidates = [bin_dir / "ssikssik-services.sha256", bin_dir / "estimators/openpilot-ubloxd"]
    try:
      for entry in sorted(bin_dir.iterdir()):
        if entry.is_dir() and not entry.is_symlink():
          candidates.append(entry / "ssikssik-services.sha256")
    except OSError:
      return {}
    stamp: dict[str, list[int]] = {}
    for path in candidates:
      try:
        st = path.lstat()
      except OSError:
        continue
      stamp[str(path.relative_to(self.repo))] = [st.st_ino, st.st_size, st.st_mtime_ns]
    return stamp

  def _clear_failed(self, *, remove_file: bool = False) -> None:
    self.failed = None
    self.failed_code = None
    self._failed_mode = None
    self._failed_stamp = None
    self._failed_persisted = False
    self._loaded_failed = None
    if remove_file:
      self._unlink_failed()

  def _unlink_failed(self) -> None:
    try:
      if self._safe_failed_path():
        self._failed_path.unlink(missing_ok=True)
    except OSError:
      pass

  def _record_failure(self, head: str | None, mode: str, code: int) -> None:
    if not head:
      return
    stamp = self._install_stamp()
    self.failed = head
    self.failed_code = code
    self._failed_mode = mode
    self._failed_stamp = stamp
    self._failed_persisted = False
    self._loaded_failed = (head, mode)
    record = {"head": head, "mode": mode, "code": code, "stamp": stamp}
    try:
      if self._safe_failed_path():
        self._failed_path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self._failed_path.with_suffix(".tmp")
        if not tmp.is_symlink():
          tmp.unlink(missing_ok=True)
          with tmp.open("x") as f:
            json.dump(record, f, sort_keys=True)
            f.flush()
            os.fsync(f.fileno())
          tmp.replace(self._failed_path)
          self._failed_persisted = True
    except OSError:
      pass
    print(f"Rust update paused for {head[:10]} (exit {code}); waiting for checkout change or manual refresh", flush=True)

  def _is_failed(self, head: str, mode: str) -> bool:
    if self.failed == head and self._failed_mode == mode:
      if self._failed_stamp != self._install_stamp():
        self._clear_failed()
        return False
      if self._failed_persisted:
        try:
          if not self._safe_failed_path() or not self._failed_path.is_file():
            self._clear_failed()
            return False
        except OSError:
          return True
      return True
    if self._loaded_failed == (head, mode):
      return False
    self._loaded_failed = (head, mode)
    try:
      if not self._safe_failed_path() or not self._failed_path.is_file():
        return False
      data = json.loads(self._failed_path.read_text())
    except (OSError, ValueError):
      return False
    code = data.get("code") if isinstance(data, dict) else None
    stamp = self._install_stamp()
    if (isinstance(data, dict) and data.get("head") == head and data.get("mode") == mode
        and isinstance(code, int) and not isinstance(code, bool) and code > 0
        and isinstance(data.get("stamp"), dict) and data.get("stamp") == stamp):
      self.failed = head
      self.failed_code = code
      self._failed_mode = mode
      self._failed_stamp = stamp
      self._failed_persisted = True
      print(f"Rust update still paused for {head[:10]} (prior exit {code}); waiting for checkout change or manual refresh", flush=True)
      return True
    return False

  def refresh(self) -> None:
    """Clear recorded deterministic failure state so the current checkout can be retried."""
    self._clear_failed(remove_file=True)
    self.retry = 0.

  def stop(self):
    if self.job is not None and self.job.poll() is None:
      try:
        os.killpg(self.job.pid, signal.SIGKILL)
      except ProcessLookupError:
        pass
      try:
        self.job.wait(timeout=2)
      except subprocess.TimeoutExpired:
        pass
    self.job = None

  def _updates_disabled(self) -> bool:
    if self.params is not None:
      return bool(self.params.get_bool("DisableUpdates"))
    params_root = Path(os.getenv("PARAMS_ROOT", "/data/params"))
    flag = params_root / "d" / "DisableUpdates"
    try:
      if any(p.is_symlink() for p in (params_root, params_root / "d", flag)) or not flag.is_file():
        return False
      return flag.read_bytes().strip() == b"1"
    except OSError:
      return False

  def update(self, sm, head: str | None, now: float):
    mode = os.getenv("SSIKSSIK_RUST", "")
    if not mode or (self.job is None and self.done == head == self.target and head is not None):
      return
    if self._updates_disabled():
      self.stop()
      self.target = None
      self.since = now
      return
    now_ns = int(now * 1_000_000_000)
    parked = (head and all(sm.valid[k] and 0 <= now_ns - sm.logMonoTime[k] < 2_000_000_000 for k in ("deviceState", "pandaStates"))
              and not sm["deviceState"].started and str(sm["deviceState"].thermalStatus) == "green"
              and len(sm["pandaStates"]) > 0 and all(not (p.ignitionLine or p.ignitionCan or p.controlsAllowed)
                                                    and str(p.pandaType) != "unknown" for p in sm["pandaStates"]))
    if self.job is not None and (result := self.job.poll()) is not None:
      self.job = None
      if result == 0:
        self.done = self.target
        self._clear_failed(remove_file=True)
      elif result == EXIT_LOCK_BUSY:
        self.retry = now + 30
      elif result == EXIT_TRANSIENT or result < 0:
        self.retry = now + 1800
      else:
        self._record_failure(self.target, mode, result)
    if not parked or head != self.target:
      self.stop()
      if head and self.target and head != self.target:
        self.retry = 0.
        if self.failed and self.failed != head:
          self._clear_failed()
      self.target = head if parked else None
      self.since = now
      return
    if self.job is not None or head == self.done or now < max(self.retry, self.since + 10) or self._is_failed(head, mode):
      return
    try:
      self.job = subprocess.Popen([sys.executable, "-B", "-m", "rust.tools.ssikssik_update", "prepare", head],
                                  cwd=self.repo, stdin=subprocess.DEVNULL, start_new_session=True)
      # A new prepare may discard the previous pending tree before it is
      # interrupted. Recheck that checkout if it is selected again.
      self.done = None
      self._clear_failed(remove_file=True)
    except OSError as e:
      print(f"Rust update deferred: {e}", flush=True)
      self.retry = now + 60
