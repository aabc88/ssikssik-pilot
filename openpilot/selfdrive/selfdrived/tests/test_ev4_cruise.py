import pytest

from openpilot.cereal import car, log
from openpilot.selfdrive.selfdrived.ev4_cruise import EV4CruiseGate

PARAMETER = 189 | 8192


class Status(dict):
  def __init__(self, *, timestamp=1., valid=True, **changes):
    panda = {'safetyModel': 'hyundaiCanfd', 'safetyParam': PARAMETER, 'alternativeExperience': 1, 'controlsAllowed': True}
    super().__init__(pandaStates=[log.PandaState(**(panda | changes))])
    self.logMonoTime = {'pandaStates': int(timestamp * 1e9)}
    self.valid = valid

  def all_checks(self, topics):
    assert topics == ['pandaStates']
    return self.valid


def gate(model='hyundaiCanfd', param=PARAMETER, experience=1):
  return EV4CruiseGate(car.CarParams(safetyConfigs=[{'safetyModel': model, 'safetyParam': param}], alternativeExperience=experience))


def press(policy, button='accelCruise', **changes):
  cs = car.CarState(gearShifter='drive', buttonEvents=[{'type': button, 'pressed': True}], **changes)
  assert policy.filter_events([], cs, Status(), 1.01, 1.01) == []
  return policy


def filter_request(policy, cs, status, *, now=1.1):
  events = [log.OnroadEvent(name=n) for n in ('buttonEnable', 'buttonCancel', 'pedalPressed', 'controlsMismatch')]
  result = policy.filter_events(events, cs, status, now, now)
  assert [str(e.name) for e in result if str(e.name) != 'buttonEnable'] == ['buttonCancel', 'pedalPressed', 'controlsMismatch']
  return any(e.name == log.OnroadEvent.EventName.buttonEnable for e in result)


@pytest.mark.parametrize('changes', [
  {'controlsAllowed': False}, {'safetyParam': 189}, {'safetyModel': 'hyundai'}, {'alternativeExperience': 0},
  {'safetyRxChecksInvalid': True}, {'heartbeatLost': True}, {'faults': ['relayMalfunction']},
  {'valid': False}, {'timestamp': 0.89}, {'timestamp': 1.11},
])
def test_automatic_engagement_requires_recent_matching_panda_permission(changes):
  cs = car.CarState(gearShifter='drive', activateCruise=1)
  assert not filter_request(gate(), cs, Status(**changes))
  assert cs.activateCruise == 1  # History consumes the edge, even if authority arrives later.


def test_pre_braking_grant_cannot_authorize_pedal_release():
  policy = gate()
  request = car.CarState(gearShifter='drive', activateCruise=1)
  assert filter_request(policy, request, Status())
  assert policy.filter_events([], car.CarState(gearShifter='drive', brakePressed=True), Status(), 1.02, 1.02) == []
  assert not filter_request(policy, request, Status())
  assert filter_request(policy, request, Status(timestamp=1.05))
  missing = Status()
  missing['pandaStates'].clear()
  assert not filter_request(gate(), request, missing)


@pytest.mark.parametrize('button,pressed,enabled,allowed', [
  ('accelCruise', False, True, True), ('decelCruise', False, True, True),
  ('accelCruise', True, True, False), ('decelCruise', False, False, False), ('gapAdjustCruise', False, True, False),
])
def test_only_physical_res_set_release_can_precede_panda_status(button, pressed, enabled, allowed):
  cs = car.CarState(gearShifter='drive', buttonEnable=enabled, buttonEvents=[{'type': button, 'pressed': pressed}])
  assert filter_request(press(gate(), button), cs, Status(controlsAllowed=False)) == allowed


def test_classic_pedal_interceptor_and_existing_canfd_modes_are_unchanged():
  assert filter_request(gate('hyundai'), car.CarState(), Status(controlsAllowed=False))
  assert filter_request(gate(param=189), car.CarState(), Status(controlsAllowed=False))


@pytest.mark.parametrize('changes', [
  {'gearShifter': 'reverse'}, {'gearShifter': 'park'}, {'brakePressed': True}, {'regenBraking': True}, {'activateCruise': -1},
])
def test_physical_button_release_cannot_override_inhibit(changes):
  cs = car.CarState(**({'gearShifter': 'drive', 'buttonEnable': True, 'buttonEvents': [{'type': 'accelCruise'}]} | changes))
  assert not filter_request(press(gate()), cs, Status())


def test_physical_release_obeys_disengage_on_gas():
  cs = car.CarState(gearShifter='drive', gasPressed=True, buttonEnable=True, buttonEvents=[{'type': 'decelCruise'}])
  assert not filter_request(press(gate(experience=0), 'decelCruise'), cs, Status(alternativeExperience=0))
  assert filter_request(press(gate(), 'decelCruise'), cs, Status(controlsAllowed=False))


