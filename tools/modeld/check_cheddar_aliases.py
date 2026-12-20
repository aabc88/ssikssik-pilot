"""Compare actual compiled internal model aliases with separate state destinations."""
import argparse
from pathlib import Path

import numpy as np

from openpilot.selfdrive.modeld.cheddar_runtime import RUNTIMES, activate, load_bundle


def check(path, kind=None):
  kind = kind or ('k-model' if 'k-model' in path.name else 'scarab' if 'scarab' in path.name else 'cheddar')
  spec = RUNTIMES[kind]
  activate(path.parent / '.cheddar-runtime', spec)
  from tinygrad import Tensor
  from openpilot.selfdrive.modeld.cheddar_adapter import CheddarAdapter

  candidate = CheddarAdapter(load_bundle(path), 1928, 1208, spec)
  reference = CheddarAdapter(load_bundle(path), 1928, 1208, spec)
  for adapter in (candidate, reference):
    adapter.bind_shared(adapter.packed)
    adapter.views['traffic_convention'][:] = [1, 0]
    adapter.views['action_t'][:] = [.3, .3]
    for name in ('tfm', 'big_tfm'):
      adapter.views[name][:] = np.diag([1928 / 512, 1208 / 256, 1]).astype(np.float32)
  for name, next_name in reference.state_pairs.items():
    shape, dtype, device = reference.specs[name]
    reference.outputs[next_name] = Tensor(np.zeros(shape, dtype=dtype), device=device).realize()
  for index in range(40):
    for adapter in (candidate, reference):
      if 'nav_map' in adapter.views:
        adapter.views['nav_map'][:, :, :, 100:140] = 210 + index
        adapter.views['navigation'][0, 10] = 1
        adapter.views['navigation'][0, -1] = np.log1p((100 - index) / 100)
      adapter.views['img'][:] = 80 + index % 11
      adapter.views['big_img'][:] = 120 + index % 7
      adapter.views['desire'][:] = 0
      adapter.views['desire'][1] = int(index % 15 == 0)
    actual, expected = candidate.run().copy(), reference.run().copy()
    for name, next_name in reference.state_pairs.items():
      if reference.separate_outputs:
        # run() has already swapped these buffers. Force a copy into the
        # original destinations for comparison with the production swap.
        reference.outputs[next_name]._buffer().copy_from(reference.queues[name]._buffer())
        reference.outputs[next_name], reference.queues[name] = reference.queues[name], reference.outputs[next_name]
      else:
        reference.queues[name]._buffer().copy_from(reference.outputs[next_name]._buffer())
    np.testing.assert_array_equal(actual, expected, err_msg=f'recurrent frame {index}')
  print(f'{kind.capitalize()} actual model: 40 production and separately copied recurrent frames match exactly', flush=True)


if __name__ == '__main__':
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('model', type=Path)
  parser.add_argument('--kind', '--key', choices=RUNTIMES)
  args = parser.parse_args()
  check(args.model, args.kind)
