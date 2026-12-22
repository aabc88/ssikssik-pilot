from types import SimpleNamespace

import pytest

from openpilot.cereal import car, log
from openpilot.selfdrive.controls.lib.high_speed_curve import HighSpeedCurve


def drive(side=1, initial=.00025, gradient=.000012, lag=.00010, speed=27., frames=48):
  cs = car.CarState.new_message(gearShifter='drive', canValid=True, vEgo=speed)
  m = log.ModelDataV2.new_message()
  m.laneLineProbs = [0., .99, .99, 0.]
  m.laneLineStds = [.04] * 4
  seq = HighSpeedCurve()
  xs = [.1875*i*i for i in range(17)]
  for i in range(frames):
    m.timestampEof = 10_000_000_000 + i*50_000_000
    k = initial + gradient*speed*i*.05
    center = [side * (.5*k*x*x + gradient*x**3/6.) for x in xs]
    m.laneLines = [dict(x=xs, y=[y + offset for y in center]) for offset in (-5., -1.75, 1.75, 5.)]
    m.action.desiredCurvature = side * (k - lag)
    for j in range(5):
      now = 10.06 + i*.05 + j*.01
      args = [cs, m, now, True, m.action.desiredCurvature, side*.000025, 0., (4.5, 3., 5.)]
      yield seq, args, seq.update(*args)


@pytest.mark.parametrize('side', [-1, 1])
@pytest.mark.parametrize('initial', [.00025, .0013])
def test_entry_and_tightening_are_confirmed_and_bounded(side, initial):
  previous = 0.
  for seq, args, extra in drive(side, initial):
    if args[2] < 11.:
      assert extra == 0.
    assert 0. <= side * extra * 27**2 <= .040001
    assert abs(extra - previous) * 27**2 <= .002001
    previous = extra
  assert previous * side > 0.


@pytest.mark.parametrize('case', [dict(speed=79/3.6), dict(speed=131/3.6), dict(lag=0.), dict(lag=-.0001),
                                  dict(gradient=0.), dict(initial=.0012, gradient=-.00001)])
def test_no_extra_when_out_of_range_or_already_leading(case):
  assert not any(extra for _, _, extra in drive(**case))


@pytest.mark.parametrize('reason', ['disabled', 'driver', 'brake', 'signal', 'turn', 'changing', 'can', 'age', 'speed', 'reverse'])
def test_immediate_reset(reason):
  seq, args, extra = list(drive())[-1]
  assert extra > 0.
  cs, m = args[:2]
  if reason == 'disabled':
    args[3] = False
  elif reason == 'driver':
    cs.steeringPressed = True
  elif reason == 'brake':
    cs.brakePressed = True
  elif reason == 'signal':
    cs.leftBlinker = True
  elif reason == 'turn':
    m.meta.desire = 'turnRight'
  elif reason == 'changing':
    m.meta.laneChangeState = 'preLaneChange'
  elif reason == 'can':
    cs.canValid = False
  elif reason == 'age':
    args[2] += .2
  elif reason == 'speed':
    cs.vEgo = 21.
  elif reason == 'reverse':
    cs.gearShifter = 'reverse'
  assert seq.update(*args) == 0.
  assert not seq.history


@pytest.mark.parametrize('reason', ['missing', 'fork', 'weak', 'nan', 'grid', 'gap'])
def test_no_new_lead_from_unreliable_geometry(reason):
  seq, args, extra = list(drive())[-1]
  m = args[1]
  m.timestampEof += 50_000_000
  args[2] += .05
  if reason == 'missing':
    m.laneLines = []
  elif reason == 'fork':
    m.laneLines[1].y[16] -= .5
  elif reason == 'weak':
    m.laneLineProbs[1] = .4
  elif reason == 'nan':
    m.laneLines[2].y[8] = float('nan')
  elif reason == 'grid':
    m.laneLines[2].x[10] = 0.
  elif reason == 'gap':
    m.timestampEof += 200_000_000
    args[2] += .20
  assert 0. <= seq.update(*args) < extra
  assert seq.target == 0.
  assert len(seq.history) <= 1


def test_no_extra_on_unwind_or_without_entry_lead():
  seq, args, extra = list(drive())[-1]
  assert extra > 0.
  args[5] = 0.
  assert seq.update(*args) == 0.
  args[5] = -.0001
  assert seq.update(*args) == 0.


@pytest.mark.parametrize('lead_time,avoidance,stale,expected', [(15, False, False, True), (0, False, False, False),
                                                               (15, True, False, True), (15, False, True, False)])
def test_control_loop_respects_settings_and_other_corrections(lead_time, avoidance, stale, expected):
  from openpilot.selfdrive.controls.tests.test_lateral_startup_control import control_fixture

  clock = SimpleNamespace(monotonic=lambda: clock.now)
  c, step = control_fixture(clock=clock, entry_lead=lead_time)
  c.high_speed_curve = HighSpeedCurve()
  c.lateral_startup.ready = True
  c.sm['selfdriveState'].enabled = c.sm['selfdriveState'].active = True
  c.sm.valid.update(radarState=True, carrotMan=True, lateralPlan=True)
  c.sm.recv_time = dict.fromkeys(c.sm, 9.95)
  # Historical logs can still carry the retired flag. It must not gate curve entry.
  c.sm['lateralPlan'].laneAvoidance.applyEnabled = avoidance
  for _, args, _ in drive():
    cs, m, now = args[:3]
    clock.now = now
    cs.latEnabled = True
    c.sm['carState'], c.sm['modelV2'] = cs, m
    for key in c.sm:
      c.sm.recv_time[key] = now - (.5 if stale and key == 'lateralPlan' else .05)
    c.sm.logMonoTime = dict.fromkeys(c.sm, int((now - .05) * 1e9))
    cc, _ = step()
    assert cc.latActive
  assert (c.high_speed_curve.extra > 0.) == expected


@pytest.mark.parametrize('reason', ['jerk', 'accel', 'fraction'])
def test_combined_command_has_no_extra_without_headroom(reason):
  seq, args, _ = list(drive())[-1]
  if reason == 'jerk':
    seq.previous = 0.
  elif reason == 'accel':
    args[7] = (.5, .5, 5.)
  else:
    args[5] = .35 * args[4]
  assert seq.update(*args) == 0.
