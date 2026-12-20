#!/usr/bin/env python3
import unittest

from opendbc.car.gm.values import GMSafetyFlags
from opendbc.car.structs import CarParams
from opendbc.safety import ALTERNATIVE_EXPERIENCE
from opendbc.safety.tests.libsafety import libsafety_py
import opendbc.safety.tests.common as common
from opendbc.safety.tests.common import CANPackerPanda


class Buttons:
  UNPRESS = 1
  RES_ACCEL = 2
  DECEL_SET = 3
  CANCEL = 6


class GmLongitudinalBase(common.PandaCarSafetyTest, common.LongitudinalGasBrakeSafetyTest):
  # pylint: disable=no-member,abstract-method

  RELAY_MALFUNCTION_ADDRS = {0: (0x180, 0x2CB)}  # ASCMLKASteeringCmd, ASCMGasRegenCmd

  MAX_POSSIBLE_BRAKE = 2 ** 12
  MAX_BRAKE = 400

  MIN_POSSIBLE_GAS = -1000
  MAX_POSSIBLE_GAS = 2000

  PCM_CRUISE = False  # openpilot can control the PCM state if longitudinal

  def _send_brake_msg(self, brake):
    values = {"FrictionBrakeCmd": -brake}
    return self.packer_chassis.make_can_msg_panda("EBCMFrictionBrakeCmd", self.BRAKE_BUS, values)

  def _send_gas_msg(self, gas):
    values = {"GasRegenCmd": gas}
    return self.packer.make_can_msg_panda("ASCMGasRegenCmd", 0, values)

  # override these tests from PandaCarSafetyTest, GM longitudinal uses button enable
  def _pcm_status_msg(self, enable):
    raise NotImplementedError

  def test_disable_control_allowed_from_cruise(self):
    pass

  def test_enable_control_allowed_from_cruise(self):
    pass

  def test_cruise_engaged_prev(self):
    pass

  def test_set_resume_buttons(self):
    """
      SET and RESUME enter controls allowed on their falling and rising edges, respectively.
    """
    for btn_prev in range(8):
      for btn_cur in range(8):
        with self.subTest(btn_prev=btn_prev, btn_cur=btn_cur):
          self._rx(self._button_msg(btn_prev))
          self.safety.set_controls_allowed(0)
          for _ in range(10):
            self._rx(self._button_msg(btn_cur))

          should_enable = btn_cur != Buttons.DECEL_SET and btn_prev == Buttons.DECEL_SET
          should_enable = should_enable or (btn_cur == Buttons.RES_ACCEL and btn_prev != Buttons.RES_ACCEL)
          should_enable = should_enable and btn_cur != Buttons.CANCEL
          self.assertEqual(should_enable, self.safety.get_controls_allowed())

  def test_cancel_button(self):
    self.safety.set_controls_allowed(1)
    self._rx(self._button_msg(Buttons.CANCEL))
    self.assertFalse(self.safety.get_controls_allowed())

  def test_gas_apply_enables_controls_allowed_in_range_only(self):
    # origin/main AutoCruiseControl parity: in-range 0x2CB with apply=1 admits controls_allowed.
    self.safety.set_controls_allowed(False)
    msg = self.packer.make_can_msg_panda("ASCMGasRegenCmd", 0, {
      "GasRegenCmd": self.INACTIVE_GAS,
      "GasRegenCmdActive": 1,
    })
    self.assertTrue(self._tx(msg))
    self.assertTrue(self.safety.get_controls_allowed())

    # Out-of-range gas with apply=1 must still be rejected without enabling controls_allowed.
    self.safety.set_controls_allowed(False)
    bad = self.packer.make_can_msg_panda("ASCMGasRegenCmd", 0, {
      "GasRegenCmd": self.MAX_GAS + 100,
      "GasRegenCmdActive": 1,
    })
    self.assertFalse(self._tx(bad))
    self.assertFalse(self.safety.get_controls_allowed())

  def test_always_on_lateral_blocks_non_apply_longitudinal(self):
    self.safety.set_controls_allowed(False)
    self.safety.set_alternative_experience(ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL)
    self.assertFalse(self._tx(self._send_gas_msg(100)))
    self.assertFalse(self._tx(self._send_brake_msg(100)))
    self.assertFalse(self.safety.get_controls_allowed())
    # Active 0x2CB apply=1 in-range restores origin/main AutoCruiseControl resume.
    self.assertTrue(self._tx(self.packer.make_can_msg_panda("ASCMGasRegenCmd", 0, {
      "GasRegenCmd": self.INACTIVE_GAS,
      "GasRegenCmdActive": 1,
    })))
    self.assertTrue(self.safety.get_controls_allowed())


