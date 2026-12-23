"""Exercise the real manager predicates for the 29 verified mixed-mode candidates."""
from openpilot.system.manager import rust_runtime as runtime
from rust.tools.ssikssik_manager import HYUNDAI, cases, python_plan


def test_c4_mixed_services_are_covered_by_two_distinct_modes():
  candidates = set(runtime.SERVICES) | set(runtime.ESTIMATORS) | {"ubloxd"} | set(runtime.SUPPORT) | set(runtime.GUIDANCE)
  for services, _, _ in runtime.PERIPHERALS.values():
    candidates.update(services)
  for bundle in runtime.OFFLINE.values():
    candidates.update(bundle.services)
  assert len(candidates) == 29

  case = next(c for c in cases() if c["device"] == "mici" and c["webcam"])
  flags = int(HYUNDAI.HyundaiFlags.CANFD | HYUNDAI.HyundaiFlags.CAMERA_SCC)
  frames = case["frames"][:5]
  for frame, (started, not_car) in zip(frames, [(False, False), (True, False), (False, False), (True, True), (False, True)], strict=True):
    frame.update(started=started, not_car=not_car, tty=True, quectel=False, brand="hyundai", flags=flags,
                 params=dict.fromkeys(("SsikssikVisionEnabled", "ShareData", "ObdBleDongle", "CcncLaneTypeDetection"), 1))
  decisions = python_plan(dict(case, frames=frames))["decisions"]
  idle, vehicle, stopped, noncar, parked = [candidates.intersection(names) for names, _ in decisions]
  assert idle == stopped == parked == {"logmessaged", "statsd", "timed", "deleter", "cweb_push", "tombstoned",
                                       "ssikssik_navi", "ssikssik_bluetooth"}
  assert vehicle == candidates - {"bridge", "webrtcd"}
  assert noncar == candidates - {"micd", "ssikssik_webrtcd"}
  assert vehicle | noncar == candidates
