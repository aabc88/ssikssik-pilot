use super::{
    adapter::{
        format_status_label, status_label_with, OwnerRecord, Progress, StatusPaths, StatusSnapshot,
        MODEL_KEY, NEXT_MODEL_KEY, PROGRESS_KEY, SPEC_KEY, USB_KEY, WIFI_KEY, WIFI_STATUS,
    },
    assets::JetlinkAssets,
    models::{
        additions_from, base_sha, builtin_models, choose_model_with, effective_sha, group_detail,
        is_n16, is_printable, lookup_with, model_detail, model_groups_with, needs_n16_server,
        parse_catalog, selected_sha_with, ADDITIONS_GROUP, BEHAVIOR_SOURCE, FAIRY, LS2_A0_SHA,
        LS2_BYTES, LS2_L10B_SHA, N16_BYTES, N16_KR5_SHA, N16_KR8_SHA, N16_SHA, N16_SHAS,
        N16_T6W5_BYTES, N16_T6W5_SHA, PARALLAX_BYTES, PARALLAX_NAME, PARALLAX_SHA, SPRINGBOCK,
    },
    park::{self, editable_with, PARK_FILE, TTL_NS},
    wifi::{
        self, confirm_peer, find_with, label_for, stage_label, stop_with, sync_with, trust_with,
        view_with, RpcAction, RpcFault, RpcRequest, RpcStage, RpcView, LABELS,
    },
    wifi_page::INFO_TEXT,
    CatalogSource, JetlinkEnv, JetlinkModelPage, JetlinkSettingsLayout, JetlinkWifiPage,
};
use crate::{
    context::{Action, Actions, Context, Page, PrimeStatus, Translations},
    device::{Config as DeviceConfig, Device as DevicePower},
    mici::{
        settings::device::{self, Device},
        widgets::big_button::{BigButton, Kind},
    },
    params::{store::Store, Read},
    state::{messages, ModelStatus, UiState},
};
use openpilot_messaging::runtime::SubMaster;
use openpilot_ui_framework::{
    draw::{Draw, ImageDraw, TextDraw},
    geometry::{MouseEvent, Point, Rect},
    keys::KeyboardInput,
    multilang::Multilang,
    navigation::NavWidget,
    stack::NavigationStack,
    text::{Font, Measure},
    widget::{Frame, NavigationQueue, RenderResult, Widget, WidgetHandle, WidgetState},
    Error,
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

#[derive(Default)]
struct DummyDraw;

impl Measure for DummyDraw {
    fn measure(&self, _: Font, text: &str, size: f32, _: f32) -> Point {
        Point {
            x: 0.5 * size * text.chars().count() as f32,
            y: size,
        }
    }
}

impl Draw for DummyDraw {
    fn text(&mut self, _: TextDraw<'_>) -> Result<(), Error> {
        Ok(())
    }
    fn rounded(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
        Ok(())
    }
    fn rounded_segments(&mut self, _: Rect, _: f32, _: i32, _: u32, _: bool) -> Result<(), Error> {
        Ok(())
    }
    fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
        Ok(())
    }
    fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
        Ok(())
    }
    fn scissor(&mut self, _: Option<Rect>) -> Result<(), Error> {
        Ok(())
    }
    fn gradient(&mut self, _: Rect, _: [u32; 4]) -> Result<(), Error> {
        Ok(())
    }
    fn image(&mut self, _: ImageDraw) -> Result<(), Error> {
        Ok(())
    }
}

#[derive(Default)]
struct RootStub {
    state: WidgetState,
}

impl Widget for RootStub {
    fn state(&self) -> &WidgetState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut WidgetState {
        &mut self.state
    }
    fn paint(&mut self, _: &Frame<'_>, _: &mut dyn Draw) -> Result<RenderResult, Error> {
        Ok(RenderResult::None)
    }
}

fn test_context(tmp: &tempfile::TempDir) -> Context {
    let params = Rc::new(Store::new(
        openpilot_params::Params::open(tmp.path(), "params").unwrap(),
    ));
    let memory = Rc::new(Store::new(
        openpilot_params::Params::open(tmp.path(), "memory").unwrap(),
    ));
    let translations_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../openpilot/selfdrive/ui/translations");
    Context {
        ui: Rc::new(RefCell::new(
            UiState::new(params.as_ref(), 0.0, ModelStatus::default()).unwrap(),
        )),
        messages: Rc::new(RefCell::new(
            SubMaster::detached(&messages::services(false), Default::default()).unwrap(),
        )),
        device: Rc::new(RefCell::new(DevicePower::new(DeviceConfig {
            big: false,
            pc: false,
            mici: true,
            target_fps: 60,
        }))),
        params,
        memory,
        translations: Translations::new(
            Multilang::new(&translations_root, Some("en")).unwrap(),
        ),
        prime: Arc::new(PrimeStatus::default()),
        api: crate::services::Api::new(
            "http://127.0.0.1:1".into(),
            tmp.path().into(),
            tmp.path().into(),
        ),
        poll_gate: Arc::default(),
        actions: Actions::default(),
        big: false,
        pc: false,
        device_type: "mici".into(),
        now_monotonic: Rc::new(|| 10.0),
        model_status: Rc::new(|| Ok(ModelStatus::default())),
        now_wall: Rc::new(chrono::Local::now),
        source_root: tmp.path().into(),
        persist_root: tmp.path().into(),
        callbacks: Rc::default(),
    }
}

fn offline_wifi_rpc() -> wifi::Rpc {
    Rc::new(|_, _| Err(RpcFault::Unavailable))
}

fn test_env(dir: &Path, clock_ns: Rc<Cell<u64>>) -> JetlinkEnv {
    JetlinkEnv {
        shm_dir: Some(dir.to_path_buf()),
        status_paths: StatusPaths::in_dir(dir),
        catalog: CatalogSource::Empty,
        boot_id: Some("boot-test-1".into()),
        now_ns: Rc::new(move || clock_ns.get()),
        wifi_rpc: offline_wifi_rpc(),
    }
}

#[derive(Clone)]
struct MockWifiDaemon {
    state: Rc<RefCell<MockWifiState>>,
}

struct MockWifiState {
    params: Rc<Store>,
    view: RpcView,
    fault: Option<RpcFault>,
    calls: Vec<(RpcRequest, u64)>,
}

impl MockWifiDaemon {
    fn new(params: Rc<Store>, view: RpcView) -> Self {
        Self {
            state: Rc::new(RefCell::new(MockWifiState {
                params,
                view,
                fault: None,
                calls: Vec::new(),
            })),
        }
    }

    fn set_view(&self, view: RpcView) {
        self.state.borrow_mut().view = view;
    }

    fn set_fault(&self, fault: Option<RpcFault>) {
        self.state.borrow_mut().fault = fault;
    }

    fn calls(&self) -> Vec<(RpcRequest, u64)> {
        self.state
            .borrow()
            .calls
            .iter()
            .map(|(req, ts)| {
                (
                    RpcRequest {
                        action: req.action,
                        peer: req.peer.clone(),
                    },
                    *ts,
                )
            })
            .collect()
    }

    fn clear_calls(&self) {
        self.state.borrow_mut().calls.clear();
    }

    fn rpc(&self) -> wifi::Rpc {
        let state = self.state.clone();
        Rc::new(move |request, issued_ns| {
            let mut s = state.borrow_mut();
            s.calls.push((
                RpcRequest {
                    action: request.action,
                    peer: request.peer.clone(),
                },
                issued_ns,
            ));
            if let Some(fault) = s.fault {
                return Err(fault);
            }
            let reply = match request.action {
                RpcAction::View => {
                    if request.peer.is_some() {
                        return Err(RpcFault::Conflict);
                    }
                    RpcView {
                        enabled: s.view.enabled,
                        editable: s.view.editable,
                        state: s.view.state,
                        trusted: s.view.trusted,
                        peer: s.view.peer.clone(),
                    }
                }
                RpcAction::Find => {
                    if !s.view.editable || s.view.trusted || request.peer.is_some() {
                        return Err(RpcFault::Conflict);
                    }
                    s.view.state = RpcStage::Search;
                    s.view.peer = None;
                    RpcView {
                        enabled: s.view.enabled,
                        editable: s.view.editable,
                        state: s.view.state,
                        trusted: s.view.trusted,
                        peer: s.view.peer.clone(),
                    }
                }
                RpcAction::Trust => {
                    let Some(peer) = request.peer else {
                        return Err(RpcFault::Conflict);
                    };
                    if !s.view.editable
                        || s.view.trusted
                        || s.view.state != RpcStage::Confirm
                        || s.view.peer.as_deref() != Some(peer.as_str())
                    {
                        return Err(RpcFault::Conflict);
                    }
                    let bytes = serde_json::to_vec(&json!({ "rust_peer": peer })).unwrap();
                    s.params.put(WIFI_KEY, &bytes).unwrap();
                    s.view.trusted = true;
                    s.view.state = RpcStage::Paired;
                    s.view.peer = Some(peer);
                    RpcView {
                        enabled: s.view.enabled,
                        editable: s.view.editable,
                        state: s.view.state,
                        trusted: s.view.trusted,
                        peer: s.view.peer.clone(),
                    }
                }
                RpcAction::Sync => {
                    let Some(peer) = request.peer else {
                        return Err(RpcFault::Conflict);
                    };
                    if !s.view.editable
                        || !s.view.trusted
                        || matches!(s.view.state, RpcStage::Search | RpcStage::Different)
                        || s.view.peer.as_deref() != Some(peer.as_str())
                    {
                        return Err(RpcFault::Conflict);
                    }
                    s.view.state = RpcStage::Search;
                    RpcView {
                        enabled: s.view.enabled,
                        editable: s.view.editable,
                        state: s.view.state,
                        trusted: s.view.trusted,
                        peer: s.view.peer.clone(),
                    }
                }
                RpcAction::Stop => {
                    let saved = wifi::state(s.params.as_ref())
                        .unwrap()
                        .0
                        .rust_peer()
                        .map(str::to_owned);
                    let expected_peer = if s.view.state == RpcStage::Disconnected {
                        saved.as_deref()
                    } else {
                        s.view.peer.as_deref()
                    };
                    if request.peer.as_deref() != expected_peer {
                        return Err(RpcFault::Conflict);
                    }
                    if saved.is_some() {
                        s.params.remove(WIFI_KEY).unwrap();
                    }
                    s.view.trusted = false;
                    s.view.peer = None;
                    if s.view.state != RpcStage::Disconnected {
                        s.view.state = RpcStage::Off;
                    }
                    RpcView {
                        enabled: s.view.enabled,
                        editable: s.view.editable,
                        state: s.view.state,
                        trusted: s.view.trusted,
                        peer: s.view.peer.clone(),
                    }
                }
            };
            Ok(reply)
        })
    }
}

