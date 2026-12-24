# K8 검증 빌드

[GitHub Actions에서 실행하기](https://github.com/aabc88/ssikssik-pilot/actions/workflows/k8-verify.yml)

**Run workflow**를 누르고 브랜치를 **main**으로 둔 채 실행합니다. 패치 브랜치를 선택할 필요가 없습니다. 실행 버튼용 파일 자체를 main에서 변경할 때도 확인을 위해 한 번 실행합니다.

GitHub의 임시 ARM64 환경에서 매번 [ssikssik-rust](https://github.com/ssikssik/ssikssik-pilot/tree/ssikssik-rust) 최신 커밋을 가져옵니다. **기존 ssikK8-rust 브랜치, GitHub Releases, 콤마에는 변경을 보내지 않습니다.** 워크플로의 저장소 권한은 읽기 전용입니다.

## 적용하는 기능

| 순서 | 패치 | 내용 |
|---|---|---|
| 1 | [CAN 표시](patches/01-can-display.patch) | K8 PE 차로, 분기 정보 수신 |
| 2 | [방향지시등과 ATC](patches/02-turn-atc.patch) | 직접 조향 점멸 분리 및 순정 내비 ATC의 롱컨 사용 조건 |
| 3 | [외부모니터](patches/03-cluster.patch) | 차량 모델, 서라운드, 밝기, 주야간 및 FPS 설정 |
| 4 | [USB 재연결](patches/04-usb-hotplug.patch) | 부팅 후 연결한 모니터 감지. 3번에 의존 |
| 5 | [포크 빌드](patches/05-fork-runtime.patch) | 개인 포크의 런타임 빌드와 설치 경로 |

원본 대조 시점은 [616f75880](https://github.com/ssikssik/ssikssik-pilot/commit/616f7588063ccbea65833b3faa2575ddab0348e1)입니다. 이식 기준은 [7743e1e1c](https://github.com/aabc88/ssikssik-pilot/commit/7743e1e1cd6377680eb5c739882fe98c34c80022)입니다. 이후 배포 브랜치에 새로 추가한 작업은 별도 패치로 등록해야 합니다. 운전자 모니터링 자동 비활성화 변경 두 건은 제외하며 원본의 모니터링 동작을 따릅니다.

## 실행 결과 읽기

1. 먼저 패치별 해시, 누락·중복 여부, 기준 커밋에서 복원한 전체 Git 트리를 검사합니다. 원본 이력이 바뀌거나 3방향 병합에서 충돌하면 멈춥니다.
2. 최신 원본에 같은 패치를 차례대로 적용합니다. 웹 번들은 최신 소스에서 다시 생성합니다. 현대·기아 레이더 정의 2개가 없으면 원본 생성기로 만듭니다. 설정 테스트와 카탈로그 검증을 거쳐 임시 커밋을 만듭니다.
3. ARM64 러너에서 Rust 테스트와 Scarab 패키지 빌드, 설치기·실행기 검증을 수행합니다. 테스트에 사용한 레이더 정의가 빌드 명세에 동일하게 포함됐는지도 해시로 대조합니다. 한 단계라도 실패하면 성공 결과물을 올리지 않습니다.
4. 성공 시 실행 화면 아래 **Artifacts**에서 결과를 7일간 받을 수 있습니다. `applied.json`은 원본 SHA와 패치 순서, `combined.patch`는 웹 번들까지 포함한 최종 차이, `changes.txt`는 변경 목록입니다. `candidate.txt`는 러너에만 존재하는 임시 커밋입니다. 런타임 명세와 바이너리도 포함합니다. 공용 모델 등은 제외하므로 단독 설치 패키지로 사용하지 마세요.

빌드 성공은 컴파일과 자동 테스트 통과를 뜻합니다. 차량 주행 성능이나 안전성을 입증하지 않습니다.

## 유지보수

- 수동으로 확인할 때는 Linux에서 이 브랜치와 원본을 별도 디렉터리에 체크아웃한 뒤 `python3 test_series.py -v`와 `python3 apply_series.py /path/to/upstream`을 실행합니다. 기본 검사는 임시 인덱스를 사용하므로 원본 작업 파일을 수정하지 않습니다. `--apply`는 변경이 없는 일회용 원본 체크아웃에서만 사용합니다.
- 충돌 시 Actions의 실패한 단계에서 패치명과 경로를 확인합니다. 새 기준에서 양쪽 변경을 검토하고 해당 패치를 다시 만듭니다. 공통 설정 파일의 변경은 각 기능에 맞게 나눕니다. 웹 자동 생성 파일은 패치에서 제외합니다.
- 패치를 새로 만들 때 기능별로 직전 트리와 차이를 `git diff --binary --full-index --no-renames`로 저장합니다. [series.json](series.json)에 순서와 SHA-256을 기록합니다. 기준 버전에서 패치를 모두 적용한 뒤 웹 번들 생성 전의 검토된 Git 트리 ID를 `base_result_tree`에 기록합니다. 기준 원본은 `base`, 이식 출처는 `source`입니다.
- 패치를 빼거나 순서를 바꿀 때는 의존성과 기준 트리까지 다시 검토합니다. 운영 브랜치를 강제로 덮어쓰지 않습니다.
