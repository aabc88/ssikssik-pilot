"""Offline V3 fixtures. The stock graph and local Parallax input remain unchanged."""
from dataclasses import replace
import json
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import numpy as np
import pytest

from jetlink import protocol as P
from jetlink.client import JetlinkClient
from jetlink.openpilot.model_state import JetlinkModelState
from jetlink.openpilot.provision import ProvisioningRun
from jetlink.spec import PARALLAX_BYTES, PARALLAX_SHA
from jetlink.transport.base import LinkError, LinkTimeout, Message
from openpilot import jetlink_adapter as bridge, jetlink_models as models
from openpilot.selfdrive.modeld.jetlink.orin_noo import EMPTY, LATERAL, OrinNavigation
from openpilot.selfdrive.modeld.parallax.context.v4 import V4Context
from openpilot.selfdrive.modeld.parallax.heads.v4 import V4Head
from openpilot.selfdrive.modeld.parallax.runner import ParallaxRunner
from openpilot.selfdrive.modeld.parse_model_outputs import Parser
from openpilot.selfdrive.navigation.map_client import MapInput
from openpilot.selfdrive.ssikssik.tests.test_ssikssik_jetlink_parallax import FakeParams, make_parallax_spec, make_springbok_spec

KEY = 'ssikssik_noo_v8'
OPTION = 'JetlinkOrinNooV8'


def client_for(enabled=True):
  tx = Mock(datagrams=False, last_receive={}, net_drops=lambda: None)
  tx.link_info.return_value = {}
  tx.recv.side_effect = LinkTimeout('no pending replies')
  client = JetlinkClient(tx, want_hidden=False)
  client.request_noo_v8 = enabled
  return client


def answer(client, fields):
  return patch.object(client, '_expect', return_value=NS(payload=json.dumps(fields).encode()))


def ensure(client, spec):
  with answer(client, {'state': 'ready', 'spec': spec.to_dict()}):
    return client.ensure_engine(spec.sha256, spec.nbytes)


def ready(enabled=True):
  client = client_for(enabled)
  with answer(client, {KEY: PARALLAX_SHA, 'frame_parts': True}):
    client.hello()
  ensure(client, make_parallax_spec())
  return client


def reply(seq, frame, raw):
  payload = P.pack_infer_resp(frame, P.Status.OK, 1000, 100, 1100) + raw.tobytes()
  return Message(P.Msg.INFER_RESP, seq, 0, memoryview(payload))


def test_v3_uses_the_original_model_and_only_negotiates_when_selected():
  p = FakeParams()
  assert models.effective_sha(p, models.SPRINGBOCK) == models.SPRINGBOCK
  p.put_bool(OPTION, True)
  assert models.effective_sha(p, models.SPRINGBOCK) == PARALLAX_SHA
  assert models.effective_sha(p, models.FAIRY) == models.FAIRY
  assert PARALLAX_SHA == '74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9'
  assert PARALLAX_BYTES == 766236295
  registry = models.DrivingModels(p)
  p.put(bridge.MODEL_KEY, {'sha256': models.FAIRY})
  assert not registry.orin_noo_v8()
  p.put(bridge.MODEL_KEY, {'sha256': PARALLAX_SHA})
  assert registry.orin_noo_v8()
  p.put_bool(OPTION, False)
  assert not registry.orin_noo_v8()
  p.put_int('SsikssikCruiseMode', 2)
  assert models.effective_sha(p, models.SPRINGBOCK) == PARALLAX_SHA


@pytest.mark.parametrize('host', [{}, {KEY: True}, {KEY: models.SPRINGBOCK}])
def test_legacy_host_or_wrong_identity_cannot_answer_noo(host):
  client = client_for()
  with answer(client, host), pytest.raises(LinkError):
    client.hello()
  assert client.t.send_json.call_args.args[2]['client'][KEY] == PARALLAX_SHA
  assert not client.orin_noo_v8
  with pytest.raises(LinkError):
    ensure(client, make_parallax_spec())
  client.t.send.assert_not_called()


def test_noo_reconnect_clears_last_frame_and_capability():
  client = ready()
  warped = bytes(client.spec.warped_nbytes)
  seq = client.infer_begin(warped, bytes(48), frame_id=7, reset=True, noo_v8=EMPTY)
  raw = np.arange(22206, dtype=np.float32)
  np.testing.assert_array_equal(client._take_reply(reply(seq, 7, raw)), raw)
  with answer(client, {}), pytest.raises(LinkError):
    client.hello()
  assert client.last_output is None and not client.orin_noo_v8
  with pytest.raises(LinkError):
    client.infer_begin(warped, bytes(48), frame_id=8)
  client.request_noo_v8 = False
  with answer(client, {}):
    client.hello()
  ensure(client, make_parallax_spec())
  assert KEY not in client.t.send_json.call_args_list[-2].args[2]['client']
  seq = client.infer_begin(warped, bytes(48), frame_id=9, reset=True)
  parts = client.t.send.call_args.args[2]
  assert len(parts) == 3 and P.unpack_infer_req(parts[0])[1] == 5
  np.testing.assert_array_equal(client._take_reply(reply(seq, 9, raw[:22040])), raw[:22040])