@pytest.mark.parametrize('changes', [
  {'safetyModel': 'hyundai'}, {'safetyParam': 189}, {'safetyRxChecksInvalid': True}, {'heartbeatLost': True},
  {'valid': False}, {'timestamp': 0.89},
])
def test_physical_release_still_requires_matching_healthy_panda(changes):
  cs = car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=[{'type': 'accelCruise'}])
  assert not filter_request(press(gate()), cs, Status(**changes))


@pytest.mark.parametrize('interrupt', [
  {'brakePressed': True}, {'activateCruise': -1}, {'buttonEvents': [{'type': 'cancel', 'pressed': True}]},
  {'buttonEvents': [{'type': 'mainCruise', 'pressed': True}]},
])
def test_inhibit_discards_pending_press(interrupt):
  policy = press(gate())
  policy.filter_events([], car.CarState(gearShifter='drive', **interrupt), Status(), 1.05, 1.05)
  cs = car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=[{'type': 'accelCruise'}])
  assert not filter_request(policy, cs, Status(timestamp=1.06))


def test_switch_without_neutral_drops_both_releases():
  policy = press(gate())
  switch = [{'type': 'accelCruise'}, {'type': 'decelCruise', 'pressed': True}]
  assert not filter_request(policy, car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=switch), Status())
  cs = car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=[{'type': 'decelCruise'}])
  assert not filter_request(policy, cs, Status(timestamp=1.12), now=1.17)


def test_invalid_can_breaks_button_cycle_and_discards_old_grant():
  policy = press(gate())
  policy.invalidate(1.05)
  cs = car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=[{'type': 'accelCruise'}])
  assert not filter_request(policy, cs, Status(timestamp=1.06))
  assert not filter_request(policy, car.CarState(gearShifter='drive', activateCruise=1), Status())


@pytest.mark.parametrize('changes,allowed', [
  ({'faultStatus': 'faultTemp', 'faults': ['interruptRateCan1']}, True),
  ({'faultStatus': 'faultPerm', 'faults': ['interruptRateCan1']}, False),
  ({'faults': ['interruptRateCan2', 'relayMalfunction']}, False),
  ({'faults': ['interruptRateCan1'], 'canState0': {'errorPassive': True}}, False),
  ({'canState1': {'busOff': True}}, False),
  ({'canState2': {'errorPassive': True}}, False),
])
def test_latched_rate_flag_is_distinct_from_a_live_bus_fault(changes, allowed):
  cs = car.CarState(gearShifter='drive', buttonEnable=True, buttonEvents=[{'type': 'accelCruise'}])
  assert filter_request(press(gate()), cs, Status(controlsAllowed=False, **changes)) == allowed


def resume_frame(policy, t, *, grant=False, enabled=False, request=False, stamp=None, healthy=True, **changes):
  status = Status(timestamp=t if stamp is None else stamp, controlsAllowed=grant, valid=healthy,
                  alternativeExperience=policy.experience)
  cs = car.CarState(**({'gearShifter': 'drive', 'cruiseState': {'available': True}, 'canValid': True, 'vEgo': 10.} | changes))
  events = [log.OnroadEvent(name='buttonEnable')] if request else []
  return bool(policy.filter_events(events, cs, status, t, t, enabled))


def braking(*, experience=33, active=True, grant=True, **interruption):
  policy = gate(experience=experience)
  resume_frame(policy, 1., enabled=active, grant=grant)
  resume_frame(policy, 1.01, enabled=True, grant=True, brakePressed=True)
  resume_frame(policy, 1.11, brakePressed=True, **interruption)
  return policy


@pytest.mark.parametrize('stationary', [True, False])
def test_only_the_original_release_event_can_resume(stationary):
  policy = braking()
  state = {'vEgo': 0., 'standstill': True, 'softHoldActive': 2} if stationary else {}
  assert resume_frame(policy, 1.21, activateCruise=2, request=True, **state)
  assert not resume_frame(policy, 1.22, activateCruise=2, request=True, grant=True, **state)
  # A residual grant must not enable unrelated gas/remote requests, even after a host restart.
  for g in [policy, gate(experience=33)]:
    assert not resume_frame(g, 1.24, activateCruise=1, grant=True, request=True)
    resume_frame(g, 1.26, buttonEvents=[{'type': 'accelCruise', 'pressed': True}])
    assert resume_frame(g, 1.30, buttonEnable=True, buttonEvents=[{'type': 'accelCruise'}], request=True)
    assert resume_frame(g, 1.35, activateCruise=1, grant=True, request=True)


