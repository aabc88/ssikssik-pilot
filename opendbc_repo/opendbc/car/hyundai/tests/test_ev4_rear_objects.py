from binascii import crc_hqx

import pytest

from opendbc.car.hyundai.ev4_rear_objects import Ev4RearObjects


def frame(addr, data, bus):
  crc = crc_hqx(data[2:] + addr.to_bytes(2, "little"), 0) ^ {16: 0x041D, 24: 0x819D, 32: 0x9F5B}[len(data)]
  return addr, crc.to_bytes(2, "little") + data[2:], bus


def scan(i, side=1, witness=True, other=None, frozen=False):
  t = (100 + i) * 100_000_000
  bsd = bytearray.fromhex("aaef3903800000880300000000000000000100000000000f")
  packets = []
  for k in (0, 1):
    bsd[2] = (250 + 2*i + k) % 256
    if i < 5 and witness:
      bsd[3 if side == 1 else 4] |= 64 if side == 1 else 1
    corner = bytes([0, 0, bsd[2], 2]) + bytes(12)
    packets.append((t - (1-k)*50_000_000, [frame(442, bytes(bsd), 2), frame(0x36A, corner, 0)]))
  objects = [(300 if frozen else 300 + i % 10, 0)]
  if i < 5 and witness:
    objects.append((-150 + i*3, 35*side))
  if other:
    objects.append(other)
  frames = []
  for addr in range(475, 479):
    z = ((250+i) % 256) << 16
    for bit in (31, 92, 145, 199):
      if objects:
        x, y = objects.pop(0)
        z |= (42 << (bit-7)) | ((x & 4095) << bit) | ((y & 2047) << (bit+12))
      else:
        z |= 2047 << bit
    frames.append(frame(addr, z.to_bytes(32, "little"), 0))
  packets.append((t, frames))
  return packets


@pytest.mark.parametrize("side", [1, -1])
def test_side_specific_history_and_approach(side):
  o = Ev4RearObjects()
  other_bit = 2 if side == 1 else 1
  for i in range(26):
    p = scan(i, side)
    o.update(p)
    # Opposite unoccupied side clears at i==21 (2.1 s); witnessed side clears at i==25 (2.1 s after i==4).
    expected = 0 if i < 21 else (other_bit if i < 25 else 3)
    assert o.mask(p[-1][0]) == expected
  assert not o.mask(p[-1][0]+150_000_001)
  # -45 m adjacent-lane vehicle blocks only that side; -90 m stays clear.
  p = scan(26, side, other=(-900, 34*side))
  o.update(p)
  assert o.mask(p[-1][0]) == 3
  p = scan(27, side, other=(-450, 34*side))
  o.update(p)
  assert o.mask(p[-1][0]) == other_bit


@pytest.mark.parametrize("mode", ["no_bsd", "frozen", "crc", "partial", "counter", "bus", "duplicate", "timeout"])
def test_unreliable_source(mode):
  o = Ev4RearObjects()
  for i in range(27):
    p = scan(i, witness=mode != "no_bsd", frozen=mode == "frozen")
    if i == 26:
      if mode == "crc":
        p[-1][1][-1] = (478, bytes(32), 0)
      if mode == "counter":
        p = scan(27)
      if mode == "partial":
        p[-1][1].pop()
      if mode == "bus":
        p[-1][1][-1] = (*p[-1][1][-1][:2], 1)
      if mode == "duplicate":
        p[-1][1].insert(0, p[-1][1][0])
      if mode == "timeout":
        p = [(p[-1][0]+200_000_000, p[-1][1])]
    o.update(p)
  assert not o.mask(p[-1][0])


def test_stage2_bsd_and_full_scan_veto_without_wiping_alignment():
  o = Ev4RearObjects()
  for i in range(26):
    p = scan(i, side=-1)
    o.update(p)
  assert o.mask(p[-1][0]) == 3
  # Stage-2 right BSD warning (INDICATOR_RIGHT_TWO = 2) clears right side only, keeps alignment.
  p = scan(26, side=-1, witness=False)
  bsd = bytearray(p[0][1][0][1])
  bsd[4] = 2
  p[0][1][0] = frame(442, bytes(bsd), 2)
  bsd[2] = (bsd[2] + 1) % 256
  p[1][1][0] = frame(442, bytes(bsd), 2)
  o.update(p)
  assert o.mask(p[-1][0]) == 1
  assert o.witness[1] > 0
  # Full 16-slot scan clears both sides without wiping alignment.
  p = scan(27, side=-1, witness=False)
  full_frames = []
  idx = 0
  for addr in range(475, 479):
    z = ((250 + 27) % 256) << 16
    for bit in (31, 92, 145, 199):
      x = 300 + idx * 10
      z |= (42 << (bit - 7)) | ((x & 4095) << bit) | (0 << (bit + 12))
      idx += 1
    full_frames.append(frame(addr, z.to_bytes(32, "little"), 0))
  p[-1] = (p[-1][0], full_frames)
  o.update(p)
  assert o.mask(p[-1][0]) == 0
  assert o.witness[1] > 0
  # Alignment stays active past 60 s on an unbroken healthy stream, but CRC fault wipes it.
  for i in range(28, 635):
    p = scan(i, side=-1, witness=False)
    o.update(p)
  assert o.mask(p[-1][0]) == 3
  bad = scan(635, side=-1, witness=False)
  bad[-1][1][-1] = (478, bytes(32), 0)
  o.update(bad)
  assert o.mask(bad[-1][0]) == 0
  assert o.witness == [0, 0]


