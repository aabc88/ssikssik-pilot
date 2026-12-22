import copy
import json
from pathlib import Path
from types import SimpleNamespace
import sys

import numpy as np
import pytest

from openpilot.selfdrive.modeld.precompiled_artifact import load_artifact, prepare_jit
from openpilot.selfdrive.modeld.generic_model_runtime import model_metadata
from openpilot.selfdrive.modeld.precompiled_model import validate_catalog
from openpilot.selfdrive.modeld.parse_model_outputs import Parser


@pytest.mark.parametrize('fixture,checkpoint_id', [('mdm2_metadata.json', '870a4823-d2ec-4b9a-8015-b947e9901fc7'),
                                                  ('mdm_retrained_metadata.json', '8d736683-fed4-4e48-96fd-eae5d9d5bc56'),
                                                  ('md_v3_metadata.json', '1365126a-e71e-4778-be00-8ab92dc82c09')])
@pytest.mark.parametrize('previous_fixture', ['cinque_v3_metadata.json', 'mdm_v1_metadata.json'])
def test_mdm_contract_matches_parser_and_preserves_history(previous_fixture, fixture, checkpoint_id):
  fixtures = Path(__file__).parent / 'fixtures'
  mdm = json.loads((fixtures / fixture).read_text())
  previous = json.loads((fixtures / previous_fixture).read_text())
  checkpoint, slices, pairs, count = model_metadata(mdm)
  assert f'/{checkpoint_id}/12864' in checkpoint
  def normalize(specs):
    return {name: (shape, np.dtype(dtype), device) for name, (shape, dtype, device) in specs.items()}
  for kind in ('input_specs', 'output_specs'):
    assert normalize(mdm[kind]) == normalize(previous[kind])
  assert slices == model_metadata(previous)[1]
  assert set(pairs) == {'state_img_q', 'state_desire_q', 'state_feat_q'}
  raw = np.zeros((1, count), np.float32)
  parsed = Parser().parse_outputs({name: raw[:, section].copy() for name, section in slices.items()})
  assert parsed['plan'].shape == (1, 33, 15)
  assert np.isfinite(parsed['action']).all()


def test_persistent_loader_uses_upstream_arena_loader(monkeypatch, tmp_path):
  artifact, calls = object(), []
  def load(path, *, out_of_band):
    calls.append((path, out_of_band))
    return artifact
  monkeypatch.setitem(sys.modules, 'examples.openpilot.helpers', SimpleNamespace(load_pickle=load))
  path = tmp_path / 'model.pkl'
  assert load_artifact(path, 'persistent-buffer-v1') is artifact
  assert calls == [(path, True)]
  with pytest.raises(ValueError, match='serialization'):
    load_artifact(path, 'unknown')


def test_legacy_loader_and_trailing_data(monkeypatch, tmp_path):
  from openpilot.selfdrive.modeld.helpers import dump_oob
  path = tmp_path / 'model.pkl'
  with path.open('wb') as stream:
    dump_oob({'metadata': 'old format'}, stream)
  assert load_artifact(path, 'oob-v1') == {'metadata': 'old format'}
  with path.open('ab') as stream:
    stream.write(b'unexpected')
  with pytest.raises(ValueError, match='trailing'):
    load_artifact(path, 'oob-v1')


def test_retargetable_dispatch_is_compiled_before_use(monkeypatch):
  original, compiled = object(), object()
  calls = []
  def lower(linear):
    calls.append(linear)
    return compiled
  monkeypatch.setitem(sys.modules, 'tinygrad.engine.realize', SimpleNamespace(lower_and_compile=lower))
  jit = SimpleNamespace(captured=SimpleNamespace(_linear=original))
  assert prepare_jit(jit) is jit
  assert jit.captured._linear is compiled and calls == [original]
  legacy = SimpleNamespace()
  assert prepare_jit(legacy) is legacy
  assert calls == [original]


@pytest.mark.parametrize('serialization,artifact_format,valid', [
  ('persistent-buffer-v1', 'comma-generic-onnx', True),
  ('oob-v1', 'comma-generic-onnx', True),
  ('persistent-buffer-v1', 'comma-run-model', False),
  ('unknown', 'comma-generic-onnx', False),
])
def test_catalog_serialization_is_explicit(serialization, artifact_format, valid):
  artifact = {'sha256': 'a' * 64, 'size': 1, 'url': 'artifact'}
  value = {'protocol': 1, 'format': artifact_format, 'serialization': serialization, 'gpu_arch': 'gfx1200',
           'frame_skip': 4, 'camera_resolutions': [[1928, 1208], [1344, 760]],
           'model_sha256': 'a' * 64, 'onnx_sha256': 'a' * 64,
           'pickle': copy.deepcopy(artifact), 'runtime': copy.deepcopy(artifact)}
  if valid:
    assert validate_catalog(value, 'a' * 64, 'https://nas.example/precompiled.json') is value
  else:
    with pytest.raises(ValueError, match='serialization'):
      validate_catalog(value, 'a' * 64, 'https://nas.example/precompiled.json')


def test_n16_chunk_upload_and_output_reuse(tmp_path, monkeypatch):
  import io
  import pickle
  import struct
  from openpilot.selfdrive.modeld import n16_runtime as n16

  synced = []
  class Device:
    DEFAULT = 'AMD'

    def __class_getitem__(cls, key):
      return SimpleNamespace(synchronize=lambda: synced.append(key))

  class Buffer:
    def __init__(self, device, size, opaque=None, preallocate=False):
      self.data = memoryview(bytearray(size)) if opaque is None else opaque
      self.nbytes = size

    def view(self, size, offset):
      return Buffer('AMD', size, self.data[offset:offset+size])

    def ensure_allocated(self):
      return self

    def copy_from(self, src):
      self.data[:] = src.data

  monkeypatch.setitem(sys.modules, 'tinygrad', SimpleNamespace(Device=Device))
  monkeypatch.setitem(sys.modules, 'tinygrad.device', SimpleNamespace(Buffer=Buffer))
  monkeypatch.setattr(n16, 'CHUNK', 8)
  meta = io.BytesIO()
  pack = pickle.Pickler(meta)
  pack.persistent_id = lambda v: (12, 4) if v == 'weights' else None
  pack.dump('weights')
  path = tmp_path / 'model.pkl'
  path.write_bytes(struct.pack('<q', meta.tell()) + meta.getvalue() + bytes(range(21)))
  with path.open('rb') as stream:
    weights = n16.load_streamed(stream)
  assert bytes(weights.data) == bytes(range(4, 16))
  assert synced == ['AMD'] * 3
  tensor = SimpleNamespace(_buffer=lambda: weights, numpy=lambda: np.frombuffer(weights.data, np.float32).copy())
  reader = n16.OutputReader(tensor, 'AMD')
  stages = []
  for i in range(3):
    weights.data[:] = np.full(3, i, np.float32).tobytes()
    out, metrics = reader.read(stages.append)
    assert out is reader.host and np.all(out == i)
    assert metrics['gpu_wait_ms'] >= 0 and metrics['usb_download_ms'] >= 0
  assert stages == ['gpu_wait', 'output_read'] * 3
