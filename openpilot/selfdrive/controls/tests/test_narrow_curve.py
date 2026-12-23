from types import SimpleNamespace as NS

import pytest

from openpilot.cereal import car, log
from openpilot.selfdrive.controls.lib.narrow_curve import NarrowCurveEntry
from openpilot.selfdrive.controls.tests.test_lateral_startup_control import control_fixture


def road(side=1, width=3.6, curve=.005, bias=.03):
  cs = car.CarState.new_message(gearShifter='drive', latEnabled=True, canValid=True, vEgo=9., vehicleNaviAvailable=True)
  m = log.ModelDataV2.new_message()
  xs = list(range(16))
  center = [side * curve * x*x for x in xs]
  m.roadEdges = [dict(x=xs, y=[y + offset for y in center]) for offset in (-width/2, width/2)]
  m.position.x = xs
  m.position.y = [y + side * (.14 + bias*x) for x, y in zip(xs, center, strict=True)]
  m.laneLineProbs = [0., .1, .1, 0.]
  m.roadEdgeStds = [.3, .3]
  m.action.desiredCurvature = side * .012
  return cs, m, log.RadarState.new_message(), NS(xTurnInfo=-1, xDistToTurn=0, vTurnSpeed=100)


def prime(entry, data):
  for i in range(10):
    data[1].timestampEof = 9_500_000_000 + i * 50_000_000
    w = entry.update(*data, 9.55 + .05*i, True)
  return w


@pytest.mark.parametrize('condition', [dict(width=5.), dict(width=2.7), dict(curve=0.), dict(curve=-.005), dict(bias=0.), dict(bias=-.03)])
def test_exclude_other_geometry(condition):
  assert prime(NarrowCurveEntry(), road(**condition)) == 0.


@pytest.mark.parametrize('key,value', [('vEgo', 3.), ('vEgo', 11.12), ('vehicleNaviAvailable', False), ('naviMotorway', True),
                                       ('vehicleNaviLaneCount', 2), ('vehicleNaviMainline', True), ('vehicleNaviJunctionType', 1),
                                       ('leftBlinker', True), ('rightBlindspot', True), ('brakePressed', True), ('steeringPressed', True),
                                       ('canValid', False), ('gearShifter', 'reverse'), ('vehicleNaviTurnInfo', 2)])
def test_immediate_veto(key, value):
  entry, data = NarrowCurveEntry(), road()
  assert prime(entry, data) == 1.
  setattr(data[0], key, value)
  assert entry.update(*data, 10., True) == 0.


@pytest.mark.parametrize('case', ['lane', 'edge', 'short', 'nan', 'traffic', 'fault', 'turn', 'desire', 'inactive', 'stale', 'gap'])
def test_reset(case):
  entry, data = NarrowCurveEntry(), road()
  assert prime(entry, data) == 1.
  _, m, radar, nav = data
  m.timestampEof += 50_000_000
  if case == 'lane':
    m.laneLineProbs[1] = .8
  elif case == 'edge':
    m.roadEdgeStds[0] = .7
  elif case == 'short':
    m.roadEdges[0].x = [0., 5.]
    m.roadEdges[0].y = [-1.8, -1.7]
  elif case == 'nan':
    m.position.y[10] = float('nan')
  elif case == 'traffic':
    radar.leadOne.status = True
    radar.leadOne.dRel = 15.
  elif case == 'fault':
    radar.radarErrors.canError = True
  elif case == 'turn':
    nav.xTurnInfo, nav.xDistToTurn = 2, 55
  elif case == 'desire':
    m.meta.desire = 'turnRight'
  elif case == 'gap':
    m.timestampEof += 300_000_000
  now = 10.35 if case in ('gap', 'stale') else 10.05
  assert entry.update(*data, now, case != 'inactive') == 0.


def test_distinct_frames_required():
  entry, data = NarrowCurveEntry(), road()
  data[1].timestampEof = 10_000_000_000
  for i in range(18):
    assert entry.update(*data, 10. + .01*i, True) == 0.


@pytest.mark.parametrize('side', [-1, 1])
@pytest.mark.parametrize('previous', [.010, .012, .014, -.001])
def test_control_only_damps_growing_same_side(side, previous):
  def run(enabled):
    c, step = control_fixture()
    data = road(side)
    c.sm.update(zip(('carState', 'modelV2', 'radarState', 'carrotMan'), data, strict=True))
    c.sm['selfdriveState'].enabled = c.sm['selfdriveState'].active = True
    c.sm.recv_time = dict.fromkeys(c.sm, 9.95)
    c.sm.valid.update(radarState=True, carrotMan=True, lateralPlan=True)
    c.lateral_startup.ready = True
    c.lateral_started = True
    c.desired_curvature = side * previous
    if enabled:
      c.narrow_curve = NarrowCurveEntry()
      assert prime(c.narrow_curve, data) == 1.
    cc, _ = step()
    assert cc.latActive
    return side * cc.actuators.curvature

  original, modified = run(False), run(True)
  if previous == .010:
    assert previous < modified < original
  else:
    assert modified == original


def easing_path(data, side):
  m = data[1]
  # Bias remains on the inside but grows only 4.5 cm from 1 to 10 m.
  m.position.y = [side * (.005*x*x + .34 + .005*x) for x in m.position.x]
  m.timestampEof += 50_000_000


