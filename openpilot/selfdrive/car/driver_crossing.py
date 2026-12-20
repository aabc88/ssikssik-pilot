"""Keep native CAN-FD steering-triggered indicators out of driver lane-change requests."""

DRIVER_CROSSING = "driver_crossing"
# Bridge the dark phase of a flash and delayed lamp feedback after the final SPAS packet.
LAMP_TAIL_NS = 1_000_000_000


class DriverCrossingLamp:
  def __init__(self):
    self.direction = 0
    self.stalk_count = 0
    self.last_ns = 0

  def _count(self, cs):
    return cs.leftBlinkerStalkCount if self.direction == 1 else cs.rightBlinkerStalkCount

  def sent(self, cs, controller, packets, now_ns):
    # A pending handshake or a filtered packet is not a lamp request. Model,
    # TBT, Bluetooth and driver pulses share SPAS2, so matching just the bus is insufficient.
    if not controller.driver_crossing_pulse:
      return
    side = controller.blinker_side
    if side in (3, 4) and any(addr == 0x16A and bus == controller.CAN.ECAN and len(data) == 32 and
                              data[16] >> 5 == side for addr, data, bus in packets):
      self.direction = side - 2
      self.stalk_count = self._count(cs)
      self.last_ns = now_ns

  def observe(self, cs, now_ns):
    if not self.direction:
      return
    # A real same-side press hands control back immediately, even during a
    # dark phase. The opposite lever must not release our still-lit side.
    if self._count(cs) != self.stalk_count:
      self.direction = 0
      return
    lit = cs.leftBlinker if self.direction == 1 else cs.rightBlinker
    if lit:
      self.last_ns = now_ns
    elif cs.canValid and now_ns - self.last_ns > LAMP_TAIL_NS:
      self.direction = 0
      return
    cs.autoTurnSignalDirection = self.direction
    cs.autoTurnSignalStatus = DRIVER_CROSSING


def split_driver_lamps(cs):
  """Return (normal lamp input, steering-only lamp) without changing carState or splitting hazards."""
  lamps = int(cs.leftBlinker) | (int(cs.rightBlinker) << 1)
  if (lamps in (1, 2) and lamps == getattr(cs, "autoTurnSignalDirection", 0)
      and getattr(cs, "autoTurnSignalStatus", "") == DRIVER_CROSSING):
    return 0, lamps
  return lamps, 0
