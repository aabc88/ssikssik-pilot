import ast
from pathlib import Path
from types import SimpleNamespace as NS

import numpy as np
import pytest


PLANNER_PATH = Path(__file__).resolve().parents[1] / 'lib/longitudinal_planner.py'


def load_gas_tok_hold():
  # The planner's generated MPC extension is unavailable on the host.
  tree = ast.parse(PLANNER_PATH.read_text(encoding='utf-8'))
  constants = [
    n for n in tree.body
    if isinstance(n, ast.Assign)
    and any(isinstance(t, ast.Name) and t.id == 'GAS_TOK_HOLD_TIME' for t in n.targets)
  ]
  method = next(
    n for n in ast.walk(tree)
    if isinstance(n, ast.FunctionDef) and n.name == 'update_gas_tok_hold'
  )
  namespace = {'np': np}
  exec(compile(ast.Module(body=[*constants, method], type_ignores=[]), str(PLANNER_PATH), 'exec'), namespace)
  return namespace['GAS_TOK_HOLD_TIME'], namespace['update_gas_tok_hold']


class TestGasTokHold:
  def setup_method(self):
    self.hold_time, self.step_fn = load_gas_tok_hold()
    self.planner = NS(
      mpc=NS(mode='acc'),
      dt=0.05,
      output_should_stop=False,
      fcw=False,
      gas_tok_hold_s=0.0,
      was_long_active=False,
    )

  def step(self, **overrides):
    kwargs = {
      'base_reset': False,
      'openpilot_long': True,
      'enabled': True,
      'gas_pressed': False,
      'brake_pressed': False,
      'standstill': False,
      'force_slow_decel': False,
      'soft_hold_active': False,
      'v_cruise_initialized': True,
    }
    kwargs.update(overrides)
    return self.step_fn(self.planner, **kwargs)

  def test_short_engaged_tap_keeps_mpc_warm_and_resets_timer_on_release(self):
    assert self.step(gas_pressed=False, base_reset=False) is False
    assert self.planner.was_long_active is True
    assert self.planner.gas_tok_hold_s == 0.0

    # Two-frame (0.10 s) gas tap: controlsState.longControlState turns off -> base_reset=True
    assert self.step(gas_pressed=True, base_reset=True) is False
    assert self.planner.gas_tok_hold_s == pytest.approx(0.05)
    assert self.step(gas_pressed=True, base_reset=True) is False
    assert self.planner.gas_tok_hold_s == pytest.approx(0.10)

    # Pedal released -> timer clears cleanly for subsequent taps (e.g. 40->50->60->70)
    assert self.step(gas_pressed=False, base_reset=False) is False
    assert self.planner.gas_tok_hold_s == 0.0
    assert self.planner.was_long_active is True

    # Consecutive second tap holds cleanly again
    assert self.step(gas_pressed=True, base_reset=True) is False
    assert self.planner.gas_tok_hold_s == pytest.approx(0.05)

  def test_sustained_gas_hold_expires_at_threshold(self):
    assert self.step(gas_pressed=False, base_reset=False) is False
    for frame in range(8):
      assert self.step(gas_pressed=True, base_reset=True) is False, f'frame {frame}'
    assert self.planner.gas_tok_hold_s == pytest.approx(self.hold_time)
    # 9th frame (0.45 s) expires hold and triggers normal MPC reset
    assert self.step(gas_pressed=True, base_reset=True) is True
    assert self.planner.was_long_active is False
    # Further held frames keep resetting until release
    assert self.step(gas_pressed=True, base_reset=True) is True

  def test_disengaged_tap_still_resets(self):
    assert self.step(gas_pressed=False, base_reset=True, enabled=False) is True
    assert self.planner.was_long_active is False
    assert self.step(gas_pressed=True, base_reset=True, enabled=True) is True

  @pytest.mark.parametrize('gate', [
    'disabled',
    'no_openpilot_long',
    'blended_mode',
    'brake_pressed',
    'standstill',
    'force_slow_decel',
    'soft_hold_active',
    'v_cruise_uninit',
    'should_stop',
    'fcw',
    'zero_dt',
    'nan_dt',
  ])
  def test_safety_gates_force_immediate_reset(self, gate):
    assert self.step(gas_pressed=False, base_reset=False) is False
    assert self.planner.was_long_active is True
    overrides = {'gas_pressed': True, 'base_reset': True}
    if gate == 'disabled':
      overrides['enabled'] = False
    elif gate == 'no_openpilot_long':
      overrides['openpilot_long'] = False
    elif gate == 'blended_mode':
      self.planner.mpc.mode = 'blended'
    elif gate == 'brake_pressed':
      overrides['brake_pressed'] = True
    elif gate == 'standstill':
      overrides['standstill'] = True
    elif gate == 'force_slow_decel':
      overrides['force_slow_decel'] = True
    elif gate == 'soft_hold_active':
      overrides['soft_hold_active'] = True
    elif gate == 'v_cruise_uninit':
      overrides['v_cruise_initialized'] = False
    elif gate == 'should_stop':
      self.planner.output_should_stop = True
    elif gate == 'fcw':
      self.planner.fcw = True
    elif gate == 'zero_dt':
      self.planner.dt = 0.0
    elif gate == 'nan_dt':
      self.planner.dt = float('nan')

    assert self.step(**overrides) is True
    assert self.planner.was_long_active is False

  def test_planner_wires_mpc_reset_only_to_mpc_and_state_wipe(self):
    tree = ast.parse(PLANNER_PATH.read_text(encoding='utf-8'))
    update_fn = next(
      n for n in ast.walk(tree)
      if isinstance(n, ast.FunctionDef) and n.name == 'update'
    )
    src = ast.get_source_segment(PLANNER_PATH.read_text(encoding='utf-8'), update_fn)
    assert 'prev_accel_constraint = not (mpc_reset or sm[\'carState\'].standstill)' in src
    assert 'if mpc_reset:' in src
    assert 'ssikssik, mpc_reset, sm[\'radarState\']' in src
    assert 'self.update_coasting(sm, ssikssik, v_cruise_kph, v_cruise, reset_state,' in src
    assert 'self.limit_lane_change_acceleration(sm[\'carState\'], ssikssik, previous_a_target, reset_state)' in src
    assert 'self.apply_closing_merge_coast(sm, ssikssik, previous_a_target, reset_state)' in src
