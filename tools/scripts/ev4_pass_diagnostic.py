"""EV4 자동추월 관찰. 인수 없이 실행하면 실시간, rlog.zst 또는 qlog.zst 경로를 주면 기록을 읽는다."""
import argparse

REAR = ("후방 진단 없음", "수신 대기 또는 불완전", "왼쪽 0x36A 감지", "왼쪽 순정 BSD 감지",
        "물체 추적 또는 빈 공간 확인 중", "최초 교차 감지 대기", "왼쪽 후방 조건 충족")
PASS = ("추월 진단 없음", "추월 평가 대기 또는 제한", "앞차 또는 속도 조건 미충족", "차선 또는 주변 차량 조건 미충족",
        "확인 시간 누적 중", "최초 교차 감지만 충족하면 추월 후보", "실제 정책의 추월 후보")


def describe(car, meta):
  rear, passing = int(car.ev4RearDiagnostic), int(meta.ev4PassDiagnostic)
  if not 0 <= rear < len(REAR) or not 0 <= passing < len(PASS):
    return "알 수 없는 진단 코드"
  if not passing and not rear:
    return "진단 기록 없음"
  source = "순정 후방 표시 활성" if car.ev4RearDisplayActive else REAR[rear]
  return f"{source} | {PASS[passing]}"


def recorded(path):
  import zstandard
  from openpilot.cereal import log

  with open(path, "rb") as fd, zstandard.ZstdDecompressor().stream_reader(fd) as stream:
    data = stream.read()
  start = stamp = car = None
  for event in log.Event.read_multiple_bytes(data):
    t = event.logMonoTime
    if start is None:
      start = t
    if event.which() == "carState":
      stamp, car = t, event.carState if event.valid else None
    elif event.which() == "modelV2":
      valid = event.valid and car is not None and 0 <= t - stamp <= 200_000_000
      yield (t - start) * 1e-9, describe(car, event.modelV2.meta) if valid else "유효한 동시 입력 대기"


def live():
  import time
  from openpilot.cereal import messaging

  sm = messaging.SubMaster(["carState", "modelV2"], poll="modelV2")
  start = time.monotonic()
  while True:
    sm.update(250)
    now = time.monotonic()
    valid = sm.all_checks() and all(0 <= now - sm.recv_time[k] < .2 for k in ("carState", "modelV2"))
    yield now - start, describe(sm["carState"], sm["modelV2"].meta) if valid else "유효한 동시 입력 대기"


def main():
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument("logs", nargs="*", help="rlog.zst 또는 qlog.zst")
  paths = parser.parse_args().logs
  print("EV4 왼쪽 자동추월 진단 | 후보 표시는 실제 차로 변경 승인이 아닙니다.")
  for path in paths or [None]:
    if path:
      print(path)
    previous = None
    for elapsed, message in (recorded(path) if path else live()):
      if previous != message:
        print(f"+{elapsed:8.2f}s  {message}", flush=True)
        previous = message
    if previous is None:
      print("모델 기록 없음")


if __name__ == "__main__":
  try:
    main()
  except KeyboardInterrupt:
    pass
