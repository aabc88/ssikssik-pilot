from types import SimpleNamespace as NS

import numpy as np
import pytest

from openpilot.selfdrive.navigation.map_client import MapInput
from openpilot.selfdrive.navigation.odin import encode_nav_instruction


@pytest.mark.parametrize('distance', [float('nan'), float('inf'), -float('inf')])
def test_invalid_distance_clears_command(distance):
  assert not encode_nav_instruction('turn', 'right', distance, distance_mode='log1p', include_destination=True).any()


@pytest.mark.parametrize('kind,side,code', [('turn', 'right', 10), ('merge', 'left', 38), ('arrive', 'right', 5),
                                            ('off ramp', 'straight', 17), ('invalid', '', None)])
def test_k_navigation_separate_from_jetlink_and_cleared_on_expiry(monkeypatch, kind, side, code):
  from openpilot.selfdrive.navigation import map_client
  monkeypatch.setattr(map_client.time, 'monotonic', lambda: 10.)
  client = MapInput(nav_command_enabled=True)
  client.client = NS(is_connected=lambda: True, recv=lambda _: None)
  client.image, client.image_time, client.route_time = np.ones((256, 256), np.uint8), 9.8, 123

  class SM(dict):
    pass

  step = NS(type=kind, modifier=side, distance=100)
  sm = SM(navInstructionCarrot=NS(maneuverType=kind, maneuverModifier=side, maneuverDistance=100, allManeuvers=[step]),
          navRoute=NS(carrotRouteId=123))
  sm.valid = {'navInstructionCarrot': True, 'navRoute': True}
  sm.recv_time = {'navInstructionCarrot': 10.}
  local = NS(k_navigation=True, views={'nav_map': None})
  disabled = MapInput(nav_command_enabled=False)
  disabled.client = client.client
  disabled.image, disabled.image_time, disabled.route_time = client.image, client.image_time, client.route_time
  map_only = disabled.update(local, sm, 0.)
  assert 'nav_map' in map_only and 'k_navigation' not in map_only and not map_only['navigation'].any()
  from jetlink.openpilot.joining import JoiningModelState
  joined = JoiningModelState.__new__(JoiningModelState)
  joined._small = local
  joined._active = NS(input_shapes={'nav_map': [1, 1, 256, 256]})
  for model in (local, NS(small=local, views={}), NS(small=local, views={'nav_map': None}), joined):
    result = client.update(model, sm, 0.)
    assert 'nav_map' in result
    vector = result['k_navigation']
    assert vector.shape == (1, 47) and vector.dtype == np.float32
    if code is not None:
      assert vector[0, code] == 1 and vector[0, -1] == pytest.approx(np.log1p(1.))
    else:
      assert not vector.any()
    if kind == 'turn':
      assert result['navigation'][10] == 1 and result['navigation'][-1] == 1
    if kind in ('merge', 'arrive'):
      assert not result['navigation'].any()
  joined._active = NS(input_shapes={})
  assert 'k_navigation' in client.update(joined, sm, 0.)
  assert 'k_navigation' not in client.update(NS(views={'nav_map': None}), sm, 0.)
  sm.recv_time['navInstructionCarrot'] = 8.
  assert client.update(local, sm, 0.) == {}


def test_k_navigation_keeps_camera_only_mode_and_distance_scale(monkeypatch):
  from openpilot.selfdrive.navigation import map_client
  monkeypatch.setattr(map_client.time, 'monotonic', lambda: 10.)
  client = MapInput()
  monkeypatch.setattr(client, '_poll_command_mode', lambda _: 2)
  client.client = NS(is_connected=lambda: True, recv=lambda _: None)
  client.image, client.image_time, client.route_time = np.zeros((256, 256), np.uint8), 9.8, 123
  client.blank = True

  class SM(dict):
    pass

  step = NS(type='turn', modifier='right', distance=11.)
  sm = SM(navInstructionCarrot=NS(allManeuvers=[step]), navRoute=NS(carrotRouteId=123))
  sm.valid = {'navInstructionCarrot': True, 'navRoute': True}
  sm.recv_time = {'navInstructionCarrot': 9.5}
  model = NS(k_navigation=True)
  monkeypatch.setattr(client.unmapped, 'update', lambda *_: False)
  result = client.update(model, sm, 2.)
  assert 'k_navigation' not in result and not result['navigation'].any()
  monkeypatch.setattr(client.unmapped, 'update', lambda *_: True)
  result = client.update(model, sm, 2.)
  assert result['navigation'][10] == result['k_navigation'][0, 10] == 1.
  assert result['navigation'][-1] == pytest.approx(.1)
  assert result['k_navigation'][0, -1] == pytest.approx(np.log1p(.1))


def test_k_navigation_mode1_subtracts_elapsed_travel_distance(monkeypatch):
  from openpilot.selfdrive.navigation import map_client
  monkeypatch.setattr(map_client.time, 'monotonic', lambda: 10.5)
  client = MapInput(nav_command_enabled=True)
  client.client = NS(is_connected=lambda: True, recv=lambda _: None)
  client.image, client.image_time, client.route_time = np.ones((256, 256), np.uint8), 10.3, 123

  class SM(dict):
    pass

  step = NS(type='turn', modifier='right', distance=100.)
  sm = SM(navInstructionCarrot=NS(maneuverType='turn', maneuverModifier='right', maneuverDistance=100., allManeuvers=[step]),
          navRoute=NS(carrotRouteId=123))
  sm.valid = {'navInstructionCarrot': True, 'navRoute': True}
  sm.recv_time = {'navInstructionCarrot': 10.0}
  model = NS(k_navigation=True, views={'nav_map': None})
  result = client.update(model, sm, 10.)
  # 10 m/s * 0.5 s = 5 m traveled -> 95 m remaining for both vectors.
  assert result['navigation'][10] == result['k_navigation'][0, 10] == 1.
  assert result['navigation'][-1] == pytest.approx(0.95)
  assert result['k_navigation'][0, -1] == pytest.approx(np.log1p(0.95))

  # Passing zero during message latency clamps at 0 m without dropping the command.
  sm['navInstructionCarrot'] = NS(maneuverType='turn', maneuverModifier='right', maneuverDistance=3., allManeuvers=[
    NS(type='turn', modifier='right', distance=3.)
  ])
  clamped = client.update(model, sm, 10.)
  assert clamped['k_navigation'][0, 10] == 1.
  assert clamped['k_navigation'][0, -1] == pytest.approx(0.)
