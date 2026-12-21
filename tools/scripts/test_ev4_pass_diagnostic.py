import zstandard

from openpilot.cereal import log
from tools.scripts.ev4_pass_diagnostic import recorded


def test_diagnostic_log_roundtrip(tmp_path):
  events = []
  for ms, kind, value in ((0, "carState", 0), (20, "modelV2", 0), (30, "carState", 5), (50, "modelV2", 5),
                          (300, "modelV2", 5), (310, "carState", 6), (320, "modelV2", 6)):
    event = log.Event.new_message(logMonoTime=ms * 1_000_000, valid=True)
    msg = event.init(kind)
    if kind == "carState":
      msg.ev4RearDiagnostic = value
    else:
      msg.meta.ev4PassDiagnostic = value
    events.append(event.to_bytes())
  path = tmp_path / "rlog.zst"
  path.write_bytes(zstandard.ZstdCompressor().compress(b"".join(events)))
  result = [line for _, line in recorded(path)]
  assert result == ["진단 기록 없음", "최초 교차 감지 대기 | 최초 교차 감지만 충족하면 추월 후보",
                    "유효한 동시 입력 대기", "왼쪽 후방 조건 충족 | 실제 정책의 추월 후보"]
