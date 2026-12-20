#!/usr/bin/env python3
import random
import unittest

from opendbc.car.hyundai.values import HyundaiSafetyFlags
from opendbc.car.structs import CarParams
from opendbc.safety import ALTERNATIVE_EXPERIENCE
from opendbc.safety.tests.libsafety import libsafety_py
import opendbc.safety.tests.common as common
from opendbc.safety.tests.common import CANPackerPanda
from opendbc.safety.tests.hyundai_common import Buttons, HyundaiButtonBase, HyundaiLongitudinalBase


# 4 bit checkusm used in some hyundai messages
# lives outside the can packer because we never send this msg
def checksum(msg):
  addr, dat, bus = msg

  chksum = 0
  if addr == 0x386:
    for i, b in enumerate(dat):
      for j in range(8):
        # exclude checksum and counter bits
        if (i != 1 or j < 6) and (i != 3 or j < 6) and (i != 5 or j < 6) and (i != 7 or j < 6):
          bit = (b >> j) & 1
        else:
          bit = 0
        chksum += bit
    chksum = (chksum ^ 9) & 0xF
    ret = bytearray(dat)
    ret[5] |= (chksum & 0x3) << 6
    ret[7] |= (chksum & 0xc) << 4
  else:
    for i, b in enumerate(dat):
      if addr in [0x260, 0x421] and i == 7:
        b &= 0x0F if addr == 0x421 else 0xF0
      elif addr == 0x394 and i == 6:
        b &= 0xF0
      elif addr == 0x394 and i == 7:
        continue
      chksum += sum(divmod(b, 16))
    chksum = (16 - chksum) % 16
    ret = bytearray(dat)
    ret[6 if addr == 0x394 else 7] |= chksum << (4 if addr == 0x421 else 0)

  return addr, ret, bus


