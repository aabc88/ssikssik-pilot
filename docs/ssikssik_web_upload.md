# ssikssik pilot NAS uploads

Dashcam uploads, onroad diagnostics, crash reports, recovery logs and Vision
diagnostics use only `https://logs.ssikssik.synology.me`. The receiver issues a
short-lived session bound to the device ID and source IP. The upload address
in **Tools > Web settings > Web upload** is read-only. **Test connection**
checks the health endpoint and requests a test session.

Previous web settings and environment overrides cannot redirect an upload.
Upload requests reject HTTP redirects. The automatic onroad report includes
`tmux.log` and `toggle_values.json`. Vision diagnostics include the console
and server snapshot in one text file.

웹 설정의 **도구**에서 tmux 로그를 서버로 전송하면 그 시점의 로그를 별도로
캡처합니다. NAS가 저장을 확인하면 완료로 표시됩니다. 연결이나 전송에 실패하면
인터넷 연결을 확인한 뒤 다시 눌러 주세요. 수동 전송은 자동 진단의 대기 중인
로그에 영향을 주지 않습니다. 이전 WebDAV 주소와 Discord 설정은 사용하지 않습니다.

Uploads use three concurrent HTTPS streams per device by default, configurable
from one to six with `CARROT_WEB_UPLOAD_CONCURRENCY`. There is no bandwidth
throttle.

Dashcam uploads offer a per-upload file scope before the size confirmation:
the default sends one original `qcamera` and one `rlog`; **All files in selected
folders** also includes `ecamera`, `fcamera`, `qlog`, and every other regular
file directly in those segment folders. Subdirectories and symlinks are not
followed. A usable `rlog` remains required. The summary, transfer byte totals,
and completion manifest use the selected scope. The choice is not saved for
future uploads, and requests without `includeAllFiles: true` keep the default.

## 로그 전송과 구간 공유