class TestGmSafetyBase(common.PandaCarSafetyTest, common.DriverTorqueSteeringSafetyTest):
  STANDSTILL_THRESHOLD = 10 * 0.0311
  # Ensures ASCM is off on ASCM cars, and relay is not malfunctioning for camera-ACC cars
  RELAY_MALFUNCTION_ADDRS = {0: (0x180,)}  # ASCMLKASteeringCmd
  BUTTONS_BUS = 0  # rx or tx
  BRAKE_BUS = 0  # tx only

  MAX_RATE_UP = 20
  MAX_RATE_DOWN = 25
  MAX_TORQUE = 300
  MAX_RT_DELTA = 128
  RT_INTERVAL = 250000
  DRIVER_TORQUE_ALLOWANCE = 65
  DRIVER_TORQUE_FACTOR = 4

  PCM_CRUISE = True  # openpilot is tied to the PCM state if not longitudinal

  @classmethod
  def setUpClass(cls):
    if cls.__name__ == "TestGmSafetyBase":
      cls.packer = None
      cls.safety = None
      raise unittest.SkipTest

  def setUp(self):
    self.packer = CANPackerPanda("gm_global_a_powertrain_generated")
    self.packer_chassis = CANPackerPanda("gm_global_a_chassis")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.gm, 0)
    self.safety.init_tests()

  def _pcm_status_msg(self, enable):
    if self.PCM_CRUISE:
      values = {"CruiseState": enable}
      return self.packer.make_can_msg_panda("AcceleratorPedal2", 0, values)
    else:
      raise NotImplementedError

  def _speed_msg(self, speed):
    values = {"%sWheelSpd" % s: speed for s in ["RL", "RR"]}
    return self.packer.make_can_msg_panda("EBCMWheelSpdRear", 0, values)

  def _user_brake_msg(self, brake):
    # GM ASCM safety uses a brake threshold of 10 (matches carstate.py TSB threshold)
    values = {"BrakePedalPos": 10 if brake else 0}
    return self.packer.make_can_msg_panda("ECMAcceleratorPos", 0, values)

  def _user_regen_msg(self, regen):
    values = {"RegenPaddle": 2 if regen else 0}
    return self.packer.make_can_msg_panda("EBCMRegenPaddle", 0, values)

  def _user_gas_msg(self, gas):
    values = {"AcceleratorPedal2": 1 if gas else 0}
    if self.PCM_CRUISE:
      # Fill CruiseState with expected value if the safety mode reads cruise state from gas msg
      values["CruiseState"] = self.safety.get_controls_allowed()
    return self.packer.make_can_msg_panda("AcceleratorPedal2", 0, values)

  def _torque_driver_msg(self, torque):
    # Safety tests assume driver torque is an int, use DBC factor
    values = {"LKADriverAppldTrq": torque * 0.01}
    return self.packer.make_can_msg_panda("PSCMStatus", 0, values)

  def _torque_cmd_msg(self, torque, steer_req=1):
    values = {"LKASteeringCmd": torque, "LKASteeringCmdActive": steer_req}
    return self.packer.make_can_msg_panda("ASCMLKASteeringCmd", 0, values)

  def _button_msg(self, buttons):
    values = {"ACCButtons": buttons}
    return self.packer.make_can_msg_panda("ASCMSteeringButton", self.BUTTONS_BUS, values)

  # origin/main parity: safety_gm.h enforces get_lateral_allowed() without blocking
  # CustomSteerMax > 300, CustomSteer ramps (rate_up=20/rate_down=25), or stock driver-override unwinds.
  def test_steer_safety_check(self):
    for enabled in [0, 1]:
      for t in range(int(-self.MAX_TORQUE * 1.5), int(self.MAX_TORQUE * 1.5)):
        self.safety.set_controls_allowed(enabled)
        self._set_prev_torque(t)
        self.assertTrue(self._tx(self._torque_cmd_msg(t)))

    self.safety.set_controls_allowed(0)
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    for t in (-self.MAX_TORQUE - 1, -self.MAX_TORQUE, -1, 0, 1, self.MAX_TORQUE, self.MAX_TORQUE + 1):
      self._set_prev_torque(t)
      self.assertEqual(t == 0, self._tx(self._torque_cmd_msg(t)))

  def test_non_realtime_limit_up(self):
    self.safety.set_controls_allowed(True)
    self._set_prev_torque(0)
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
    self.assertTrue(self._tx(self._torque_cmd_msg(-self.MAX_RATE_UP)))
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  def test_realtime_limits(self):
    self.safety.set_controls_allowed(True)
    self._set_prev_torque(0)
    for t in range(0, self.MAX_TORQUE + 1, self.MAX_RATE_UP):
      self.assertTrue(self._tx(self._torque_cmd_msg(t)))
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  def test_against_torque_driver(self):
    self.safety.set_controls_allowed(True)
    self._reset_torque_driver_measurement(-400)
    self._set_prev_torque(self.MAX_TORQUE)
    # Stock GM STEER_DELTA_DOWN=7 unwind must not be dropped during driver override.
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_TORQUE - 7)))
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))

  def test_steer_req_bit(self):
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_TORQUE, 1)))
    self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_TORQUE, 0)))

  def test_always_on_lateral_steering_only(self):
    for alt_exp in (ALTERNATIVE_EXPERIENCE.DEFAULT, ALTERNATIVE_EXPERIENCE.ALWAYS_ON_LATERAL):
      self.safety.set_controls_allowed(False)
      self.safety.set_alternative_experience(alt_exp)
      self._set_prev_torque(0)
      self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
      self.assertFalse(self.safety.get_controls_allowed())
      self.assertTrue(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))
    # RX check failure revokes lateral steering immediately.
    self.safety.set_timer(2_000_000)
    self.safety.safety_tick_current_safety_config()
    self._set_prev_torque(0)
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_RATE_UP)))
    self.assertFalse(self._tx(self._torque_cmd_msg(self.MAX_TORQUE + 1)))
    self.assertTrue(self._tx(self._torque_cmd_msg(0, steer_req=0)))