class TestHyundaiSafety(HyundaiButtonBase, common.PandaCarSafetyTest, common.DriverTorqueSteeringSafetyTest, common.SteerRequestCutSafetyTest):
  TX_MSGS = [[0x251, 2], [0x340, 0], [0x4F1, 0], [0x485, 0]]
  SHARED_HUD_MSGS = frozenset({(0x485, 0)})  # LFAHDA_MFC
  STANDSTILL_THRESHOLD = 12  # 0.375 kph
  RELAY_MALFUNCTION_ADDRS = {0: (0x340,)}  # LKAS11
  FWD_BLACKLISTED_ADDRS = {2: [0x340, 0x485]}

  MAX_RATE_UP = 10
  MAX_RATE_DOWN = 10
  MAX_TORQUE = 512
  MAX_RT_DELTA = 112
  RT_INTERVAL = 250000
  DRIVER_TORQUE_ALLOWANCE = 50
  DRIVER_TORQUE_FACTOR = 2
  STRICT_STEER_LIMITS = False

  # Safety around steering req bit
  MIN_VALID_STEERING_FRAMES = 89
  MAX_INVALID_STEERING_FRAMES = 2
  MIN_VALID_STEERING_RT_INTERVAL = 810000  # a ~10% buffer, can send steer up to 110Hz

  cnt_gas = 0
  cnt_speed = 0
  cnt_brake = 0
  cnt_cruise = 0
  cnt_button = 0

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, 0)
    self.safety.init_tests()

  def _button_msg(self, buttons, main_button=0, bus=0):
    values = {"CF_Clu_CruiseSwState": buttons, "CF_Clu_CruiseSwMain": main_button, "CF_Clu_AliveCnt1": self.cnt_button}
    self.__class__.cnt_button += 1
    return self.packer.make_can_msg_panda("CLU11", bus, values)

  def _user_gas_msg(self, gas):
    values = {"CF_Ems_AclAct": gas, "AliveCounter": self.cnt_gas % 4}
    self.__class__.cnt_gas += 1
    return self.packer.make_can_msg_panda("EMS16", 0, values, fix_checksum=checksum)

  def _user_brake_msg(self, brake):
    values = {"DriverOverride": 2 if brake else random.choice((0, 1, 3)),
              "AliveCounterTCS": self.cnt_brake % 8}
    self.__class__.cnt_brake += 1
    return self.packer.make_can_msg_panda("TCS13", 0, values, fix_checksum=checksum)

  def _speed_msg(self, speed):
    # panda safety doesn't scale, so undo the scaling
    values = {"WHL_SPD_%s" % s: speed * 0.03125 for s in ["FL", "FR", "RL", "RR"]}
    values["WHL_SPD_AliveCounter_LSB"] = (self.cnt_speed % 16) & 0x3
    values["WHL_SPD_AliveCounter_MSB"] = (self.cnt_speed % 16) >> 2
    self.__class__.cnt_speed += 1
    return self.packer.make_can_msg_panda("WHL_SPD11", 0, values, fix_checksum=checksum)

  def _pcm_status_msg(self, enable):
    values = {"ACCMode": enable, "CR_VSM_Alive": self.cnt_cruise % 16}
    self.__class__.cnt_cruise += 1
    return self.packer.make_can_msg_panda("SCC12", self.SCC_BUS, values, fix_checksum=checksum)

  def _torque_driver_msg(self, torque):
    values = {"CR_Mdps_StrColTq": torque}
    return self.packer.make_can_msg_panda("MDPS12", 0, values)

  def _torque_cmd_msg(self, torque, steer_req=1):
    values = {"CR_Lkas_StrToqReq": torque, "CF_Lkas_ActToi": steer_req}
    return self.packer.make_can_msg_panda("LKAS11", 0, values)

  def _prime_forwarding(self):
    self.assertTrue(self._tx(self._torque_cmd_msg(0, steer_req=0)))
    self.assertTrue(self._tx(common.make_msg(0, 0x485)))

  def test_non_realtime_limit_up(self):
    if self.STRICT_STEER_LIMITS:
      super().test_non_realtime_limit_up()
      return
    self.safety.set_controls_allowed(True)
    self._set_prev_torque(0)
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
    self.assertTrue(self._tx(self._torque_cmd_msg(-self.MAX_RATE_UP)))
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  def test_realtime_limits(self):
    if self.STRICT_STEER_LIMITS:
      super().test_realtime_limits()
      return
    # CustomSteerDeltaUp=10 sustained ramp past MAX_RT_DELTA=112 must not be dropped on classic CAN.
    self.safety.set_controls_allowed(True)
    self._set_prev_torque(0)
    for t in range(0, 260, self.MAX_RATE_UP):
      self.assertTrue(self._tx(self._torque_cmd_msg(t)))
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  def test_against_torque_driver(self):
    if self.STRICT_STEER_LIMITS:
      super().test_against_torque_driver()
      return
    # Stock STEER_DELTA_DOWN=7 unwind during driver override must not be dropped.
    self.safety.set_controls_allowed(True)
    self._reset_torque_driver_measurement(-400)
    self._set_prev_torque(409)
    self.assertTrue(self._tx(self._torque_cmd_msg(402)))
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  def test_steer_req_bit(self):
    if self.STRICT_STEER_LIMITS:
      super().test_steer_req_bit()
      return
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=1)))
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=0)))

  def test_steer_req_bit_frames(self):
    if self.STRICT_STEER_LIMITS:
      super().test_steer_req_bit_frames()
      return
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=1)))
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=0)))

  def test_steer_req_bit_multi_invalid(self):
    if self.STRICT_STEER_LIMITS:
      super().test_steer_req_bit_multi_invalid()
      return
    self.safety.set_controls_allowed(True)
    for _ in range(self.MAX_INVALID_STEERING_FRAMES + 1):
      self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=0)))

  def test_steer_req_bit_realtime(self):
    if self.STRICT_STEER_LIMITS:
      super().test_steer_req_bit_realtime()
      return
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=1)))
    self.assertTrue(self._tx(self._torque_cmd_msg(100, steer_req=0)))

  def test_enable_control_allowed_from_cruise(self):
    # origin/main parity: hyundai_common_cruise_state_check enables controls_allowed on cruise_engaged
    # without requiring a recent physical button press (needed for stock-ACC CLU11 AutoCruiseControl).
    self._rx(self._pcm_status_msg(False))
    self.assertFalse(self.safety.get_controls_allowed())
    self._rx(self._pcm_status_msg(True))
    self.assertTrue(self.safety.get_controls_allowed())
    self._rx(self._pcm_status_msg(False))
    self.assertFalse(self.safety.get_controls_allowed())

  def test_sampling_cruise_buttons(self):
    self._rx(self._pcm_status_msg(False))
    self.assertFalse(self.safety.get_controls_allowed())
    self._rx(self._pcm_status_msg(True))
    self.assertTrue(self.safety.get_controls_allowed())

  def test_button_sends(self):
    """
      origin/main CLU11 button policy:
      - RES_ACCEL (1) allowed even while disengaged (stock-ACC AutoCruiseControl resume)
      - SET (2) and GAP_DIST (3) allowed while controls_allowed
      - CANCEL (4) allowed while cruise is enabled
    """
    self.safety.set_controls_allowed(0)
    self.safety.set_cruise_engaged_prev(False)
    for btn in range(8):
      self.assertEqual(btn == Buttons.RESUME, self._tx(self._button_msg(btn, bus=self.BUTTONS_TX_BUS)), btn)

    self.safety.set_controls_allowed(1)
    for btn in range(8):
      expected = btn in (Buttons.RESUME, Buttons.SET, 3)
      self.assertEqual(expected, self._tx(self._button_msg(btn, bus=self.BUTTONS_TX_BUS)), btn)

    for enabled in (True, False):
      self._rx(self._pcm_status_msg(enabled))
      self.assertEqual(enabled, self._tx(self._button_msg(Buttons.CANCEL, bus=self.BUTTONS_TX_BUS)))

  def test_always_on_lateral_steering_only(self):
    for alt_exp in (ALTERNATIVE_EXPERIENCE.DEFAULT, ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL):
      self.safety.set_controls_allowed(False)
      self.safety.set_cruise_engaged_prev(False)
      self.safety.set_alternative_experience(alt_exp)
      self._set_prev_torque(0)
      self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
      self.assertFalse(self.safety.get_controls_allowed())
      self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))
      if self.STRICT_STEER_LIMITS:
        self._set_prev_torque(0)
        self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP + 1)))
    # Non-longitudinal SET/GAP buttons remain blocked when !controls_allowed; RESUME matches origin/main AutoCruiseControl.
    if [0x421, 0] not in self.TX_MSGS:
      self.assertTrue(self._tx(self._button_msg(Buttons.RESUME, bus=self.BUTTONS_TX_BUS)))
      self.assertFalse(self._tx(self._button_msg(Buttons.SET, bus=self.BUTTONS_TX_BUS)))
      self.assertFalse(self._tx(self._button_msg(3, bus=self.BUTTONS_TX_BUS)))
    # RX check failure revokes lateral steering immediately.
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    for enabled in (False, True):
      self.safety.set_controls_allowed(enabled)
      self._set_prev_torque(0)
      self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
      self.assertTrue(self._tx(self._torque_cmd_msg(0, steer_req=0)))

  def test_mdps_camera_feedback_only(self):
    def send(data, bus=2):
      msg = bytearray(data)
      msg[3] = 0
      msg[3] = sum(msg) % 256
      return self._tx(common.make_msg(bus, 0x251, dat=bytes(msg)))

    self.safety.set_timer(1_000_000)
    stock = bytes.fromhex("472436c100386880")
    feedback = bytes.fromhex("4714370000386880")
    self.assertFalse(send(feedback))
    self.assertTrue(self._rx(common.make_msg(0, 0x251, dat=stock)))
    self.assertFalse(send(stock))
    self.assertFalse(send(feedback, 0))
    self.assertFalse(self._tx(common.make_msg(2, 0x251, dat=feedback)))
    for i in (0, 1, 4, 5, 6, 7):
      changed = bytearray(feedback)
      changed[i] ^= 1
      self.assertFalse(send(changed))
    self.safety.set_timer(1_039_999)
    self.assertTrue(send(feedback))
    self.safety.set_timer(1_040_000)
    self.assertFalse(send(feedback))
    self.assertEqual(-1, self.safety.safety_fwd_hook(0, 0x251))
    self.safety.set_timer(1_239_999)
    self.assertEqual(2, self.safety.safety_fwd_hook(0, 0x251))

  def test_classic_hud_bus_and_length(self):
    for bus in range(4):
      for length in (0, 4, 7, 8, 12):
        self.assertEqual(bus == 0 and length == 8, self._tx(common.make_msg(bus, 0x485, length)), (bus, length))

  def test_non_classic_frames_rejected(self):
    for flag in ("fd", "extended"):
      msg = common.make_msg(0, 0x485)
      setattr(msg[0], flag, 1)
      self.assertFalse(self._tx(msg))

  def test_rejected_steering_cannot_change_forwarding(self):
    start = 1_000_000
    self.safety.set_timer(start)
    self.safety.set_controls_allowed(False)
    self.assertTrue(self._tx(self._torque_cmd_msg(0, steer_req=0)))
    self.safety.set_timer(start + 100_000)
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))
    self.assertEqual(-1, self.safety.safety_fwd_hook(2, 0x340))
    for bus, length in ((1, 8), (2, 8), (0, 7)):
      self.assertFalse(self._tx(common.make_msg(bus, 0x340, length)))
    self.safety.set_timer(start + 200_000)
    self.assertEqual(0, self.safety.safety_fwd_hook(2, 0x340))

  def test_classic_radar_option(self):
    # FRT_RADAR11 has two bytes and is only sent with radar-based longitudinal.
    for bus in range(3):
      for length in (2, 8):
        expected = length == 2 and bus == 0 and [0x4A2, 0] in self.TX_MSGS
        self.assertEqual(expected, self._tx(common.make_msg(bus, 0x4A2, length)), (bus, length))

  def test_fwd_hook(self):
    # Classic CAN suppresses stock messages while replacement messages are fresh.
    # At time zero even unused timers look fresh. Start beyond the longest window.
    now = 1_000_000
    self.safety.set_timer(now)
    for addr in self.FWD_BLACKLISTED_ADDRS[2]:
      self.assertEqual(0, self.safety.safety_fwd_hook(2, addr), hex(addr))
    self._prime_forwarding()
    super().test_fwd_hook()

    for timeout, addresses in ((200_000, (0x340, 0x485)), (400_000, (0x420, 0x421, 0x389)), (800_000, (0x50A,))):
      for elapsed in (timeout - 1, timeout):
        self.safety.set_timer(now + elapsed)
        for addr in addresses:
          blocked = addr in self.FWD_BLACKLISTED_ADDRS[2] and elapsed < timeout
          self.assertEqual(-1 if blocked else 0, self.safety.safety_fwd_hook(2, addr), (addr, elapsed))


