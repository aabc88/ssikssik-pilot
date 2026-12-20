"""Source pins for the two sunnypilot Chestnut plan generations."""
from functools import lru_cache
import json
from pathlib import Path

# The same tinygrad HCQ2 runtime used by the Springbok worker. The SPT files
# provide only AMD programs and data. Never import code from their server.
RUNTIME = {
  'url': 'https://upload.shind0.synology.me/models/comma4-big-springbock-165e00a3/precompiled-runtime.tar.gz',
  'size': 3001284,
  'sha256': 'f0660608e381557aa51103b8cc4c3058826caac87da707f9c830a2bd6e3cd5bf',
}


@lru_cache(maxsize=1)
def pins():
  rows = json.loads(Path(__file__).with_name('model_catalog').joinpath('spt.json').read_text())
  return {p['sha256']: p for p in rows}


def manifest(digest):
  pin = pins()[digest]
  return {'model_id': 'spt-' + digest[:12], 'filename': 'driving_tinygrad.pkl',
          **{k: pin[k] for k in ('size', 'sha256', 'url')}}


def catalog_for(digest):
  model = manifest(digest)
  return {'protocol': 1, 'format': 'comma-generic-onnx', 'serialization': 'SPTGPLN1',
          'model_sha256': digest, 'model_checkpoint': model['model_id'], 'gpu_arch': 'gfx1200',
          'frame_skip': 4, 'camera_resolutions': [[1928, 1208], [1344, 760]],
          'pickle': {k: model[k] for k in ('size', 'sha256', 'url')}, 'runtime': RUNTIME.copy()}


def validate(value, digest, url):
  if digest not in pins() or url != pins()[digest]['url']:
    raise ValueError('unknown SPT model or download origin')
  expected = catalog_for(digest)
  if any(value.get(k) != v for k, v in expected.items()):
    raise ValueError('SPT artifact differs from source pin')
  return expected