[WIP-FR의 대시캠 화면과 구간 추출 코드](https://github.com/leehyuk1108/carrotpilot/tree/e4e894a5260f20dd21f21cb975987d211e913088/openpilot/selfdrive/carrot)를
기반으로 합니다. 영상 변환과 링크 재생은 씩씩파일럿 NAS 수신기가 담당합니다.

기존 프로젝트의 **YAML 구성**을 [File Station용 수신기](../tools/ssikssik_upload_server/compose.filestation.yml)로
업데이트한 뒤 콤마에서 새 버전을 사용하세요. 기존 폴더와 볼륨, 역방향 프록시 설정을 유지하세요.
업데이트할 때 영상 변환용 FFmpeg도 설치합니다. [수신기 상태](https://logs.ssikssik.synology.me/api/v1/health)에
`"clipSharing": true`가 표시되면 새 구간 공유를 사용할 수 있습니다.

### 구간 공유로 짧은 영상 만들기

1. 시동을 끄고 콤마가 켜져 있을 때 웹 설정에서 **로그 → 대시캠**으로 들어갑니다.
2. 영상을 열고 **구간 공유**를 누릅니다. 10·20·30·60초 중 길이를 고르고
   선택 영역을 끌거나 5초씩 옮깁니다. 제목과 설명은 선택 사항입니다.
3. **링크 만들기**를 누르면 NAS가 선택 구간을 MP4로 변환합니다. 원본 화질을 선택해도
   사용할 수 있는 원본이 없으면 qcamera로 만듭니다. 변환에 필요한 원본 영상 일부 또는
   qcamera 세그먼트 전체가 NAS에 임시 전송될 수 있습니다.
4. 링크를 가진 사람은 7일 동안 선택한 구간의 영상과 핸들 각도, 모델 경로, 속도, 토크 등을
   볼 수 있습니다. GPS 좌표, 오디오, rlog 파일은 이 링크에 포함되지 않습니다.
   영상에 보이는 지명과 직접 적은 설명으로 위치를 알 수 있으니 공유 전에 확인하세요.

File Station의 `docker/ssikssik-upload/logs/clips/<ID>/`에 `video.mp4`와 `data.json`이 남습니다.
7일이 지나면 링크만 만료됩니다. **내가 공유한 영상 → 지우기**는 링크와 NAS의 해당
공유용 파일을 삭제합니다. 별도 전송한 주행 로그와 기기의 원본은 유지됩니다.

### 로그 전송으로 원본 보내기

1. 로그 화면에서 구간과 전송할 파일을 선택합니다. 문제 유형을 여러 개 고르고 주행 상황을
   300자 이내로 입력할 수 있습니다. 재생 중 전송하면 문제 시점도 함께 표시할 수 있습니다.
   원본은 `logs/routes`에 저장되고 입력한 사유와 시점은 `logs/reports`에서 확인할 수 있습니다.
2. 전송 확인창에서 기본으로 선택된 **7일 공유 링크 만들기**를 해제하면 NAS에만 저장됩니다.
3. 전송 결과에서 **Open**을 누르면 그 구간의 다운로드 페이지가 열립니다.
   **복사**는 주행 상황, 전송 시각, 차종, 동글 ID, 시리얼, 브랜치, 커밋과 구간별 결과를 복사합니다.
   외부로 보내기 전에 기기 정보와 링크를 확인하세요.

링크를 받은 사람은 로그인 없이 발급 시점부터 7일간 해당 구간에서 이번에 받은
주행 로그와 전방 영상만 내려받을 수 있습니다. 로그에 위치와 차량 정보가,
영상에 녹음된 소리가 포함될 수 있습니다. 만료되어도 NAS 원본과 이미 내려받은 파일은 남습니다.
같은 이름으로 다시 업로드하면 이전 링크로 교체된 파일을 받을 수 없습니다.
기존 파일이나 자동 진단 전송에는 링크를 발급하지 않습니다.

### 본인 기기만 주행 후 자동 보관하기

[NAS와 콤마의 일회 등록 안내](../tools/ssikssik_private_archive/README.md)에 따라 등록한 기기만
주행을 마치면 기존 업로드 주소로 직접 전송합니다. 모든 파일의 SHA-256을 NAS에서 다시 검증하고
기기 원본이 그대로인지 확인한 구간만 지웁니다. 보관 경로는 `logs/archive`이며 공개 링크를 만들지 않습니다.
등록 기기에서만 **도구 → 웹 설정 → 웹 업로드 → 주행 로그 자동 전송**이 보입니다.
꺼도 미전송 자료는 보존됩니다. NAS가 등록한 동글 ID와 시리얼 기반 식별값이 모두 일치하면
자동·수동 로그와 진단 전송에 기기당 하루 1 GiB 한도를 적용하지 않습니다.
IP당 하루 8 GiB 한도와 파일 크기 제한, 익명 클립 공유 한도는 유지합니다.
등록하지 않은 기기의 수동 전송과 저장 정책은 유지됩니다.

## API and protection policy

- `GET /api/v1/health` is public and reports readiness and limits.
- `POST /api/v1/session` validates a Dongle ID and returns a random,
  short-lived session bound to that device and source IP.
- `PUT /api/v1/upload/{device}/{segment}/{filename}` streams one file. The
  client sends `X-File-Size`; the server writes to a temporary file, verifies
  the exact size, fsyncs it, and atomically renames it.
- `POST /api/v1/complete` stores the manifest. An explicit `share: true` returns
  a random token for each successful segment with an rlog receipt from this
  session, plus a common Unix expiry time. The manifest contains no tokens.
- `GET /s/{token}` lists that segment's permitted downloads. Each
  `GET /s/{token}/{filename}` checks expiry and file identity again. The
  receiver stores only token hashes. Protect proxy logs that may contain URLs.
- `POST /api/v1/tmux/upload` accepts the tmux log and optional settings file as
  multipart data.

The deployed defaults are:

- 1 GiB per Dongle ID per UTC day
- 8 GiB per source IP per UTC day
- no transfer-speed limit
- 3 concurrent uploads per device and 16 globally
- 512 MiB maximum per dashcam file and 16 MiB per tmux request
- 10 GiB free-space floor; existing files are never deleted automatically
- strict device, segment, filename, file-type, and path-confinement checks

There is no directory listing or direct access by storage path. Uploaded files are never executed.
Session issuance is automatic for clients with a valid device ID format.
Any installation that can reach the server can upload.

## DSM deployment with direct File Station storage

Use the standalone [receiver YAML](../tools/ssikssik_upload_server/compose.filestation.yml)
in the **ssikssik-upload** project. The file embeds the server for DSM's
single-file editor. The packaging test checks it against the Python source.

1. In File Station, check that `docker/ssikssik-upload/logs` exists, belongs
   to a regular DSM user and is private. The receiver needs write access.
   A root-owned or anonymous directory fails startup. Leave existing files
   in place. Folder ownership alone may not grant access through a DSM ACL.
   In File Station check Properties > Permission on `logs`. Allow its owner
   read/write access on this folder, its subfolders and files. The process
   does not inherit the DSM user's supplementary groups. Avoid granting
   access to Everyone or changing the entire docker share.
2. If the old `ssikssik-files` copy project is installed, stop it and
   disable its automatic restart. Wait for active uploads to finish.
3. Edit the existing **ssikssik-upload** project's YAML and redeploy it
   in place. Keep the project path `docker/ssikssik-upload`. Do not clean
   or delete the project or remove the old volume. For a new installation
   create the receiver project in that directory with Web Station disabled.
4. The storage and dependency containers exit after setup. The receiver
   drops privileges to the folder owner before importing the server. It
   tests writes under `routes` and `main` before accepting traffic. Check
   its log for `File Station direct storage ready` and the listening port.
   If the probe gets permission denied, the receiver stays offline and
   retries every 15 seconds in the same process. The proxy may return 502
   while it waits. Once the owner can write, startup resumes automatically.
   Keep the same folder owner so the private database remains accessible.
5. Keep the reverse proxy from HTTPS `logs.ssikssik.synology.me` on port
   443 to `http://127.0.0.1:18080`. Leave the DSM management hostname and
   public ports unchanged. Check that `/api/v1/health` returns JSON with
   `ok: true` and `service: "carrot-upload"`. Check an uploaded segment
   and a diagnostic in File Station to confirm the destination.

The receiver streams new files directly into the project's `logs` directory.
Temporary files are renamed there after validation. There is no second log
store, copy job or backfill. Paths relative to that directory are:

- Drive logs and video: `routes/<CarName> <DongleID>/<segment>/`
- Diagnostics and settings: `<GitBranch>/<CarName> <DongleID>/`

The old `ssikssik-upload_upload_logs` volume stays detached. Files already
exported to File Station stay there. As before, a new upload to the same
path replaces the file. Sessions, daily counters and completion manifests
use a separate private `receiver_state` volume. Switching from the old
layout starts new sessions and counters once. Later restarts reuse them.
