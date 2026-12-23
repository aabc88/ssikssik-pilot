"""EV4 ALT2 requires an independent Panda grant for automatic cruise requests."""

import math

from opendbc.car.hyundai.values import HyundaiSafetyFlags
from opendbc.safety import ALTERNATIVE_EXPERIENCE
from openpilot.cereal import car, log

Button = car.CarState.ButtonEvent.Type
SafetyModel = car.CarParams.SafetyModel
ENABLE = log.OnroadEvent.EventName.buttonEnable
Fault = log.PandaState.FaultType
CAN_RATE_FLAGS = (Fault.interruptRateCan1, Fault.interruptRateCan2, Fault.interruptRateCan3)


class EV4CruiseGate:
  def __init__(self, cp):
    self.index = next((i for i, cfg in enumerate(cp.safetyConfigs)
                       if cfg.safetyModel == SafetyModel.hyundaiCanfd and cfg.safetyParam & HyundaiSafetyFlags.CANFD_EV4_ALT2), None)
    if self.index is not None:
      self.parameter = cp.safetyConfigs[self.index].safetyParam
      self.experience = cp.alternativeExperience
    # A restarted host has no proof that a leftover grant came from a button.
    self.block_other_auto = self.index is not None and bool(
      self.experience & (ALTERNATIVE_EXPERIENCE.EV4_BRAKE_RESUME | ALTERNATIVE_EXPERIENCE.EV4_GAS_RESUME))
    self.last_sample = 0
    self.resume_armed = False
    self.brake_start = 0
    self.standstill_brake_start = 0
    self.standstill_brake_blocked = False
    self.gas_last_sample = 0
    self.gas_armed = False
    self.gas_start = 0
    self.last_inhibit = 0.
    self.pressed = None

  def invalidate(self, car_time):
    self.last_sample = 0
    self.resume_armed = False
    self.brake_start = 0
    self.standstill_brake_start = 0
    self.standstill_brake_blocked = True
    self.gas_last_sample = 0
    self.gas_armed = False
    self.gas_start = 0
    self.last_inhibit = car_time
    self.pressed = None

  def _brake_release(self, cs, sm, car_time, now, enabled):
    if not self.experience & ALTERNATIVE_EXPERIENCE.EV4_BRAKE_RESUME:
      return False
    if not (0. < car_time and 0. <= now - car_time < .12 and math.isfinite(cs.vEgo)):
      self.invalidate(car_time)
      return False
    ns = round(car_time * 1e9)
    continuous = 0 < ns - self.last_sample < 120_000_000
    self.last_sample = ns
    clean = (cs.canValid and not cs.canTimeout and cs.cruiseState.available and cs.gearShifter == car.CarState.GearShifter.drive and
             not (cs.cruiseCancelState or cs.parkingBrake or cs.brakeHoldActive or cs.gasPressed or cs.regenBraking or
                  cs.buttonEnable or cs.buttonEvents or cs.activateCruise < 0 or cs.doorOpen or cs.seatbeltUnlatched or
                  cs.espActive or cs.espDisabled or cs.stockAeb or cs.stockFcw or cs.accFaulted or cs.vehicleSensorsInvalid or
                  cs.invalidLkasSetting or cs.steerFaultTemporary or cs.steerFaultPermanent))
    observe_stopped = (not enabled and not self.standstill_brake_blocked and
                       ((cs.brakePressed and cs.standstill) or bool(self.standstill_brake_start)))
    panda = self._healthy_panda(sm, now) if clean and (enabled or self.resume_armed or self.brake_start or observe_stopped) else None
    start, armed = self.brake_start, self.resume_armed
    stopped_start, stopped_blocked = self.standstill_brake_start, self.standstill_brake_blocked
    self.brake_start = 0
    self.resume_armed = False
    self.standstill_brake_start = 0
    if not cs.brakePressed:
      self.standstill_brake_blocked = False
    if panda is None:
      if cs.brakePressed and (not clean or observe_stopped):
        self.standstill_brake_blocked = True
      return False
    if cs.brakePressed:
      if continuous and cs.activateCruise == 0 and (armed or (start and ns - start < 60_000_000_000)):
        self.brake_start = start or ns
      elif not armed and not start:
        if enabled or panda.controlsAllowed or not continuous or cs.activateCruise != 0:
          self.standstill_brake_blocked = True
        elif cs.standstill and not stopped_blocked:
          if stopped_start and ns - stopped_start >= 60_000_000_000:
            self.standstill_brake_blocked = True
          else:
            self.standstill_brake_start = stopped_start or ns
      elif not continuous or cs.activateCruise != 0 or (start and ns - start >= 60_000_000_000):
        self.standstill_brake_blocked = True
      return False
    self.resume_armed = (cs.activateCruise == 0 and enabled and panda.controlsAllowed and
                         sm.logMonoTime['pandaStates'] * 1e-9 > self.last_inhibit)
    # One edge only. A delayed grant cannot replay a denied entry. The board
    # independently requires an engaged -> disengaged -> engaged heartbeat or
    # >=600 ms continuous stationary braking with no cancel latch.
    engaged_resume = bool(start and continuous and 200_000_000 <= ns - start < 60_000_000_000 and
                          not enabled and not panda.controlsAllowed and sm.logMonoTime['pandaStates'] > start and
                          cs.activateCruise == 2 and ((cs.standstill and cs.softHoldActive == 2) or
                                                      (not cs.standstill and cs.vEgo > 0.3 and cs.softHoldActive == 0)))
    stopped_resume = bool(stopped_start and not stopped_blocked and continuous and
                          600_000_000 <= ns - stopped_start < 60_000_000_000 and
                          not enabled and not panda.controlsAllowed and sm.logMonoTime['pandaStates'] > stopped_start and
                          cs.activateCruise == 2 and cs.standstill and cs.softHoldActive == 2)
    return engaged_resume or stopped_resume

  def _gas_release(self, cs, sm, car_time, now, enabled):
    if not ((self.experience & ALTERNATIVE_EXPERIENCE.EV4_GAS_RESUME) and
            (self.experience & ALTERNATIVE_EXPERIENCE.DISABLE_DISENGAGE_ON_GAS)):
      return False
    if not (0. < car_time and 0. <= now - car_time < .12 and math.isfinite(cs.vEgo)):
      self.invalidate(car_time)
      return False
    ns = round(car_time * 1e9)
    continuous = 0 < ns - self.gas_last_sample < 120_000_000
    self.gas_last_sample = ns
    clean = (cs.canValid and not cs.canTimeout and cs.cruiseState.available and cs.gearShifter == car.CarState.GearShifter.drive and
             not cs.standstill and cs.vEgo > 0.3 and
             not (cs.cruiseCancelState or cs.parkingBrake or cs.brakeHoldActive or cs.brakePressed or cs.regenBraking or
                  cs.buttonEnable or cs.buttonEvents or cs.activateCruise < 0 or cs.doorOpen or cs.seatbeltUnlatched or
                  cs.espActive or cs.espDisabled or cs.stockAeb or cs.stockFcw or cs.accFaulted or cs.vehicleSensorsInvalid or
                  cs.invalidLkasSetting or cs.steerFaultTemporary or cs.steerFaultPermanent))
    panda = self._healthy_panda(sm, now) if clean and (not enabled or self.gas_armed or self.gas_start) else None
    start, armed = self.gas_start, self.gas_armed
    self.gas_start = 0
    self.gas_armed = False
    if panda is None or enabled or panda.controlsAllowed or sm.logMonoTime['pandaStates'] * 1e-9 <= self.last_inhibit:
      return False
    if cs.gasPressed:
      if continuous and cs.activateCruise == 0 and (armed or (start and ns - start < 400_000_000)):
        self.gas_start = start or ns
      return False
    # One edge only. A delayed grant cannot replay a denied entry.
    resumed = bool(start and continuous and 0 < ns - start < 400_000_000 and cs.activateCruise == 3)
    if not resumed and cs.activateCruise == 0:
      self.gas_armed = True
    return resumed

  def filter_events(self, events, cs, sm, car_time, now, enabled=False):
    if self.index is None:
      return events
    resume = self._brake_release(cs, sm, car_time, now, enabled)
    gas_resume = self._gas_release(cs, sm, car_time, now, enabled)
    inhibit = (cs.gearShifter != car.CarState.GearShifter.drive or cs.brakePressed or cs.regenBraking or cs.activateCruise < 0 or
               (cs.gasPressed and not (self.experience & ALTERNATIVE_EXPERIENCE.DISABLE_DISENGAGE_ON_GAS)) or
               len(cs.buttonEvents) > 1 or any(b.type in (Button.cancel, Button.mainCruise) for b in cs.buttonEvents))
    # A release+press in one sample is a switch without neutral. Neither
    # that release nor the next one is a complete physical button cycle.
    manual = False
    if inhibit:
      self.last_inhibit = car_time
      self.pressed = None
    elif cs.buttonEvents:
      b = cs.buttonEvents[0]
      manual = cs.buttonEnable and not b.pressed and self.pressed == b.type
      self.pressed = b.type if b.pressed and b.type in (Button.accelCruise, Button.decelCruise) else None
    if not any(event.name == ENABLE for event in events):
      return events
    if cs.activateCruise == 2:
      authorized = resume
    elif cs.activateCruise == 3:
      authorized = gas_resume
    else:
      authorized = (manual or (not self.block_other_auto and not cs.buttonEnable)) and self._authorized(sm, now, manual)
    if not inhibit and authorized:
      # A residual grant after this resume must not enable a gas or remote request.
      self.block_other_auto = resume or gas_resume
      return events

    # Consume this edge without changing CS. A later status cannot replay it.
    return [event for event in events if event.name != ENABLE]

  def _authorized(self, sm, now, manual):
    panda = self._healthy_panda(sm, now)
    # A physical release can precede its 10 Hz grant. Still check identity and health.
    return panda is not None and (manual or (sm.logMonoTime['pandaStates'] * 1e-9 > self.last_inhibit and panda.controlsAllowed))

  def _healthy_panda(self, sm, now):
    stamp = sm.logMonoTime['pandaStates'] * 1e-9
    if not (stamp > 0 and 0. <= now - stamp <= .2 and sm.all_checks(['pandaStates'])):
      return None
    pandas = sm['pandaStates']
    if self.index >= len(pandas):
      return None
    panda = pandas[self.index]
    # CAN rate flags can stay latched across an entire drive. Reject live bus
    # faults here and keep VehicleFaultMonitor's sustained-fault check intact.
    if (panda.faultStatus == log.PandaState.FaultStatus.faultPerm or any(f not in CAN_RATE_FLAGS for f in panda.faults) or
        any(bus.busOff or bus.errorPassive for bus in (panda.canState0, panda.canState1, panda.canState2))):
      return None
    if (panda.safetyModel != SafetyModel.hyundaiCanfd or panda.safetyParam != self.parameter or
        panda.alternativeExperience != self.experience or panda.safetyRxChecksInvalid or panda.heartbeatLost):
      return None
    return panda
