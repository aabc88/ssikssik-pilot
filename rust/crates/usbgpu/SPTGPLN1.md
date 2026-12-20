# 체스트넛 SPTGPLN1 실행기

[배포 목록 v28](https://raw.githubusercontent.com/sunnypilot/sunnypilot-models/gh-pages/docs/driving_models_chestnut_v28.json)과
[v29](https://raw.githubusercontent.com/sunnypilot/sunnypilot-models/gh-pages/docs/driving_models_chestnut_v29.json)의
첫 모델 파일을 SHA-256으로 중복 제거한 33개 배포본을 사용한다.
`src/spt/models.json`에 원본 URL, 파일 길이와 해시, 헤더 및 커널 해시를 고정했다.
파일 확장자가 pkl이어도 Python 객체를 역직렬화하지 않는다.

- 13개 구형 배포본은 카메라 크기에 맞는 실행 계획을 골라 변환 행렬 2개,
  주행 입력 12개, 직전 출력의 hidden_state, 두 NV12 영상을 순서대로 보낸다.
- 20개 신형 배포본은 기본 패키지의 AMD 카메라 변환을 사용한다.
  이전 상태와 다음 상태의 주소를 맞바꾼 명령 목록을 번갈아 제출한다.
  fidx와 behavior_cond는 0으로 초기화하며 별도 조절 기능은 없다.
- 초기화마다 내장 시험 입력을 한 번 실행한다. 영상 상태는 바이트 단위로,
  실수는 절대 및 상대 오차 각 0.001로 비교하고 모든 상태를 초기화한다.
  BMRLNAP 초판의 두 시험 벡터는 앞 917개가 NaN이라 해당 위치만 같은 NaN을 요구한다.
  부팅 시험과 주행 출력은 전 항목이 유한해야 한다.

## 오프라인 재현

`SPT_FIXTURES` 아래 파일 이름은 목록의 두 자리 인덱스 i와 0부터 시작하는
실행 계획 번호 j를 사용한다. 원본을 보관할 필요 없이 HTTP Range로 아래 범위를
받을 수 있다. 범위의 끝은 제외한다.

- `ii.raw`에는 파일 첫 16바이트와 뒤따르는 JSON 헤더를 넣는다.
  8~15번째 바이트는 리틀엔디언 u64 헤더 길이 N이다.
  데이터 시작점은 16+N을 256의 배수로 올림한 위치다.
- `ii.kernj`에는 데이터 시작점을 기준으로 parts[j].header.calls 안의
  모든 lib 범위 중 가장 작은 시작부터 가장 큰 끝까지를 넣는다.
  커널 해시는 중복을 제거한 lib 범위를 시작과 끝 순으로 정렬한 뒤
  각 범위의 실제 바이트만 차례로 해시한 값이다.
- `ii.refj`에는 같은 기준으로 header.check.outputs[0].data 범위를 넣는다.
- 설치 검사에는 전체 원본 `00.full`과 `31.full`도 필요하다.
  `SSIKSSIK_NATIVE_PROBE/assets`에는 런타임 기본 패키지의 검증된 GPU 자산을 둔다.

rust 디렉터리에서 다음 명령으로 검사한다.

```sh
cargo test -p openpilot-usbgpu --lib --no-default-features spt:: -- --ignored --nocapture
```

이 검사는 파일 형식, 커널 로드와 명령 생성, 두 대표 파일의 설치 및 준비를 확인한다.
실제 GPU에서의 출력 일치와 프레임 지연은 별도 측정이 필요하다.