@pytest.mark.parametrize('interruption', [
  {'experience': 1}, {'active': False}, {'grant': False}, {'gearShifter': 'reverse'}, {'gasPressed': True},
  {'brakeHoldActive': True}, {'parkingBrake': True}, {'espActive': True}, {'activateCruise': -1},
  {'activateCruise': 1}, {'doorOpen': True}, {'seatbeltUnlatched': True}, {'regenBraking': True},
  {'cruiseCancelState': True}, {'buttonEvents': [{'type': 'cancel'}]}, {'buttonEvents': [{'type': 'accelCruise'}]},
  {'stockAeb': True}, {'healthy': False}, {'canValid': False}, {'canTimeout': True}, {'vEgo': float('nan')},
])
def test_brake_history_is_discarded_on_interruption(interruption):
  assert not resume_frame(braking(**interruption), 1.21, request=True, activateCruise=2)


@pytest.mark.parametrize('overrides', [
  {'enabled': True}, {'grant': True}, {'stamp': 1.01}, {'healthy': False}, {'vEgo': 0.2},
  {'standstill': True, 'vEgo': 0.}, {'softHoldActive': 2}, {'buttonEnable': True}, {'gasPressed': True},
  {'activateCruise': 1}, {'brakePressed': True}, {'request': False}, {'t': 1.19}, {'t': 1.23},
])
def test_brake_release_never_retries_an_unconfirmed_event(overrides):
  policy = braking()
  assert not resume_frame(policy, **({'t': 1.21, 'request': True, 'activateCruise': 2} | overrides))
  assert not resume_frame(policy, 1.24, request=True, activateCruise=2)


def stopped_braking(*, experience=33, duration_s=0.60, moving_first=False, **interruption):
  policy = gate(experience=experience)
  resume_frame(policy, 1.00, enabled=False, grant=False, vEgo=5. if moving_first else 0., standstill=not moving_first)
  t = 1.01
  if moving_first:
    for _ in range(3):
      resume_frame(policy, t, brakePressed=True, vEgo=2., standstill=False)
      t += 0.05
  start = t
  while t <= start + duration_s - 0.05 + 1e-9:
    resume_frame(policy, t, brakePressed=True, vEgo=0., standstill=True)
    t += 0.05
  if interruption:
    mid_t = start + duration_s / 2.
    if 't_override' in interruption:
      mid_t = interruption.pop('t_override')
    resume_frame(policy, mid_t, **({'brakePressed': True, 'vEgo': 0., 'standstill': True} | interruption))
    t = mid_t + 0.05
  return policy, start + duration_s


@pytest.mark.parametrize('moving_first', [False, True])
def test_stopped_brake_soft_hold_without_prior_cruise_accepts_once_and_blocks_other_auto(moving_first):
  policy, release_t = stopped_braking(duration_s=0.60, moving_first=moving_first)
  assert resume_frame(policy, release_t, activateCruise=2, request=True, vEgo=0., standstill=True, softHoldActive=2)
  assert not resume_frame(policy, release_t + 0.01, activateCruise=2, request=True, grant=True, vEgo=0., standstill=True, softHoldActive=2)
  # Residual grant still cannot authorize unrelated activateCruise=1 until physical RES/SET.
  assert not resume_frame(policy, release_t + 0.02, activateCruise=1, grant=True, request=True, vEgo=0., standstill=True)


@pytest.mark.parametrize('interruption', [
  {'experience': 1}, {'duration_s': 0.59}, {'duration_s': 60.0},
  {'cruiseCancelState': True}, {'buttonEvents': [{'type': 'cancel', 'pressed': True}]},
  {'buttonEvents': [{'type': 'accelCruise', 'pressed': True}]}, {'gasPressed': True},
  {'gearShifter': 'reverse'}, {'brakeHoldActive': True}, {'parkingBrake': True},
  {'regenBraking': True}, {'healthy': False}, {'canValid': False}, {'canTimeout': True},
  {'enabled': True}, {'grant': True}, {'activateCruise': 1},
])
def test_stopped_brake_soft_hold_is_discarded_on_interruption(interruption):
  if 'experience' in interruption or 'duration_s' in interruption:
    policy, release_t = stopped_braking(**interruption)
  else:
    policy, _ = stopped_braking(duration_s=0.30)
    t = 1.15
    resume_frame(policy, t, **({'brakePressed': True, 'vEgo': 0., 'standstill': True} | interruption))
    # Even holding another >=600 ms on the same press stays blocked.
    for k in range(1, 15):
      resume_frame(policy, t + k * 0.05, brakePressed=True, vEgo=0., standstill=True)
    release_t = t + 15 * 0.05
  assert not resume_frame(policy, release_t, request=True, activateCruise=2, vEgo=0., standstill=True, softHoldActive=2)


