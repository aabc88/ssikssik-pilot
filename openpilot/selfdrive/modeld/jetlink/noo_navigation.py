"""Common camera-side readouts for signed V2 and negotiated Orin V3."""
import hashlib
from pathlib import Path
from types import SimpleNamespace

import numpy as np

from .noo_readout import Readout


class NavigationBase:
  def __init__(self):
    path = Path(__file__).parent
    for name, digest in (('weights7.json', '7099e2e266b6cad00d964ffc809c2ab41458d5be9660e0082cd2da90cda16491'),
                         ('weights8.json', 'c94e851e356e539e8b7e80667d463185040ca544353d06e9bc605e6780a1da32')):
      if hashlib.sha256((path / name).read_bytes().replace(b'\r\n', b'\n')).hexdigest() != digest:
        raise ValueError('NOO calibration mismatch')
    self.off, self.on = Readout(path), Readout(path)
    self.views = {'nav_map': np.zeros((256, 256), np.float32), 'navigation': np.zeros(47, np.float32)}
    self.motion = self.route = None

  def select(self, row, actual, curvature):
    forecast = SimpleNamespace(curvature=float(curvature)) if actual == 2 else None
    # Maintain a separate non-Parallax history. A missed deadline or a decel-only
    # section must not inject an ineligible Parallax steering prediction.
    base = self.off.select(*self.motion, row, None, self.route)
    steering = self.on.select(*self.motion, row, forecast, self.route)
    if not np.isfinite([base.curvature, steering.curvature]).all():
      raise ValueError('Non-finite NOO readout')
    return base.curvature if base.active else None, steering.curvature if steering.active else None, actual
