"""Springbok NOO v8 on JetLink V3. Never feed route corrections to Parallax."""
import time

import numpy as np

from .noo_navigation import NavigationBase


LATERAL = [917 + 15 * i + j for j in (1, 4, 7, 11, 14) for i in range(33)] + [2062]
EMPTY = bytes(52 * 4 + 65536)


class OrinNavigation(NavigationBase):
  metadata = None
  row = None

  def set_metadata(self, metadata):
    self.metadata = metadata

  def pack(self, inputs, reset):
    if reset:
      self.off.reset()
      self.on.reset()
    self.route = None
    self.row = None
    meta, self.metadata = self.metadata, None
    if self.motion is None:
      return EMPTY
    controls = np.zeros(52, dtype='<f4')
    controls[0] = self.motion[2]
    image = inputs.get('nav_map')
    command = inputs.get('navigation')
    if command is not None:
      if command.shape != (47,) or not np.isfinite(command).all():
        raise ValueError('Invalid NOO command')
      controls[5:] = command
    if (meta and 0 < meta[0] < 2**64 and 0 < meta[1] <= time.monotonic_ns() < meta[2] and
        isinstance(image, np.ndarray) and image.dtype == np.uint8 and image.shape == (256, 256)):
      controls[1:5] = [(meta[0] >> shift) & 65535 for shift in (48, 32, 16, 0)]
      cmd = controls[5:]
      if (np.count_nonzero(cmd[:-1]) == 1 and max(cmd[10], cmd[15]) == 1 and 0 <= cmd[-1] <= 1 and image.any()):
        self.route = meta[0], int(np.argmax(cmd[:-1]))
      return controls.tobytes() + image.tobytes()
    return controls.tobytes() + bytes(65536)

  def merge(self, raw):
    if raw.shape != (22040 + len(LATERAL),) or not np.isfinite(raw).all():
      raise ValueError('Invalid Orin NOO v8 response')
    corrected = raw[:22040].copy()
    corrected[LATERAL] = raw[22040:]
    # Parsing normalizes slices in place. Keep the raw corrected prefix for readout.
    self.row = corrected[:2066].copy()
    return corrected

  def predict(self, action):
    row, self.row = self.row, None
    if self.motion is None or row is None:
      self.off.reset()
      self.on.reset()
      return None
    actual, curvature = (0, 0.) if action is None else (action[0], action[2])
    result = self.select(row, actual, curvature)
    self.motion = None
    return result