class TestGmAscmSafety(GmLongitudinalBase, TestGmSafetyBase):
  TX_MSGS = [[0x180, 0], [0x409, 0], [0x40A, 0], [0x2CB, 0], [0x370, 0],  # pt bus
             [0xA1, 1], [0x306, 1], [0x308, 1], [0x310, 1],  # obs bus
             [0x315, 2]]  # ch bus
  FWD_BLACKLISTED_ADDRS: dict[int, list[int]] = {}
  FWD_BUS_LOOKUP: dict[int, int] = {}
  BRAKE_BUS = 2

  MAX_GAS = 1018
  MIN_GAS = -650  # maximum regen (Nm)
  INACTIVE_GAS = -650

  def setUp(self):
    self.packer = CANPackerPanda("gm_global_a_powertrain_generated")
    self.packer_chassis = CANPackerPanda("gm_global_a_chassis")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.gm, 0)
    self.safety.init_tests()

  def test_brake_threshold_matches_carstate(self):
    self.safety.set_controls_allowed(True)
    self._rx(self.packer.make_can_msg_panda("ECMAcceleratorPos", 0, {"BrakePedalPos": 9}))
    self.assertFalse(self.safety.get_brake_pressed_prev())
    self.assertTrue(self.safety.get_controls_allowed())
    self._rx(self.packer.make_can_msg_panda("ECMAcceleratorPos", 0, {"BrakePedalPos": 10}))
    self.assertTrue(self.safety.get_brake_pressed_prev())
    self.assertFalse(self.safety.get_controls_allowed())


