"""Execute pinned SPTGPLN1 AMD programs with the isolated Python tinygrad worker.

Only the length-prefixed JSON and its raw byte ranges are consumed. In particular,
the Python pickle in the extras section is never deserialized.
"""
import hashlib
import json
import time

import numpy as np

from openpilot.selfdrive.modeld.output_validation import validate_compiled_output
from openpilot.selfdrive.modeld.spt_catalog import pins

OUTPUTS = ('outputs', 'next_state_img_q', 'next_state_desire_q', 'next_state_feat_q')


def read_segment(stream, base, span):
  a, b = span
  if not (0 <= a < b and b - a <= 64 * 1024**2):
    raise ValueError('invalid SPT range')
  stream.seek(base + a)
  data = stream.read(b - a)
  if len(data) != b - a:
    raise ValueError('truncated SPT data')
  return data


def read_header(stream, pin, camera):
  prefix = stream.read(16)
  length = int.from_bytes(prefix[8:], 'little')
  if prefix[:8] != b'SPTGPLN1' or not 0 < length <= 2 * 1024**2:
    raise ValueError('invalid SPT header')
  raw = stream.read(length)
  if hashlib.sha256(prefix + raw).hexdigest() != pin['header']:
    raise ValueError('SPT header checksum mismatch')
  plan = json.loads(raw)
  base = (16 + length + 255) // 256 * 256
  if list(camera) not in ([1344, 760], [1928, 1208]) or base + plan['extras'][1] != pin['size']:
    raise ValueError('incompatible SPT camera or size')
  for part, checksum in zip(plan['parts'], pin['kernels'], strict=True):
    if part['key'] in ('run', list(camera)) and part['blob'] == [0, plan['extras'][1]]:
      return part['header'], base, checksum
  raise ValueError('missing SPT camera plan')


def read_programs(header, checksum, read):
  libs = {}
  sha = hashlib.sha256()
  for span in sorted({tuple(c['lib']) for c in header['calls'] if c['kind'] == 'program'}):
    libs[span] = read(span)
    sha.update(libs[span])
  if sha.hexdigest() != checksum:
    raise ValueError('SPT kernel checksum mismatch')
  return libs


def output_slices(count):
  if count not in (2580, 18452):
    raise ValueError('unsupported SPT output')
  ends = {'lane_lines': 528, 'lane_lines_prob': 536, 'road_edges': 800, 'meta': 855, 'desire_pred': 887, 'pose': 899,
              'wide_from_device_euler': 905, 'road_transform': 917, 'plan': 1907, 'lead': 2051, 'lead_prob': 2054,
              'desire_state': 2062, 'action': 2066, 'hidden_state': count-2, 'pad': count}
  return {key: slice(start, stop) for (key, stop), start in zip(ends.items(), [0, *list(ends.values())[:-1]], strict=True)}


def slots(header):
  remaining = iter(OUTPUTS)
  sizes = {}
  for idx, row in enumerate(header['inputs']):
    name = row['name'] or next(remaining)
    if idx != row['slot'] or name in sizes:
      raise ValueError('invalid SPT input bindings')
    sizes[name] = row['numel'] * {'dtypes.u8': 1, 'dtypes.uchar': 1, 'dtypes.f32': 4, 'dtypes.float': 4}[row['dtype']]
  return sizes


def compile_plan(header, libs):
  # These calls already contain gfx1200 machine code. Compile just the host
  # queue submission. PARAM addresses can change as the state buffers swap.
  from tinygrad.codegen.compile import compile_linear
  from tinygrad.dtype import dtypes
  from tinygrad.helpers import Target
  from tinygrad.uop.ops import UOp, Ops, KernelInfo, ProgramInfo

  inputs = [UOp.param(i, dtypes.u8, size, 'AMD') for i, size in enumerate(slots(header).values())]
  buffers = [UOp.new_buffer('AMD', row['nbytes'], dtypes.u8).as_extern(i + len(inputs)) for i, row in enumerate(header['buffers'])]
  calls = []
  for index, call in enumerate(header['calls']):
    if call['kind'] == 'copy' and index == 0 and call['args'][1] == {'input': 4}:
      # The packed NPY frame is uploaded directly into this destination.
      if call['args'][0]['buffer'] != 0 or call['args'][0]['offset'] != 0:
        raise ValueError('unexpected SPT copy destination')
      continue
    target = Target(**call['target'])
    if (target.device, target.arch, target.interface) != ('AMD', 'gfx1200', 'USB') or call['globals'] != list(range(len(call['args']))):
      raise ValueError('unsupported SPT kernel ABI')
    params = tuple(UOp.param(i, dtypes.u8, 1) for i in call['globals'])
    info = ProgramInfo(tuple(call['global_size']), tuple(call['local_size']), params, tuple(call['globals']),
                       tuple(call['outs']), tuple(call['ins']), target)
    program = UOp(Ops.PROGRAM, src=(UOp.sink(arg=KernelInfo(call['name'])), UOp(Ops.LINEAR, src=params),
                                   UOp(Ops.SOURCE, arg=''), UOp(Ops.BINARY, arg=libs[tuple(call['lib'])])), arg=info)
    args = []
    for arg in call['args']:
      if 'input' in arg:
        args.append(inputs[arg['input']])
      else:
        start, stop = arg['offset'], arg['offset'] + arg['nbytes']
        buf = buffers[arg['buffer']]
        if not 0 <= start < stop <= buf.max_numel():
          raise ValueError('SPT buffer view out of range')
        args.append(buf.shrink(((start, stop),)))
    calls.append(program.call(*args))
  return compile_linear(UOp(Ops.LINEAR, src=tuple(calls)), beam=0, profile=False)