@pytest.mark.parametrize('overrides', [
  {'enabled': True}, {'grant': True}, {'healthy': False}, {'vEgo': 0.5, 'standstill': False},
  {'softHoldActive': 0}, {'softHoldActive': 1}, {'activateCruise': 1}, {'activateCruise': 3},
  {'buttonEnable': True}, {'gasPressed': True}, {'brakePressed': True}, {'request': False},
])
def test_stopped_brake_soft_hold_release_requires_stationary_hold_and_never_retries(overrides):
  policy, release_t = stopped_braking(duration_s=0.65)
  base = {'t': release_t, 'request': True, 'activateCruise': 2, 'vEgo': 0., 'standstill': True, 'softHoldActive': 2}
  assert not resume_frame(policy, **(base | overrides))
  assert not resume_frame(policy, release_t + 0.01, request=True, activateCruise=2, vEgo=0., standstill=True, softHoldActive=2)


def gas_tapping(*, experience=161, duration_s=0.10, **interruption):
  policy = gate(experience=experience)
  resume_frame(policy, 1.00, enabled=False, grant=False)
  resume_frame(policy, 1.01, enabled=False, grant=False, gasPressed=True)
  mid_kwargs = {'enabled': False, 'grant': False, 'gasPressed': True} | interruption
  if duration_s > 0.02:
    mid_t = 1.01 + duration_s / 2.
    resume_frame(policy, mid_t, **mid_kwargs)
  elif interruption:
    resume_frame(policy, 1.015, **mid_kwargs)
  return policy, 1.01 + duration_s


def test_ev4_gas_tap_resume_accepts_short_moving_tap_once_and_keeps_other_auto_blocked():
  # Works even when 10 Hz pandaStates timestamp does not advance during a crisp 60 ms tap.
  policy = gate(experience=161)
  assert not resume_frame(policy, 1.00, stamp=1.00, enabled=False, grant=False)
  assert not resume_frame(policy, 1.01, stamp=1.00, enabled=False, grant=False, gasPressed=True)
  assert not resume_frame(policy, 1.05, stamp=1.00, enabled=False, grant=False, gasPressed=True)
  assert resume_frame(policy, 1.07, stamp=1.00, enabled=False, grant=False, activateCruise=3, request=True)
  # One edge only; cannot replay on next tick even if Panda grant appears.
  assert not resume_frame(policy, 1.08, stamp=1.08, enabled=False, grant=True, activateCruise=3, request=True)
  # Residual grant still cannot authorize generic activateCruise=1 until a physical RES/SET release.
  assert not resume_frame(policy, 1.09, stamp=1.09, enabled=False, grant=True, activateCruise=1, request=True)


@pytest.mark.parametrize('interruption', [
  {'experience': 33}, {'experience': 128}, {'duration_s': 0.40}, {'gearShifter': 'reverse'},
  {'brakePressed': True}, {'brakeHoldActive': True}, {'parkingBrake': True}, {'espActive': True},
  {'activateCruise': -1}, {'activateCruise': 1}, {'doorOpen': True}, {'seatbeltUnlatched': True},
  {'regenBraking': True}, {'cruiseCancelState': True}, {'buttonEvents': [{'type': 'cancel'}]},
  {'buttonEvents': [{'type': 'accelCruise'}]}, {'stockAeb': True}, {'healthy': False},
  {'canValid': False}, {'canTimeout': True}, {'vEgo': 0.2}, {'standstill': True, 'vEgo': 0.},
  {'vEgo': float('nan')}, {'enabled': True}, {'grant': True},
])
def test_ev4_gas_tap_history_is_discarded_on_interruption(interruption):
  policy, release_t = gas_tapping(**interruption)
  assert not resume_frame(policy, release_t, request=True, activateCruise=3)


@pytest.mark.parametrize('overrides', [
  {'enabled': True}, {'grant': True}, {'healthy': False}, {'vEgo': 0.2}, {'standstill': True, 'vEgo': 0.},
  {'buttonEnable': True}, {'brakePressed': True}, {'activateCruise': 1}, {'activateCruise': 2},
  {'request': False}, {'cruiseCancelState': True},
])
def test_ev4_gas_tap_release_never_retries_or_falls_back(overrides):
  policy, release_t = gas_tapping(duration_s=0.10)
  assert not resume_frame(policy, **({'t': release_t, 'request': True, 'activateCruise': 3} | overrides))
  assert not resume_frame(policy, release_t + 0.01, request=True, activateCruise=3)
