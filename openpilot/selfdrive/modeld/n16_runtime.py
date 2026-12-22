"""C3-family transfer path for the pinned d3f09c9b persistent-buffer ABI only."""
import os
import pickle
import struct
import time

import numpy as np

from openpilot.selfdrive.modeld.egpu_usb_wait import RUNTIME_SHA

N16_SHA = '52205044e136efb64a6a841c9b016cf35b1db81186dd0f941b62eee5ebdcde24'
MIB = 1024**2
CHUNK = 8 * MIB


def enabled(manifest, width, height):
  return ((width, height) == (1928, 1208) and manifest.get('format') == 'comma-generic-onnx' and
          manifest.get('serialization') == 'persistent-buffer-v1' and manifest.get('pickle', {}).get('sha256') == N16_SHA and
          manifest.get('runtime', {}).get('sha256') == RUNTIME_SHA)


def arena_layout(stream):
  size, = struct.unpack('<q', stream.read(8))
  remaining = os.fstat(stream.fileno()).st_size - 8 - size
  if size <= 0 or remaining <= 0:
    raise ValueError('invalid N16 arena layout')
  return size, remaining


def required_memory(path):
  with path.open('rb') as stream:
    opcodes, _ = arena_layout(stream)
  # Keep headroom for the live internal model, Python/JIT and temporary metadata.
  # The weight arena lives on AMD; only a single transfer chunk is resident here.
  return max(1280 * MIB, 1024 * MIB + 3 * opcodes + CHUNK)


def load_streamed(stream):
  """Same persistent IDs as upstream load_pickle; caller verifies the artifact first."""
  from tinygrad import Device
  from tinygrad.device import Buffer

  size, remaining = arena_layout(stream)
  opcodes = stream.read(size)
  if len(opcodes) != size:
    raise EOFError('short N16 metadata')
  arena = Buffer(Device.DEFAULT, remaining, preallocate=True)
  staging = memoryview(bytearray(min(CHUNK, remaining)))
  for offset in range(0, remaining, CHUNK):
    data = staging[:remaining - offset]
    if stream.readinto(data) != len(data):
      raise EOFError('short N16 weights')
    src = Buffer('NPY', len(data), opaque=data)
    arena.view(len(data), offset).ensure_allocated().copy_from(src)
    Device[Device.DEFAULT].synchronize()  # never overwrite an in-flight source

  from io import BytesIO
  reader = pickle.Unpickler(BytesIO(opcodes))
  reader.persistent_load = lambda pid: arena.view(*pid)
  return reader.load()


class OutputReader:
  """Reuse the same private NPY destination as tinygrad Buffer.as_memoryview."""
  def __init__(self, tensor, device):
    from tinygrad import Device
    from tinygrad.device import Buffer

    self.source = tensor._buffer()
    reference = tensor.numpy().reshape(-1)
    self.host = np.empty_like(reference)
    if self.host.nbytes != self.source.nbytes:
      raise ValueError('N16 output storage mismatch')
    self.target = Buffer('NPY', self.host.nbytes, opaque=memoryview(self.host).cast('B'))
    self.sync = Device[device].synchronize
    actual, _ = self.read(lambda _: None)
    if not np.array_equal(reference, actual, equal_nan=True):
      raise ValueError('N16 output transfer mismatch')

  def read(self, progress):
    progress('gpu_wait')
    start = time.monotonic()
    self.sync()
    ready = time.monotonic()
    progress('output_read')
    cpu = time.thread_time()
    self.target.copy_from(self.source)
    return self.host, {'gpu_wait_ms': (ready - start) * 1000, 'usb_download_ms': (time.monotonic() - ready) * 1000,
                       'usb_download_cpu_ms': (time.thread_time() - cpu) * 1000}
