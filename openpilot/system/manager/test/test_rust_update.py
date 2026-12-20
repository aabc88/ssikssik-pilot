import os
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from openpilot.system.manager.rust_update import RustUpdate


def _parked_messages(t: float):
  state = SimpleNamespace(started=False, thermalStatus="green")
  panda = SimpleNamespace(ignitionLine=False, ignitionCan=False, controlsAllowed=False, pandaType="tres")

  class Messages(dict):
    valid = {"deviceState": True, "pandaStates": True}
    logMonoTime = {"deviceState": int(t * 1_000_000_000), "pandaStates": int(t * 1_000_000_000)}

  return Messages(deviceState=state, pandaStates=[panda])


class TestRustUpdateDisableUpdates(unittest.TestCase):
  def test_disable_updates_param_object_blocks_spawn_and_stops_running_job(self):
    disabled = {"value": True}
    params = SimpleNamespace(get_bool=lambda key: disabled["value"] if key == "DisableUpdates" else False)
    with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {"SSIKSSIK_RUST": "estimators"}):
      scheduler = RustUpdate(Path(tmp), params=params)
      with patch("subprocess.Popen") as spawn, patch("os.killpg") as kill:
        spawn.return_value.poll.return_value = None
        scheduler.update(_parked_messages(0), "a", 0)
        scheduler.update(_parked_messages(11), "a", 11)
        spawn.assert_not_called()

        disabled["value"] = False
        scheduler.update(_parked_messages(12), "a", 12)
        scheduler.update(_parked_messages(22), "a", 22)
        spawn.assert_called_once()

        disabled["value"] = True
        scheduler.update(_parked_messages(23), "a", 23)
        kill.assert_called_once()
        self.assertIsNone(scheduler.job)
        self.assertIsNone(scheduler.target)

  def test_disable_updates_file_respects_params_root_and_ignores_symlink(self):
    with tempfile.TemporaryDirectory() as tmp:
      root = Path(tmp)
      params_dir = root / "params" / "d"
      params_dir.mkdir(parents=True)
      flag = params_dir / "DisableUpdates"
      flag.write_bytes(b"1")
      with patch.dict(os.environ, {"SSIKSSIK_RUST": "estimators", "PARAMS_ROOT": str(root / "params")}):
        scheduler = RustUpdate(root / "repo")
        with patch("subprocess.Popen") as spawn:
          scheduler.update(_parked_messages(0), "a", 0)
          scheduler.update(_parked_messages(15), "a", 15)
          spawn.assert_not_called()

        # Replace flag with a symlink to "1": symlinked param files must be ignored.
        target = root / "outside"
        target.write_bytes(b"1")
        flag.unlink()
        flag.symlink_to(target)
        self.assertFalse(scheduler._updates_disabled())


if __name__ == "__main__":
  unittest.main()
