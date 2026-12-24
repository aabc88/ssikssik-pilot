#!/usr/bin/env bash
# Run from the CI workspace. Both Git checkouts are disposable.
set -euo pipefail
tools="$PWD/kit"
out="$PWD/result"
mkdir -p "$out"
python3 "$tools/test_series.py" -v
git clone --no-tags --single-branch --branch ssikssik-rust \
  https://github.com/ssikssik/ssikssik-pilot.git source
cd source
upstream=$(git rev-parse HEAD)
kit=$(git -C "$tools" rev-parse HEAD)
printf '업스트림 %s  \n패치 %s\n' "$upstream" "$kit" >> "$GITHUB_STEP_SUMMARY"
python3 "$tools/apply_series.py" . --apply --report "$out/applied.json"
python3 "$tools/radar_assets.py"
python3 rust/tools/ssikssik_catalog.py --check
web=openpilot/selfdrive/ssikssik/web
(
  cd "$web"
  npm ci --ignore-scripts --no-audit --no-fund
  npm run build
  npm run test:settings
)
git add -u -- "$web/generated" "$web/js/generated" "$web/css/generated"
git diff --exit-code
git diff --cached --check
git -c user.name=aabc88 -c user.email=aabc88@nate.com commit --allow-empty \
  -m "검증용 K8 기능 패치 적용" -m "원본 $upstream / 패치 $kit"
git diff --full-index --binary "$upstream" HEAD > "$out/combined.patch"
git diff --stat "$upstream" HEAD > "$out/changes.txt"
git rev-parse HEAD > "$out/candidate.txt"
printf '검증용 커밋 %s  \n' "$(cat "$out/candidate.txt")" >> "$GITHUB_STEP_SUMMARY"
git diff --shortstat "$upstream" HEAD >> "$GITHUB_STEP_SUMMARY"