@pytest.mark.parametrize('side', [-1, 1])
def test_smoothing_fades_at_control_rate_and_needs_fresh_confirmation(side):
  entry, data = NarrowCurveEntry(), road(side)
  assert prime(entry, data) == 1.
  assert entry.smoothing_weight(True, .01) == 1.
  easing_path(data, side)
  for i in range(1, 22):
    if i > 1 and i % 5 == 1:
      data[1].timestampEof += 50_000_000
    assert entry.update(*data, 10.04 + i*.01, True) == 0.
    assert entry.smoothing_weight(True, .01) == pytest.approx(max(0., 1. - i/20)**2)
  data[1].position.y = list(road(side)[1].position.y)
  data[1].timestampEof += 50_000_000
  assert entry.update(*data, 10.30, True) == 0.
  assert entry.smoothing_weight(True, .01) == 0.


@pytest.mark.parametrize('case', ['steering', 'radar', 'edge', 'gap', 'inactive', 'unwind', 'opposite', 'speed'])
def test_smoothing_release_stops_immediately(case):
  entry, data = NarrowCurveEntry(), road()
  assert prime(entry, data) == 1.
  assert entry.smoothing_weight(True, .01) == 1.
  easing_path(data, 1)
  assert entry.update(*data, 10.05, True) == 0.
  assert 0. < entry.smoothing_weight(True, .01) < 1.
  cs, m, radar, _ = data
  m.timestampEof += 50_000_000
  if case == 'steering':
    cs.steeringPressed = True
  elif case == 'radar':
    radar.leadOne.status = True
    radar.leadOne.dRel = 10.
  elif case == 'edge':
    m.roadEdgeStds[0] = .9
  elif case == 'gap':
    m.timestampEof += 200_000_000
  elif case == 'opposite':
    m.action.desiredCurvature = -.012
  elif case == 'speed':
    cs.vEgo = 12.
  assert entry.update(*data, 10.30 if case == 'gap' else 10.10, case != 'inactive') == 0.
  assert entry.smoothing_weight(case != 'unwind', .01) == 0.
  assert entry.smoothing_weight(True, .01) == 0.


def next_frame(entry, data, active=True):
  data[1].timestampEof += 50_000_000
  return entry.update(*data, data[1].timestampEof * 1e-9 + .04, active)


def widening(side):
  data = road(side)
  cs, m, _, _ = data
  cs.vEgo = 7.
  for i, edge in enumerate(m.roadEdges):
    inside = i == int(side > 0)
    m.roadEdgeStds[i] = .4 if inside else .85
    edge.y = [side * (.005*x*x + (1.6 if inside else -4.1)) for x in edge.x]
  m.position.y = [side * .0065*x*x for x in m.position.x]
  return data


@pytest.mark.parametrize('side', [-1, 1])
def test_widening_needs_narrow_approach_and_expires(side):
  entry = NarrowCurveEntry()
  data = widening(side)
  assert prime(entry, data) == 0.
  approach = road(side)
  approach[0].vEgo = 7.
  prime(entry, approach)
  data[1].timestampEof = approach[1].timestampEof
  weights = [next_frame(entry, data) for _ in range(55)]
  assert max(weights[:4]) < 1e-8
  assert max(weights) == pytest.approx(.35)
  assert weights[-1] == 0.


@pytest.mark.parametrize('case', ['driver', 'turn', 'lead', 'lane', 'speed', 'gap', 'reverse', 'wide', 'uncertain', 'flat', 'opening'])
def test_widening_rejects_conflicts(case):
  entry = NarrowCurveEntry()
  approach = road()
  approach[0].vEgo = 7.
  prime(entry, approach)
  data = widening(-1 if case == 'reverse' else 1)
  cs, m, radar, nav = data
  m.timestampEof = 9_950_000_000
  if case == 'driver':
    cs.steeringPressed = True
  elif case == 'turn':
    nav.xTurnInfo, nav.xDistToTurn = 2, 30.
  elif case == 'lead':
    radar.leadOne.status, radar.leadOne.dRel = True, 12.
  elif case == 'lane':
    m.laneLineProbs[1] = .25
  elif case == 'speed':
    cs.vEgo = 9.
  elif case == 'gap':
    m.timestampEof += 200_000_000
  elif case == 'wide':
    m.roadEdgeStds[0] = .4
  elif case == 'uncertain':
    m.roadEdgeStds[1] = .65
  elif case == 'flat':
    m.position.y = [.005*x*x for x in m.position.x]
  elif case == 'opening':
    m.position.y = [.004*x*x for x in m.position.x]
  assert max(next_frame(entry, data) for _ in range(12)) == 0.


@pytest.mark.parametrize('side', [-1, 1])
def test_noisy_growth_needs_sustained_bias(side):
  entry, data = NarrowCurveEntry(), road(side)
  m = data[1]
  m.timestampEof = 10_000_000_000

  def sample(growth):
    m.position.y = [side * (.005*x*x + .34 + growth*x/9) for x in m.position.x]
    return next_frame(entry, data)

  assert max(sample(g) for g in [.06, .06, .3, .06, .06, .06] * 2) == 0.
  assert max(sample(g) for g in [.105, .07] * 8) == pytest.approx(.50)
  assert sample(.04) == 0.
  assert entry.smoothing_weight(False, .01) == 0.


def test_edge_weight_drops_on_speed_change_even_with_repeated_image():
  entry, approach = NarrowCurveEntry(), road()
  approach[0].vEgo = 7.
  prime(entry, approach)
  data = widening(1)
  data[1].timestampEof = approach[1].timestampEof
  assert max(next_frame(entry, data) for _ in range(10)) > 0.
  data[0].vEgo = 8.5
  assert entry.update(*data, 10.50, True) == 0.


def test_continuous_entry_does_not_extend_on_rolling_history():
  entry, data = NarrowCurveEntry(), road()
  assert prime(entry, data) == 1.
  m = data[1]
  m.position.y = [.005*x*x + .34 + .007*x for x in m.position.x]
  assert next_frame(entry, data) == 0.
