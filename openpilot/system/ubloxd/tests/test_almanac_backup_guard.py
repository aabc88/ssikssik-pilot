import importlib.util
from pathlib import Path
import sys
from types import ModuleType, SimpleNamespace


def _load_pigeond(monkeypatch):
  module_path = Path(__file__).resolve().parents[1] / "pigeond.py"
  stub_logs = []

  class FakeCloudlog:
    def debug(self, msg):
      stub_logs.append(("debug", msg))

    def info(self, msg):
      stub_logs.append(("info", msg))

    def warning(self, msg):
      stub_logs.append(("warning", msg))

    def error(self, msg):
      stub_logs.append(("error", msg))

  def set_mod(name, **attrs):
    mod = ModuleType(name)
    for k, v in attrs.items():
      setattr(mod, k, v)
    monkeypatch.setitem(sys.modules, name, mod)

  set_mod("serial", VTIMESerial=object)
  set_mod("requests", get=lambda *a, **k: None)
  set_mod("openpilot.cereal", messaging=SimpleNamespace())
  set_mod("openpilot.common.time_helpers", system_time_valid=lambda: True)
  set_mod("openpilot.common.params", Params=object)
  set_mod("openpilot.common.swaglog", cloudlog=FakeCloudlog())
  set_mod("openpilot.system.hardware", TICI=True)
  set_mod("openpilot.common.gpio", gpio_init=lambda *a: None, gpio_set=lambda *a: None)
  set_mod(
    "openpilot.system.hardware.tici.pins",
    GPIO=SimpleNamespace(UBLOX_SAFEBOOT_N=0, GNSS_PWR_EN=1, UBLOX_RST_N=2),
  )

  spec = importlib.util.spec_from_file_location("test_pigeond_isolated", module_path)
  module = importlib.util.module_from_spec(spec)
  spec.loader.exec_module(module)
  return module, stub_logs


def test_almanac_backup_guard_pauses_after_two_consecutive_nacks(monkeypatch):
  pigeond, _ = _load_pigeond(monkeypatch)
  guard = pigeond.AlmanacBackupGuard()

  assert guard.should_attempt() is True
  # Single NACK + timeout continues retrying; ACK resets the counter.
  assert guard.observe(False) is False
  assert guard.should_attempt() is True
  assert guard.observe(None) is False
  assert guard.should_attempt() is True
  assert guard.observe(True) is False
  assert guard.should_attempt() is True

  # Two consecutive explicit NACKs transition to disabled once.
  assert guard.observe(False) is False
  assert guard.should_attempt() is True
  assert guard.observe(False) is True
  assert guard.should_attempt() is False
  assert guard.observe(False) is False

  # Re-init resets the guard.
  guard.reset()
  assert guard.should_attempt() is True


def test_save_almanac_returns_ack_nack_and_timeout_outcomes(monkeypatch):
  pigeond, logs = _load_pigeond(monkeypatch)

  class FakePigeon:
    def __init__(self, result):
      self.sent = []
      self.result = result

    def send(self, dat: bytes) -> None:
      self.sent.append(dat)

    def wait_for_ack(self, ack=None, nack=None, timeout=0.5):
      assert ack == pigeond.UBLOX_SOS_ACK
      assert nack == pigeond.UBLOX_SOS_NACK
      if self.result == "timeout":
        raise TimeoutError("timeout")
      return self.result

  ack_pigeon = FakePigeon(True)
  assert pigeond.save_almanac(ack_pigeon) is True
  assert ack_pigeon.sent == [b"\xB5\x62\x09\x14\x04\x00\x00\x00\x00\x00\x21\xEC"]
  assert ("info", "Done storing almanac") in logs

  nack_pigeon = FakePigeon(False)
  assert pigeond.save_almanac(nack_pigeon) is False
  assert ("error", "Error storing almanac") in logs

  timeout_pigeon = FakePigeon("timeout")
  assert pigeond.save_almanac(timeout_pigeon) is None


def test_wait_for_ack_silences_duplicate_sos_nack_but_logs_config_nack(monkeypatch):
  pigeond, logs = _load_pigeond(monkeypatch)
  pigeon = pigeond.TTYPigeon.__new__(pigeond.TTYPigeon)

  pigeon.receive = lambda: pigeond.UBLOX_SOS_NACK
  assert pigeon.wait_for_ack(ack=pigeond.UBLOX_SOS_ACK, nack=pigeond.UBLOX_SOS_NACK, timeout=0.1) is False
  assert ("error", "Received NACK from ublox") not in logs

  pigeon.receive = lambda: pigeond.UBLOX_NACK
  assert pigeon.wait_for_ack(ack=pigeond.UBLOX_ACK, nack=pigeond.UBLOX_NACK, timeout=0.1) is False
  assert ("error", "Received NACK from ublox") in logs


def test_init_pigeon_logs_missing_almanac_backup_at_info(monkeypatch):
  pigeond, logs = _load_pigeond(monkeypatch)
  monkeypatch.setattr(pigeond, "system_time_valid", lambda: False)
  monkeypatch.setattr(pigeond, "Params", lambda: SimpleNamespace(get=lambda key: None))

  class FakePigeon:
    def send(self, dat: bytes) -> None:
      pass

    def send_with_ack(self, dat: bytes, ack=None, nack=None) -> None:
      pass

    def wait_for_backup_restore_status(self, timeout: float = 1.) -> int:
      return 3

  assert pigeond.init_pigeon(FakePigeon()) is True
  assert ("info", "no almanac backup found") in logs
  assert ("warning", "no almanac backup found") not in logs
