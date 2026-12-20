"""ModelState interface for the isolated internal execution process."""
import hashlib
import json
import mmap
import os
from pathlib import Path
import selectors
import subprocess
import sys
import tempfile
import time

import numpy as np

from openpilot.selfdrive.modeld.cheddar_runtime import RUNTIMES
from openpilot.selfdrive.modeld.helpers import get_tg_input_devices
from openpilot.selfdrive.modeld.output_validation import validate_compiled_output
from openpilot.selfdrive.modeld.parse_model_outputs import Parser
from openpilot.system.camerad.cameras.nv12_info import get_nv12_info


SCARAB_DIR = Path(__file__).resolve().parents[3] / 'rust/bin/scarab'
SCARAB_PKL = '6934f1eca13fa415150729bebac95cc483ebbbba5726fc2dd5e51e922b1c1e0e'


def scarab_worker(kind, device, size, pkl_path):
  # Device-local opt-in. A rebuild, a different camera or a missing installation
  # keeps the original worker for the whole session, including Jetlink fallback.
  if kind != 'scarab' or device != 'QCOM' or size != (1344, 760) or os.getenv('SSIKSSIK_RUST') != 'estimators':
    return None
  marker = SCARAB_DIR / 'enabled.sha256'
  if not marker.is_file():
    return None
  from openpilot.common.file_chunker import open_file_chunked
  from openpilot.selfdrive.ssikssik.bluetooth.support import c4_variant
  try:
    if c4_variant() != '20.8-ssikssik-bt2':
      return None
    if Path('/sys/class/kgsl/kgsl-3d0/gpu_model').read_text().strip() != 'Adreno630v2':
      return None
    worker = SCARAB_DIR / 'ssikssik-scarab'
    with worker.open('rb') as f:
      expected = hashlib.file_digest(f, 'sha256').hexdigest()
    if marker.read_text().strip() != f'{expected}  {worker.name}':
      return None
    with open_file_chunked(pkl_path) as f:
      if hashlib.file_digest(f, 'sha256').hexdigest() != SCARAB_PKL:
        return None
    return worker
  except (OSError, ValueError):
    return None