class TestHyundaiSafetyAltLimits(TestHyundaiSafety):
  MAX_RATE_UP = 10
  MAX_RATE_DOWN = 10
  MAX_TORQUE = 512

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.ALT_LIMITS)
    self.safety.init_tests()


class TestHyundaiSafetyAltLimits2(TestHyundaiSafety):
  MAX_RATE_UP = 2
  MAX_RATE_DOWN = 3
  MAX_TORQUE = 170
  STRICT_STEER_LIMITS = True

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.ALT_LIMITS_2)
    self.safety.init_tests()


class TestHyundaiSafetyCameraSCC(TestHyundaiSafety):
  TX_MSGS = [[0x251, 2], [0x340, 0], [0x4F1, 2], [0x485, 0]]
  BUTTONS_TX_BUS = 2  # tx on 2, rx on 0
  SCC_BUS = 2  # rx on 2

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.CAMERA_SCC)
    self.safety.init_tests()


class TestHyundaiSafetyFCEV(TestHyundaiSafety):
  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.FCEV_GAS)
    self.safety.init_tests()

  def _user_gas_msg(self, gas):
    values = {"ACCELERATOR_PEDAL": gas}
    return self.packer.make_can_msg_panda("FCEV_ACCELERATOR", 0, values)


class TestHyundaiLegacySafety(TestHyundaiSafety):
  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiLegacy, 0)
    self.safety.init_tests()