def test_noo_rejects_wrong_graph_or_layout():
  client = ready()
  spec = client.spec
  bad_inputs = {'desire': (47,), 'traffic_convention': (2,), 'action_t': (1, 1), 'new_img': (2, 6, 256, 128)}
  for bad in (make_springbok_spec(), replace(spec, output_shapes={**spec.output_shapes, 'outputs': (1, 22240)}),
              replace(spec, frame_skip=2), *(replace(spec, input_shapes={**spec.input_shapes, k: v}) for k, v in bad_inputs.items())):
    with pytest.raises(LinkError):
      ensure(client, bad)


@pytest.mark.parametrize('enabled', [False, True])
@pytest.mark.parametrize('preloaded', [False, True])
def test_noo_wire_shapes_and_opt_in(enabled, preloaded):
  client = ready(enabled)
  assert client.orin_noo_v8 == enabled
  warped = None if preloaded else bytes(client.spec.warped_nbytes)
  extra = EMPTY if enabled else None
  seq = client.infer_begin(warped, bytes(48), frame_id=7, reset=True, preloaded=preloaded, noo_v8=extra)
  parts = client.t.send.call_args.args[2]
  assert P.unpack_infer_req(parts[0])[1] == 5 + 64 * enabled + 8 * preloaded
  assert len(parts) == 3 - preloaded + enabled
  assert bytes(parts[-1]) == (EMPTY if enabled else bytes(48))
  raw = np.arange(22040 + 166 * enabled, dtype=np.float32)
  np.testing.assert_array_equal(client._take_reply(reply(seq, 7, raw)), raw)
  with pytest.raises(LinkError):
    client.infer_begin(warped, bytes(48), preloaded=preloaded, noo_v8=None if enabled else EMPTY)


@pytest.mark.parametrize('count', [22040, 22205, 22207])
def test_noo_requires_exact_reply_length(count):
  client = ready()
  seq = client.infer_begin(bytes(client.spec.warped_nbytes), bytes(48), frame_id=3, reset=True, noo_v8=EMPTY)
  with pytest.raises(LinkError):
    client._take_reply(reply(seq, 3, np.zeros(count, dtype=np.float32)))
  assert client.dead and client.last_output is None


def test_noo_rejects_wrong_map_and_datagrams():
  client = ready()
  for kwargs in ({'noo_v8': EMPTY[:-1]}, {'noo_v8': EMPTY, 'nav_map': bytes(65536)}):
    with pytest.raises(LinkError):
      client.infer_begin(bytes(client.spec.warped_nbytes), bytes(48), **kwargs)
  client.t.datagrams = True
  with pytest.raises(LinkError):
    client.infer_begin(bytes(client.spec.warped_nbytes), bytes(48), noo_v8=EMPTY)
  client.t.send.assert_not_called()


def test_parked_renegotiation():
  registry = Mock()
  run = NS(parts=NS(models=registry), client=Mock(), loan=None)
  for wanted in (True, False):
    registry.orin_noo_v8.return_value = wanted
    ProvisioningRun.hello(run)
    assert run.client.request_noo_v8 is wanted


def model_state():
  client = ready()
  face = NS(constants=None, lat_smooth_seconds=0., long_smooth_seconds=.3,
            get_action_from_model=None, desire_len=8, parser=Parser)
  warp = Mock(output=bytes(client.spec.warped_nbytes))
  return JetlinkModelState(client, client.spec, warp, face=face, log=Mock(), event=Mock())


def test_map_input_expiry_and_route_id():
  model = model_state()
  maps = MapInput(nav_command_enabled=False)
  image = np.arange(65536, dtype=np.uint8).reshape(256, 256)
  route = 0xfedcba9876543210
  maps.client = Mock(timestamp_eof=19_950_000_000, timestamp_sof=route)
  maps.client.recv.side_effect = [NS(width=256, height=256, data=image.tobytes()), None]
  sm = Mock(valid={'navInstructionCarrot': True, 'navRoute': True}, recv_time={'navInstructionCarrot': 19.9})
  sm.__getitem__ = Mock(return_value=NS(carrotRouteId=route))
  with patch('openpilot.selfdrive.navigation.map_client.time', NS(monotonic=lambda: 20.)):
    inputs = maps.update(model, sm, 7.)
  inputs['navigation'][10] = 1.
  nav = model.orin_noo
  nav.motion = (1, 20_000_000_000, 7., 0.)
  with patch('openpilot.selfdrive.modeld.jetlink.orin_noo.time', NS(monotonic_ns=lambda: 20_000_000_000)):
    packet = nav.pack(inputs, True)
    assert nav.route == (route, 10)
    assert np.frombuffer(packet, '<f4', 5).tolist() == [7., 0xfedc, 0xba98, 0x7654, 0x3210]
    np.testing.assert_array_equal(np.frombuffer(packet, '<f4', 47, 20), inputs['navigation'])
    assert packet[208:] == image.tobytes()
    assert not any(nav.pack(inputs, False)[208:])
    assert nav.route is None
  with patch('openpilot.selfdrive.navigation.map_client.time', NS(monotonic=lambda: 20.1)):
    inputs = maps.update(model, sm, 7.)
  with patch('openpilot.selfdrive.modeld.jetlink.orin_noo.time', NS(monotonic_ns=lambda: 20_450_000_000)):
    assert not any(nav.pack(inputs, False)[208:])
  nav.motion = None
  assert nav.pack(inputs, False) == EMPTY


