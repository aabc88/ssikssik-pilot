import { radioStatus, bluetoothDeviceName, groupBluetoothDevices, mappingButtons, gestureToken, splitGesture, learnEvents, REMOTE_ACTIONS, gestureOptions, canChangeBluetooth, obdTransport } from "./bluetooth_mapping.js";

const WORDS = {
  ko: {
    bt2Waiting: "주차 후 시동을 끄고 전원과 인터넷을 유지하면 bt2가 자동으로 설치됩니다.",
    bt2Ready: "bt2 설치 완료 · 다음 재부팅 때 적용됩니다.", bt2Paused: "bt2 자동 설치가 보류됐습니다. 설치 안내를 확인하세요.",
    radioOff: "블루투스 꺼짐", needsImage: "블루투스 지원 OS 필요", imageGuide: "설치 안내",
    tile: "블루투스", caption: "주행 중에는 동승자만 설정해 주세요.", radioRow: "블루투스",
    savedDevices: "등록한 장치", nearby: "주변 장치", scanBtn: "검색", scanNow: "검색 중…", settings: "입력 설정",
    helpTitle: "도움말", keyHelp: "버튼 동작 도움말", confirmCode: "장치에 표시된 번호와 일치하는지 확인하세요.",
    useRemote: "리모컨 연결", obdOptions: "OBD2 연결 옵션", pinOption: "PIN 페어링",
    connecting: "페어링 중…", otherDevices: "이름 없는 장치",
    remoteHow: "블루투스 리모컨: ‘리모컨 연결’을 누르면 페어링 후 입력 설정이 열립니다.",
    obdUse: "OBD2 동글로 사용", obdPinUse: "OBD2 동글로 사용 (PIN 페어링)", obdTag: "OBD2 동글", obdNone: "OBD2 동글: 선택 안 됨", remoteUse: "리모컨 연결", remoteSettings: "리모컨 설정",
    forgetConfirm: "이 장치의 저장된 연결 정보(페어링, 리모컨 매핑, OBD2 동글 지정)를 지웁니다. 장치는 다시 검색하면 목록에 나오고, 새로 고를 수 있습니다.", obdHint: "ELM327 추정 (FFF0)",
    fwCurrent: "펌웨어 최신", fwUpdating: "펌웨어 업데이트 중", fwVerify: "업데이트 확인 대기",
    b1Register: "B1 자동 연결 등록", b1Forget: "B1 자동 연결 해제",
    blinkerLeft: "왼쪽 방향지시등 켜기", blinkerRight: "오른쪽 방향지시등 켜기", hazard: "비상등 켜기/끄기 (CAN 시험, 0x1ea·SPAS2)", hazardFast: "빠른 비상등 켜기/끄기 (CAN 시험)",
    blinkRequested: "방향지시등 요청 전달",
    doubleEnabled: "더블클릭 사용", longEnabled: "길게 누르기 사용",
    fastHelp: "두 옵션을 끄면 키 버튼은 누르는 즉시 한 번 실행합니다. 터치 방향은 판별되는 즉시 실행하며, 터치 탭은 뗄 때 실행합니다. 꺼둔 동작의 매핑은 보존됩니다.",
    blinkHelp: "지원하는 젯슨 USB-CAN/B1 차량에서 실제 방향지시등을 조작합니다. 반대 방향을 빠르게 누르면 현재 점멸 종료 후 가장 최근 요청을 실행합니다(대기 최대 3.2초). 방향지시등 자동제어 1·2에서는 5km/h 이하에서 켠 신호를 회전 완료까지 유지하며 같은 버튼으로 취소합니다. 순정 레버가 우선합니다. 실제 방향지시등 입력에 기존 차로변경 설정이 반응할 수 있습니다.",
    title: "블루투스 연결", close: "닫기", scan: "검색", on: "블루투스 켜기", off: "블루투스 끄기",
    help: "조향보조 중에도 동승자가 설정할 수 있습니다. 연결을 끊으면 해당 리모컨을 사용할 수 없습니다. 매핑을 켜면 해당 장치의 원래 터치·키보드·볼륨 입력을 차단합니다. 차로변경은 기존 속도·측후방·조향 조건을 따릅니다. 휴대폰도 페어링할 수 있지만 통화·오디오·네트워크 기능은 제공하지 않습니다.",
    empty: "장치를 페어링 모드로 놓고 검색하세요. 기존 휴대폰에 연결되어 있다면 그 연결을 해제하세요.",
    pair: "페어링", connect: "연결", disconnect: "연결 해제", forget: "삭제", paired: "페어링됨", connected: "연결됨",
    profile: "입력 종류", generic: "일반 키보드 / HID", enabled: "버튼 매핑 사용 (원래 HID 입력 차단)",
    save: "매핑 저장", saved: "저장했습니다", test: "키 등록 / 시험 시작 (120초)", stop: "시험 종료", waiting: "시험 준비 중…",
    testing: "시험 중: 차량 명령은 보내지 않습니다. 버튼을 누르면 아래에 표시됩니다. 새 키는 자동으로 목록에 추가됩니다.",
    idle: "입력 대기",
    grabbed: "HID 입력 독점 중", inactive: "입력 독점 대기 (연결·매핑 사용 여부 확인)", learnHelp: "먼저 입력 종류와 매핑을 저장한 뒤 시험을 시작하세요. 일반 HID는 시험 중 버튼을 눌렀다 떼어 등록합니다. 변경한 기능은 다시 저장해야 적용됩니다. Yiser-J6의 길게 누르기 지원 여부는 리모컨이 보내는 실제 입력에 따라 다릅니다.",
    none: "사용 안 함", accelCruise: "크루즈 + (accelCruise)", decelCruise: "크루즈 − (decelCruise)",
    laneLeft: "왼쪽 차로변경", laneRight: "오른쪽 차로변경", paddleDecel: "패들 감속", gapAdjustCruise: "크루즈 갭",
    up: "위", down: "아래", left: "왼쪽", right: "오른쪽", center: "중앙", "1": "1", "2": "2",
    cancel: "취소", confirm: "확인", pin: "PIN / 패스키", prompt: "페어링 확인", display: "상대 장치에 표시된 번호를 입력하거나 아래 번호를 확인하세요.",
    scanning: "검색 중", ready: "준비", unavailable: "블루투스 어댑터를 사용할 수 없습니다", noService: "입력 서비스가 실행되지 않았습니다",
    unsaved: "변경 내용을 저장하세요", sent: "차량 명령 전달", testEvent: "시험 입력", ignored: "명령 미전달", battery: "배터리",
    single: "짧게 누르기", double: "더블클릭", long: "길게 누르기", carrotCruise: "ssikssik Cruise (가속 제한 진입)",
    gestures: "더블클릭은 두 번의 뗌 간격이 350ms 이내일 때 인식합니다. 더블클릭을 지정한 키는 짧게 누르기도 350ms 기다립니다. ‘길게 누르기’에 기능을 지정하면 누른 채 700ms 후 실행합니다. 크루즈 +/−(10단위 동작 포함)는 이후 500ms 간격으로 반복하고, 나머지 기능은 한 번만 실행합니다. 버튼을 떼거나 연결이 끊기면 반복을 멈춥니다. 페달·핸들 버튼 조작, 크루즈 해제 또는 10초 경과 후에는 떼었다 다시 눌러야 합니다. 누름 시간을 보내지 않는 리모컨은 길게 누르기를 구분할 수 없습니다. 시험 중에는 모든 키에서 세 동작을 구분합니다.",
    multi: "여러 장치를 함께 사용할 수 있으며 장치별로 매핑을 저장합니다 (최대 16개 등록, 실제 동시 연결 수는 기기에 따라 다름). 입력은 순서대로 처리하며 400ms 지난 명령은 버립니다. 키 등록 시험은 선택한 한 장치에만 적용됩니다. 다른 활성 장치는 계속 동작합니다.",
    ssikssikHelp: "씩씩 크루즈는 기존 가속 제한 모드에 진입합니다. 다시 눌러도 해제되지 않으며 크루즈 +로 해제합니다. 실제 가속 제한은 해당 차종의 기존 지원과 씩씩 크루즈 감속 설정을 따릅니다.",
    mappingOn: "매핑 켜짐", mappingOff: "매핑 꺼짐", receiving: "입력 수신 중",
    accelCruiseLong: "크루즈 + 길게 (10단위 조절)", decelCruiseLong: "크루즈 − 길게 (10단위 조절)",
    gapAdjustCruiseLong: "갭 길게 (주행 모드 순환)", lfaButton: "LFA 버튼", lfaButtonLong: "LFA 길게 (차선 모드 전환)",
    cancelCruise: "크루즈 취소", cancelLong: "취소 길게 (크루즈·조향 해제)",
    buttonHelp: "크루즈 +/−는 크루즈가 꺼져 있으면 기존 활성화 조건을 거쳐 켜기를 요청합니다. 버튼의 ‘길게’ 동작도 기능 목록에서 선택할 수 있습니다. 예: 리모컨 짧게 누르기 → 크루즈 + 길게. 이 경우 추가로 기다리지 않고 핸들 버튼의 롱 동작을 한 번 실행합니다. LFA와 갭의 동작은 기존 설정을 따릅니다.",
    b1State_idle: "대기", b1State_connecting: "연결 중", b1State_ready: "준비됨", b1State_sending: "전송 중",
    b1State_waiting: "응답 대기", b1State_driver_override: "운전자 조작 우선", b1State_error: "오류", b1State_missing: "미연결",
    keyPrefix: "키", swipePrefix: "스와이프", tapPrefix: "터치",
  },
  en: {
    bt2Waiting: "Park, switch off the ignition and keep power and internet connected for the automatic bt2 update.",
    bt2Ready: "bt2 installed. Takes effect on the next reboot.", bt2Paused: "Automatic bt2 installation paused. See the installation guide.",
    radioOff: "Bluetooth off", needsImage: "Bluetooth OS required", imageGuide: "Installation guide",
    tile: "Bluetooth", caption: "Only passengers should change settings while driving.", radioRow: "Bluetooth",
    savedDevices: "Saved devices", nearby: "Nearby devices", scanBtn: "Scan", scanNow: "Scanning…", settings: "Input setup",
    helpTitle: "Help", keyHelp: "About buttons", confirmCode: "Check that the code matches the one on your device.",
    useRemote: "Pair remote", obdOptions: "OBD2 options", pinOption: "Pair with PIN",
    connecting: "Pairing…", otherDevices: "Unnamed devices",
    remoteHow: "Bluetooth remote: press ‘Pair remote’; after pairing, the remote settings open.",
    obdUse: "Use as OBD2 dongle", obdPinUse: "Use as OBD2 dongle (PIN pairing)", obdTag: "OBD2 dongle", obdNone: "OBD2 dongle: none selected", remoteUse: "Pair remote", remoteSettings: "Remote settings",
    forgetConfirm: "Delete this device's saved connection (pairing, remote mapping, OBD2 dongle choice)? It shows up again when you scan, and you can choose it again.", obdHint: "likely ELM327 (FFF0)",
    fwCurrent: "Firmware current", fwUpdating: "Updating firmware", fwVerify: "Awaiting firmware verification",
    b1Register: "Register B1 auto-connect", b1Forget: "Remove B1 auto-connect",
    blinkerLeft: "Turn on left indicator", blinkerRight: "Turn on right indicator", hazard: "Hazard lights on/off (CAN test, 0x1ea or SPAS2)", hazardFast: "Fast hazard flash on/off (CAN test)",
    blinkRequested: "Indicator request forwarded",
    doubleEnabled: "Enable double click", longEnabled: "Enable long press",
    fastHelp: "With both options off, keys fire once on press. Touch directions fire when identified; touch taps fire on release. Disabled gesture mappings are preserved.",
    blinkHelp: "Controls physical indicators on supported Jetson USB-CAN/B1 vehicles. Rapid opposite inputs keep the latest request until the current sequence ends (up to 3.2 seconds). Automatic turn signals mode 1/2 holds signals started at or below 5 km/h until turn completion; the same button cancels. The stock lever has priority. Existing lane-change settings may react to the actual indicators.",
    title: "Bluetooth connections", close: "Close", scan: "Scan", on: "Enable Bluetooth", off: "Disable Bluetooth",
    help: "Passengers can change settings while steering assist is active. Disconnecting a remote stops its input. Enabling a mapping captures this device's original touch, keyboard and volume input. Lane changes retain existing speed, blind-spot and steering conditions. Phones can pair; calls, audio and networking are not provided.",
    empty: "Put your device in pairing mode and scan. Disconnect it from its previous phone if needed.",
    pair: "Pair", connect: "Connect", disconnect: "Disconnect", forget: "Forget", paired: "Paired", connected: "Connected",
    profile: "Input profile", generic: "Generic keyboard / HID", enabled: "Use button mapping (capture original HID input)",
    save: "Save mapping", saved: "Saved", test: "Learn / test keys (120s)", stop: "End test", waiting: "Preparing test…",
    testing: "Test mode: no vehicle commands. Press and release a button to see it below. New keys are added to the list automatically.",
    idle: "Waiting for input",
    grabbed: "Exclusive HID capture active", inactive: "Waiting for HID capture (check connection and mapping)",
    learnHelp: "Save the input profile and mapping before testing. Press and release each generic HID button during the test to learn it. Save again to apply edited actions. Long-press support on Yiser-J6 depends on the events reported by the remote.",
    none: "No action", accelCruise: "Cruise + (accelCruise)", decelCruise: "Cruise − (decelCruise)", laneLeft: "Lane change left", laneRight: "Lane change right",
    paddleDecel: "Paddle deceleration", gapAdjustCruise: "Cruise gap", up: "Up", down: "Down", left: "Left", right: "Right", center: "Center", "1": "1", "2": "2",
    cancel: "Cancel", confirm: "Confirm", pin: "PIN / passkey", prompt: "Pairing confirmation", display: "Enter the code shown on the other device, or verify the code below.",
    scanning: "Scanning", ready: "Ready", unavailable: "Bluetooth adapter unavailable", noService: "Input service is not running",
    unsaved: "Save your changes", sent: "Vehicle command sent", testEvent: "Test input", ignored: "Command not sent", battery: "Battery",
    single: "Short press", double: "Double click", long: "Long press", carrotCruise: "ssikssik Cruise (enter acceleration limit)",
    gestures: "Double clicks require releases within 350ms. Assigning a double click delays the short press by 350ms. An assigned Long press fires after holding for 700ms. Cruise +/− (including 10-step actions) then repeat every 500ms; other actions fire once. Release or disconnection stops repetition. After a pedal or steering-wheel button input, cruise disengagement, or 10 seconds, release and press again. Remotes that do not report hold duration cannot distinguish long presses. Test mode recognizes all three gestures on every key.",
    multi: "Use multiple devices with separate mappings (up to 16 saved; simultaneous connections depend on hardware). Commands are processed in order and expire after 400ms. Learning tests only the selected device; other enabled devices continue operating.",
    ssikssikHelp: "ssikssik Cruise enters the existing acceleration-limiting mode. Repeating it keeps the mode on; Cruise + exits it. Actual limiting follows existing vehicle support and the ssikssik Cruise deceleration setting.",
    mappingOn: "Mapping on", mappingOff: "Mapping off", receiving: "Receiving input",
    accelCruiseLong: "Cruise + long (10-step adjustment)", decelCruiseLong: "Cruise − long (10-step adjustment)",
    gapAdjustCruiseLong: "Gap long (cycle driving mode)", lfaButton: "LFA button", lfaButtonLong: "LFA long (toggle lane-line mode)",
    cancelCruise: "Cancel cruise", cancelLong: "Cancel long (cruise and lateral off)",
    buttonHelp: "Cruise +/− request engagement through existing checks when cruise is off. Native long-button actions are separate choices: for example, a short remote press can run Cruise + long once, with no additional hold delay. LFA and gap actions follow existing settings.",
    b1State_idle: "Idle", b1State_connecting: "Connecting", b1State_ready: "Ready", b1State_sending: "Sending",
    b1State_waiting: "Waiting", b1State_driver_override: "Driver override", b1State_error: "Error", b1State_missing: "Missing",
    keyPrefix: "Key", swipePrefix: "Swipe", tapPrefix: "Tap",
  },
  zh: {
    bt2Waiting: "停车熄火后，请保持电源和网络连接，以便自动安装 bt2。",
    bt2Ready: "bt2 已安装，下次重启生效。", bt2Paused: "已暂停自动安装 bt2，请查看安装指南。",
    radioOff: "蓝牙已关闭", needsImage: "需要支持蓝牙的系统", imageGuide: "安装指南",
    tile: "蓝牙", caption: "行驶中请仅由乘客更改设置。", radioRow: "蓝牙",
    savedDevices: "已保存的设备", nearby: "附近设备", scanBtn: "搜索", scanNow: "搜索中…", settings: "输入设置",
    helpTitle: "帮助", keyHelp: "按键操作帮助", confirmCode: "请核对设备上显示的数字。",
    useRemote: "连接遥控器", obdOptions: "OBD2 连接选项", pinOption: "PIN 配对",
    connecting: "配对中…", otherDevices: "未命名设备",
    remoteHow: "蓝牙遥控器：点击“连接遥控器”，配对完成后会打开遥控器设置。",
    obdUse: "用作 OBD2 适配器", obdPinUse: "用作 OBD2 适配器 (PIN 配对)", obdTag: "OBD2 适配器", obdNone: "OBD2 适配器: 未选择", remoteUse: "连接遥控器", remoteSettings: "遥控器设置",
    forgetConfirm: "删除该设备保存的连接信息（配对、遥控映射、OBD2 适配器选择）？重新扫描后仍会显示，可以重新选择。", obdHint: "疑似 ELM327 (FFF0)",
    fwCurrent: "固件已是最新", fwUpdating: "正在更新固件", fwVerify: "等待验证固件",
    b1Register: "注册 B1 自动连接", b1Forget: "取消 B1 自动连接",
    blinkerLeft: "开启左转向灯", blinkerRight: "开启右转向灯",
    blinkRequested: "已转发转向灯请求",
    doubleEnabled: "启用双击", longEnabled: "启用长按",
    fastHelp: "关闭这两个选项时，按键在按下时立即触发一次；触摸方向在识别后立即触发，轻触点击在松开时触发。已关闭手势的映射配置会保留。",
    blinkHelp: "在支持的 Jetson USB-CAN/B1 车辆上控制物理转向灯。快速按反方向会在当前闪烁结束后执行最新请求（最多等待 3.2 秒）。自动转向灯模式 1/2 在 5 km/h 以下开启的信号会保持到转弯完成，再按同侧按钮取消。原车拨杆优先。实际转向灯输入可能会触发已有变道设置。",
    title: "蓝牙连接", close: "关闭", scan: "搜索", on: "开启蓝牙", off: "关闭蓝牙",
    help: "转向辅助开启时乘客也可设置。断开遥控器后将无法使用该遥控器。启用映射会接管该设备原有的触摸、键盘和音量输入。变道仍遵循现有车速、盲区和转向条件。手机也可配对，但不提供通话、音频或网络功能。",
    empty: "请将设备置于配对模式后开始扫描。若已连接其他手机，请先断开。",
    pair: "配对", connect: "连接", disconnect: "断开连接", forget: "删除", paired: "已配对", connected: "已连接",
    profile: "输入类型", generic: "通用键盘 / HID", enabled: "启用 ssikssik 映射（接管原 HID 输入）",
    save: "保存映射", saved: "已保存", test: "按键学习 / 测试 (120秒)", stop: "结束测试", waiting: "正在准备测试…",
    testing: "测试中：不会发送控车指令。按下并松开按钮即可在下方显示，新按键会自动加入列表。",
    idle: "等待输入",
    grabbed: "已独占接管 HID 输入", inactive: "等待接管 HID（请检查连接状态与是否启用映射）",
    learnHelp: "请先保存输入类型和映射配置，再开始测试。通用 HID 在测试期间按下并松开按键即可学习。修改功能后需再次保存生效。Yiser-J6 是否支持长按取决于遥控器实际发送的事件。",
    none: "不使用", accelCruise: "巡航 + (accelCruise)", decelCruise: "巡航 − (decelCruise)",
    laneLeft: "向左变道", laneRight: "向右变道", paddleDecel: "拨片减速", gapAdjustCruise: "跟车时距",
    up: "上", down: "下", left: "左", right: "右", center: "中键", "1": "1", "2": "2",
    cancel: "取消", confirm: "确认", pin: "PIN / 配对码", prompt: "配对确认", display: "请输入对方设备上显示的配对码，或核对下方数字。",
    scanning: "正在扫描", ready: "就绪", unavailable: "蓝牙适配器不可用", noService: "输入服务未运行",
    unsaved: "请先保存更改", sent: "已发送控车指令", testEvent: "测试输入", ignored: "未发送指令", battery: "电量",
    single: "短按", double: "双击", long: "长按", carrotCruise: "ssikssik Cruise（进入加速限制）",
    gestures: "两次松开间隔在 350ms 内识别为双击。若为按键指定了双击，短按也会延迟 350ms 触发。指定“长按”后需按住 700ms 触发；巡航 +/−（含 10 单位调节）随后每 500ms 重复一次，其余功能仅触发一次。松开按键或断开连接会停止重复。踩踏板、操作方向盘按键、退出巡航或超过 10 秒后需松开重按。不上报按住时长的遥控器无法区分长按。测试模式下所有按键均会区分三种手势。",
    multi: "可同时使用多个设备并分别保存映射（最多保存 16 个，实际并发连接数取决于硬件）。指令按顺序处理，超过 400ms 的指令会被丢弃。按键学习仅针对当前选中的设备，其他已启用设备继续正常工作。",
    ssikssikHelp: "ssikssik Cruise 会进入现有加速限制模式。再次按下不会退出，需按巡航 + 退出。实际加速限制遵循车辆支持及 ssikssik 巡航减速设置。",
    mappingOn: "映射已开启", mappingOff: "映射已关闭", receiving: "正在接收输入",
    accelCruiseLong: "巡航 + 长按（10 单位调节）", decelCruiseLong: "巡航 − 长按（10 单位调节）",
    gapAdjustCruiseLong: "时距长按（切换驾驶模式）", lfaButton: "LFA 按键", lfaButtonLong: "LFA 长按（切换车道线模式）",
    cancelCruise: "取消巡航", cancelLong: "长按取消（退出巡航与横向控制）",
    buttonHelp: "巡航关闭时按巡航 +/− 会通过现有条件请求激活。原车按键的“长按”动作可单独选择，例如遥控器短按直接执行一次“巡航 + 长按”，无需额外长按等待。LFA 和时距动作遵循现有设置。",
    b1State_idle: "空闲", b1State_connecting: "连接中", b1State_ready: "就绪", b1State_sending: "发送中",
    b1State_waiting: "等待响应", b1State_driver_override: "驾驶员接管优先", b1State_error: "错误", b1State_missing: "未连接",
    keyPrefix: "按键", swipePrefix: "滑动", tapPrefix: "点击",
  },
};
const DEFAULTS = { up: "accelCruise", down: "decelCruise", left: "laneLeft", right: "laneRight", center: "paddleDecel", "1": "gapAdjustCruise", "2": "none" };
const ACTIONS = REMOTE_ACTIONS;
let dialog, state, selected, draft, timer, devicesSignature, busy = false, promptId, dirty = false, openAfterPair = null, obdAfterPair = null;
const t = (key) => WORDS[typeof LANG !== "undefined" && (LANG === "ko" || LANG === "zh") ? LANG : "en"][key] || key;
const actionLabel = (action) => t(action === "cancel" ? "cancelCruise" : action);
const buttonLabel = (base) => {
  if (base.startsWith("key:")) return `${t("keyPrefix")} ${base.slice(4)}`;
  if (base.startsWith("swipe:")) return `${t("swipePrefix")} ${base.slice(6).toUpperCase()}`;
  if (base.startsWith("tap:")) return `${t("tapPrefix")} (${base.slice(4).replace(":", ", ")})`;
  return t(base);
};
const tokenLabel = (token) => { const [base, gesture] = splitGesture(token); return `${buttonLabel(base)} · ${t(gesture)}`; };
const b1StateLabel = (value) => {
  if (!value) return "";
  const [state, ...details] = value.split(" · ");
  const key = `b1State_${state}`, label = t(key);
  return [label === key ? state : label, ...details].join(" · ");
};
let seenEvents = new Set();
const element = (tag, text, className) => { const e = document.createElement(tag); if (text != null) e.textContent = text; if (className) e.className = className; return e; };
const part = (id) => dialog.querySelector(`[data-bt="${id}"]`);
const region = (id, tag = "div", className) => { const e = element(tag, null, className); e.dataset.bt = id; return e; };
// Ink for the one action a card is about, fill for the rest; text links for row actions, red for what cannot be undone.
function button(label, action, { mutation = true, kind = "fill" } = {}) {
  const e = element("button", t(label), `bt-pill bt-pill--${kind}`); e.type = "button";
  if (mutation) e.dataset.mutation = "true";
  e.onclick = mutation ? () => run(action) : action; return e;
}
function link(label, action, danger = false) {
  const e = element("button", t(label), `bt-link${danger ? " bt-link--danger" : ""}`); e.type = "button";
  e.dataset.mutation = "true"; e.onclick = () => run(action); return e;
}
function section(titleKey, ...children) {
  const box = element("section", null, "bt-section"), head = element("div", null, "bt-section__head");
  head.append(element("h3", t(titleKey), "bt-section__title")); box.append(head, ...children); return box;
}
function details(summary, ...children) {
  const box = element("details", null, "bt-details"); box.append(element("summary", summary), ...children); return box;
}
// appConfirm shows the page-level #appDialog, but this showModal() <dialog> sits in the top layer and would cover it
// (seen on the device 12-09: the confirm stayed hidden behind and the buttons stayed locked). Show it inside for the call.
async function confirmHere(message, title) {
  const box = document.getElementById("appDialog"), home = box?.parentNode, next = box?.nextSibling;
  if (box && dialog?.open) dialog.append(box);
  try { return await appConfirm(message, { title }); }
  finally { if (box && home && box.parentNode !== home) home.insertBefore(box, next); }
}
async function api(operation, data) {
  const response = await fetch(`/api/bluetooth${operation ? `/${operation}` : ""}`, operation ? {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(data || {}),
  } : { cache: "no-store" });
  if (!response.ok) throw new Error(await response.text());
  return response.json();
}
async function run(action) {
  if (busy) return;
  busy = true; lock(); part("error").textContent = "";
  try { await action(); await refresh(); } catch (error) { part("error").textContent = error.message; }
  finally { busy = false; lock(); }
}
function lock() {
  dialog?.querySelectorAll('[data-mutation="true"]').forEach(e => {
    e.disabled = busy || !canChangeBluetooth(state, e.dataset.bt) || e.dataset.gestureDisabled === "true";
  });
}
function selectDevice(device) {
  if (dirty) { part("error").textContent = t("unsaved"); return; }
  selected = device.address;
  const stored = state.config.devices[selected];
  draft = stored ? structuredClone(stored) : { name: device.name, profile: /yiser-j6/i.test(device.name) ? "yiser-j6" : "generic", enabled: false, mapping: {}, gestures: { double: false, long: false } };
  if (!stored && draft.profile === "yiser-j6") draft.mapping = { ...DEFAULTS };
  draft.gestures = { ...gestureOptions(draft) };
  dirty = false;
  seenEvents = new Set((state.runtime.recent_events || []).map(e => e.id)); renderEditor();
  part("editor").scrollIntoView({ block: "start" });
}
function renderEditor() {
  const editor = part("editor"); editor.replaceChildren(); editor.hidden = !draft; if (!draft) return;
  const head = element("div", null, "bt-section__head");
  const close = element("button", t("close"), "bt-link"); close.type = "button";
  close.onclick = () => { selected = draft = null; dirty = false; renderEditor(); };
  head.append(element("h3", `${t("settings")} · ${draft.name || selected}`, "bt-section__title"), close);
  const card = element("div", null, "bt-card bt-list");
  const label = element("label", null, "bt-row bt-row--field"), select = element("select");
  for (const [value, text] of [["yiser-j6", "Yiser-J6"], ["generic", t("generic")]]) { const option = element("option", text); option.value = value; select.append(option); }
  select.value = draft.profile; select.dataset.mutation = "true";
  select.onchange = () => { draft.profile = select.value; draft.mapping = select.value === "yiser-j6" ? { ...DEFAULTS } : {}; dirty = true; renderEditor(); };
  label.append(element("span", t("profile"), "bt-row__label"), select);
  const enabledLabel = element("label", null, "bt-row bt-row--field"), enabled = element("input", null, "bt-switch");
  enabled.type = "checkbox"; enabled.checked = draft.enabled; enabled.dataset.mutation = "true";
  enabled.onchange = () => { draft.enabled = enabled.checked; dirty = true; };
  enabledLabel.append(element("span", t("enabled"), "bt-row__label"), enabled);
  card.append(label, enabledLabel);
  for (const kind of ["double", "long"]) {
    const row = element("label", null, "bt-row bt-row--field"), toggle = element("input", null, "bt-switch");
    toggle.type = "checkbox"; toggle.checked = draft.gestures[kind]; toggle.dataset.mutation = "true";
    toggle.onchange = () => { draft.gestures[kind] = toggle.checked; dirty = true; renderMappings(); };
    row.append(element("span", t(`${kind}Enabled`), "bt-row__label"), toggle); card.append(row);
  }
  const actions = element("div", null, "bt-actions bt-actions--editor");
  actions.append(button("save", async () => {
    await api("device-config", { address: selected, device: draft });
    dirty = false; part("notice").textContent = t("saved");
  }, { kind: "ink" }), button("test", async () => {
    if (dirty || !state.config.devices[selected]) throw new Error(t("unsaved"));
    seenEvents = new Set((state.runtime.recent_events || []).map(e => e.id));
    await api("learn", { address: selected, enabled: true }); part("notice").textContent = t("waiting");
  }), button("stop", async () => { await api("learn", { address: selected, enabled: false }); }));
  editor.append(head, card, region("mapping", "div", "bt-mapping"), actions, region("notice", "p", "bt-note"), region("capture", "p", "bt-note"),
    region("event", "output", "bt-event"),
    details(t("keyHelp"), element("p", t("fastHelp")), element("p", t("blinkHelp")), element("p", t("learnHelp")), element("p", t("gestures")), element("p", t("buttonHelp")), element("p", t("ssikssikHelp"))));
  renderMappings(); lock();
}
function renderMappings() {
  const rows = part("mapping"); rows.replaceChildren();
  for (const base of mappingButtons(draft.mapping)) {
    const group = element("fieldset", null, "bt-card bt-list bt-mapping__group"); group.append(element("legend", buttonLabel(base)));
    for (const gesture of ["single", "double", "long"]) {
      const token = gestureToken(base, gesture), label = element("label", null, "bt-row bt-row--field"), select = element("select"); select.dataset.mutation = "true";
      select.dataset.gestureDisabled = String(gesture !== "single" && !draft.gestures[gesture]);
      select.setAttribute("aria-label", tokenLabel(token));
      for (const value of ACTIONS) { const option = element("option", actionLabel(value)); option.value = value; select.append(option); }
      select.value = draft.mapping[token] || "none"; select.onchange = () => { draft.mapping[token] = select.value; dirty = true; };
      label.append(element("span", t(gesture), "bt-row__label"), select); group.append(label);
    }
    rows.append(group);
  }
  lock();
}
function deviceRow(device) {
  const { address, connected, paired, battery, uuids } = device;
  const name = bluetoothDeviceName(device);
  const transport = obdTransport(uuids);
  const stored = state.config.devices[address], isObd = state.obd?.address === address;
  const row = element("div", null, "bt-row bt-device"), main = element("div", null, "bt-row__main");
  const meta = [connected ? t("connected") : paired ? t("paired") : "", battery != null && t("battery") + " " + battery + "%",
    isObd ? t("obdTag") : transport === "ble" && t("obdHint"), stored && t(stored.enabled ? "mappingOn" : "mappingOff"),
    state.runtime.grabbed?.includes(address) && t("receiving")].filter(Boolean);
  main.append(element("strong", name === "Carrot-B1" ? "ssikssik B1" : name || address, "bt-row__head"), element("span", meta.join(" · "), "bt-row__sub"));
  if (name) main.append(element("span", address, "bt-address"));
  row.append(main);
  if (name === "Carrot-B1" && uuids?.includes("db340a90-804c-4ead-af37-8a0e6af754a1")) {
    if (state.b1?.address !== address) row.append(button("b1Register", () => api("b1-register", { address })));
    return row;
  }
  const pairObd = async () => { openAfterPair = null; await api("pair", { address }); obdAfterPair = address; };
  const useObd = () => api("obd-select", { address });
  if (!isObd && !paired) {
    const options = element("div", null, "bt-actions");
    options.append(button("obdUse", useObd), button("pinOption", pairObd));
    const obd = details(t("obdOptions"), options);
    obd.open = !!transport;
    main.append(obd);
    row.append(button("useRemote", async () => { obdAfterPair = null; await api("pair", { address }); openAfterPair = address; }));
  } else {
    const links = element("div", null, "bt-row__links");
    if (isObd) {
      if (!paired) links.append(link("pinOption", pairObd));
    } else {
      const action = connected ? "disconnect" : "connect";
      links.append(link(action, () => api(action, { address })));
      if (transport) links.append(link("obdUse", useObd));
      row.append(button("settings", () => selectDevice(device), { mutation: false }));
    }
    links.append(link("forget", async () => {
      if (!await confirmHere(t("forgetConfirm"), name || address)) return;
      await api("forget", { address });
      if (selected === address) { selected = draft = null; dirty = false; renderEditor(); }
    }, true));
    main.append(links);
  }
  return row;
}
function renderDevices() {
  const devices = [...state.devices].sort((a, b) => a.address.localeCompare(b.address));
  const signature = JSON.stringify(devices.map(({ address, name, paired, connected, battery, uuids }) => ({ address, name, paired, connected, battery, uuids,
    enrolled: state.b1?.address, obd: state.obd?.address, enabled: state.config.devices[address]?.enabled, grabbed: state.runtime.grabbed?.includes(address) })));
  if (signature === devicesSignature) return;
  devicesSignature = signature;
  const { saved, nearby, unknown } = groupBluetoothDevices(devices, state.obd?.address, state.b1?.address);
  for (const [id, items] of [["devices", saved], ["nearby", nearby], ["unknown", unknown]]) {
    const list = part(id);
    const expanded = new Map([...list.querySelectorAll(".bt-device details")].map(el => [el.closest(".bt-device").dataset.address, el.open]));
    list.replaceChildren(...items.map(device => {
      const row = deviceRow(device);
      row.dataset.address = device.address;
      const options = row.querySelector("details");
      if (options && expanded.has(device.address)) options.open = expanded.get(device.address);
      return row;
    }));
    list.hidden = !items.length;
  }
  part("savedSection").hidden = !saved.length;
  part("unnamed").hidden = !unknown.length;
  part("unnamed").querySelector("summary").textContent = t("otherDevices") + " (" + unknown.length + ")";
  part("nearbyNote").textContent = !nearby.length && !unknown.length ? t("empty") : "";
}
function renderPrompt() {
  const prompt = state.prompt;
  if ((prompt?.id || null) === promptId) return;
  promptId = prompt?.id || null; const box = part("prompt"); box.replaceChildren(); box.hidden = !prompt;
  if (!prompt) return;
  box.append(element("span", t("prompt"), "bt-kicker"));
  if (prompt.name || prompt.address) {
    box.append(element("strong", prompt.name || prompt.address, "bt-prompt__device"));
    if (prompt.name && prompt.address) box.append(element("span", prompt.address, "bt-prompt__address"));
  }
  box.append(element("p", t(prompt.kind === "RequestConfirmation" ? "confirmCode" : "display")));
  if (prompt.value != null && prompt.value !== "") box.append(element("div", prompt.value, "bt-code"));
  let input;
  if (["RequestPinCode", "RequestPasskey"].includes(prompt.kind)) {
    input = element("input"); input.placeholder = t("pin"); input.setAttribute("aria-label", t("pin")); input.maxLength = prompt.kind === "RequestPasskey" ? 6 : 16;
    input.inputMode = prompt.kind === "RequestPasskey" ? "numeric" : "text"; box.append(input);
  }
  const actions = element("div", null, "bt-actions"), cancel = button("cancel", () => api("cancel"));
  actions.append(cancel);
  if (!prompt.kind.startsWith("Display")) actions.append(button("confirm", () => api("answer", { id: prompt.id, value: input ? input.value : true }), { kind: "ink" }));
  box.append(actions); lock(); box.scrollIntoView({ block: "nearest" });
}
async function refresh() {
  if (!dialog?.open) return;
  const sheet = dialog, next = await api();
  if (dialog !== sheet || !sheet.open) return;
  state = next;
  const mode = radioStatus(state), scanning = mode === "scanning";
  part("meta").textContent = t(mode);
  const osLabel = { waiting: "bt2Waiting", ready: "bt2Ready", paused: "bt2Paused" }[state.bt2Status];
  part("bt2Status").textContent = osLabel ? t(osLabel) : "";
  part("bt2Status").hidden = !osLabel;
  part("imageGuide").hidden = !state.imageRequired && !osLabel;
  part("status").textContent = state.runtime.alive ? "" : t("noService");
  const radio = part("radio");
  radio.dataset.state = state.radioEnabled ? "on" : "off"; radio.setAttribute("aria-checked", String(!!state.radioEnabled));
  part("service").textContent = [state.error, ...Object.values(state.runtime.errors || {}), state.pair?.error].filter(Boolean).join(" · ");
  part("scan").textContent = t(scanning ? "scanNow" : "scanBtn");
  part("pairState").textContent = state.pair?.state === "pairing" ? t("connecting") : "";
  part("cancel").hidden = !scanning && state.pair?.state !== "pairing";
  const firmwareLabel = { current: "fwCurrent", updating: "fwUpdating", "waiting for reboot": "fwVerify", "waiting for build identity": "fwVerify" }[state.b1?.firmware];
  part("b1Status").textContent = state.b1?.address ? ["ssikssik B1", state.b1.address, b1StateLabel(state.b1.state), firmwareLabel && t(firmwareLabel)].filter(Boolean).join(" · ") : "";
  part("b1Status").parentElement.hidden = !state.b1?.address;
  part("obdStatus").parentElement.hidden = !state.obd?.address;
  const obd = state.devices.find(d => d.address === state.obd?.address);
  part("obdStatus").textContent = state.obd?.address ? `${t("obdTag")}: ${[obd?.name, state.obd.address].filter(Boolean).join(" · ")}` : t("obdNone");
  renderDevices(); renderPrompt();
  const paired = openAfterPair && state.devices.find(d => d.address === openAfterPair && d.paired);
  if (paired && !dirty) { openAfterPair = null; selectDevice(paired); }  // "Use as Bluetooth remote": pairing done -> remote settings
  // PIN pairing done -> OBD2 pick. Wait for the Pair reply (pair.state 'paired'), not the device's Paired flag: BlueZ
  // sets Paired before its SDP browse fills UUIDs, and obdd needs the serial port UUID to pick RFCOMM (review 12-10).
  const pin = obdAfterPair && state.pair?.address === obdAfterPair ? state.pair.state : null;
  if (state.pair?.address === openAfterPair && ["cancelled", "error"].includes(state.pair.state)) openAfterPair = null;
  if (pin === "cancelled" || pin === "error") obdAfterPair = null;  // never pick it later on a remote pairing
  else if (pin === "paired") { const mac = obdAfterPair; obdAfterPair = null; await api("obd-select", { address: mac }); }
  const learning = state.runtime.learning;
  if (draft) {
    part("capture").textContent = (state.runtime.grabbed || []).includes(selected) ? t("grabbed") : t("inactive");
    part("notice").textContent = learning?.address === selected ? `${t("testing")} (${Math.max(0, Math.ceil(learning.until - state.runtime.time))}s)` : dirty ? t("unsaved") : "";
    const events = state.runtime.recent_events || (state.runtime.last_event ? [state.runtime.last_event] : []);
    const fresh = events.filter(e => e.address === selected && !seenEvents.has(e.id));
    for (const event of fresh) {
      seenEvents.add(event.id);
      const sentLabel = ["blinkerLeft", "blinkerRight"].includes(event.action) ? "blinkRequested" : "sent";
      part("event").textContent = `${tokenLabel(event.button)} → ${actionLabel(event.action)} · ${t(event.reason === "test" ? "testEvent" : event.emitted ? sentLabel : "ignored")}`;
    }
    if (learning?.address === selected && learnEvents(draft.mapping, fresh)) { dirty = true; renderMappings(); }
    if (seenEvents.size > 256) seenEvents = new Set(events.map(e => e.id));
  }
  lock();
}
function open() {
  if (dialog?.open) return;
  dialog?.remove(); state = selected = draft = promptId = devicesSignature = openAfterPair = obdAfterPair = null; dirty = false; seenEvents = new Set();
  dialog = element("dialog", null, "tools-sheet carrot-bt-dialog"); dialog.setAttribute("aria-label", t("title"));
  const sheet = dialog;
  const head = element("header", null, "bt-head"), titles = element("div");
  titles.append(element("h2", t("title"), "bt-title"), region("meta", "p", "bt-meta"));
  const close = element("button", null, "tools-sheet__close"); close.type = "button"; close.setAttribute("aria-label", t("close")); close.onclick = () => dialog.close();
  head.append(titles, close);

  const radioCard = element("div", null, "bt-card bt-list bt-card--first");
  const radio = element("button", null, "bt-row bt-row--switch"); radio.type = "button"; radio.dataset.bt = "radio"; radio.dataset.mutation = "true";
  radio.setAttribute("role", "switch"); radio.append(element("span", t("radioRow"), "bt-row__label"));
  radio.onclick = () => run(() => api("radio", { enabled: !state.radioEnabled }));
  const guide = element("a", t("imageGuide"), "bt-row");
  guide.href = "https://github.com/ssikssik/ssikssik-pilot/tree/main/tools/agnos/c4_bluetooth";
  guide.target = "_blank"; guide.rel = "noopener noreferrer"; guide.dataset.bt = "imageGuide"; guide.hidden = true;
  radioCard.append(radio, guide);
  const b1 = element("div", null, "bt-row");
  const b1Forget = link("b1Forget", () => api("b1-forget"), true);
  b1.append(region("b1Status", "span", "bt-row__sub"), b1Forget);
  const obd = element("div", null, "bt-row");
  obd.append(region("obdStatus", "span", "bt-row__sub"));
  b1.hidden = obd.hidden = true;
  radioCard.append(b1, obd);
  const saved = section("savedDevices", region("devices", "div", "bt-card bt-list"));
  saved.dataset.bt = "savedSection"; saved.hidden = true;
  const unnamed = details(t("otherDevices"), region("unknown", "div", "bt-card bt-list"));
  unnamed.dataset.bt = "unnamed"; unnamed.hidden = true;
  const nearby = section("nearby", region("nearby", "div", "bt-card bt-list"), unnamed, region("nearbyNote", "p", "bt-note"));
  const scan = button("scanBtn", () => api("scan"), { kind: "ink" }); scan.dataset.bt = "scan"; scan.title = t("scan");
  const cancel = link("cancel", () => api("cancel")); cancel.dataset.bt = "cancel"; cancel.hidden = true;
  const actions = element("div", null, "bt-actions"); actions.append(cancel, scan); nearby.firstChild.append(actions);
  const steps = element("ol");
  for (const line of getUIText("obd_howSteps").split("\n")) steps.append(element("li", line));
  const help = details(t("helpTitle"), element("p", t("remoteHow")), element("p", t("help")), element("p", t("multi")));
  help.classList.add("bt-help");
  dialog.append(head, element("p", t("caption"), "bt-caption"), region("status", "p", "bt-alert"), region("service", "p", "bt-alert"),
    region("error", "p", "bt-alert"), region("bt2Status", "p", "bt-note"), radioCard, region("pairState", "p", "bt-note"), region("prompt", "div", "bt-card bt-prompt"),
    saved, nearby, region("editor", "section", "bt-section bt-editor"), help, details(getUIText("obd_howTitle"), steps));
  part("prompt").hidden = true; part("editor").hidden = true;
  part("error").setAttribute("role", "alert"); part("status").setAttribute("role", "status");
  dialog.addEventListener("close", () => { if (dialog === sheet) clearTimeout(timer); /* Test expiry is explicit; closing never silently re-enables commands. */ });
  document.body.append(dialog); dialog.showModal(); lock();
  let pollFailed = false;
  const poll = async () => {
    try { await refresh(); if (pollFailed && dialog === sheet) part("error").textContent = ""; pollFailed = false; }
    catch (error) { pollFailed = true; if (dialog === sheet) part("error").textContent = error.message; }
    finally { if (dialog === sheet && sheet.open) timer = setTimeout(poll, 250); }
  }; poll();
}
globalThis.SsikssikBluetooth = {
  init() {
    const syncButton = () => {
      const button = document.getElementById("btnToolsBluetooth");
      if (button) {
        const label = button.querySelector("#toolsBluetoothLabel") || button;
        label.textContent = t("tile");
        button.onclick = open;
      }
    };
    syncButton();
    if (!globalThis.__ssikssikBluetoothLangBound) {
      globalThis.__ssikssikBluetoothLangBound = true;
      window.addEventListener("carrot:languagechange", syncButton);
    }
  },
};