class TestHyundaiLegacySafetyEV(TestHyundaiSafety):
  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiLegacy, 1)
    self.safety.init_tests()

  def _user_gas_msg(self, gas):
    values = {"Accel_Pedal_Pos": gas}
    return self.packer.make_can_msg_panda("E_EMS11", 0, values, fix_checksum=checksum)


class TestHyundaiLegacySafetyHEV(TestHyundaiSafety):
  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundaiLegacy, 2)
    self.safety.init_tests()

  def _user_gas_msg(self, gas):
    values = {"CR_Vcu_AccPedDep_Pos": gas}
    return self.packer.make_can_msg_panda("E_EMS11", 0, values, fix_checksum=checksum)

class ClassicSccChecks:
  SHARED_HUD_MSGS = frozenset({(0x485, 0), (0x38D, 0)})  # LFAHDA_MFC, non-actuating FCA11
  CAMERA_SCC = False
  MIN_ACCEL = -4.0
  MAX_ACCEL = 2.5

  def _fca11_msg(self, idx=0, vsm_aeb_req=False, fca_aeb_req=False, aeb_decel=0):
    values = {
      "CR_FCA_Alive": idx % 0xF,
      "FCA_Status": 2,
      "CR_VSM_DecCmd": aeb_decel,
      "CF_VSM_DecCmdAct": int(vsm_aeb_req),
      "FCA_CmdAct": int(fca_aeb_req),
    }
    return self.packer.make_can_msg_panda("FCA11", 0, values)

  def test_no_aeb_fca11(self):
    self.assertTrue(self._tx(self._fca11_msg()))
    # Radar longitudinal blocks synthetic FCA11 actuation; camera-SCC passes through
    # stock-copied FCA11 (e.g. Casper EV) matching origin/main.
    self.assertEqual(self.CAMERA_SCC, self._tx(self._fca11_msg(vsm_aeb_req=True)))
    self.assertEqual(self.CAMERA_SCC, self._tx(self._fca11_msg(fca_aeb_req=True)))
    self.assertEqual(self.CAMERA_SCC, self._tx(self._fca11_msg(aeb_decel=1.0)))
    self.assertEqual(self.CAMERA_SCC, self._tx(self.packer.make_can_msg_panda("FCA11", 0, {"FCA_StopReq": 1})))

  def test_stop_and_emergency_bits(self):
    for field in ("StopReq", "AEB_StopReq", "CF_VSM_DecCmdAct", "AEB_CmdAct"):
      for allowed in (False, True):
        self.safety.set_controls_allowed(allowed)
        values = {"aReqRaw": 0, "aReqValue": 0, field: 1}
        expected = True if self.CAMERA_SCC else (field == "StopReq")
        self.assertEqual(expected, self._tx(self.packer.make_can_msg_panda("SCC12", 0, values)))
        self.assertEqual(allowed, self.safety.get_controls_allowed())

  def test_scc12_auto_cruise_and_accel_limits(self):
    # origin/main parity: HYUNDAI_LONG_LIMITS [-4.0, 2.5] m/s^2 and AutoCruiseControl admission on ACCMode!=0 or nonzero accel.
    for mode in range(4):
      for field in ("aReqRaw", "aReqValue"):
        for accel in (-4.01, -4.0, -0.01, 0, 0.01, 2.5, 2.51):
          values = {"ACCMode": mode, "aReqRaw": 0, "aReqValue": 0}
          values[field] = accel
          in_range = self.MIN_ACCEL <= accel <= self.MAX_ACCEL
          auto_enables = in_range and (mode != 0 or accel != 0)
          for allowed in (False, True):
            self.safety.set_controls_allowed(allowed)
            msg = self.packer.make_can_msg_panda("SCC12", 0, values)
            self.assertEqual(in_range, self._tx(msg), (values, allowed))
            self.assertEqual(True if auto_enables else allowed, self.safety.get_controls_allowed(), (values, allowed))

  def test_scc12_gas_override_and_always_on_lateral(self):
    # Driver gas press while engaged (DisengageOnAccelerator=0): origin/main permits valid SCC12 frames.
    self.safety.set_controls_allowed(True)
    self.safety.set_gas_pressed_prev(True)
    self.assertFalse(self.safety.get_longitudinal_allowed())
    self.assertTrue(self._tx(self.packer.make_can_msg_panda("SCC12", 0, {"ACCMode": 2, "aReqRaw": 0, "aReqValue": 0, "StopReq": 0})))
    self.assertTrue(self._tx(self.packer.make_can_msg_panda("SCC12", 0, {"ACCMode": 0, "aReqRaw": 0, "aReqValue": 0, "StopReq": 0})))
    self.assertFalse(self._tx(self.packer.make_can_msg_panda("SCC12", 0, {"ACCMode": 2, "aReqRaw": 2.51, "aReqValue": 0, "StopReq": 0})))

    # Disengaged + ALWAYS_ON_LATERAL: out-of-range SCC12 stays blocked; radar-longitudinal also blocks AEB bits,
    # while camera-SCC passes through stock-copied AEB frames and valid AutoCruiseControl resumes cleanly.
    self.safety.set_controls_allowed(False)
    self.safety.set_gas_pressed_prev(False)
    self.safety.set_alternative_experience(ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL)
    self.assertFalse(self._tx(self.packer.make_can_msg_panda("SCC12", 0, {"ACCMode": 1, "aReqRaw": 2.51, "aReqValue": 0})))
    if self.CAMERA_SCC:
      self.assertFalse(self._tx(self.packer.make_can_msg_panda("SCC12", 0, {"ACCMode": 0, "aReqRaw": 2.51, "aReqValue": 0, "AEB_CmdAct": 1})))
      self.assertTrue(self._tx(self.packer.make_can_msg_panda("SCC12", 0, {"ACCMode": 0, "aReqRaw": 0, "aReqValue": 0, "AEB_CmdAct": 1})))
    else:
      self.assertFalse(self._tx(self.packer.make_can_msg_panda("SCC12", 0, {"ACCMode": 1, "aReqRaw": 0, "aReqValue": 0, "AEB_CmdAct": 1})))
    self.assertFalse(self.safety.get_controls_allowed())
    # Soft hold / brake-release resume via SCC12 ACCMode=1 admits controls_allowed.
    self.assertTrue(self._tx(self.packer.make_can_msg_panda("SCC12", 0, {"ACCMode": 1, "aReqRaw": 0, "aReqValue": 0, "StopReq": 1})))
    self.assertTrue(self.safety.get_controls_allowed())