class TestGmCameraSafetyBase(TestGmSafetyBase):


  @classmethod
  def setUpClass(cls):
    if cls.__name__ == "TestGmCameraSafetyBase":
      cls.packer = None
      cls.safety = None
      raise unittest.SkipTest

  def _user_brake_msg(self, brake):
    values = {"BrakePressed": brake}
    return self.packer.make_can_msg_panda("ECMEngineStatus", 0, values)


class TestGmCameraSafety(TestGmCameraSafetyBase):
  TX_MSGS = [[0x180, 0],  # pt bus
             [0x184, 2]]  # camera bus
  FWD_BLACKLISTED_ADDRS = {2: [0x180], 0: [0x184]}  # block LKAS message and PSCMStatus
  BUTTONS_BUS = 2  # tx only

  def setUp(self):
    self.packer = CANPackerPanda("gm_global_a_powertrain_generated")
    self.packer_chassis = CANPackerPanda("gm_global_a_chassis")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.gm, GMSafetyFlags.HW_CAM)
    self.safety.init_tests()

  def test_buttons(self):
    # Only CANCEL button is allowed while cruise is enabled
    self.safety.set_controls_allowed(0)
    for btn in range(8):
      self.assertFalse(self._tx(self._button_msg(btn)))

    self.safety.set_controls_allowed(1)
    for btn in range(8):
      self.assertFalse(self._tx(self._button_msg(btn)))

    for enabled in (True, False):
      self._rx(self._pcm_status_msg(enabled))
      self.assertEqual(enabled, self._tx(self._button_msg(Buttons.CANCEL)))


class TestGmCameraLongitudinalSafety(GmLongitudinalBase, TestGmCameraSafetyBase):
  TX_MSGS = [[0x180, 0], [0x315, 0], [0x2CB, 0], [0x370, 0],  # pt bus
             [0x184, 2]]  # camera bus
  FWD_BLACKLISTED_ADDRS = {2: [0x180, 0x2CB, 0x370, 0x315], 0: [0x184]}  # block LKAS, ACC messages and PSCMStatus
  BUTTONS_BUS = 0  # rx only

  MAX_GAS = 1346
  MIN_GAS = -540  # maximum regen (Nm)
  INACTIVE_GAS = -500

  def setUp(self):
    self.packer = CANPackerPanda("gm_global_a_powertrain_generated")
    self.packer_chassis = CANPackerPanda("gm_global_a_chassis")
    self.safety = libsafety_py.libsafety
    self.safety.set_safety_hooks(CarParams.SafetyModel.gm, GMSafetyFlags.HW_CAM | GMSafetyFlags.HW_CAM_LONG)
    self.safety.init_tests()

  def test_cc_long_overrides_cam_long_across_init(self):
    # First enable HW_CAM_LONG so stale global state would leak if gm_init reads gm_cc_long too late.
    self.safety.set_safety_hooks(CarParams.SafetyModel.gm, GMSafetyFlags.HW_CAM | GMSafetyFlags.HW_CAM_LONG)
    self.safety.init_tests()
    self.safety.set_controls_allowed(True)
    self.assertTrue(self._tx(self._send_gas_msg(0)))
    self.assertEqual(-1, self.safety.safety_fwd_hook(2, 0x2CB))

    # With CC_LONG also set, gm_cam_long must be cleared and longitudinal TX messages rejected.
    self.safety.set_safety_hooks(
      CarParams.SafetyModel.gm,
      GMSafetyFlags.HW_CAM | GMSafetyFlags.HW_CAM_LONG | GMSafetyFlags.CC_LONG,
    )
    self.safety.init_tests()
    self.safety.set_controls_allowed(True)
    self.assertFalse(self._tx(self._send_gas_msg(0)))
    self.assertEqual(0, self.safety.safety_fwd_hook(2, 0x2CB))



if __name__ == "__main__":
  unittest.main()
