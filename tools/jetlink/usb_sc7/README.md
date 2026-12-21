# EV4 주차 절전 감시기

**선택 기능입니다.** 지원 대상은 EV4의 문 신호를 검증한 comma 4와 [호스트 전용 Orin NX](https://github.com/ssikssik/ssikssik-jetson/tree/main/usb-sc7) 조합입니다. 다른 차량이나 USB 구성을 자동 감지해 켜지 않습니다. JetLink 서버 0.9.2에는 주차 승인 요청을 전달하는 기능이 있습니다. 서버 업데이트가 기기별 페어링이나 부팅 설정을 만들지는 않습니다.

## 동작

- 감시기는 comma 계정으로 공유 메모리의 마지막 메시지를 읽습니다. 차량에 CAN을 전송하지 않습니다. 이 기기에서 확인한 64비트 msgq 레이아웃과 UDC `a600000.dwc3`를 사용합니다.
- 시동 꺼짐, 오프로드 상태, 같은 부팅의 마지막 P단 정차, 제어와 주행 추론 정지, 네 문 닫힘 및 V3 Orin 5Gbps 연결을 확인합니다. 콤마가 재부팅된 뒤 주차 기록이 없으면 보류합니다. 버스 0의 0x3E2 메시지에서 길이, CRC와 연속 두 번의 문 상태가 맞아야 합니다. 주차 뒤 버스가 조용해지면 마지막 닫힘을 유지합니다.
- 시동을 끈 뒤 최소 300초를 기다립니다. 문을 열었다 닫으면 닫은 시점부터 다시 셉니다. 모델 준비나 업데이트가 진행 중이면 더 기다립니다. Python과 Rust의 USB 소유자만 로컬 소켓으로 일회성 승인을 요청할 수 있습니다. 두 기기가 승인한 뒤에만 절전을 위해 USB를 분리합니다.
- 문이 열리면 감시기가 소유자에게 USB 재연결을 요청합니다. 시동에 따른 복귀도 유지합니다. 와이파이는 필요 없습니다. 콤마가 꺼졌거나 문 신호가 전달되지 않으면 문으로 깨울 수 없습니다. 재연결 후 양쪽 USB 속도와 모델 준비 상태를 별도로 확인하세요.

## 이미 페어링한 기기의 감시기 갱신

기존 USB 시험본에서 Rust를 계속 쓰는 경우 기존 감시기와 호환됩니다. 이전 Rust 전용 감시기에서 Python으로 전환하려면 먼저 아래 공용 감시기로 갱신하세요. 콤마의 Git 업데이트는 `/data/etc`의 설치본을 덮어쓰지 않습니다.

1. P단 정차, 시동 꺼짐, 젯슨 전원 버튼 접근 가능 상태를 유지합니다. JetLink가 5Gbps 연결 중인지 확인합니다. 절전 중이나 업데이트 도중에는 교체하지 마세요.
2. 기존 `/data/etc/ssikssik-sc7`에 root가 관리하는 `usb-v1` 표시와 comma 소유의 32바이트 `pair` 파일(0400 또는 0600), 부팅 시 `start`를 호출하는 설정이 있어야 합니다. 키를 명령행, 저장소나 로그에 넣지 마세요. 이 절차는 부팅 파일을 수정하지 않습니다.
3. 기존 감시기 두 파일을 별도로 보관한 뒤 콤마에서 아래 명령을 실행합니다. 주차 확인이 실패하면 작업을 중단하세요.

```bash
set -eu
cd /data/openpilot/tools/jetlink/usb_sc7
d=/data/etc/ssikssik-sc7
test -f "$d/usb-v1"
test -f "$d/pair"
PYTHONPATH=/data/openpilot /usr/local/venv/bin/python -B watch.py check
sudo install -m 0644 watch.py "$d/watch.py"
sudo install -m 0755 start "$d/start"
sudo systemctl stop ssikssik-sc7-wake.service
sudo "$d/start"
systemctl is-active ssikssik-sc7-wake.service
journalctl -u ssikssik-sc7-wake.service -b -n 30 --no-pager
```

원복할 때는 동일한 주차 조건에서 보관한 두 파일을 같은 권한으로 되돌리고 감시기를 다시 시작합니다. 페어링이 없는 장치에 활성화 표시만 복제하지 마세요.

모의 시험은 저장소 루트에서 `python3 -m unittest discover -s tools/jetlink/usb_sc7`로 실행합니다. 실제 장치 복귀 시간이나 주행 중 추론 성능을 측정하는 시험은 아닙니다.