def validate_reference(actual, expected, image=False, nan_prefix=0):
  if len(actual) != len(expected):
    raise ValueError('SPT reference size mismatch')
  if image:
    if bytes(actual) != expected:
      raise ValueError('SPT image state mismatch')
    return
  a, b = (np.frombuffer(data, np.float32) for data in (actual, expected))
  # Only the first BMRLNAP export has a known NaN prefix on random test inputs.
  # The live path always validates the entire output as finite.
  if not 0 <= nan_prefix < len(a) or not (np.isnan(a[:nan_prefix]).all() and np.isnan(b[:nan_prefix]).all() and
          np.isfinite(a[nan_prefix:]).all() and np.isfinite(b[nan_prefix:]).all() and
          np.allclose(a[nan_prefix:], b[nan_prefix:], atol=.001, rtol=.001)):
    raise ValueError('SPT GPU reference mismatch')


def upload(buf, data):
  from tinygrad.device import Buffer
  if len(data) != buf.nbytes:
    raise ValueError('SPT upload size mismatch')
  buf.copy_from(Buffer('NPY', buf.nbytes, opaque=np.frombuffer(data, np.uint8)))


def allocate_storage(header, stream, base):
  from tinygrad.device import Buffer
  # Group weights into aligned blocks to avoid compiling a USB copy for every
  # tiny constant. Keep distinct storage even for duplicated source ranges.
  buffers, batch = [], []
  size = 0

  def flush():
    block = Buffer('AMD', size, preallocate=True)
    data = bytearray(size)
    for offset, row in batch:
      n = row['nbytes']
      buffers.append(block.view(n, offset).ensure_allocated())
      if 'init' in row:
        a, b = row['init']
        if b - a != n:
          raise ValueError('SPT weight size mismatch')
        stream.seek(base + a)
        if stream.readinto(memoryview(data)[offset:offset+n]) != n:
          raise ValueError('truncated SPT weights')
    upload(block, data)

  for row in header['buffers']:
    n = (row['nbytes'] + 255) // 256 * 256
    if batch and size + n > 16 << 20:
      flush()
      batch, size = [], 0
    batch.append((size, row))
    size += n
  flush()
  return buffers


def legacy_layout(frame_size, count):
  # Legacy plans consume tightly packed transforms, policy, previous features
  # and two NV12 frames. The parent updates prev_feat after a valid output.
  shapes = {'tfm': (3, 3), 'big_tfm': (3, 3), 'desire': (8,), 'traffic_convention': (1, 2),
            'action_t': (1, 2), 'prev_feat': (count - 2068,), 'img': (frame_size,), 'big_img': (frame_size,)}
  packed = np.zeros(120 + 4 * (count - 2068) + 2 * frame_size, np.uint8)
  views, offset = {}, 0
  for name, shape in shapes.items():
    dtype = np.uint8 if name in ('img', 'big_img') else np.float32
    views[name] = np.ndarray(shape, dtype, buffer=packed, offset=offset)
    offset += views[name].nbytes
  return packed, views


