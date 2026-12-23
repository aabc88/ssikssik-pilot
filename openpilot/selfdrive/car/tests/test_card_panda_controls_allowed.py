import ast
from pathlib import Path
from types import SimpleNamespace

from opendbc.car import structs
from opendbc.car.hyundai.values import HyundaiSafetyFlags


def _load_card_helpers():
  path = Path(__file__).parents[1] / 'card.py'
  tree = ast.parse(path.read_text(encoding='utf-8'), filename=str(path))
  names = {'panda_safety_index', 'panda_controls_allowed'}
  nodes = [n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name in names]
  assert {n.name for n in nodes} == names
  namespace = {
    'structs': structs,
    'HyundaiSafetyFlags': HyundaiSafetyFlags,
  }
  exec(compile(ast.Module(body=nodes, type_ignores=[]), str(path), 'exec'), namespace)
  return namespace['panda_safety_index'], namespace['panda_controls_allowed'], path


def test_panda_safety_index_prefers_ev4_alt2_then_hyundai_canfd_then_zero():
  panda_safety_index, _, _ = _load_card_helpers()
  sm = structs.CarParams.SafetyModel
  ev4_param = int(HyundaiSafetyFlags.CANFD_EV4_ALT2) | int(HyundaiSafetyFlags.CANFD_EV4_ALWAYS_LATERAL)

  # Multi-panda config where EV4 ALT2 sits at index 1
  cp_ev4 = SimpleNamespace(
    passive=False,
    safetyConfigs=[
      SimpleNamespace(safetyModel=sm.hyundaiCanfd, safetyParam=0),
      SimpleNamespace(safetyModel=sm.hyundaiCanfd, safetyParam=ev4_param),
    ],
  )
  assert panda_safety_index(cp_ev4) == 1

  # Non-EV4 Hyundai CAN-FD falls back to first hyundaiCanfd config
  cp_fd = SimpleNamespace(
    passive=False,
    safetyConfigs=[
      SimpleNamespace(safetyModel=sm.noOutput, safetyParam=0),
      SimpleNamespace(safetyModel=sm.hyundaiCanfd, safetyParam=1),
    ],
  )
  assert panda_safety_index(cp_fd) == 1

  # Passive or non-hyundai defaults to index 0
  assert panda_safety_index(SimpleNamespace(passive=True, safetyConfigs=cp_ev4.safetyConfigs)) == 0
  assert panda_safety_index(SimpleNamespace(passive=False, safetyConfigs=[SimpleNamespace(safetyModel=sm.tesla, safetyParam=0)])) == 0


def test_panda_controls_allowed_tracks_live_valid_state_and_returns_none_when_stale():
  _, panda_controls_allowed, _ = _load_card_helpers()

  class FakeSM(dict):
    def __init__(self, states, valid=True, alive=True):
      super().__init__(pandaStates=states)
      self.valid = {'pandaStates': valid}
      self.alive = {'pandaStates': alive}

  states = [SimpleNamespace(controlsAllowed=False), SimpleNamespace(controlsAllowed=True)]
  assert panda_controls_allowed(FakeSM(states), 0) is False
  assert panda_controls_allowed(FakeSM(states), 1) is True
  assert panda_controls_allowed(FakeSM(states), 2) is None
  assert panda_controls_allowed(FakeSM(states), -1) is None
  assert panda_controls_allowed(FakeSM(states, valid=False, alive=True), 1) is None
  assert panda_controls_allowed(FakeSM(states, valid=True, alive=False), 1) is None


def test_card_controls_update_populates_cs_panda_controls_allowed_before_apply():
  _, _, path = _load_card_helpers()
  source = path.read_text(encoding='utf-8')
  assign_pos = source.index('self.CI.CS.panda_controls_allowed = panda_controls_allowed(self.sm, self._panda_safety_index)')
  apply_pos = source.index('self.last_actuators_output, can_sends = self.CI.apply(CC, now_nanos, model_v2, radar_state)')
  assert assign_pos < apply_pos
  init_pos = source.index('self._panda_safety_index = panda_safety_index(self.CP)')
  assert init_pos > source.index('self.CP.safetyConfigs = [safety_config]')
  refresh_pos = source.index('self.CI.CC.refresh_ev4_safety()')
  assert refresh_pos > source.index('self.CP.alternativeExperience = get_alternative_experience(')