def corner(counter, flags=2):
  return frame(0x36A, bytes([0, 0, counter, flags]) + bytes(12), 0)


@pytest.mark.parametrize("side,flags,expected", [(1, 18, 2), (1, 10, 1), (-1, 18, 2), (-1, 10, 1), (1, 26, 0)])
def test_corner_warning_between_lists(side, flags, expected):
  o = Ev4RearObjects()
  for i in range(26):
    o.update(scan(i, side))
  t = o.stamp
  assert o.mask(t) == 3
  o.update([(t + 50_000_000, [corner(46, flags)])])
  assert o.mask(t + 50_000_000) == expected
  o.update([(t + 80_000_000, [corner(47)])])
  assert o.mask(t + 80_000_000) == expected


@pytest.mark.parametrize("bad", [corner(45), corner(47), corner(46, 0), (0x36A, bytes(16), 0), (0x36A, bytes(8), 0)])
def test_invalid_corner_revokes_clearance(bad):
  o = Ev4RearObjects()
  for i in range(26):
    o.update(scan(i))
  t = o.stamp
  assert o.mask(t) == 3
  o.update([(t + 50_000_000, [bad])])
  assert o.mask(t + 50_000_000) == 0


def test_missing_corner_cannot_be_replaced_by_another_bus():
  o = Ev4RearObjects()
  for i in range(30):
    p = scan(i)
    if i >= 26:
      for _, frames in p[:2]:
        frames[1] = (*frames[1][:2], 1)
    o.update(p)
    if i == 25:
      assert o.mask(o.stamp) == 3
  assert not o.mask(o.stamp)


def test_continuous_corner_stream_keeps_alignment_after_one_minute_but_loss_requires_reacquisition():
  o = Ev4RearObjects()
  for i in range(630):
    p = scan(i)
    o.update(p)
  assert o.mask(p[-1][0]) == 3
  # A lost ECAN corner counter must invalidate alignment, even when both flags are off.
  p = scan(630)
  p[0][1].pop()
  o.update(p)
  for i in range(631, 660):
    p = scan(i)
    o.update(p)
  assert o.mask(p[-1][0]) == 0


def test_diagnostic_never_authorizes_an_unaligned_window():
  o = Ev4RearObjects()
  for i in range(26):
    o.update(scan(i, witness=False))
    assert o.mask(o.stamp) == 0
  assert o.left_diagnostic(o.stamp) == 5
  assert o.left_diagnostic(o.stamp + 150_000_001) == 1
  o.update([(o.stamp + 50_000_000, [corner(46, 18)])])
  assert o.left_diagnostic(o.stamp + 50_000_000) == 2
  assert o.mask(o.stamp + 50_000_000) == 0


def test_same_lane_rear_and_far_lateral_do_not_veto_and_any_moving_vehicle_proves_live():
  def scan_objs(i, objs, witness_side=None):
    t = (100 + i) * 100_000_000
    bsd = bytearray.fromhex("aaef3903800000880300000000000000000100000000000f")
    packets = []
    for k in (0, 1):
      bsd[2] = (250 + 2*i + k) % 256
      if witness_side is not None:
        bsd[3 if witness_side == 1 else 4] |= 64 if witness_side == 1 else 1
      c = bytes([0, 0, bsd[2], 2]) + bytes(12)
      packets.append((t - (1-k)*50_000_000, [frame(442, bytes(bsd), 2), frame(0x36A, c, 0)]))
    rem = list(objs)
    frames = []
    for addr in range(475, 479):
      z = ((250+i) % 256) << 16
      for bit in (31, 92, 145, 199):
        if rem:
          x, y = rem.pop(0)
          z |= (42 << (bit-7)) | ((x & 4095) << bit) | ((y & 2047) << (bit+12))
        else:
          z |= 2047 << bit
      frames.append(frame(addr, z.to_bytes(32, "little"), 0))
    packets.append((t, frames))
    return packets

  # Empty front (12..80m): distant moving vehicle at +95 m + same-lane trailing car at -35 m clear both sides.
  o = Ev4RearObjects()
  for i in range(26):
    objs = [(950 + i % 10, 0), (-350, 2)]
    if i < 5:
      objs.append((-150 + i*3, 35))
    o.update(scan_objs(i, objs, witness_side=1 if i < 5 else None))
  assert o.mask(o.stamp) == 3
  # Far-lateral vehicle (-10 m, -7.0 m) does not block right side.
  o.update(scan_objs(26, [(956, 0), (-100, -70)]))
  assert o.mask(o.stamp) == 3
  # Adjacent-lane vehicle (-10 m, -3.5 m) blocks right side only.
  o.update(scan_objs(27, [(957, 0), (-100, -35)]))
  assert o.mask(o.stamp) == 1
  # Near-centerline rear vehicle (-3.0 m, +0.2 m) blocks both sides.
  o.update(scan_objs(28, [(958, 0), (-30, 2)]))
  assert o.mask(o.stamp) == 0

  # Two frozen vehicles 1.0 m apart must NOT look like motion (mask drops after 1.0 s).
  o2 = Ev4RearObjects()
  for i in range(26):
    objs = [(300, 0), (310, 0)]
    if i < 5:
      objs.append((-150 + i*3, 35))
    o2.update(scan_objs(i, objs, witness_side=1 if i < 5 else None))
  assert o2.mask(o2.stamp) == 0
