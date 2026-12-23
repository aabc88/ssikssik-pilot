from openpilot.system.ui.lib import wifi_manager
from openpilot.system.ui.lib.wifi_manager import WifiManager


class InlineThread:
  def __init__(self, target, daemon=None):
    self._target = target

  def start(self):
    self._target()


def test_saved_wifi_uses_ipv4_and_ipv6(mocker):
  wm = WifiManager.__new__(WifiManager)
  wm._exit = True
  wm._wifi_device = "/device"
  wm._nm = mocker.MagicMock()
  wm._router_main = mocker.MagicMock()
  wm._set_connecting = mocker.MagicMock()
  wm.forget_connection = mocker.MagicMock()
  mocker.patch.object(wifi_manager.threading, "Thread", InlineThread)
  call = mocker.patch.object(wifi_manager, "new_method_call")

  wm.connect_to_network("phone", "password")

  connection = call.call_args.args[3][0]
  for family in ("ipv4", "ipv6"):
    assert connection[family] == {"method": ("s", "auto"), "dns-priority": ("i", 600)}