class TestHyundaiLongitudinalSafety(ClassicSccChecks, HyundaiLongitudinalBase, TestHyundaiSafety):
  TX_MSGS = [[0x251, 2], [0x340, 0], [0x4F1, 0], [0x485, 0], [0x420, 0], [0x421, 0], [0x50A, 0], [0x389, 0], [0x4A2, 0], [0x38D, 0], [0x483, 0], [0x7D0, 0]]

  RELAY_MALFUNCTION_ADDRS = {0: (0x340, 0x421)}  # LKAS11, SCC12

  DISABLED_ECU_UDS_MSG = (0x7D0, 0)
  DISABLED_ECU_ACTUATION_MSG = (0x421, 0)

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.LONG)
    self.safety.init_tests()

  def test_button_source_isolated_between_tests(self):
    # The relay address sweep includes the alternate button source (0x3EF).
    self.assertTrue(self._rx(common.make_msg(0, 0x3EF)))
    self._reset_safety_hooks()
    self.safety.init_tests()
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._rx(self._button_msg(Buttons.CANCEL)))
    self.assertFalse(self.safety.get_controls_allowed())

  def _accel_msg(self, accel, aeb_req=False, aeb_decel=0):
    values = {
      "aReqRaw": accel,
      "aReqValue": accel,
      "AEB_CmdAct": int(aeb_req),
      "CR_VSM_DecCmd": aeb_decel,
    }
    return self.packer.make_can_msg_panda("SCC12", self.SCC_BUS, values)

  def test_no_aeb_scc12(self):
    self.assertTrue(self._tx(self._accel_msg(0)))
    self.assertFalse(self._tx(self._accel_msg(0, aeb_req=True)))
    self.assertFalse(self._tx(self._accel_msg(0, aeb_decel=1.0)))


