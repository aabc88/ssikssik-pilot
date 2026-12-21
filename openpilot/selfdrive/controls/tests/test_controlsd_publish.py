import ast
from pathlib import Path
from types import SimpleNamespace as NS

import pytest

from openpilot.cereal import car, log
from openpilot.common.constants import CV
from openpilot.common.realtime import DT_CTRL
from openpilot.selfdrive.ssikssik.ssikssik_man_input import get_ssikssik_man
from openpilot.selfdrive.monitoring.dm_alerts import driver_monitoring_hud_alert
from opendbc.car.hyundai.stop_object import signal_stop_object_requested
from opendbc.car.hyundai.values import HyundaiFlags


class Messages(dict):
  def __init__(self):
    super().__init__({
      'carState': car.CarState.new_message(canValid=True, gearShifter='drive'),
      'carOutput': car.CarOutput.new_message(),
      'longitudinalPlan': log.LongitudinalPlan.new_message(shouldStop=True, xState=3),
      'radarState': log.RadarState.new_message(),
      'carrotMan': new_message('carrotMan').carrotMan,
      'selfdriveState': log.SelfdriveState.new_message(active=True),
      'modelV2': log.ModelDataV2.new_message(),
      'driverMonitoringState': log.DriverMonitoringState.new_message(),
      'driverAssistance': new_message('driverAssistance').driverAssistance,
    })
    self.frame = 100
    self.recv_frame = dict.fromkeys(self, self.frame)
    self.logMonoTime = dict.fromkeys(self, 0)
    self.valid = dict.fromkeys(self, True)
    self.seen = dict.fromkeys(self, False)

  def all_checks(self, services):
    return all(self.valid[service] for service in services)


def new_message(service):
  message = log.Event.new_message()
  message.init(service)
  return message


def publish_fixture_with_cc(brand='hyundai', flags=0, *, enabled=False, long_active=False, lat_active=False):
  # Execute the entire production method with real cereal messages. Only live
  # IPC, settings and the physical blinker reader are replaced.
  path = Path(__file__).parents[1] / 'controlsd.py'
  tree = ast.parse(path.read_text(encoding='utf-8'))
  controls = next(node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == 'Controls')
  publish = next(node for node in controls.body if isinstance(node, ast.FunctionDef) and node.name == 'publish')
  namespace = {
    'car': car, 'log': log, 'CV': CV, 'DT_CTRL': DT_CTRL,
    'State': log.SelfdriveState.OpenpilotState,
    'get_ssikssik_man': get_ssikssik_man,
    'driver_monitoring_hud_alert': driver_monitoring_hud_alert,
    'signal_stop_object_requested': signal_stop_object_requested,
    'messaging': NS(new_message=new_message),
  }
  exec(compile(ast.Module(body=[publish], type_ignores=[]), str(path), 'exec'), namespace)
  cp = car.CarParams.new_message(brand=brand, flags=flags, openpilotLongitudinalControl=True)
  cp.lateralTuning.init('pid')
  sent = {}
  control = NS(CP=cp, sm=Messages(), curvature=0.0, desired_curvature=0.0, calibrated_pose=None,
               desired_curvature_target=0.0, force_decel=lambda: False,
               physical_blinker_hold=NS(read=lambda valid: 0), is_vw_meb=False,
               steer_limited_by_safety=False, parallax_lat_active=False, px_steering=NS(active=False),
               params=NS(get_int=lambda key: 0), clamp_steer_corrector=NS(alert_active=False),
               lat_hud_state=lambda lat_active, lac_log: 0,  # joongyu01: Controls.lat_hud_state is outside the compiled publish()
               LoC=NS(long_control_state='off', pid=NS(p=0.0, i=0.0, f=0.0)),
               pm=NS(send=lambda service, message: sent.update({service: message})))
  cc = car.CarControl.new_message(enabled=enabled, longActive=long_active, latActive=lat_active)
  lac_log = log.ControlsState.LateralPIDState.new_message()
  return control, cc, sent, lambda: namespace['publish'](control, cc, lac_log)


def publish_fixture(brand, flags, enabled):
  control, _, sent, publish = publish_fixture_with_cc(
    brand, flags, enabled=enabled, long_active=enabled, lat_active=enabled,
  )
  return control, sent, publish


@pytest.mark.parametrize('brand,flags', [
  ('hyundai', int(HyundaiFlags.CANFD | HyundaiFlags.CAMERA_SCC)),
  ('hyundai', 0),
  ('toyota', 0),
])
@pytest.mark.parametrize('enabled', [False, True])
@pytest.mark.parametrize('service,age,valid', [
  ('longitudinalPlan', 0, True),
  ('longitudinalPlan', 20, True),
  ('longitudinalPlan', 21, True),
  ('longitudinalPlan', -1, True),
  ('longitudinalPlan', 0, False),
  ('radarState', 20, True),
  ('radarState', 21, True),
  ('radarState', -1, True),
  ('radarState', 0, False),
])
def test_complete_publish_checks_message_age_and_publishes_both_services(brand, flags, enabled, service, age, valid):
  control, sent, publish = publish_fixture(brand, flags, enabled)
  control.sm.recv_frame[service] -= age
  control.sm.valid[service] = valid
  publish()
  assert set(sent) == {'controlsState', 'carControl'}
  assert all(message.valid for message in sent.values())
  expected = brand == 'hyundai' and flags != 0 and enabled and valid and 0 <= age <= 20
  assert sent['carControl'].carControl.hudControl.signalStopObject == expected


