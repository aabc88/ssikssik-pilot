import time

from openpilot.system.ui.widgets.scroller import NavScroller
from openpilot.selfdrive.ui.mici.widgets.button import BigButton, BigToggle, GreyBigButton
from openpilot.system.ui.lib.application import gui_app
from openpilot.selfdrive.ui.ui_state import ui_state
from openpilot import jetlink_park
from openpilot.jetlink_adapter import USB_KEY


def editable():
  return ui_state.is_offroad() or jetlink_park.in_park()


class JetlinkModelPage(NavScroller):
  def __init__(self, settings, group: str | None = None):
    super().__init__()
    from jetlink.spec import NAV_SHAS
    from openpilot.jetlink_models import base_sha, lookup, model_groups, selected_sha
    groups = model_groups()
    self._settings = settings
    current = selected_sha(ui_state.params)
    base_current = base_sha(current)
    buttons = []
    if group is None:
      for title, models in groups.items():
        detail = lookup(current)[0] if base_current in models else f"{len(models)} models"
        button = BigButton(title, detail)
        button.set_click_callback(lambda key=title: gui_app.push_widget(JetlinkModelPage(settings, key)))
        buttons.append(button)
    else:
      for sha, (name, size, _) in groups.get(group, {}).items():
        detail = "선택됨" if sha == base_current else f"{size // 1_000_000} MB"
        if sha in NAV_SHAS:
          detail = f"NOO 지원\n{detail} · N16 서버"
        else:
          detail = f"NOO 미지원\n{detail}"
          if group in ("Archive", "Exports"):
            detail += " · 시험"
        button = BigButton(name, detail, scroll=True)
        button.set_click_callback(lambda key=sha: self._select(key))
        buttons.append(button)
    for button in buttons:
      button.set_enabled(editable)
    self._scroller.add_widgets(buttons)

  def _select(self, sha):
    from openpilot.jetlink_models import choose_model
    if editable() and choose_model(ui_state.params, sha):
      gui_app.pop_widgets_to(self._settings)


class JetlinkWifiPage(NavScroller):
  def __init__(self):
    super().__init__()
    from openpilot.jetlink_adapter import adapter
    from openpilot.jetlink_wifi import retry, select, state

    params = adapter()
    config, status = state(params)
    peer = status.get("peer") if config.get("pair") and status.get("state") == "confirm" else None
    if not isinstance(peer, str) or len(peer) != 64:
      peer = None

    def change(choice):
      if editable() and config == state(params)[0] and select(params, choice):
        self.dismiss()

    if config.get("peer"):
      action = BigButton("Sync now", "current Wi-Fi")
      def sync_now():
        if editable() and retry(params, config):
          self.dismiss()
      action.set_click_callback(sync_now)
    elif peer:
      action = BigButton("Trust Jetson", peer[:12])
      action.set_click_callback(lambda: change(peer))
    else:
      action = BigButton("Find Jetson", "USB only")
      action.set_click_callback(lambda: change(None))

    items = [GreyBigButton("", "Share current Wi-Fi\npassword over USB\nwhile parked."), action]
    if config:
      disable = BigButton("Stop sharing", "keeps saved Wi-Fi")
      disable.set_click_callback(lambda: change(""))
      items.append(disable)
    for item in items[1:]:
      item.set_enabled(editable)
    self._scroller.add_widgets(items)


class JetlinkSettingsLayout(NavScroller):
  def __init__(self):
    super().__init__()
    self._jetlink_refresh = 0.
    def toggle(enabled):
      if editable():
        ui_state.params.put_bool(USB_KEY, enabled)
        if enabled:
          jetlink_park.request()
      self._jetlink_refresh = 0.
    self._jetlink = BigToggle("Jetlink USB", toggle_callback=toggle)
    self._jetlink_model = BigButton("Jetlink 모델")
    self._jetlink_model.set_click_callback(lambda: gui_app.push_widget(JetlinkModelPage(self)))
    self._jetlink_wifi = BigButton("Jetson Wi-Fi")
    self._jetlink_wifi.set_click_callback(lambda: gui_app.push_widget(JetlinkWifiPage()))
    buttons = [self._jetlink, self._jetlink_model, self._jetlink_wifi]
    for button in buttons:
      button.set_enabled(editable)
    self._scroller.add_widgets(buttons)

  def _update_state(self):
    super()._update_state()
    if time.monotonic() >= self._jetlink_refresh:
      self._jetlink_refresh = time.monotonic() + 1.
      value = ""
      enabled = ui_state.params.get_bool(USB_KEY)
      self._jetlink_model.set_visible(enabled)
      self._jetlink_wifi.set_visible(enabled)
      if enabled:
        from openpilot.jetlink_wifi import LABELS, state
        config, status = state(ui_state.params)
        default = "paired" if config.get("peer") else "finding Jetson"
        label = LABELS.get(status.get("state"), default) if config else "off"
        if label != self._jetlink_wifi.get_value():
          self._jetlink_wifi.set_value(label)
        from openpilot.jetlink_models import lookup, selected_sha
        name = lookup(selected_sha(ui_state.params))[0]
        if name != self._jetlink_model.get_value():
          self._jetlink_model.set_value(name)
        from openpilot.jetlink_adapter import status_label
        value = status_label(editable())
      if value != self._jetlink.get_value():
        self._jetlink.set_value(value)
      self._jetlink.set_checked(enabled)

  def show_event(self):
    super().show_event()
    self._jetlink_refresh = 0.