class SPTRuntime:
  device = 'AMD'

  def __init__(self, stream, manifest, width, height, frame_info):
    from tinygrad import Device
    from tinygrad.device import Buffer
    from tinygrad.dtype import dtypes
    from tinygrad.engine.jit import CapturedJit
    from tinygrad.uop.ops import UOp
    from openpilot.selfdrive.modeld.generic_model_runtime import host_input_layout

    if Device[self.device].arch != 'gfx1200':
      raise ValueError('SPT requires gfx1200')
    pin = pins()[manifest['model_sha256']]
    self.checkpoint = manifest['model_checkpoint']
    stride, y_height, uv_height = frame_info[:3]
    self.frame_size = stride * (y_height + uv_height)
    self.input_shapes = {'img': [self.frame_size], 'big_img': [self.frame_size]}
    h, base, checksum = read_header(stream, pin, (width, height))
    libs = read_programs(h, checksum, lambda span: read_segment(stream, base, span))
    self.legacy = bool(h['returns']['tensors'])
    check = h['check']
    self.count = int(np.prod(check['outputs'][0]['shape']))
    self.output_slices = output_slices(self.count)
    self.names = list(slots(h))
    self.phase = 0
    self.last_timings = {}
    linear = compile_plan(h, libs)
    self.buffers = allocate_storage(h, stream, base)
    externs = tuple(UOp.from_buffer(buf, dtypes.u8) for buf in self.buffers)
    self.jit = CapturedJit(None, linear, externs, [], [], {})
    self.inputs = {name: Buffer('AMD', n, preallocate=True) for name, n in slots(h).items() if name != 'packed_npy_inputs'}
    if self.legacy:
      self.packed, self.views = legacy_layout(self.frame_size, self.count)
      if self.packed.nbytes != slots(h)['packed_npy_inputs']:
        raise ValueError('SPT legacy input size mismatch')
      self.inputs['packed_npy_inputs'] = self.buffers[0].view(self.packed.nbytes, 0).ensure_allocated()
      out, = h['returns']['tensors']
      self.inputs['outputs'] = self.buffers[out['buffer']].view(out['nbytes'], out['offset']).ensure_allocated()
    else:
      from examples.openpilot.compile_warp import NV12Frame
      from openpilot.selfdrive.modeld.precompiled_artifact import compile_warp, prepare_jit
      specs = {path[0]: (t['shape'], t['dtype'], device) for path, t, device in check['inputs'] if len(path) == 1}
      self.packed, self.views, self.frames_offset = host_input_layout(specs, self.frame_size, {k[5:] for k in OUTPUTS[1:]})
      warp = compile_warp(NV12Frame(width, height, stride, y_height, uv_height, self.frame_size),
                          (512, 256), layout='yuv420', frames=2, benchmark_runs=1)
      self.warp = prepare_jit(warp['run'])

    # Run the artifact's own input/output vectors before accepting live data.
    for path, tensor, _ in check['inputs']:
      upload(self.inputs[path[-1]], read_segment(stream, base, tensor['data']))
    self.dispatch()
    names = OUTPUTS[:1] if self.legacy else OUTPUTS
    for name, expected in zip(names, check['outputs'], strict=True):
      validate_reference(self.inputs[name].as_memoryview(), read_segment(stream, base, expected['data']),
                         name == 'next_state_img_q', pin.get('reference_nan_prefix', 0) if name == 'outputs' else 0)
    self.reset_state()

  def reset_state(self):
    from tinygrad import Device
    self.phase = 0
    for name, buf in self.inputs.items():
      if name.endswith('_q') or name in ('behavior_cond', 'fidx'):
        upload(buf, bytes(buf.nbytes))
    if self.legacy and hasattr(self, 'shared'):
      self.shared[120:120 + 4 * (self.count - 2068)] = 0
    Device[self.device].synchronize()

  def dispatch(self):
    from tinygrad.dtype import dtypes
    from tinygrad.uop.ops import UOp
    buffers = self.inputs.copy()
    if self.phase:
      for nxt in OUTPUTS[1:]:
        current = nxt[5:]
        buffers[current], buffers[nxt] = buffers[nxt], buffers[current]
    self.jit([UOp.from_buffer(buffers[name], dtypes.u8) for name in self.names], {})

  def bind_shared(self, packed):
    from tinygrad.device import Buffer
    from tinygrad.dtype import dtypes
    from openpilot.selfdrive.modeld.generic_model_runtime import input_view
    self.shared = packed
    self.host = Buffer('NPY', packed.nbytes, opaque=packed)
    if self.legacy:
      self.device_buffer = self.inputs['packed_npy_inputs']
    else:
      self.device_buffer = Buffer('AMD', packed.nbytes, preallocate=True)
      self.frames = input_view(self.device_buffer, (2, self.frame_size), dtypes.u8, self.frames_offset)
      self.transforms = input_view(self.device_buffer, (2, 3, 3), dtypes.float32)
      for name, view in self.views.items():
        if name in self.inputs:
          offset = view.ctypes.data - self.packed.ctypes.data
          self.inputs[name] = self.device_buffer.view(view.nbytes, offset).ensure_allocated()

  def run(self):
    self.progress('input_upload')
    started = time.monotonic()
    self.device_buffer.copy_from(self.host)
    uploaded = time.monotonic()
    if not self.legacy:
      self.progress('warp')
      self.inputs['new_img'] = self.warp(input_frame=self.frames, M_inv=self.transforms)._buffer()
    warped = time.monotonic()
    self.progress('model_call')
    self.dispatch()
    dispatched = time.monotonic()
    self.progress('output_read')
    result = np.frombuffer(self.inputs['outputs'].as_memoryview(), np.float32)
    validate_compiled_output(result, self.count)
    if not self.legacy:
      self.phase ^= 1
    self.last_timings = {'input_upload_ms': (uploaded-started)*1000, 'warp_call_ms': (warped-uploaded)*1000,
                         'model_call_ms': (dispatched-warped)*1000, 'output_read_ms': (time.monotonic()-dispatched)*1000}
    return result