def test_publish_reports_clamp_activity():
  control, sent, publish = publish_fixture('hyundai', 0, True)
  control.clamp_steer_corrector.alert_active = True
  publish()
  assert sent['controlsState'].controlsState.clampSteerActive


@pytest.mark.parametrize('active, clamp', [(False, 400), (True, 400), (True, 0)])
def test_ev4_input_times_preserve_selected_publications(active, clamp):
  control, sent, publish = publish_fixture('hyundai', 0, active)
  control.CP.carFingerprint = 'KIA_EV4'
  names = ('carState', 'liveParameters', 'carrotMan', 'radarState', 'lateralPlan', 'selfdriveState', 'onroadEvents')
  for index, name in enumerate(names):
    control.sm.logMonoTime[name] = 100 + index
  control.sm.logMonoTime['modelV2'] = 200
  control.path_evaluation_ns = 300
  control.sm.logMonoTime['longitudinalPlan'] = 250
  control.path_clamp_ns = clamp
  control.clamp_steer_corrector._prev_time = 1e-7  # stale mutable history is not a receipt
  publish()
  state = sent['controlsState'].controlsState
  assert state.lateralPlanMonoTime == 200
  assert state.longitudinalPlanMonoTime == 250
  for index, name in enumerate(names):
    assert getattr(state.ev4Inputs, name) == 100 + index
  assert state.ev4Inputs.evaluation == 300
  assert state.ev4Inputs.clamp == (clamp if active else 0)


def test_card_publishes_previous_apply_once_and_current_receipts_every_tick():
  path = Path(__file__).parents[2] / 'car' / 'card.py'
  tree = ast.parse(path.read_text(encoding='utf-8'))
  card = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == 'Car')
  publish = next(n for n in card.body if isinstance(n, ast.FunctionDef) and n.name == 'state_publish')
  namespace = {'car': car, 'DT_CTRL': DT_CTRL, 'messaging': NS(new_message=new_message),
               'time': NS(monotonic_ns=lambda: 500), 'XIAOGE_SOURCE_HEARTBEAT_NS': 1000}
  exec(compile(ast.Module(body=[publish], type_ignores=[]), str(path), 'exec'), namespace)
  sent = {}
  sm = Messages()
  sm.valid["carControl"] = True
  sm.logMonoTime.update(carControl=200, modelV2=300, radarState=400)
  device = NS(sm=sm, pm=NS(send=lambda name, msg: sent.update({name: msg})), previous_apply_ns=100,
              last_actuators_output=car.CarControl.Actuators.new_message(), can_rcv_cum_timeout_counter=0,
              rk=NS(remaining=0.), xiaoge_blindspot_sources=None, xiaoge_blindspot_sources_published=None,
              xiaoge_blindspot_sources_published_ns=500)
  for expected in (100, 0):
    namespace['state_publish'](device, sm['carState'])
    output = sent['carOutput'].carOutput
    assert output.previousApplyMonoTime == expected
    assert (output.carControlMonoTime, output.modelMonoTime, output.radarStateMonoTime) == (200, 300, 400)


def test_sendcan_apply_clock_survives_without_next_output(monkeypatch):
  from openpilot.selfdrive.pandad import pandad_api_impl as wire

  monkeypatch.setattr(wire, "time", NS(monotonic=lambda: 2.0))
  frames = [(123, b"abc", 2)]
  for kind, clock, expected in (("sendcan", 1_998_765_432, 1_998_765_432), ("sendcan", 0, 0), ("can", 17, 0)):
    packet = wire.can_list_to_can_capnp(frames, kind, False, apply_mono_time=clock)
    with log.Event.from_bytes(packet) as event:
      assert event.sendcanApplyMonoTime == expected
      assert event.logMonoTime == 2_000_000_000 and not event.valid
    assert wire.can_capnp_to_list([packet], kind) == [(2_000_000_000, frames)]


@pytest.mark.parametrize('cmd_torque, out_torque, expected', [
  (0.50, 0.40, True),
  (-0.30, -0.25, True),
  (0.50, 0.495, False),
  (0.50, 0.50, False),
])
def test_always_lateral_updates_steer_limited_by_safety(cmd_torque, out_torque, expected):
  control, cc, _, publish = publish_fixture_with_cc(enabled=False, long_active=False, lat_active=True)
  control.sm['selfdriveState'].active = False
  cc.actuators.torque = cmd_torque
  control.sm['carOutput'].actuatorsOutput.torque = out_torque
  publish()
  assert control.steer_limited_by_safety is expected


@pytest.mark.parametrize('sd_active', [False, True])
def test_lat_inactive_clears_stale_steer_limited_by_safety(sd_active):
  control, cc, _, publish = publish_fixture_with_cc(enabled=sd_active, long_active=sd_active, lat_active=True)
  control.sm['selfdriveState'].active = sd_active
  cc.actuators.torque = 0.80
  control.sm['carOutput'].actuatorsOutput.torque = 0.20
  publish()
  assert control.steer_limited_by_safety is True

  # Disengage / steerFaultTemporary drops CC.latActive: stale saturation must clear.
  cc.latActive = False
  control.sm['carState'].steerFaultTemporary = True
  publish()
  assert control.steer_limited_by_safety is False


@pytest.mark.parametrize('active', [False, True])
def test_publish_parallax_steering_selection(active):
  control, sent, publish = publish_fixture('hyundai', 0, True)
  control.px_steering.active = active
  publish()
  assert sent['controlsState'].controlsState.parallaxSteeringActive == active