fn frame_at<'a>(
    monotonic: f64,
    keyboard: &'a KeyboardInput,
    navigation: &'a NavigationQueue,
) -> Frame<'a> {
    Frame {
        index: 1,
        now: monotonic,
        monotonic,
        keyboard,
        navigation,
        dt: 1.0 / 60.0,
        target_fps: 60.0,
        awake: true,
        events: &[],
        last_event: MouseEvent::default(),
        cursor: Point::default(),
        wheel: 0.0,
        show_touches: false,
    }
}

fn viewport() -> Rect {
    Rect {
        x: 0.0,
        y: 0.0,
        width: 536.0,
        height: 240.0,
    }
}

fn button_at(scroller: &openpilot_ui_framework::scroller::Scroller, index: usize) -> &BigButton {
    (scroller.item(index).unwrap() as &dyn std::any::Any)
        .downcast_ref::<BigButton>()
        .unwrap()
}

fn button_mut_at(
    scroller: &mut openpilot_ui_framework::scroller::Scroller,
    index: usize,
) -> &mut BigButton {
    (scroller.item_mut(index).unwrap() as &mut dyn std::any::Any)
        .downcast_mut::<BigButton>()
        .unwrap()
}

fn read_param_json(params: &Store, key: &str) -> Option<Value> {
    let bytes = params.bytes(key).unwrap()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

#[test]
fn editable_offroad_onroad_and_park_window_ttl() {
    let tmp = tempfile::tempdir().unwrap();
    let shm = tmp.path().join("shm");
    fs::create_dir_all(&shm).unwrap();
    let context = test_context(&tmp);
    let clock = Rc::new(Cell::new(10_000_000_000u64));
    let env = test_env(&shm, clock.clone());

    // Pure predicate checks.
    assert!(editable_with(false, false));
    assert!(editable_with(false, true));
    assert!(!editable_with(true, false));
    assert!(editable_with(true, true));

    // Offroad is editable even with no park file.
    context.ui.borrow_mut().started = false;
    assert!(env.editable(&context));

    // Onroad without park file is not editable.
    context.ui.borrow_mut().started = true;
    assert!(!env.editable(&context));

    // Fresh park stamp within 0.5s TTL makes onroad editable.
    let stamp = clock.get();
    assert!(openpilot_jetlink::park::publish_in(&shm, stamp));
    assert!(park::in_park_in(&shm, stamp));
    assert!(env.editable(&context));

    clock.set(stamp + TTL_NS - 1);
    assert!(env.editable(&context));

    // Stale (at/past 0.5s TTL) fails closed.
    clock.set(stamp + TTL_NS);
    assert!(!park::in_park_in(&shm, clock.get()));
    assert!(!env.editable(&context));

    // Future stamp fails closed.
    clock.set(stamp - 1);
    assert!(!env.editable(&context));

    // Zero or corrupt stamp fails closed.
    clock.set(stamp);
    assert!(openpilot_jetlink::park::publish_in(&shm, 0));
    assert!(!env.editable(&context));
    fs::write(shm.join(PARK_FILE), "corrupt").unwrap();
    assert!(!env.editable(&context));
}

#[test]
fn wifi_labels_cover_all_known_states_and_fallbacks() {
    let expected = [
        ("search", "finding Jetson"),
        ("confirm", "confirm Jetson"),
        ("paired", "paired"),
        ("sent", "sent"),
        ("missing", "connect Wi-Fi"),
        ("unsupported", "WPA2/3 only"),
        ("different", "different Jetson"),
        ("upgrade", "update server"),
        ("failed", "retry"),
        ("busy", "Jetson busy"),
    ];
    assert_eq!(LABELS.len(), expected.len());
    for (state, label) in expected {
        assert_eq!(label_for(state), Some(label));
    }
    assert_eq!(label_for("unknown"), None);

    let tmp = tempfile::tempdir().unwrap();
    let context = test_context(&tmp);
    let peer = "a".repeat(64);

    // Empty config always shows "off", even if stale status exists.
    context
        .params
        .put(WIFI_STATUS, br#"{"state":"sent"}"#)
        .unwrap();
    let (cfg, st) = wifi::state(context.params.as_ref()).unwrap();
    assert_eq!(wifi::status_label(&cfg, &st), "off");

    // Pairing config falls back to "finding Jetson" when status state is missing or unknown.
    context
        .params
        .put(WIFI_KEY, br#"{"pair":true}"#)
        .unwrap();
    context
        .params
        .put(WIFI_STATUS, br#"{"state":"unrecognized"}"#)
        .unwrap();
    let (cfg, st) = wifi::state(context.params.as_ref()).unwrap();
    assert_eq!(wifi::status_label(&cfg, &st), "finding Jetson");

    // Known status state overrides fallback.
    context
        .params
        .put(WIFI_STATUS, br#"{"state":"confirm"}"#)
        .unwrap();
    let (cfg, st) = wifi::state(context.params.as_ref()).unwrap();
    assert_eq!(wifi::status_label(&cfg, &st), "confirm Jetson");

    // Paired legacy config falls back to "paired" when status is absent or unknown.
    context
        .params
        .put(WIFI_KEY, format!(r#"{{"peer":"{peer}"}}"#).as_bytes())
        .unwrap();
    context.params.remove(WIFI_STATUS).unwrap();
    let (cfg, st) = wifi::state(context.params.as_ref()).unwrap();
    assert_eq!(wifi::status_label(&cfg, &st), "paired");

    context
        .params
        .put(WIFI_STATUS, br#"{"state":"missing"}"#)
        .unwrap();
    let (cfg, st) = wifi::state(context.params.as_ref()).unwrap();
    assert_eq!(wifi::status_label(&cfg, &st), "connect Wi-Fi");

    // Web-paired rust_peer always shows "paired" in offline fallback (never "off"),
    // ignoring any stale legacy WIFI_STATUS.
    context
        .params
        .put(WIFI_KEY, format!(r#"{{"rust_peer":"{peer}"}}"#).as_bytes())
        .unwrap();
    context
        .params
        .put(WIFI_STATUS, br#"{"state":"failed"}"#)
        .unwrap();
    let (cfg, st) = wifi::state(context.params.as_ref()).unwrap();
    assert_eq!(cfg.rust_peer(), Some(peer.as_str()));
    assert_eq!(cfg.peer(), Some(peer.as_str()));
    assert_eq!(wifi::status_label(&cfg, &st), "paired");

    // Live jetlinkd-rs stage labels cover all 12 RpcStage variants.
    for (stage, label) in [
        (RpcStage::Off, "off"),
        (RpcStage::Search, "finding Jetson"),
        (RpcStage::Confirm, "confirm Jetson"),
        (RpcStage::Paired, "paired"),
        (RpcStage::Sent, "sent"),
        (RpcStage::Missing, "connect Wi-Fi"),
        (RpcStage::Unsupported, "WPA2/3 only"),
        (RpcStage::Different, "different Jetson"),
        (RpcStage::Upgrade, "update server"),
        (RpcStage::Failed, "retry"),
        (RpcStage::Busy, "Jetson busy"),
        (RpcStage::Disconnected, "disconnected"),
    ] {
        assert_eq!(stage_label(stage), label);
    }
}

#[test]
fn wifi_state_validates_config_status_and_64_char_peer() {
    let tmp = tempfile::tempdir().unwrap();
    let context = test_context(&tmp);
    let valid_peer = "0123456789abcdef".repeat(4);

    // Invalid configs normalize to empty.
    for raw in [
        "null",
        "[]",
        "not-json",
        r#"{"pair":false}"#,
        r#"{"pair":1}"#,
        &format!(r#"{{"peer":"{}"}}"#, "a".repeat(63)),
        &format!(r#"{{"peer":"{}"}}"#, "a".repeat(65)),
        &format!(r#"{{"peer":"{}"}}"#, "A".repeat(64)),
        &format!(r#"{{"peer":"{}"}}"#, "g".repeat(64)),
        &format!(r#"{{"rust_peer":"{}"}}"#, "a".repeat(63)),
        &format!(r#"{{"rust_peer":"{}"}}"#, "a".repeat(65)),
        &format!(r#"{{"rust_peer":"{}"}}"#, "A".repeat(64)),
        &format!(r#"{{"rust_peer":"{}"}}"#, "g".repeat(64)),
    ] {
        context.params.put(WIFI_KEY, raw.as_bytes()).unwrap();
        let (cfg, _) = wifi::state(context.params.as_ref()).unwrap();
        assert!(cfg.is_empty(), "expected empty config for {raw}");
    }

    // Valid rust_peer is recognized as paired (never empty / never "off").
    context
        .params
        .put(
            WIFI_KEY,
            format!(r#"{{"rust_peer":"{valid_peer}"}}"#).as_bytes(),
        )
        .unwrap();
    let (cfg, st) = wifi::state(context.params.as_ref()).unwrap();
    assert!(!cfg.is_empty());
    assert_eq!(cfg.rust_peer(), Some(valid_peer.as_str()));
    assert_eq!(cfg.legacy_peer(), None);
    assert_eq!(cfg.peer(), Some(valid_peer.as_str()));
    assert_eq!(wifi::status_label(&cfg, &st), "paired");

    // Invalid statuses normalize to empty.
    for raw in ["null", "[]", "{}", r#"{"state":123}"#, r#"{"state":null}"#] {
        context.params.put(WIFI_STATUS, raw.as_bytes()).unwrap();
        let (_, st) = wifi::state(context.params.as_ref()).unwrap();
        assert!(st.is_empty(), "expected empty status for {raw}");
    }

    // confirm_peer validates pair == true, state == "confirm", and 64-char lowercase hex peer.
    context
        .params
        .put(WIFI_KEY, br#"{"pair":true}"#)
        .unwrap();
    context
        .params
        .put(
            WIFI_STATUS,
            format!(r#"{{"state":"confirm","peer":"{valid_peer}"}}"#).as_bytes(),
        )
        .unwrap();
    let (cfg, st) = wifi::state(context.params.as_ref()).unwrap();
    assert_eq!(confirm_peer(&cfg, &st), Some(valid_peer.as_str()));

    for bad_peer in [
        "short".to_owned(),
        "a".repeat(63),
        "a".repeat(65),
        "A".repeat(64),
        "z".repeat(64),
    ] {
        context
            .params
            .put(
                WIFI_STATUS,
                format!(r#"{{"state":"confirm","peer":"{bad_peer}"}}"#).as_bytes(),
            )
            .unwrap();
        let (cfg, st) = wifi::state(context.params.as_ref()).unwrap();
        assert_eq!(confirm_peer(&cfg, &st), None, "bad peer {bad_peer}");
    }

    // Wrong state rejects confirm_peer even with valid 64-char peer.
    context
        .params
        .put(
            WIFI_STATUS,
            format!(r#"{{"state":"search","peer":"{valid_peer}"}}"#).as_bytes(),
        )
        .unwrap();
    let (cfg, st) = wifi::state(context.params.as_ref()).unwrap();
    assert_eq!(confirm_peer(&cfg, &st), None);
}

#[test]
fn wifi_rpc_dispatches_find_trust_sync_stop_and_never_clobbers_rust_peer() {
    let tmp = tempfile::tempdir().unwrap();
    let context = test_context(&tmp);
    let peer = "0123456789abcdef".repeat(4);
    let other_peer = "fedcba9876543210".repeat(4);
    let daemon = MockWifiDaemon::new(
        context.params.clone(),
        RpcView {
            enabled: true,
            editable: true,
            state: RpcStage::Off,
            trusted: false,
            peer: None,
        },
    );
    let rpc = daemon.rpc();

    // Denied when USB is off or neither offroad nor parked (no RPC sent).
    assert!(!find_with(&context.params, false, 100, rpc.as_ref()).unwrap());
    context.params.put_bool(USB_KEY, true).unwrap();
    assert!(!find_with(&context.params, false, 100, rpc.as_ref()).unwrap());
    assert!(daemon.calls().is_empty());

    // Find sends Action::Find with peer=None and exact issued_ns; NEVER writes {"pair": true}.
    assert!(find_with(&context.params, true, 123_456, rpc.as_ref()).unwrap());
    assert_eq!(
        daemon.calls(),
        vec![(
            RpcRequest {
                action: RpcAction::Find,
                peer: None,
            },
            123_456
        )]
    );
    assert_eq!(context.params.bytes(WIFI_KEY).unwrap(), None);
    assert_eq!(context.params.bytes(WIFI_STATUS).unwrap(), None);

    // Confirm stage: invalid or mismatched peer rejected; exact 64-hex peer calls Action::Trust.
    daemon.set_view(RpcView {
        enabled: true,
        editable: true,
        state: RpcStage::Confirm,
        trusted: false,
        peer: Some(peer.clone()),
    });
    daemon.clear_calls();
    assert!(!trust_with(&context.params, "short", true, 200, rpc.as_ref()).unwrap());
    assert!(daemon.calls().is_empty());
    assert!(!trust_with(&context.params, &other_peer, true, 201, rpc.as_ref()).unwrap());
    assert!(trust_with(&context.params, &peer, true, 202, rpc.as_ref()).unwrap());
    assert_eq!(
        daemon.calls().last().unwrap(),
        &(
            RpcRequest {
                action: RpcAction::Trust,
                peer: Some(peer.clone()),
            },
            202
        )
    );
    assert_eq!(
        read_param_json(&context.params, WIFI_KEY),
        Some(json!({"rust_peer": peer}))
    );

    // Guard: Find refuses when rust_peer is persisted (never overwrites Web-paired rust_peer).
    daemon.clear_calls();
    assert!(!find_with(&context.params, true, 250, rpc.as_ref()).unwrap());
    assert!(daemon.calls().is_empty());
    assert_eq!(
        read_param_json(&context.params, WIFI_KEY),
        Some(json!({"rust_peer": peer}))
    );

    // Sync dispatches Action::Sync with exact 64-hex peer (never writes legacy retry field).
    assert!(sync_with(&context.params, &peer, true, 300, rpc.as_ref()).unwrap());
    assert_eq!(
        daemon.calls(),
        vec![(
            RpcRequest {
                action: RpcAction::Sync,
                peer: Some(peer.clone()),
            },
            300
        )]
    );
    assert_eq!(
        read_param_json(&context.params, WIFI_KEY),
        Some(json!({"rust_peer": peer}))
    );

    // Stop while daemon rejects with Conflict preserves rust_peer (no fallback clobber!).
    let (saved_cfg, _) = wifi::state(context.params.as_ref()).unwrap();
    assert!(!stop_with(
        &context.params,
        Some(&other_peer),
        &saved_cfg,
        true,
        350,
        rpc.as_ref()
    )
    .unwrap());
    assert_eq!(
        read_param_json(&context.params, WIFI_KEY),
        Some(json!({"rust_peer": peer}))
    );

    // Stop with exact peer succeeds via daemon RPC and removes rust_peer.
    assert!(stop_with(
        &context.params,
        Some(&peer),
        &saved_cfg,
        true,
        400,
        rpc.as_ref()
    )
    .unwrap());
    assert_eq!(context.params.bytes(WIFI_KEY).unwrap(), None);

    // Offline fallback: when daemon is Fault::Unavailable, view reads rust_peer as "paired",
    // Find/Sync leave rust_peer intact, and Stop cleanly clears only on optimistic config match.
    context
        .params
        .put(WIFI_KEY, format!(r#"{{"rust_peer":"{peer}"}}"#).as_bytes())
        .unwrap();
    let offline = offline_wifi_rpc();
    let snapshot = view_with(context.params.as_ref(), 500, offline.as_ref()).unwrap();
    assert_eq!(snapshot.label(), "paired");
    assert!(!sync_with(&context.params, &peer, true, 501, offline.as_ref()).unwrap());
    assert_eq!(
        read_param_json(&context.params, WIFI_KEY),
        Some(json!({"rust_peer": peer}))
    );

    // Mismatched expected_config blocks offline fallback Stop.
    let stale_cfg = wifi::WifiConfig::default();
    assert!(!stop_with(
        &context.params,
        Some(&peer),
        &stale_cfg,
        true,
        502,
        offline.as_ref()
    )
    .unwrap());
    assert_eq!(
        read_param_json(&context.params, WIFI_KEY),
        Some(json!({"rust_peer": peer}))
    );

    // Matching expected_config allows offline fallback Stop to clear rust_peer.
    assert!(stop_with(
        &context.params,
        Some(&peer),
        &snapshot.saved_config,
        true,
        503,
        offline.as_ref()
    )
    .unwrap());
    assert_eq!(context.params.bytes(WIFI_KEY).unwrap(), None);
}

#[test]
fn wifi_page_wires_rpc_actions_preserves_web_rust_peer_and_handles_all_stages() {
    let tmp = tempfile::tempdir().unwrap();
    let shm = tmp.path().join("shm");
    fs::create_dir_all(&shm).unwrap();
    let context = test_context(&tmp);
    context.params.put_bool(USB_KEY, true).unwrap();
    context.params.put_bool("IsOffroad", true).unwrap();
    let clock = Rc::new(Cell::new(10_000_000_000u64));
    let peer = "0123456789abcdef".repeat(4);
    let daemon = MockWifiDaemon::new(
        context.params.clone(),
        RpcView {
            enabled: true,
            editable: true,
            state: RpcStage::Off,
            trusted: false,
            peer: None,
        },
    );
    let mut env = test_env(&shm, clock.clone());
    env.wifi_rpc = daemon.rpc();
    let assets = JetlinkAssets::dummy();
    let keyboard = KeyboardInput::default();
    let navigation = NavigationQueue::default();
    let frame = frame_at(10.0, &keyboard, &navigation);
    let mut draw = DummyDraw;

    // 1. Live Off state: grey info + "Find Jetson"/"USB only", no "Stop sharing".
    let mut page = JetlinkWifiPage::new_with(
        context.clone(),
        assets,
        env.clone(),
        Rc::new(Cell::new(50.0)),
    )
    .unwrap();
    assert_eq!(page.scroller.len(), 2);
    let info = button_at(&page.scroller, 0);
    assert!(matches!(info.kind, Kind::Grey));
    assert_eq!(info.text, "");
    assert_eq!(info.value, INFO_TEXT);
    assert_eq!(button_at(&page.scroller, 1).text, "Find Jetson");
    assert_eq!(button_at(&page.scroller, 1).value, "USB only");

    // Concurrent Web pairing writes rust_peer -> clicking stale Find button NEVER overwrites it.
    context
        .params
        .put(WIFI_KEY, format!(r#"{{"rust_peer":"{peer}"}}"#).as_bytes())
        .unwrap();
    daemon.clear_calls();
    button_mut_at(&mut page.scroller, 1)
        .mouse_release(Point::default(), &frame, &mut draw)
        .unwrap();
    assert!(!page.dismiss_requested());
    assert!(daemon.calls().is_empty());
    assert_eq!(
        read_param_json(&context.params, WIFI_KEY),
        Some(json!({"rust_peer": peer}))
    );

    // Clean Off state -> clicking "Find Jetson" dispatches Action::Find (no legacy {"pair": true}).
    context.params.remove(WIFI_KEY).unwrap();
    let refresh = Rc::new(Cell::new(50.0));
    let mut page =
        JetlinkWifiPage::new_with(context.clone(), assets, env.clone(), refresh.clone()).unwrap();
    daemon.clear_calls();
    button_mut_at(&mut page.scroller, 1)
        .mouse_release(Point::default(), &frame, &mut draw)
        .unwrap();
    assert!(page.dismiss_requested());
    assert_eq!(refresh.get(), 0.0);
    assert_eq!(
        daemon.calls(),
        vec![(
            RpcRequest {
                action: RpcAction::Find,
                peer: None,
            },
            10_000_000_000
        )]
    );
    assert_eq!(context.params.bytes(WIFI_KEY).unwrap(), None);

    // 2. Live Confirm state: "Trust Jetson" / peer[..12] + "Stop sharing".
    daemon.set_view(RpcView {
        enabled: true,
        editable: true,
        state: RpcStage::Confirm,
        trusted: false,
        peer: Some(peer.clone()),
    });
    let mut page = JetlinkWifiPage::new_with(
        context.clone(),
        assets,
        env.clone(),
        Rc::new(Cell::new(50.0)),
    )
    .unwrap();
    assert_eq!(page.scroller.len(), 3);
    assert_eq!(button_at(&page.scroller, 1).text, "Trust Jetson");
    assert_eq!(button_at(&page.scroller, 1).value, &peer[..12]);
    assert_eq!(button_at(&page.scroller, 2).text, "Stop sharing");
    assert_eq!(button_at(&page.scroller, 2).value, "keeps saved Wi-Fi");

    // Onroad & not parked disables action buttons and blocks clicks.
    context.ui.borrow_mut().started = true;
    assert!(!button_at(&page.scroller, 1).state.enabled.get());
    assert!(!button_at(&page.scroller, 2).state.enabled.get());
    daemon.clear_calls();
    button_mut_at(&mut page.scroller, 1)
        .mouse_release(Point::default(), &frame, &mut draw)
        .unwrap();
    assert!(!page.dismiss_requested());
    assert!(daemon.calls().is_empty());

    // Offroad allows Trust Jetson -> sends Action::Trust with exact 64-hex peer and dismisses.
    context.ui.borrow_mut().started = false;
    button_mut_at(&mut page.scroller, 1)
        .mouse_release(Point::default(), &frame, &mut draw)
        .unwrap();
    assert!(page.dismiss_requested());
    assert_eq!(
        daemon.calls(),
        vec![(
            RpcRequest {
                action: RpcAction::Trust,
                peer: Some(peer.clone()),
            },
            10_000_000_000
        )]
    );
    assert_eq!(
        read_param_json(&context.params, WIFI_KEY),
        Some(json!({"rust_peer": peer}))
    );

    // 3. Live Paired state: "Sync now" / "current Wi-Fi" + "Stop sharing".
    let mut page = JetlinkWifiPage::new_with(
        context.clone(),
        assets,
        env.clone(),
        Rc::new(Cell::new(50.0)),
    )
    .unwrap();
    assert_eq!(page.scroller.len(), 3);
    assert_eq!(button_at(&page.scroller, 1).text, "Sync now");
    assert_eq!(button_at(&page.scroller, 1).value, "current Wi-Fi");
    daemon.clear_calls();
    button_mut_at(&mut page.scroller, 1)
        .mouse_release(Point::default(), &frame, &mut draw)
        .unwrap();
    assert!(page.dismiss_requested());
    assert_eq!(
        daemon.calls(),
        vec![(
            RpcRequest {
                action: RpcAction::Sync,
                peer: Some(peer.clone()),
            },
            10_000_000_000
        )]
    );
    assert_eq!(
        read_param_json(&context.params, WIFI_KEY),
        Some(json!({"rust_peer": peer}))
    );

    // 4. Live Different state: "Sync now" disabled ("different Jetson"), "Stop sharing" enabled.
    daemon.set_view(RpcView {
        enabled: true,
        editable: true,
        state: RpcStage::Different,
        trusted: true,
        peer: Some(peer.clone()),
    });
    let page = JetlinkWifiPage::new_with(
        context.clone(),
        assets,
        env.clone(),
        Rc::new(Cell::new(50.0)),
    )
    .unwrap();
    assert_eq!(button_at(&page.scroller, 1).text, "Sync now");
    assert_eq!(button_at(&page.scroller, 1).value, "different Jetson");
    assert!(!button_at(&page.scroller, 1).state.enabled.get());
    assert!(button_at(&page.scroller, 2).state.enabled.get());

    // 5. Live Disconnected state with persisted Web-paired rust_peer:
    // NEVER shows "Find Jetson"; disables "Sync now", keeps "Stop sharing" able to unpair.
    daemon.set_view(RpcView {
        enabled: true,
        editable: false,
        state: RpcStage::Disconnected,
        trusted: false,
        peer: None,
    });
    let mut page = JetlinkWifiPage::new_with(
        context.clone(),
        assets,
        env.clone(),
        Rc::new(Cell::new(50.0)),
    )
    .unwrap();
    assert_eq!(page.scroller.len(), 3);
    assert_eq!(button_at(&page.scroller, 1).text, "Sync now");
    assert_eq!(button_at(&page.scroller, 1).value, "disconnected");
    assert!(!button_at(&page.scroller, 1).state.enabled.get());
    assert_eq!(button_at(&page.scroller, 2).text, "Stop sharing");
    assert!(button_at(&page.scroller, 2).state.enabled.get());

    // Stop sharing dispatches Action::Stop with persisted rust_peer and dismisses.
    daemon.clear_calls();
    button_mut_at(&mut page.scroller, 2)
        .mouse_release(Point::default(), &frame, &mut draw)
        .unwrap();
    assert!(page.dismiss_requested());
    assert_eq!(
        daemon.calls(),
        vec![(
            RpcRequest {
                action: RpcAction::Stop,
                peer: Some(peer.clone()),
            },
            10_000_000_000
        )]
    );
    assert_eq!(context.params.bytes(WIFI_KEY).unwrap(), None);

    // 6. Offline fallback with Web-paired rust_peer: shows "Sync now" + "Stop sharing" (never "Find Jetson").
    context
        .params
        .put(WIFI_KEY, format!(r#"{{"rust_peer":"{peer}"}}"#).as_bytes())
        .unwrap();
    let offline_env = test_env(&shm, clock);
    let mut page = JetlinkWifiPage::new_with(
        context.clone(),
        assets,
        offline_env,
        Rc::new(Cell::new(50.0)),
    )
    .unwrap();
    assert_eq!(page.scroller.len(), 3);
    assert_eq!(button_at(&page.scroller, 1).text, "Sync now");
    assert_eq!(button_at(&page.scroller, 1).value, "current Wi-Fi");
    // Clicking Sync now while offline fails cleanly without clobbering rust_peer.
    button_mut_at(&mut page.scroller, 1)
        .mouse_release(Point::default(), &frame, &mut draw)
        .unwrap();
    assert!(!page.dismiss_requested());
    assert_eq!(
        read_param_json(&context.params, WIFI_KEY),
        Some(json!({"rust_peer": peer}))
    );
    // Stop sharing while offline falls back cleanly to removing WIFI_KEY.
    button_mut_at(&mut page.scroller, 2)
        .mouse_release(Point::default(), &frame, &mut draw)
        .unwrap();
    assert!(page.dismiss_requested());
    assert_eq!(context.params.bytes(WIFI_KEY).unwrap(), None);
}

#[test]
fn models_groups_lookup_choose_model_and_detail_formatting() {
    let groups = model_groups_with(&[]);
    let titles: Vec<&str> = groups.iter().map(|group| group.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "Nov - Dec",
            "N16",
            "LS2 Nav",
            "Sep - Oct",
            "BMRLNAP",
            "Jul - Aug",
            "Archive",
            "Exports",
        ]
    );
    let total_models: usize = groups.iter().map(|group| group.models.len()).sum();
    assert_eq!(total_models, 43);

    for sha in N16_SHAS {
        assert!(is_n16(sha));
        assert!(lookup_with(sha, &[]).is_some());
    }
    assert!(!is_n16(FAIRY));
    assert_eq!(lookup_with(FAIRY, &[]).unwrap().name, "Fairy Tale v1.1");
    assert_eq!(lookup_with("unknown", &[]), None);

    // Group overview detail: selected model name vs "{len} models".
    assert_eq!(group_detail(&groups[0], FAIRY), "Fairy Tale v1.1");
    assert_eq!(group_detail(&groups[1], FAIRY), "4 models");
    assert_eq!(group_detail(&groups[1], N16_KR8_SHA), "N16 KR v8");

    // Model detail formatting: selected / MB, N16 server, Archive/Exports test.
    assert_eq!(model_detail(FAIRY, 766_137_036, FAIRY, "Nov - Dec"), "NOO 미지원\n선택됨");
    assert_eq!(
        model_detail(FAIRY, 766_137_036, N16_SHA, "Nov - Dec"),
        "NOO 미지원\n766 MB"
    );
    assert_eq!(
        model_detail(N16_SHA, N16_BYTES, N16_SHA, "N16"),
        "NOO 지원\n선택됨 · N16 서버"
    );
    assert_eq!(
        model_detail(N16_SHA, N16_BYTES, FAIRY, "N16"),
        "NOO 지원\n814 MB · N16 서버"
    );
    assert_eq!(
        model_detail(N16_T6W5_SHA, N16_T6W5_BYTES, FAIRY, "N16"),
        "NOO 지원\n817 MB · N16 서버"
    );
    // LS2 also takes the route map, so it needs the same Jetson server.
    assert_eq!(group_detail(&groups[2], FAIRY), "2 models");
    assert_eq!(group_detail(&groups[2], LS2_L10B_SHA), "LS2 Nav L10B");
    for sha in [LS2_A0_SHA, LS2_L10B_SHA] {
        assert!(!is_n16(sha) && needs_n16_server(sha));
        assert_eq!(
            model_detail(sha, LS2_BYTES, FAIRY, "LS2 Nav"),
            "NOO 지원\n793 MB · N16 서버"
        );
    }
    assert_eq!(
        model_detail(
            "1563b85f6bd00d9e2edf50bdb69646f0d95d5ac0f218d5abe3fe54a13427d71b",
            792_485_215,
            FAIRY,
            "Archive"
        ),
        "NOO 미지원\n792 MB · 시험"
    );
    assert_eq!(
        model_detail(
            "1563b85f6bd00d9e2edf50bdb69646f0d95d5ac0f218d5abe3fe54a13427d71b",
            792_485_215,
            "1563b85f6bd00d9e2edf50bdb69646f0d95d5ac0f218d5abe3fe54a13427d71b",
            "Archive"
        ),
        "NOO 미지원\n선택됨 · 시험"
    );
    assert_eq!(
        model_detail(
            "350a47ea36e554fb71634c7361b2c2a2a3da07ecb211a4c6cff3d2c3013d1d82",
            69_671_018,
            FAIRY,
            "Exports"
        ),
        "NOO 미지원\n69 MB · 시험"
    );

    // selected_sha & choose_model rules.
    let tmp = tempfile::tempdir().unwrap();
    let context = test_context(&tmp);
    assert_eq!(selected_sha_with(context.params.as_ref(), &[]), FAIRY);
    context
        .params
        .put(MODEL_KEY, format!(r#"{{"sha256":"{N16_KR5_SHA}"}}"#).as_bytes())
        .unwrap();
    assert_eq!(
        selected_sha_with(context.params.as_ref(), &[]),
        N16_KR5_SHA
    );
    context
        .params
        .put(MODEL_KEY, br#"{"sha256":"unknown"}"#)
        .unwrap();
    assert_eq!(selected_sha_with(context.params.as_ref(), &[]), FAIRY);

    let park_requests = Cell::new(0usize);
    // Blocked when USB is off or neither offroad nor onroad.
    assert!(!choose_model_with(
        &context.params,
        N16_KR8_SHA,
        &[],
        "boot-1",
        || park_requests.set(park_requests.get() + 1),
    )
    .unwrap());
    context.params.put_bool(USB_KEY, true).unwrap();
    assert!(!choose_model_with(
        &context.params,
        N16_KR8_SHA,
        &[],
        "boot-1",
        || park_requests.set(park_requests.get() + 1),
    )
    .unwrap());
    context.params.put_bool("IsOffroad", true).unwrap();
    assert!(!choose_model_with(
        &context.params,
        &"0".repeat(64),
        &[],
        "boot-1",
        || park_requests.set(park_requests.get() + 1),
    )
    .unwrap());

    // Picking a different model writes NEXT_MODEL_KEY without calling park_request.
    assert!(choose_model_with(
        &context.params,
        N16_KR8_SHA,
        &[],
        "boot-1",
        || park_requests.set(park_requests.get() + 1),
    )
    .unwrap());
    assert_eq!(park_requests.get(), 0);
    assert_eq!(
        read_param_json(&context.params, NEXT_MODEL_KEY),
        Some(json!({"sha256": N16_KR8_SHA, "boot": "boot-1"}))
    );

    // Re-selecting the current model triggers park_request.
    assert!(choose_model_with(
        &context.params,
        FAIRY,
        &[],
        "boot-1",
        || park_requests.set(park_requests.get() + 1),
    )
    .unwrap());
    assert_eq!(park_requests.get(), 1);
}

#[test]
fn models_catalog_additions_parse_and_reject_invalid_entries() {
    let base: Vec<Value> = builtin_models()
        .map(|(sha, _, size)| json!({"sha": sha, "size": size}))
        .collect();
    // Place a lexicographically larger SHA first to confirm feed order is preserved (not SHA-sorted).
    let first_sha = "fedcba9876543210".repeat(4);
    let second_sha = "1234567890abcdef".repeat(4);
    let first_row = json!({
        "sha": first_sha,
        "name": "새 모델 v2",
        "size": 760_000_000u64,
        "jetlink": "standard-v1",
        "export": "2e54b310-8aec-4921-940d-050e97d73506/1234"
    });
    let valid_row = json!({
        "sha": second_sha,
        "name": "Fresh Export",
        "size": 750_000_000u64,
        "jetlink": "standard-v1",
        "export": "3f1a78e6-9a79-4d85-b796-1cd573bd5a3a/999"
    });
    let ignored_row = json!({
        "sha": "abcdef0123456789".repeat(4),
        "name": "Future Layout",
        "size": 800_000_000u64,
        "jetlink": "future-v2"
    });

    let mut feed = base.clone();
    feed.push(first_row);
    feed.push(valid_row.clone());
    feed.push(ignored_row);
    let bytes = serde_json::to_vec(&feed).unwrap();
    let extra = parse_catalog(&bytes).unwrap();
    assert_eq!(extra.len(), 2);
    assert_eq!(extra[0].sha, first_sha);
    assert_eq!(extra[0].name, "새 모델 v2");
    assert_eq!(extra[1].sha, second_sha);
    assert_eq!(extra[1].name, "Fresh Export");

    let groups = model_groups_with(&extra);
    assert_eq!(groups[0].title, ADDITIONS_GROUP);
    assert_eq!(groups[0].models.len(), 2);
    assert_eq!(groups[0].models[0].sha, first_sha);
    assert_eq!(groups[0].models[1].sha, second_sha);
    assert_eq!(groups[1].title, "Nov - Dec");

    // Reads cleanly from disk; missing/corrupt files degrade to empty.
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("ssikssik-jetlink-v1.json");
    assert!(additions_from(&cache).is_empty());
    fs::write(&cache, &bytes).unwrap();
    assert_eq!(additions_from(&cache), extra);

    // Invalid entries fail validation (including Python str.isprintable() non-ASCII whitespace & format chars).
    let bad_rows = [
        json!({"sha": format!("{}{}", &FAIRY[..16], "0".repeat(48)), "name": "Collide", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": format!("{}{}", &BEHAVIOR_SOURCE[..16], "0".repeat(48)), "name": "CollideSrc", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "N16 Custom", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "<script>", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "WithUrl", "size": 100, "jetlink": "standard-v1", "url": "https://example.com"}),
        json!({"sha": second_sha, "name": "BadExport", "size": 100, "jetlink": "standard-v1", "export": "../bad"}),
        json!({"sha": second_sha, "name": "ZeroSize", "size": 0, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "Bad\u{00a0}Nbsp", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "Bad\u{3000}Ideographic", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "Bad\tTab", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "Bad\u{200b}Zwsp", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "Bad\u{202e}Rlo", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "Bad\u{feff}Bom", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "Bad\u{00ad}Shy", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "Bad\u{e000}Pua", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "Bad\u{0378}UnassignedCn", "size": 100, "jetlink": "standard-v1"}),
        json!({"sha": second_sha, "name": "Bad\u{0530}UnassignedCn", "size": 100, "jetlink": "standard-v1"}),
    ];
    assert!(!is_printable('\u{0378}'));
    assert!(!is_printable('\u{0379}'));
    assert!(!is_printable('\u{0530}'));
    assert!(is_printable(' '));
    assert!(is_printable('새'));
    assert!(is_printable('A'));
    for bad in bad_rows {
        let mut feed = base.clone();
        feed.push(bad);
        assert!(parse_catalog(&serde_json::to_vec(&feed).unwrap()).is_err());
    }
    // Missing built-ins rejected.
    assert!(parse_catalog(&serde_json::to_vec(&vec![valid_row]).unwrap()).is_err());
}

#[test]
fn adapter_status_label_formats_progress_phases_and_owner_states() {
    assert_eq!(format_status_label(true, None, None), "unavailable");

    // Offroad progress formatting (N16 upgrade and stage percentages).
    let n16_upgrade = StatusSnapshot {
        enabled: true,
        progress: Some(Progress {
            stage: Some("failed".into()),
            frac: 0.0,
            code: Some("n16_upgrade".into()),
        }),
        ..StatusSnapshot::default()
    };
    assert_eq!(
        format_status_label(true, Some(&n16_upgrade), None),
        "N16 server needed"
    );
    assert_eq!(
        format_status_label(false, Some(&n16_upgrade), None),
        "failed"
    );

    for stage in ["download", "upload", "build", "load"] {
        let snapshot = StatusSnapshot {
            enabled: true,
            progress: Some(Progress {
                stage: Some(stage.into()),
                frac: 0.659,
                code: None,
            }),
            ..StatusSnapshot::default()
        };
        assert_eq!(
            format_status_label(true, Some(&snapshot), None),
            format!("{stage} 65%")
        );
        assert_eq!(
            format_status_label(false, Some(&snapshot), None),
            "preparing"
        );
    }

    // Owner record states: USB idle & Sleep off (offroad USB present only).
    let prepared = StatusSnapshot {
        enabled: true,
        runnable: true,
        ..StatusSnapshot::default()
    };
    let dormant_owner = OwnerRecord {
        stopping: false,
        mode: "usb".into(),
        present: true,
        dormant: true,
        server_sleep_after: None,
    };
    assert_eq!(
        format_status_label(true, Some(&prepared), Some(&dormant_owner)),
        "USB idle"
    );
    assert_eq!(
        format_status_label(false, Some(&prepared), Some(&dormant_owner)),
        "prepared"
    );

    let sleep_off_owner = OwnerRecord {
        stopping: false,
        mode: "usb".into(),
        present: true,
        dormant: false,
        server_sleep_after: Some(0.0),
    };
    assert_eq!(
        format_status_label(true, Some(&prepared), Some(&sleep_off_owner)),
        "Sleep off"
    );
    let preparing = StatusSnapshot {
        enabled: true,
        runnable: false,
        ..StatusSnapshot::default()
    };
    assert_eq!(
        format_status_label(true, Some(&preparing), Some(&sleep_off_owner)),
        "preparing"
    );

    // Phase decision order.
    assert_eq!(
        StatusSnapshot {
            enabled: true,
            reason: Some("gadget error".into()),
            active: true,
            ..StatusSnapshot::default()
        }
        .phase(),
        "unavailable"
    );
    assert_eq!(StatusSnapshot::default().phase(), "off");
    assert_eq!(
        StatusSnapshot {
            enabled: true,
            active: true,
            ..StatusSnapshot::default()
        }
        .phase(),
        "active"
    );
    assert_eq!(
        StatusSnapshot {
            enabled: true,
            running: Some("ready".into()),
            ..StatusSnapshot::default()
        }
        .phase(),
        "waiting"
    );
    assert_eq!(
        StatusSnapshot {
            enabled: true,
            running: Some("retrying".into()),
            ..StatusSnapshot::default()
        }
        .phase(),
        "reconnecting"
    );
    assert_eq!(
        StatusSnapshot {
            enabled: true,
            running: Some("joining".into()),
            ..StatusSnapshot::default()
        }
        .phase(),
        "connecting"
    );

    // File-backed status_label_with for Python owner record and Rust jetlinkd-rs records.
    let tmp = tempfile::tempdir().unwrap();
    let shm = tmp.path().join("shm");
    fs::create_dir_all(&shm).unwrap();
    let paths = StatusPaths::in_dir(&shm);
    let context = test_context(&tmp);
    context.params.put_bool(USB_KEY, true).unwrap();
    context
        .params
        .put(SPEC_KEY, br#"{"ready":true,"sha256":"abc"}"#)
        .unwrap();
    write_json(
        &paths.owner_status,
        &json!({
            "at": 100.0,
            "stopping": false,
            "mode": "usb",
            "present": true,
            "dormant": false,
            "server": {"sleep_after": 0}
        }),
    );
    assert_eq!(
        status_label_with(true, context.params.as_ref(), &paths, 100.5),
        "Sleep off"
    );

    // Progress param takes precedence offroad.
    context
        .params
        .put(PROGRESS_KEY, br#"{"stage":"upload","frac":0.42}"#)
        .unwrap();
    assert_eq!(
        status_label_with(true, context.params.as_ref(), &paths, 100.5),
        "upload 42%"
    );
    context.params.remove(PROGRESS_KEY).unwrap();

    // Rust jetlinkd-rs fallback when Python owner status is absent.
    fs::remove_file(&paths.owner_status).unwrap();
    write_json(
        &paths.link_status,
        &json!({
            "state": "ready",
            "transport": "usb",
            "updated": 100.0,
            "peer": {"sleep_after": 600}
        }),
    );
    assert_eq!(
        status_label_with(true, context.params.as_ref(), &paths, 100.5),
        "prepared"
    );
    fs::write(&paths.dormant_marker, "1234\n").unwrap();
    assert_eq!(
        status_label_with(true, context.params.as_ref(), &paths, 100.5),
        "USB idle"
    );
    write_json(
        &paths.model_status,
        &json!({"active": true, "updated": 100.2}),
    );
    assert_eq!(
        status_label_with(false, context.params.as_ref(), &paths, 100.5),
        "active"
    );
}

#[test]
fn settings_layout_visibility_toggle_park_request_and_1s_refresh() {
    let tmp = tempfile::tempdir().unwrap();
    let shm = tmp.path().join("shm");
    fs::create_dir_all(&shm).unwrap();
    let context = test_context(&tmp);
    context.params.put_bool("IsOffroad", true).unwrap();
    let clock = Rc::new(Cell::new(10_000_000_000u64));
    assert!(openpilot_jetlink::park::publish_in(&shm, clock.get()));
    let env = test_env(&shm, clock.clone());
    let assets = JetlinkAssets::dummy();
    let keyboard = KeyboardInput::default();
    let navigation = NavigationQueue::default();
    let mut draw = DummyDraw;

    let mut layout =
        JetlinkSettingsLayout::new_with(context.clone(), assets, env, Rc::new(RefCell::new(None)))
            .unwrap();

    // Initial refresh with USB off hides model & wifi buttons and leaves USB value empty.
    let frame = frame_at(10.0, &keyboard, &navigation);
    layout.show(&frame);
    layout.update(&frame, &mut draw).unwrap();
    assert_eq!(button_at(&layout.scroller, 0).text, "Jetlink USB");
    assert_eq!(button_at(&layout.scroller, 0).checked(), Some(false));
    assert_eq!(button_at(&layout.scroller, 0).value, "");
    assert_eq!(button_at(&layout.scroller, 1).text, "Jetlink 모델");
    assert!(!button_at(&layout.scroller, 1).state.visible.get());
    assert_eq!(button_at(&layout.scroller, 2).text, "Jetson Wi-Fi");
    assert!(!button_at(&layout.scroller, 2).state.visible.get());

    // Toggle USB ON: persists SsikssikJetlinkUSB, writes park request, refreshes immediately.
    button_mut_at(&mut layout.scroller, 0)
        .mouse_release(Point::default(), &frame, &mut draw)
        .unwrap();
    assert!(context.params.boolean(USB_KEY).unwrap());
    assert!(openpilot_jetlink::park::pending_in(&shm) > 0);

    // Even at t = 10.1 (< 11.0), toggle reset refresh_at so update refreshes immediately.
    let frame_10_1 = frame_at(10.1, &keyboard, &navigation);
    layout.update(&frame_10_1, &mut draw).unwrap();
    assert_eq!(button_at(&layout.scroller, 0).checked(), Some(true));
    assert_eq!(button_at(&layout.scroller, 0).value, "preparing");
    assert!(button_at(&layout.scroller, 1).state.visible.get());
    assert_eq!(button_at(&layout.scroller, 1).value, "Fairy Tale v1.1");
    assert!(button_at(&layout.scroller, 2).state.visible.get());
    assert_eq!(button_at(&layout.scroller, 2).value, "off");

    // 1-second refresh cadence: mutations before t + 1.0 are deferred until t >= 11.1.
    let peer = "a".repeat(64);
    context
        .params
        .put(MODEL_KEY, format!(r#"{{"sha256":"{N16_KR8_SHA}"}}"#).as_bytes())
        .unwrap();
    context
        .params
        .put(WIFI_KEY, br#"{"pair":true}"#)
        .unwrap();
    context
        .params
        .put(
            WIFI_STATUS,
            format!(r#"{{"state":"confirm","peer":"{peer}"}}"#).as_bytes(),
        )
        .unwrap();

    let frame_10_6 = frame_at(10.6, &keyboard, &navigation);
    layout.update(&frame_10_6, &mut draw).unwrap();
    assert_eq!(button_at(&layout.scroller, 1).value, "Fairy Tale v1.1");
    assert_eq!(button_at(&layout.scroller, 2).value, "off");

    let frame_11_1 = frame_at(11.1, &keyboard, &navigation);
    layout.update(&frame_11_1, &mut draw).unwrap();
    assert_eq!(button_at(&layout.scroller, 1).value, "N16 KR v8");
    assert_eq!(button_at(&layout.scroller, 2).value, "confirm Jetson");

    // show() resets the refresh timer for immediate refresh on the very next update.
    context
        .params
        .put(WIFI_KEY, format!(r#"{{"peer":"{peer}"}}"#).as_bytes())
        .unwrap();
    context
        .params
        .put(WIFI_STATUS, br#"{"state":"sent"}"#)
        .unwrap();
    let frame_11_2 = frame_at(11.2, &keyboard, &navigation);
    layout.show(&frame_11_2);
    layout.update(&frame_11_2, &mut draw).unwrap();
    assert_eq!(button_at(&layout.scroller, 2).value, "sent");

    // All 3 buttons follow editable() dynamically.
    context.ui.borrow_mut().started = true;
    clock.set(clock.get() + TTL_NS);
    for idx in 0..3 {
        assert!(!button_at(&layout.scroller, idx).state.enabled.get());
    }
    context.ui.borrow_mut().started = false;
    for idx in 0..3 {
        assert!(button_at(&layout.scroller, idx).state.enabled.get());
    }

    // Toggling USB OFF hides sub-buttons and clears USB status text.
    button_mut_at(&mut layout.scroller, 0)
        .mouse_release(Point::default(), &frame_11_2, &mut draw)
        .unwrap();
    assert!(!context.params.boolean(USB_KEY).unwrap());
    let frame_11_3 = frame_at(11.3, &keyboard, &navigation);
    layout.update(&frame_11_3, &mut draw).unwrap();
    assert_eq!(button_at(&layout.scroller, 0).checked(), Some(false));
    assert_eq!(button_at(&layout.scroller, 0).value, "");
    assert!(!button_at(&layout.scroller, 1).state.visible.get());
    assert!(!button_at(&layout.scroller, 2).state.visible.get());
}

#[test]
fn model_page_navigation_pushes_group_and_pops_to_settings_on_select() {
    let tmp = tempfile::tempdir().unwrap();
    let shm = tmp.path().join("shm");
    fs::create_dir_all(&shm).unwrap();
    let context = test_context(&tmp);
    context.params.put_bool(USB_KEY, true).unwrap();
    context.params.put_bool("IsOffroad", true).unwrap();
    let clock = Rc::new(Cell::new(10_000_000_000u64));
    let env = test_env(&shm, clock);
    let assets = JetlinkAssets::dummy();
    let keyboard = KeyboardInput::default();
    let navigation = NavigationQueue::default();
    let mut draw = DummyDraw;
    let mut stack = NavigationStack::default();

    let frame0 = frame_at(10.0, &keyboard, &navigation);
    stack
        .push(WidgetHandle::new(RootStub::default()), &frame0)
        .unwrap();
    let settings = JetlinkSettingsLayout::create_with(context.clone(), assets, env).unwrap();
    stack.push(settings.clone(), &frame0).unwrap();
    stack.render(&frame0, viewport(), &mut draw).unwrap();

    // Open JetlinkModelPage overview by clicking "Jetlink 모델".
    {
        let mut nav = settings.get_mut::<NavWidget>().unwrap();
        let content = (nav.content.as_mut() as &mut dyn std::any::Any)
            .downcast_mut::<JetlinkSettingsLayout>()
            .unwrap();
        button_mut_at(&mut content.scroller, 1)
            .mouse_release(Point::default(), &frame0, &mut draw)
            .unwrap();
    }
    let frame1 = frame_at(10.05, &keyboard, &navigation);
    stack.render(&frame1, viewport(), &mut draw).unwrap();
    assert_eq!(stack.len(), 3);

    // Verify overview page and click "N16" (index 1).
    let overview = stack.active().unwrap();
    {
        let mut nav = overview.get_mut::<NavWidget>().unwrap();
        let page = (nav.content.as_mut() as &mut dyn std::any::Any)
            .downcast_mut::<JetlinkModelPage>()
            .unwrap();
        assert_eq!(button_at(&page.scroller, 0).text, "Nov - Dec");
        assert_eq!(button_at(&page.scroller, 0).value, "Fairy Tale v1.1");
        assert_eq!(button_at(&page.scroller, 1).text, "N16");
        assert_eq!(button_at(&page.scroller, 1).value, "4 models");
        button_mut_at(&mut page.scroller, 1)
            .mouse_release(Point::default(), &frame1, &mut draw)
            .unwrap();
    }
    let frame2 = frame_at(10.10, &keyboard, &navigation);
    stack.render(&frame2, viewport(), &mut draw).unwrap();
    assert_eq!(stack.len(), 4);

    // Verify N16 detail page and select "N16 KR v8" (index 2).
    let detail = stack.active().unwrap();
    {
        let mut nav = detail.get_mut::<NavWidget>().unwrap();
        let page = (nav.content.as_mut() as &mut dyn std::any::Any)
            .downcast_mut::<JetlinkModelPage>()
            .unwrap();
        assert_eq!(button_at(&page.scroller, 0).text, "N16 Nav");
        assert_eq!(button_at(&page.scroller, 0).value, "NOO 지원\n814 MB · N16 서버");
        assert!(button_at(&page.scroller, 0).scroll);
        assert_eq!(button_at(&page.scroller, 2).text, "N16 KR v8");
        button_mut_at(&mut page.scroller, 2)
            .mouse_release(Point::default(), &frame2, &mut draw)
            .unwrap();
    }
    assert_eq!(
        read_param_json(&context.params, NEXT_MODEL_KEY),
        Some(json!({"sha256": N16_KR8_SHA, "boot": "boot-test-1"}))
    );

    // PopTo removes the intermediate overview immediately and dismisses detail back to settings.
    for step in 0..80 {
        let frame = frame_at(10.15 + f64::from(step) * 0.05, &keyboard, &navigation);
        stack.render(&frame, viewport(), &mut draw).unwrap();
        if stack.len() == 2 {
            break;
        }
    }
    assert_eq!(stack.len(), 2);
    assert!(stack.active().unwrap().same(&settings));
}

#[test]
fn wifi_page_navigation_pushes_from_settings_and_dismisses_back() {
    let tmp = tempfile::tempdir().unwrap();
    let shm = tmp.path().join("shm");
    fs::create_dir_all(&shm).unwrap();
    let context = test_context(&tmp);
    context.params.put_bool(USB_KEY, true).unwrap();
    context.params.put_bool("IsOffroad", true).unwrap();
    let clock = Rc::new(Cell::new(10_000_000_000u64));
    let daemon = MockWifiDaemon::new(
        context.params.clone(),
        RpcView {
            enabled: true,
            editable: true,
            state: RpcStage::Off,
            trusted: false,
            peer: None,
        },
    );
    let mut env = test_env(&shm, clock);
    env.wifi_rpc = daemon.rpc();
    let assets = JetlinkAssets::dummy();
    let keyboard = KeyboardInput::default();
    let navigation = NavigationQueue::default();
    let mut draw = DummyDraw;
    let mut stack = NavigationStack::default();

    let frame0 = frame_at(10.0, &keyboard, &navigation);
    stack
        .push(WidgetHandle::new(RootStub::default()), &frame0)
        .unwrap();
    let settings = JetlinkSettingsLayout::create_with(context.clone(), assets, env).unwrap();
    stack.push(settings.clone(), &frame0).unwrap();
    stack.render(&frame0, viewport(), &mut draw).unwrap();

    // Open JetlinkWifiPage by clicking "Jetson Wi-Fi".
    {
        let mut nav = settings.get_mut::<NavWidget>().unwrap();
        let content = (nav.content.as_mut() as &mut dyn std::any::Any)
            .downcast_mut::<JetlinkSettingsLayout>()
            .unwrap();
        assert_eq!(button_at(&content.scroller, 2).value, "off");
        button_mut_at(&mut content.scroller, 2)
            .mouse_release(Point::default(), &frame0, &mut draw)
            .unwrap();
    }
    let frame1 = frame_at(10.05, &keyboard, &navigation);
    stack.render(&frame1, viewport(), &mut draw).unwrap();
    assert_eq!(stack.len(), 3);

    // Click "Find Jetson" -> calls jetlinkd-rs Action::Find (no legacy params write) and dismisses.
    let wifi_handle = stack.active().unwrap();
    {
        let mut nav = wifi_handle.get_mut::<NavWidget>().unwrap();
        let page = (nav.content.as_mut() as &mut dyn std::any::Any)
            .downcast_mut::<JetlinkWifiPage>()
            .unwrap();
        button_mut_at(&mut page.scroller, 1)
            .mouse_release(Point::default(), &frame1, &mut draw)
            .unwrap();
    }
    assert_eq!(context.params.bytes(WIFI_KEY).unwrap(), None);
    for step in 0..80 {
        let frame = frame_at(10.10 + f64::from(step) * 0.05, &keyboard, &navigation);
        stack.render(&frame, viewport(), &mut draw).unwrap();
        if stack.len() == 2 {
            break;
        }
    }
    assert_eq!(stack.len(), 2);
    assert!(stack.active().unwrap().same(&settings));

    // Returning refreshes Jetson Wi-Fi label immediately via Action::View (even before 1s elapsed).
    let frame_after = frame_at(10.95, &keyboard, &navigation);
    stack.render(&frame_after, viewport(), &mut draw).unwrap();
    {
        let nav = settings.get::<NavWidget>().unwrap();
        let content = (nav.content.as_ref() as &dyn std::any::Any)
            .downcast_ref::<JetlinkSettingsLayout>()
            .unwrap();
        assert_eq!(button_at(&content.scroller, 2).value, "finding Jetson");
    }

    // Web-paired rust_peer while jetlinkd-rs is unavailable still renders "paired" (never "off").
    let peer = "a".repeat(64);
    context
        .params
        .put(WIFI_KEY, format!(r#"{{"rust_peer":"{peer}"}}"#).as_bytes())
        .unwrap();
    daemon.set_fault(Some(RpcFault::Unavailable));
    let frame_offline = frame_at(20.0, &keyboard, &navigation);
    stack.render(&frame_offline, viewport(), &mut draw).unwrap();
    let nav = settings.get::<NavWidget>().unwrap();
    let content = (nav.content.as_ref() as &dyn std::any::Any)
        .downcast_ref::<JetlinkSettingsLayout>()
        .unwrap();
    assert_eq!(button_at(&content.scroller, 2).value, "paired");
}

#[test]
fn device_jetlink_button_wiring_and_updater_index() {
    let tmp = tempfile::tempdir().unwrap();
    let context = test_context(&tmp);
    let assets = JetlinkAssets::dummy();
    let keyboard = KeyboardInput::default();
    let navigation = NavigationQueue::default();
    let frame = frame_at(10.0, &keyboard, &navigation);
    let mut draw = DummyDraw;

    let mut button =
        Device::jetlink_button(context.clone(), |path, size| assets.get(path, size)).unwrap();
    assert_eq!(button.text, "Jetlink");
    assert_eq!(button.value, "");
    assert!(button.icon.is_none());
    assert!(button.state.visible.get());
    assert!(button.state.enabled.get());

    button
        .mouse_release(Point::default(), &frame, &mut draw)
        .unwrap();
    assert!(matches!(
        context.actions.pop(),
        Some(Action::Open(Page::Jetlink))
    ));
    assert!(context.actions.pop().is_none());

    // Device scroller places Info at 0, Jetlink at 1, and Updater at 2.
    assert_eq!(device::UPDATER_INDEX, 2);
}

#[test]
fn parallax_models_lookup_selection_detail_and_catalog_parity() {
    let groups = model_groups_with(&[]);
    let nov_dec = &groups[0];

    let entry = lookup_with(PARALLAX_SHA, &[]).expect("parallax lookup");
    assert_eq!(entry.sha, PARALLAX_SHA);
    assert_eq!(entry.name, PARALLAX_NAME);
    assert_eq!(entry.size, PARALLAX_BYTES);
    assert_eq!(base_sha(PARALLAX_SHA), SPRINGBOCK);
    assert_eq!(base_sha(FAIRY), FAIRY);

    // Group overview shows Parallax full label on Nov - Dec; Springbok row stays selected.
    assert_eq!(group_detail(nov_dec, PARALLAX_SHA), PARALLAX_NAME);
    assert_eq!(group_detail(&groups[1], PARALLAX_SHA), "4 models");
    assert_eq!(
        model_detail(SPRINGBOCK, 766_137_036, PARALLAX_SHA, "Nov - Dec"),
        "NOO v8 선택 가능\n선택됨 · 호환 V3 서버 필요"
    );
    assert_eq!(
        model_detail(FAIRY, 766_137_036, PARALLAX_SHA, "Nov - Dec"),
        "NOO 미지원\n766 MB"
    );

    let tmp = tempfile::tempdir().unwrap();
    let context = test_context(&tmp);
    context.params.put_bool(USB_KEY, true).unwrap();
    context.params.put_bool("IsOffroad", true).unwrap();
    context
        .params
        .put(MODEL_KEY, format!(r#"{{"sha256":"{PARALLAX_SHA}"}}"#).as_bytes())
        .unwrap();
    assert_eq!(selected_sha_with(context.params.as_ref(), &[]), PARALLAX_SHA);

    // NOO v8 may use the graph while Parallax cruise stays off.
    context.params.put("SsikssikCruiseMode", b"0").unwrap();
    assert_eq!(effective_sha(context.params.as_ref(), SPRINGBOCK), SPRINGBOCK);
    context.params.put_bool("JetlinkOrinNooV8", true).unwrap();
    assert_eq!(effective_sha(context.params.as_ref(), SPRINGBOCK), PARALLAX_SHA);
    assert_eq!(effective_sha(context.params.as_ref(), FAIRY), FAIRY);
    context.params.put_bool("JetlinkOrinNooV8", false).unwrap();
    let park_requests = Cell::new(0usize);
    assert!(choose_model_with(
        &context.params,
        SPRINGBOCK,
        &[],
        "boot-1",
        || park_requests.set(park_requests.get() + 1),
    )
    .unwrap());
    assert_eq!(park_requests.get(), 0);

    context.params.put("SsikssikCruiseMode", b"3").unwrap();
    assert_eq!(effective_sha(context.params.as_ref(), SPRINGBOCK), PARALLAX_SHA);
    context.params.put("SsikssikCruiseMode", b"2").unwrap();
    assert_eq!(effective_sha(context.params.as_ref(), SPRINGBOCK), PARALLAX_SHA);
    assert!(choose_model_with(
        &context.params,
        SPRINGBOCK,
        &[],
        "boot-1",
        || park_requests.set(park_requests.get() + 1),
    )
    .unwrap());
    assert_eq!(park_requests.get(), 1);

    // Settings layout refresh renders Parallax display name instead of Fairy fallback.
    let shm = tmp.path().join("shm");
    fs::create_dir_all(&shm).unwrap();
    let clock = Rc::new(Cell::new(10_000_000_000u64));
    let env = test_env(&shm, clock);
    let assets = JetlinkAssets::dummy();
    let mut layout =
        JetlinkSettingsLayout::new_with(context.clone(), assets, env, Rc::new(RefCell::new(None)))
            .unwrap();
    layout.refresh().unwrap();
    assert_eq!(button_at(&layout.scroller, 1).value, PARALLAX_NAME);

    // Catalog parsing skips matching Parallax row, rejects altered size, and reserves name/prefix.
    let mut base: Vec<Value> = builtin_models()
        .map(|(sha, _, size)| json!({"sha": sha, "size": size}))
        .collect();
    base.push(json!({
        "sha": PARALLAX_SHA,
        "name": PARALLAX_NAME,
        "size": PARALLAX_BYTES,
        "jetlink": "standard-v1"
    }));
    assert!(parse_catalog(&serde_json::to_vec(&base).unwrap())
        .unwrap()
        .is_empty());

    let mut bad_size = base.clone();
    bad_size.last_mut().unwrap()["size"] = json!(PARALLAX_BYTES + 1);
    assert!(parse_catalog(&serde_json::to_vec(&bad_size).unwrap()).is_err());

    let mut bad_name: Vec<Value> = builtin_models()
        .map(|(sha, _, size)| json!({"sha": sha, "size": size}))
        .collect();
    bad_name.push(json!({
        "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "name": PARALLAX_NAME,
        "size": 700_000_000u64,
        "jetlink": "standard-v1"
    }));
    assert!(parse_catalog(&serde_json::to_vec(&bad_name).unwrap()).is_err());

    let mut bad_prefix: Vec<Value> = builtin_models()
        .map(|(sha, _, size)| json!({"sha": sha, "size": size}))
        .collect();
    bad_prefix.push(json!({
        "sha": format!("{}{}", &PARALLAX_SHA[..16], "0".repeat(48)),
        "name": "Collision Model",
        "size": 700_000_000u64,
        "jetlink": "standard-v1"
    }));
    assert!(parse_catalog(&serde_json::to_vec(&bad_prefix).unwrap()).is_err());
}