def copy_camera_frame(destination, buffer, width, height):
  """Keep the existing PC camera's tightly packed NV12 compatibility."""
  stride, yh, uvh, _ = get_nv12_info(width, height)
  source = np.frombuffer(buffer.data, np.uint8)
  src_stride = getattr(buffer, 'stride', stride)
  src_uv = getattr(buffer, 'uv_offset', stride * yh)
  if src_stride == stride and src_uv == stride * yh and source.size >= destination.size:
    np.copyto(destination, source[:destination.size])
    return
  if src_stride < width or src_uv < src_stride * height or source.size < src_uv + src_stride * (height // 2):
    raise ValueError('incomplete internal camera frame')
  destination[:] = 0
  y = destination[:stride * yh].reshape(yh, stride)
  uv = destination[stride * yh:].reshape(uvh, stride)
  y[:height, :width] = source[:src_stride * height].reshape(height, src_stride)[:, :width]
  uv[:height // 2, :width] = source[src_uv:src_uv + src_stride * (height // 2)].reshape(height // 2, src_stride)[:, :width]


class CheddarModelState:
  _reset_pending = False
  vision_input_names = ('img', 'big_img')
  usbgpu = False
  isolated_runtime = True
  signal_shadow = None  # The optional observer's CD210 feature contract is incompatible.

  def __init__(self, cam_w, cam_h, pkl_path, kind='cheddar'):
    spec = RUNTIMES[kind]
    self.kind = kind
    self.output_count = spec.output_count
    self.k_navigation = kind == 'k-model'
    self.camera_size = cam_w, cam_h
    self.process = self.shared = self.file = None
    self.views = {}
    self.output = None
    self.prev_desire = np.zeros(8, np.float32)
    self.parser = Parser()
    try:
      self.file = tempfile.NamedTemporaryFile(prefix='carrot-internal-', delete=False)
      worker = Path(__file__).with_name('cheddar_worker.py')
      device = get_tg_input_devices('openpilot.selfdrive.modeld.modeld', False)['WARP_DEV']
      # The device file stores the backend name, while Linux compilation uses
      # the LLVM renderer. Preserve that choice for runtime transfer kernels.
      if device == 'CPU' and sys.platform != 'darwin':
        device = 'CPU:LLVM'
      self.inference_timeout = .15 if device.split(':')[0] == 'QCOM' else 10
      env = os.environ | {'DEV': device, 'IMAGE': '1', 'FLOAT16': '1', 'NOLOCALS': '1',
                          'JIT_BATCH_SIZE': '0', 'OPENPILOT_HACKS': '1'}
      native = scarab_worker(kind, device, self.camera_size, pkl_path)
      if native is not None:
        try:
          self.process = subprocess.Popen([str(native), self.file.name], stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, env=env)
          info = json.loads(self._receive(10))
          stride, y_rows, uv_rows, _ = get_nv12_info(cam_w, cam_h)
          frame_bytes = stride * (y_rows + uv_rows)
          packed_bytes = 2 * frame_bytes + (2 * 9 + 8 + 2 + 2) * 4
          if (not isinstance(info, dict) or info.get('backend') != 'rust-scarab' or info.get('checkpoint') != RUNTIMES[kind].checkpoint
              or info.get('output_count') != 2580 or info.get('frame_size') != frame_bytes or info.get('input_bytes') != packed_bytes
              or info.get('size') != packed_bytes + 2580 * 4 or os.fstat(self.file.fileno()).st_size != info['size']):
            raise ValueError('unexpected Rust Scarab worker')
        except (OSError, ValueError, RuntimeError) as exc:
          print(f'Scarab native startup failed, using original worker ({type(exc).__name__})', file=sys.stderr)
          self._stop_worker()
          self.file.truncate(0)
      if self.process is None:
        self.process = subprocess.Popen([sys.executable, str(worker), str(pkl_path), self.file.name, str(cam_w), str(cam_h), kind],
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, env=env)
        info = json.loads(self._receive(110))
      self.worker_info = info
      if info['checkpoint'] != spec.checkpoint or info['output_count'] != self.output_count:
        raise ValueError('internal worker model contract mismatch')
      self.shared = mmap.mmap(self.file.fileno(), info['size'])
      if info.get('backend') == 'rust-scarab':
        # Both processes have the file open. Never leave camera buffers behind on parent loss.
        Path(self.file.name).unlink(missing_ok=True)
      self.views = {name: np.ndarray(spec['shape'], np.dtype(spec['dtype']), buffer=self.shared, offset=spec['offset'])
                    for name, spec in info['layout'].items()}
      nav_shapes = {name: self.views[name].shape for name in ('nav_map', 'navigation') if name in self.views}
      expected = {'nav_map': (1, 1, 256, 256), 'navigation': (1, 47)} if self.k_navigation else {}
      if nav_shapes != expected or any(self.views[name].dtype != np.float32 for name in nav_shapes):
        raise ValueError('internal worker navigation contract mismatch')
      self.output = np.ndarray((info['output_count'],), np.float32, buffer=self.shared, offset=info['input_bytes'])
      self.frame_size = info['frame_size']
      self.input_shapes = {name: [self.frame_size] for name in self.vision_input_names}
      self.output_slices = {name: slice(*value) for name, value in info['output_slices'].items()}
    except BaseException:
      self.close()
      raise

  def _receive(self, timeout):
    with selectors.DefaultSelector() as selector:
      selector.register(self.process.stdout, selectors.EVENT_READ)
      deadline, response = time.monotonic() + timeout, b''
      while time.monotonic() < deadline:
        if selector.select(max(0, deadline - time.monotonic())):
          chunk = os.read(self.process.stdout.fileno(), 16384)
          if not chunk:
            raise RuntimeError(f'internal model worker exited ({self.process.poll()})')
          response += chunk
          if len(response) > 32768:
            raise ValueError('oversized internal worker response')
          if response.endswith(b'\n'):
            return response
    raise TimeoutError('internal model worker timed out')

  def _start_reset(self):
    # Single writer, one outstanding byte. The worker clears both GPU history
    # banks and the shared frame file before replying. Only reset() consumes Z.
    if not self._reset_pending:
      if self.process.stdin.write(b'z') != 1:
        raise OSError('incomplete internal reset request')
      self._reset_pending = True

  def prepare_standby_reset(self):
    if self.worker_info.get('backend') == 'rust-scarab':
      self._start_reset()

  def reset(self):
    try:
      self._start_reset()
      if self._receive(1) != b'Z\n':
        raise RuntimeError('invalid internal reset response')
      self._reset_pending = False
      self.prev_desire[:] = 0
    except BaseException:
      self.close()
      raise

  def run(self, bufs, transforms, inputs, prepare_only):
    # Also fence direct callers that resume without a JetLink demotion.
    if self._reset_pending:
      self.reset()
    try:
      for name in self.vision_input_names:
        copy_camera_frame(self.views[name], bufs[name], *self.camera_size)
      desire = np.asarray(inputs['desire_pulse']).copy()
      desire[0] = 0
      if 'nav_map' in self.views:
        # A missing or expired route must not reuse the previous shared buffer.
        self.views['nav_map'][:] = inputs.get('nav_map', 0)
        self.views['navigation'][:] = inputs.get('k_navigation', 0)
        if 'nav_map' in inputs:
          desire[[1, 2, 5, 6]] = 0  # upstream K-model, preserve lane changes
      self.views['desire'][:] = np.where(desire - self.prev_desire > .99, desire, 0)
      self.prev_desire[:] = desire
      for name in ('traffic_convention', 'action_t'):
        self.views[name][:] = inputs[name]
      self.views['tfm'][:] = transforms['img']
      self.views['big_tfm'][:] = transforms['big_img']
      self.process.stdin.write(b'r')
      if self._receive(self.inference_timeout) != b'1\n':
        raise RuntimeError('invalid internal inference response')
      result = self.output.copy()
      validate_compiled_output(result, self.output_count)
    except BaseException:
      self.close()
      raise
    # Cheddar/Scarab advance image/desire/feature history together inside ONNX. Even
    # catch-up calls produce a complete current-frame policy, as upstream does.
    raw = result.copy() if os.getenv('SEND_RAW_PRED') else None
    outputs = self.parser.parse_outputs({name: result[np.newaxis, section] for name, section in self.output_slices.items()})
    if os.getenv('SEND_RAW_PRED'):
      outputs['raw_pred'] = raw
    return outputs

  def _stop_worker(self):
    process, self.process = self.process, None
    if process is not None:
      if process.poll() is None:
        process.kill()
      try:
        process.wait(timeout=.2)
      except subprocess.TimeoutExpired:
        # No new context is opened in this instance after any failure.
        pass
      process.stdin.close()
      process.stdout.close()

  def close(self):
    self._stop_worker()
    self.views.clear()
    self.output = None
    if self.shared is not None:
      self.shared.close()
      self.shared = None
    if self.file is not None:
      self.file.close()
      Path(self.file.name).unlink(missing_ok=True)
      self.file = None

  def __del__(self):
    if getattr(self, 'process', None) is not None:
      self.close()
