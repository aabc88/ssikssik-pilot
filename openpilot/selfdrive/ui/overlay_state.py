"""One shared, cheap invalidation snapshot for both onroad display layers."""
from openpilot.system.ui.lib.application import gui_app
from openpilot.selfdrive.ssikssik.signal_display import signal_display_status


class OverlayState:
  def __init__(self, *, include_hud: bool = True):
    self.key = None
    self.model_key = None
    self.enabled = False
    self.urgent = False
    self._include_hud = include_hud

  def update(self, ui, camera, stream, mode, *, include_hud: bool | None = None):
    sm = ui.sm
    cs, ss, lp = sm['carState'], sm['selfdriveState'], sm['longitudinalPlan']
    # Warnings, BSD and touch processing never wait for a layer's next turn.
    self.enabled = ui.started
    self.urgent = (ss.alertSize.raw != 0 or ss.alertHudVisual.raw != 0 or cs.leftBlindspot or cs.rightBlindspot or
                   sm['modelV2'].meta.laneChangeState.raw != 0 or bool(gui_app.mouse_events))
    show_radar_info = getattr(ui, 'show_radar_info', 0)
    # Only include discrete transitions that require an immediate out-of-turn
    # OverlayLayer repaint; 20 Hz modelV2/radarState ticks and continuous vEgo
    # zoom updates refresh on the layer's normal alternating turn.
    self.model_key = (
      ui.started_frame, ui.status, getattr(ui, 'lat_active', False),
      show_radar_info, bool(getattr(ui, 'is_metric', True)) if show_radar_info > 0 else False,
      stream, ss.experimentalMode, lp.allowThrottle,
      sm.recv_frame['liveCalibration'], sm.recv_frame.get('carParams', 0),
      sm.valid['modelV2'], sm.alive['modelV2'],
      sm.valid['radarState'], sm.alive['radarState'],
    )
    use_hud = self._include_hud if include_hud is None else include_hud
    if not use_hud:
      self.key = self.model_key
      return
    cm, radar = sm['carrotMan'], sm['radarState']
    self.key = (
      ui.started_frame, ui.status, camera, camera.is_connected(), stream, mode,
      ss.enabled, ss.experimentalMode, cs.vCruiseCluster, cs.gearShifter.raw,
      cs.brakePressed, cs.gasPressed, cs.brakeHoldActive, cs.softHoldActive, cs.carrotCruise,
      cs.parallaxAutoState, sm.valid['carControl'] and sm.alive['carControl'] and sm['carControl'].actuators.parallaxActive,
      lp.xState, lp.trafficState, lp.allowThrottle, cm.trafficState,
      getattr(lp, 'signalDetectionSuspended', False),
      getattr(lp, 'signalObservationColor', 0), getattr(lp, 'signalAssistAction', 0),
      signal_display_status(),
      radar.leadOne.status, radar.leadOne.radarTrackId, radar.leadTwo.status,
      sm.recv_frame['liveCalibration'],
      sm.valid['modelV2'], sm.alive['modelV2'], sm.valid['carState'], sm.alive['carState'],
      sm.valid['radarState'], sm.alive['radarState'], sm.valid['longitudinalPlan'], sm.alive['longitudinalPlan'],
      sm.valid['carrotMan'], sm.alive['carrotMan'],
      ui.usbgpu_active, ui.usbgpu_loading, ui.usbgpu_startup_failed,
      getattr(ui, 'usbgpu_recovery_badge', None),
      getattr(ui, 'comma_temperature_badge', None),
    )
