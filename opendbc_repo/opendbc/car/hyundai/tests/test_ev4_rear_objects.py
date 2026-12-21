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


@pytest.mark.parametrize("side,mask", [(1, 1), (-1, 2)])
def test_side_specific_history_and_approach(side, mask):
  o = Ev4RearObjects()
  for i in range(26):
    p = scan(i, side)
    o.update(p)
    assert o.mask(p[-1][0]) == (mask if i == 25 else 0)
  assert not o.mask(p[-1][0]+150_000_001)
  p = scan(26, side, other=(-900, 34*side))
  o.update(p)
  assert not o.mask(p[-1][0])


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


def test_witness_expires_even_with_live_list():
  o = Ev4RearObjects()
  for i in range(606):
    p = scan(i)
    o.update(p)
  assert not o.mask(p[-1][0])


def corner(counter, flags=2):
  return frame(0x36A, bytes([0, 0, counter, flags]) + bytes(12), 0)


@pytest.mark.parametrize("side,flags,expected", [(1, 18, 0), (1, 10, 1), (-1, 18, 2), (-1, 10, 0), (1, 26, 0)])
def test_corner_warning_between_lists(side, flags, expected):
  o = Ev4RearObjects()
  for i in range(26):
    o.update(scan(i, side))
  t = o.stamp
  assert o.mask(t) == (1 if side == 1 else 2)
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
  assert o.mask(t) == 1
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
      assert o.mask(o.stamp) == 1
  assert not o.mask(o.stamp)
