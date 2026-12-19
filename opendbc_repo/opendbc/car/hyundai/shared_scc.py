"""Share validated Hyundai SCC_CONTROL values from card with the matching radarcan batch."""
from struct import Struct
from zlib import crc32

from opendbc.can.parser import CANParser
from opendbc.car import structs

_ADDRESS = 0x1A0
_MAX_FRAMES = 64
_TAG = Struct("<I")


def _layout(parser: CANParser) -> tuple[Struct, int]:
  # One batch = records followed by a CRC over the layout, bus and records. Each
  # record holds the original timestamp, payload and all DBC values as Float64.
  msg = parser.dbc.addr_to_msg[_ADDRESS]
  fields = [(s.name, s.start_bit, s.size, s.is_little_endian, s.is_signed, s.factor, s.offset, s.type) for s in msg.sigs.values()]
  seed = crc32(repr((parser.bus, msg.address, msg.size, fields)).encode())
  return Struct(f"<Q{msg.size}s{len(fields)}d"), seed


class SccPublisher:
  """Observe only successful decodes. Do not register a new required CAN message."""

  def __init__(self, parser: CANParser):
    self.record, self.seed = _layout(parser)
    self.states = parser.message_states
    self.signal_count = len(parser.dbc.addr_to_msg[_ADDRESS].sigs)
    self.frames = b""
    self.max_bytes = _MAX_FRAMES * self.record.size
    parser.frame_observers[_ADDRESS] = self._observe

  def _observe(self, now, ts, address, data, values):
    if values is None or len(data) != 32 or not 0 < ts <= now or len(self.frames) >= self.max_bytes:
      return
    state = self.states[address]
    if state.ignore_checksum or len(state.vals) != self.signal_count:
      return
    # Snapshot the validated DBC vector before another frame overwrites it.
    self.frames += self.record.pack(ts, data, *state.vals)

  def publish(self, ret: structs.CarStateT):
    if self.frames:
      ret.radarInput.sharedScc = self.frames + _TAG.pack(crc32(self.frames, self.seed))
      self.frames = b""


class SccRadarParser(CANParser):
  """Single-message radar consumer. Keep timing and counter history local across worker resets."""

  def __init__(self, dbc_name: str, bus: int):
    super().__init__(dbc_name, [(_ADDRESS, 50)], bus)
    self.scc = self.message_states[_ADDRESS]
    self.record, self.seed = _layout(self)
    self.max_bytes = _MAX_FRAMES * self.record.size
    self.batch = b""
    # Bind the public numeric and named views once, including the per-batch lists.
    self.values = self.vl[_ADDRESS]
    self.times = self.ts_nanos[_ADDRESS]
    self.names = tuple(self.values)
    self.counter_index = self.names.index("COUNTER")
    self.counter_bits = self.scc.signals[self.counter_index].size
    self.scc.vals = [0.0] * len(self.names)
    self.scc.all_vals = [self.vl_all[_ADDRESS][name] for name in self.names]

  def set_batch(self, data: bytes):
    self.batch = b""
    size = len(data) - _TAG.size
    if 0 < size <= self.max_bytes and size % self.record.size == 0:
      records = data[:size]
      if crc32(records, self.seed) == _TAG.unpack_from(data, size)[0]:
        self.batch = records

  def update(self, strings, sendcan: bool = False):
    data, self.batch = self.batch, b""
    if strings and not isinstance(strings[0], (list, tuple)):
      strings = [strings]

    state = self.scc
    if self._updated_lists:
      for history in self._updated_lists:
        history.clear()
      self._updated_lists.clear()

    offset = 0
    updated = False
    observe = self.frame_observers.get(_ADDRESS)
    for ts, frames in strings:
      self._last_update_nanos = ts
      for address, raw, bus in frames:
        if bus != self.bus:
          continue
        self.last_nonempty_nanos = ts
        if self.controls_ready:
          self.seen_addresses.add(address)
        if address != _ADDRESS or len(raw) > 64:
          continue

        matched = False
        if offset < len(data):
          stamp, payload, *values = self.record.unpack_from(data, offset)
          if ts == stamp and raw == payload:
            # card already checked the checksum of exactly these bytes.
            offset += self.record.size
            if not state.update_counter(int(values[self.counter_index]), self.counter_bits):
              continue
            state.vals = values
            state.timestamps.append(ts)
            matched = True

        # Startup, old logs, missing or rejected frames use the original full
        # decoder, including checksum and counter checks, in the same order.
        if not matched and not state.parse(ts, raw):
          continue
        updated = True
        self.dat[address] = bytes(raw)
        for name, value, history in zip(self.names, state.vals, state.all_vals, strict=True):
          self.values[name] = value
          self.times[name] = ts
          if matched:  # MessageState.parse already filled the lists on fallback.
            history.append(value)
        if observe:
          observe(strings[-1][0], ts, address, raw, self.values)

    if updated:
      self._updated_lists.extend(state.all_vals)
      return {_ADDRESS}
    return set()
