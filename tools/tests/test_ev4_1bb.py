"""Native Panda forwarding tests. All timestamps are synthetic MCU microseconds."""
import ctypes
import os
from pathlib import Path
import shlex
import subprocess

import pytest

ROOT = Path(__file__).resolve().parents[2]
EV4 = 189 | 8192
EMPTY = b"\xff\xff" + bytes(30)


@pytest.fixture(scope="module")
def native(tmp_path_factory):
  temp = tmp_path_factory.mktemp("ev4-1bb")
  source = temp / "forward.c"
  source.write_text("""
#include "hyundai_canfd_alt_buttons.c"
EXPORT int route(int bus, uint32_t now, int addr, int len, uint8_t *data, int flags) {
  CANPacket_t pkt = packet(addr, bus, len, data);
  timer.CNT = now;
  pkt.extended = flags & 1;
  pkt.fd = !(flags & 2);
  pkt.returned = (flags >> 2) & 1;
  pkt.rejected = (flags >> 3) & 1;
  int dest = safety_fwd_hook(&pkt);
  return memcmp(pkt.data, data, len) == 0 ? dest : -99;
}
""")
  safety = ROOT / "opendbc_repo/opendbc/safety"
  lib = temp / "forward.so"
  subprocess.run([*shlex.split(os.getenv("CC", "cc")), "-shared", "-fPIC", "-O1", f"-I{safety}/tests",
                  f"-I{safety}", f"-I{ROOT}/panda/board", f"-I{ROOT}/panda", source, "-o", lib], check=True)
  hooks = ctypes.CDLL(str(lib))
  hooks.route.argtypes = [ctypes.c_int, ctypes.c_uint32, ctypes.c_int, ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
  return hooks


def send(lib, bus, now, data=EMPTY, addr=0x1BB, flags=0):
  return lib.route(bus, now, addr, len(data), data, flags)


def train(lib, start=0, param=EV4):
  lib.alt2_test_init(param)
  for i in range(2):
    assert send(lib, 0, start + i * 50000) == 2
    assert send(lib, 2, start + i * 50000 + 1000) == 0


@pytest.mark.parametrize("param", [EV4, EV4 | 16384, 189])
@pytest.mark.parametrize("start", [0, 2**32 - 100500])
def test_only_second_direction_once(native, param, start):
  train(native, start, param)
  assert send(native, 0, start + 100000) == 2
  assert send(native, 2, start + 101000) == (-1 if param != 189 else 0)
  assert send(native, 2, start + 101001) == 0
  assert send(native, 2, start + 151000) == 0


@pytest.mark.parametrize("bus", [0, 2])
@pytest.mark.parametrize("change", [{"flags": 1}, {"flags": 2}, {"flags": 4}, {"flags": 8},
                                     {"data": EMPTY[:24]}, {"data": EMPTY + bytes(16)}] +
                                    [{"data": EMPTY[:i] + bytes([EMPTY[i] ^ 1]) + EMPTY[i+1:]} for i in range(32)])
def test_unrecognized_frame_breaks_pair(native, bus, change):
  train(native)
  assert send(native, 0, 100000, **(change if bus == 0 else {})) == 2
  assert send(native, 2, 101000, **(change if bus == 2 else {})) == 0
  assert send(native, 0, 150000) == 2
  assert send(native, 2, 151000) == 0


@pytest.mark.parametrize("period,skew,expected", [(50000, 5000, -1), (50000, 5001, 0), (50000, 20000, 0),
                                                 (39999, 1000, 0), (60001, 1000, 0), (100000, 1000, 0)])
def test_timing(native, period, skew, expected):
  train(native)
  assert send(native, 0, 50000 + period) == 2
  assert send(native, 2, 50000 + period + skew) == expected


def test_restart_and_reverse_order(native):
  train(native)
  assert send(native, 2, 99000) == 0
  assert send(native, 0, 100000) == 2
  assert send(native, 2, 149000) == 0
  train(native)
  assert send(native, 0, 100000) == 2
  native.alt2_test_init(EV4)
  assert send(native, 2, 100001) == 0
  train(native)
  assert send(native, 0, 100000) == 2
  assert send(native, 2, 100001, addr=0x1BA) == 0
  assert send(native, 2, 100002) == -1
  assert native.alt2_test_tx(0x1BB, 0, 32, EMPTY, 100003) == 0


def test_sustained_pairs_then_source_loss(native):
  train(native)
  for i in range(2, 302):
    now = i * 50000
    assert send(native, 0, now) == 2
    assert send(native, 2, now + 1000) == -1
  # Missed vehicle RX must never turn into a predicted duplicate.
  assert send(native, 2, now + 51000) == 0
  for i in range(3):
    t = now + 100000 + i * 50000
    assert send(native, 0, t) == 2
    assert send(native, 2, t + 1000) == (0 if i < 2 else -1)
  # Missed camera RX and a new vehicle RX also invalidate the streak.
  assert send(native, 0, t + 50000) == 2
  assert send(native, 0, t + 100000) == 2
  assert send(native, 2, t + 101000) == 0


def test_camera_cadence_independent_of_vehicle(native):
  train(native)
  assert send(native, 0, 110000) == 2
  assert send(native, 2, 115000) == 0  # vehicle period 60 ms, camera period 64 ms