def test_corrected_lateral_only_and_bad_responses():
  nav = OrinNavigation()
  raw = np.arange(22206, dtype=np.float32)
  expected = raw[:22040].copy()
  indices = [917 + 15 * i + j for j in (1, 4, 7, 11, 14) for i in range(33)] + [2062]
  assert LATERAL == indices
  expected[indices] = raw[22040:]
  result = nav.merge(raw)
  np.testing.assert_array_equal(result, expected)
  result[:] = 0.
  np.testing.assert_array_equal(raw, np.arange(22206))
  np.testing.assert_array_equal(nav.row, expected[:2066])
  for bad in (raw[:-1], raw.reshape(2, -1), np.where(raw == raw[-1], np.nan, raw)):
    with pytest.raises(ValueError):
      nav.merge(bad)


def test_noo_preserves_local_parallax_and_never_reuses_held_result():
  model = model_state()
  reference = ParallaxRunner(context=V4Context(max_bridge=1), heads=V4Head())
  frames = {k: NS(data=bytes(64)) for k in ('img', 'big_img')}
  transforms = {k: np.eye(3, dtype=np.float32) for k in frames}
  rng = np.random.default_rng(12)
  for i in range(34):
    ts = 20_000_000_000 + i * 50_000_000
    model.orin_noo.motion = (i, ts, 13., 0.)
    stock = rng.normal(0., .1, 22040).astype(np.float32)
    expected = reference.step_output(i, ts, 13., 0., False, False, stock.copy())
    raw = np.concatenate([stock, stock[LATERAL] + np.float32(.3)])
    inputs = {'desire_pulse': np.zeros(8, dtype=np.float32), 'traffic_convention': np.array([1., 0.], dtype=np.float32),
              'action_t': np.array([.2, .3], dtype=np.float32), '_parallax_req': (2, 13., 0., False, False, i, ts, False)}
    model.prepare(frames, transforms, inputs)
    model.send()
    parts = model.client.t.send.call_args.args[2]
    assert len(parts[-1]) == 65744 and np.frombuffer(parts[-1], '<f4', 1)[0] == 13.
    assert bool(P.unpack_infer_req(parts[0])[1] & P.Flag.RESET_QUEUES) == (i == 0)
    msg = reply(model._frame.seq, model._frame_id, raw)
    with patch.object(model.client, '_expect', return_value=msg):
      outputs = model.end()
    assert not model._can_hold
    np.testing.assert_array_equal(model.client.last_output, raw)
    if i >= 30:
      px = outputs['_parallax']
      assert outputs['_noo'][2] == px[0] == 2
      assert px[1] == pytest.approx(expected.acceleration)
      assert px[2] == pytest.approx(expected.curvature)
      assert bool(px[3]) == expected.should_stop
  repeated = model._outputs(model.client.last_output)
  assert '_noo' not in repeated and '_parallax' not in repeated


def test_join_requested_noo_cannot_use_old_server_or_standin():
  from jetlink.openpilot.link import open_link
  parts, link = Mock(), Mock()
  parts.models.orin_noo_v8.return_value = True
  parts.models.hello_pick.return_value = None
  client = client_for(False)
  with patch('jetlink.openpilot.link.connect_patiently', return_value=client), answer(client, {}), pytest.raises(LinkError):
    open_link(parts, link)
  assert client.t.send_json.call_args.args[2]['client'][KEY] == PARALLAX_SHA
  link.close.assert_called_once()
  parts.models.adopt.assert_not_called()


def test_map_service_requires_usb_running_parallax_and_opt_in():
  p = FakeParams()
  with patch('jetlink.openpilot.status.runtime', return_value=NS(active=True, sha256=PARALLAX_SHA)) as runtime:
    assert not bridge.n16_map_active(p)
    p.put_bool(bridge.USB_KEY, True)
    assert not bridge.n16_map_active(p)
    p.put_bool(OPTION, True)
    assert bridge.n16_map_active(p)
    runtime.return_value.active = False
    assert not bridge.n16_map_active(p)
    runtime.return_value = NS(active=True, sha256=models.FAIRY)
    assert not bridge.n16_map_active(p)
