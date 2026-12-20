from io import BytesIO
import hashlib
import os
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest

from openpilot.common import big_model_catalog as catalog
from openpilot.selfdrive.modeld import big_model, model_library, spt_catalog, spt_runtime as spt
from openpilot.selfdrive.modeld.precompiled_model import validate_catalog


def test_selection_preserves_jetson_and_protects_shared_cache(tmp_path, monkeypatch):
  monkeypatch.setenv('CARROT_BIG_MODEL_DIR', str(tmp_path))
  monkeypatch.setattr(catalog, 'boot_id', lambda: 'initial')
  catalog.select('flip-flop')
  catalog.freeze_boot()
  available = catalog.available()
  assert len({row['egpu']['sha256'] for row in available.values()}) == 41
  assert len(spt.pins()) == 33
  for key, row in available.items():
    if not row.get('egpu_only'):
      continue
    catalog.select(key)
    monkeypatch.setattr(catalog, 'boot_id', lambda key=key: key)
    assert catalog.freeze_boot() == key
    assert catalog.jetson_id() == 'flip-flop' and not catalog.noo(key)
    assert big_model.fetch_manifest(row['manifest_url']).sha256 == row['egpu']['sha256']
  catalog.select('md-v3-egpu')
  target = model_library.paths('md-v3')[0]
  target.write_bytes(b'active')
  with pytest.raises(ValueError, match='protected'):
    model_library._remove_cache('md-v3')
  catalog.select('n16')
  assert model_library.reconcile_retired(SimpleNamespace(get_bool=lambda key: key == 'IsOffroad')) == []
  assert target.read_bytes() == b'active'


@pytest.mark.parametrize('digest', spt.pins())
def test_source_pins(digest):
  pin = spt.pins()[digest]
  value = spt_catalog.catalog_for(digest)
  assert validate_catalog(value, digest, pin['url']) == value
  for field in ('runtime', 'pickle', 'serialization', 'model_sha256'):
    with pytest.raises(ValueError):
      validate_catalog({**value, field: 'changed'}, digest, pin['url'])
  with pytest.raises(ValueError):
    validate_catalog(value, digest, pin['url'] + '.other')


def test_reject_corruption():
  pin = next(iter(spt.pins().values()))
  for raw in (b'', b'SPTGPLN1' + (1).to_bytes(8, 'little') + b'{'):
    with pytest.raises(ValueError):
      spt.read_header(BytesIO(raw), pin, (1344, 760))
  with pytest.raises(ValueError):
    spt.read_segment(BytesIO(b'abc'), 0, (0, 4))
  with pytest.raises(ValueError, match='checksum'):
    spt.read_programs({'calls': [{'kind': 'program', 'lib': [0, 1]}]}, hashlib.sha256(b'x').hexdigest(), lambda span: b'y')


def test_reference_exception_does_not_apply_to_live_frames():
  values = np.array([np.nan, 1], np.float32)
  spt.validate_reference(values.tobytes(), values.tobytes(), nan_prefix=1)
  with pytest.raises(ValueError):
    spt.validate_reference(values.tobytes(), values.tobytes())
  with pytest.raises(ValueError):
    spt.validate_compiled_output(values, 2)
  with pytest.raises(ValueError):
    spt.validate_reference(b'x', b'y', image=True)


@pytest.mark.parametrize('count', [2580, 18452])
def test_legacy_layout(count):
  packed, views = spt.legacy_layout(1024, count)
  views['prev_feat'][:] = np.arange(count, dtype=np.float32)[spt.output_slices(count)['hidden_state']]
  assert np.frombuffer(packed, np.float32, count=1, offset=120)[0] == 2066
  assert packed[-2048:].sum() == 0


@pytest.mark.skipif('SPT_FIXTURES' not in os.environ, reason='requires pinned runtime and model ranges')
def test_all_plans():
  from openpilot.system.camerad.cameras.nv12_info import get_nv12_info
  from openpilot.selfdrive.modeld.parse_model_outputs import Parser
  root = Path(os.environ['SPT_FIXTURES'])
  total = 0
  for i, pin in enumerate(spt.pins().values()):
    for j in range(len(pin['kernels'])):
      with (root / f'{i:02}.raw').open('rb') as stream:
        h, _, checksum = spt.read_header(stream, pin, [(1344, 760), (1928, 1208)][j])
      sizes = spt.slots(h)
      for path, tensor, _ in h['check']['inputs']:
        a, b = tensor['data']
        assert sizes[path[-1]] == b - a
      if h['returns']['tensors']:
        stride, y, uv, _ = get_nv12_info(*[(1344, 760), (1928, 1208)][j])
        packed, _ = spt.legacy_layout(stride * (y + uv), h['check']['outputs'][0]['shape'][-1])
        assert sizes['packed_npy_inputs'] == packed.nbytes
      else:
        for key in spt.OUTPUTS[1:]:
          assert sizes[key] == sizes[key[5:]]
      start = min(c['lib'][0] for c in h['calls'] if 'lib' in c)
      with (root / f'{i:02}.kern{j}').open('rb') as stream:
        libs = spt.read_programs(h, checksum, lambda span, start=start: spt.read_segment(stream, -start, span))
      assert spt.compile_plan(h, libs).src
      ref = (root / f'{i:02}.ref{j}').read_bytes()
      assert len(ref) == np.prod(h['check']['outputs'][0]['shape']) * 4
      spt.validate_reference(ref, ref, nan_prefix=pin.get('reference_nan_prefix', 0))
      raw = np.frombuffer(ref, np.float32).copy()
      parsed = Parser().parse_outputs({k: raw[None, section] for k, section in spt.output_slices(raw.size).items()})
      assert parsed['plan'].shape == (1, 33, 15)
      total += 1
  assert total == 46