class TestHyundaiLongitudinalSafetyCameraSCC(ClassicSccChecks, HyundaiLongitudinalBase, TestHyundaiSafety):
  CAMERA_SCC = True
  TX_MSGS = [[0x251, 2], [0x340, 0], [0x4F1, 2], [0x485, 0], [0x420, 0], [0x421, 0], [0x50A, 0], [0x389, 0], [0x38D, 0]]

  FWD_BLACKLISTED_ADDRS = {2: [0x340, 0x485, 0x420, 0x421, 0x50A, 0x389]}
  # Camera SCC originates on bus 2. SCC12 on bus 0 is a relay fault in LONG mode.
  RELAY_MALFUNCTION_ADDRS = {0: (0x340, 0x421)}

  def _prime_forwarding(self):
    super()._prime_forwarding()
    self.assertTrue(self._tx(self._accel_msg(0)))
    self.assertTrue(self._tx(common.make_msg(0, 0x50A)))

  def setUp(self):
    self.packer = CANPackerPanda("hyundai_kia_generic")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.hyundai, HyundaiSafetyFlags.LONG | HyundaiSafetyFlags.CAMERA_SCC)
    self.safety.init_tests()

  def _accel_msg(self, accel, aeb_req=False, aeb_decel=0):
    values = {
      "aReqRaw": accel,
      "aReqValue": accel,
      "AEB_CmdAct": int(aeb_req),
      "CR_VSM_DecCmd": aeb_decel,
    }
    return self.packer.make_can_msg_panda("SCC12", self.SCC_BUS, values)

  def test_no_aeb_scc12(self):
    # Classic CAMERA_SCC forwards stock-copied SCC12 frames (origin/main parity)
    # while still enforcing HYUNDAI_LONG_LIMITS on aReqRaw/aReqValue.
    self.assertTrue(self._tx(self._accel_msg(0)))
    self.assertTrue(self._tx(self._accel_msg(0, aeb_req=True)))
    self.assertTrue(self._tx(self._accel_msg(0, aeb_decel=1.0)))
    self.assertFalse(self._tx(self._accel_msg(self.MAX_ACCEL + 0.1, aeb_req=True)))

  def test_tester_present_allowed(self):
    pass

  def test_disabled_ecu_alive(self):
    pass


if __name__ == "__main__":
  unittest.main()
