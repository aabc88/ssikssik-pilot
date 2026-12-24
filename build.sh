#!/usr/bin/env bash
set -euo pipefail
out="$PWD/result"
cd source
test "$(uname -m)" = aarch64
test "$(git rev-parse HEAD)" = "$(cat "$out/candidate.txt")"
mkdir -p "$OPENPILOT_BUILD_STORE" "$CARGO_TARGET_DIR" "$RELEASE_OUT"
export CARGO_BUILD_JOBS=$(nproc)
run_cargo_step() {
  local label=$1 log="$RUNNER_TEMP/k8-$1.log" start=$SECONDS count
  shift
  bash rust/tools/ssikssik_build.sh "$@" 2>&1 | tee "$log"
  count=$(awk '$1=="Compiling" {n++} END {print n+0}' "$log")
  echo "$label $((SECONDS-start))초 · Cargo 컴파일 $count건" >> "$GITHUB_STEP_SUMMARY"
}
case "$1" in
  tests)
    run_cargo_step 테스트 verify
    ;;
  package)
    git diff --exit-code HEAD
    run_cargo_step 패키징 release-pack --schema 3 --model scarab \
      --output "$RELEASE_OUT" --verify
    python3 - "$RELEASE_OUT" "$out" <<'PY'
import json, sys
from pathlib import Path
release, out = map(Path, sys.argv[1:])
candidate = (out / 'candidate.txt').read_text().strip()
for name in ('runtime-release.json', 'runtime-manifest.json'):
    data = (release / name).read_bytes()
    if json.loads(data)['source_commit'] != candidate:
        raise SystemExit(f'{name} 빌드 커밋 불일치')
    (out / name).write_bytes(data)
PY
    test -d "$RELEASE_OUT/bins-upload"
    cp -r "$RELEASE_OUT/bins-upload" "$out/"
    echo 'ARM64 검증 빌드 완료. 기기 설치 및 배포 없음.' >> "$GITHUB_STEP_SUMMARY"
    ;;
  *) exit 2 ;;
esac
