"""Parked / non-forward driving states suppress trafficStopping and trafficSignGreen."""
from types import SimpleNamespace as NS

import pytest

from openpilot.selfdrive.ssikssik.signal_assist import SignalAssist
from openpilot.selfdrive.ssikssik.signal_start_guard import SignalStartGuard
from tools.signal_analysis.replay_signal_assist import REPO, planner_class  # noqa: TID251 -- root analysis tools
from tools.signal_analysis.test_signal_assist_planner import inputs  # noqa: TID251 -- root analysis tools


def _planner():
  cls, ns = planner_class(
    (REPO / 'openpilot/selfdrive/ssikssik/ssikssik_functions.py').read_text(encoding='utf-8')
  )
  p = cls(start_guard=SignalStartGuard(), signal_assist=SignalAssist())
  p._prepare_runtime = None
  p.stop_prepare = None
  return p, ns


def _set_model_stop(sm):
  sm['modelV2'].position = NS(x=[5.] * 33, y=[0.] * 33)
  sm['modelV2'].velocity = NS(x=[0.] * 33)


def _set_model_go(sm):
  sm['modelV2'].position = NS(x=[30.] * 33, y=[0.] * 33)
  sm['modelV2'].velocity = NS(x=[0.] + [10.] * 32)


@pytest.mark.parametrize('gear', ['park', 'reverse', 'neutral', 'unknown'])
def test_non_forward_gear_suppresses_traffic_stopping_and_clears_state(gear):
  p, ns = _planner()
  sm = inputs(speed=0., distance=5.)
  _set_model_stop(sm)
  sm['carState'].gearShifter = gear
  sm['carState'].parkingBrake = False
  p.xState = ns['XState'].e2eCruise
  p.stopSignCount = 4
  p.startSignCount = 6
  p.trafficState = ns['TrafficState'].red
  p.update(sm, 80., 'acc')
  assert 'trafficStopping' not in p.events.events
  assert p.xState == ns['XState'].e2eCruise
  assert p.trafficState == ns['TrafficState'].off
  assert p.stopSignCount == 0 and p.startSignCount == 0


def test_parking_brake_suppresses_traffic_stopping_even_in_drive():
  p, ns = _planner()
  sm = inputs(speed=0., distance=5.)
  _set_model_stop(sm)
  sm['carState'].gearShifter = 'drive'
  sm['carState'].parkingBrake = True
  p.xState = ns['XState'].e2eCruise
  p.update(sm, 80., 'acc')
  assert 'trafficStopping' not in p.events.events
  assert p.xState == ns['XState'].e2eCruise
  assert p.trafficState == ns['TrafficState'].off


@pytest.mark.parametrize('gear,parking_brake', [
  ('park', False),
  ('reverse', False),
  ('neutral', False),
  ('unknown', False),
  ('drive', True),
])
@pytest.mark.parametrize('state_name', ['e2eStopped', 'e2eStop'])
def test_parked_state_suppresses_traffic_sign_green(gear, parking_brake, state_name):
  p, ns = _planner()
  speed = 5. if state_name == 'e2eStop' else 0.
  sm = inputs(speed=speed, distance=30.)
  _set_model_go(sm)
  sm['carState'].gearShifter = gear
  sm['carState'].parkingBrake = parking_brake
  p.xState = ns['XState'][state_name]
  p.stopping_count = 0
  p.startSignCount = 10
  p.trafficState = ns['TrafficState'].green
  p.update(sm, 80., 'acc')
  assert 'trafficSignGreen' not in p.events.events
  assert p.xState == ns['XState'][state_name]
  assert p.trafficState == ns['TrafficState'].off


@pytest.mark.parametrize('gear', ['drive', 'low', 'sport', 'brake', 'eco', 'manumatic'])
def test_forward_gears_at_standstill_preserve_traffic_events(gear):
  p, ns = _planner()
  sm = inputs(speed=0., distance=5.)
  _set_model_stop(sm)
  sm['carState'].gearShifter = gear
  sm['carState'].parkingBrake = False
  p.xState = ns['XState'].e2eCruise
  p.trafficState = ns['TrafficState'].off
  p.update(sm, 80., 'acc')
  assert 'trafficStopping' in p.events.events
  assert p.xState == ns['XState'].e2eStop

  p2, ns2 = _planner()
  sm2 = inputs(speed=0., distance=30.)
  _set_model_go(sm2)
  sm2['carState'].gearShifter = gear
  sm2['carState'].parkingBrake = False
  p2.xState = ns2['XState'].e2eStopped
  p2.stopping_count = 0
  p2.startSignCount = 5
  p2.trafficState = ns2['TrafficState'].off
  p2.last_event_time = 0.
  p2.update(sm2, 80., 'acc')
  assert 'trafficSignGreen' in p2.events.events
  assert p2.xState == ns2['XState'].e2eCruise
