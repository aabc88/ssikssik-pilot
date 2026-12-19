use crate::alerts::{enum_wire, Alert};
use crate::state::EventType;
use openpilot_cereal::log_capnp::onroad_event::EventName;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "name", rename_all = "snake_case")]
pub enum Callback {
    AudioFeedbackAlert,
    BelowEngageSpeedAlert,
    BelowSteerSpeedAlert,
    CalibrationIncompleteAlert,
    CalibrationInvalidAlert,
    CameraMalfunctionAlert,
    CarParserResult,
    CommIssueAlert,
    InvalidLkasSettingAlert,
    JoystickAlert,
    LongitudinalManeuverAlert,
    LowMemoryAlert,
    ModeldLaggingAlert,
    OutOfSpaceAlert,
    OverheatAlert,
    ParamsdInvalidAlert,
    PersonalityChangedAlert,
    PosenetInvalidAlert,
    ProcessNotRunningAlert,
    SoftDisableAlert { text: String },
    StartupMasterAlert,
    TorqueNnLoadAlert,
    UserSoftDisableAlert { text: String },
    WrongCarModeAlert,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Definition {
    Static { alert: Alert },
    Callback { callback: Callback },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Category {
    pub category: EventType,
    pub definition: Definition,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EventDefinition {
    #[serde(with = "enum_wire")]
    pub event: EventName,
    pub name: String,
    pub definitions: Vec<Category>,
}

#[derive(Deserialize)]
struct CatalogData {
    tici: Vec<EventDefinition>,
    mici: Vec<EventDefinition>,
}

pub struct Catalog {
    mici: bool,
    definitions: BTreeMap<u16, EventDefinition>,
}

impl Catalog {
    pub fn load(mici: bool) -> Result<Self, serde_json::Error> {
        let data: CatalogData = serde_json::from_str(include_str!("../data/alerts.json"))?;
        let definitions = if mici { data.mici } else { data.tici };
        Ok(Self {
            mici,
            definitions: definitions
                .into_iter()
                .map(|entry| (entry.event.into(), entry))
                .collect(),
        })
    }

    pub fn is_mici(&self) -> bool {
        self.mici
    }

    pub fn get(&self, event: EventName) -> Option<&EventDefinition> {
        self.definitions.get(&event.into())
    }

    pub fn definitions(&self) -> impl Iterator<Item = &EventDefinition> {
        self.definitions.values()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CreateAlertError<E> {
    #[error("event {0:?} has no alert definition")]
    UndefinedEvent(EventName),
    #[error("alert callback failed: {0}")]
    Callback(E),
}

const LANE_NOTICES: [EventName; 3] = [
    EventName::AutoOvertake,
    EventName::AutoOvertakeReturn,
    EventName::KeepRightLane,
];

pub struct Events {
    catalog: Catalog,
    events: Vec<EventName>,
    static_events: Vec<EventName>,
    silent_lane_notice: bool,
    counters: BTreeMap<u16, u64>,
    steer_warning_fault_frames: u32,
    steer_warning_clear_frames: u32,
}

impl Events {
    pub fn new(catalog: Catalog) -> Self {
        Self {
            counters: catalog.definitions.keys().map(|key| (*key, 0)).collect(),
            catalog,
            events: Vec::new(),
            static_events: Vec::new(),
            silent_lane_notice: false,
            steer_warning_fault_frames: 0,
            steer_warning_clear_frames: 0,
        }
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn names(&self) -> &[EventName] {
        &self.events
    }
    pub fn static_names(&self) -> &[EventName] {
        &self.static_events
    }

    pub fn counters(&self) -> &BTreeMap<u16, u64> {
        &self.counters
    }

    pub fn add(&mut self, event: EventName, static_event: bool) {
        let insert = |events: &mut Vec<EventName>| {
            let index = events.partition_point(|existing| u16::from(*existing) <= u16::from(event));
            events.insert(index, event);
        };
        if static_event {
            insert(&mut self.static_events);
        }
        insert(&mut self.events);
    }

    pub fn add_lane_change(&mut self, notice: Option<EventName>, chime: bool) {
        self.silent_lane_notice = !chime;
        self.add(notice.unwrap_or(EventName::LaneChange), false);
    }

    pub fn clear(&mut self) {
        self.silent_lane_notice = false;
        if self.events.iter().any(|e| {
            matches!(
                e,
                EventName::SteerTempUnavailable | EventName::SteerTempUnavailableSilent
            )
        }) {
            self.steer_warning_fault_frames = (self.steer_warning_fault_frames + 1).min(12);
            self.steer_warning_clear_frames = 0;
        } else {
            self.steer_warning_clear_frames = (self.steer_warning_clear_frames + 1).min(100);
            if self.steer_warning_clear_frames >= 100 {
                self.steer_warning_fault_frames = 0;
            }
        }
        for (event, counter) in &mut self.counters {
            *counter = if self.events.iter().any(|item| u16::from(*item) == *event) {
                *counter + 1
            } else {
                0
            };
        }
        self.events.clone_from(&self.static_events);
    }

    pub fn contains(&self, category: EventType) -> bool {
        self.events.iter().any(|event| {
            self.categories(*event)
                .any(|item| item.category == category)
        })
    }

    pub fn categories(&self, event: EventName) -> impl Iterator<Item = &Category> {
        self.catalog
            .get(event)
            .into_iter()
            .flat_map(|entry| entry.definitions.iter())
    }

    pub fn create_alerts<E>(
        &self,
        categories: &[EventType],
        callback: impl FnMut(&Callback) -> Result<Alert, E>,
        translate: impl FnMut(&str) -> String,
    ) -> Result<Vec<Alert>, CreateAlertError<E>> {
        self.create_alerts_with_presentation(
            categories,
            callback,
            |_, _, _| (BTreeMap::new(), false),
            translate,
        )
    }

    pub fn create_alerts_with_presentation<E>(
        &self,
        categories: &[EventType],
        mut callback: impl FnMut(&Callback) -> Result<Alert, E>,
        mut presentation: impl FnMut(EventName, &str, EventType) -> (BTreeMap<String, String>, bool),
        mut translate: impl FnMut(&str) -> String,
    ) -> Result<Vec<Alert>, CreateAlertError<E>> {
        let mut alerts = Vec::new();
        for event in &self.events {
            let definition = self
                .catalog
                .get(*event)
                .ok_or(CreateAlertError::UndefinedEvent(*event))?;
            for category in categories {
                let Some(entry) = definition
                    .definitions
                    .iter()
                    .find(|entry| entry.category == *category)
                else {
                    continue;
                };
                let mut alert = match &entry.definition {
                    Definition::Static { alert } => alert.clone(),
                    Definition::Callback {
                        callback: definition,
                    } => callback(definition).map_err(CreateAlertError::Callback)?,
                };
                if matches!(
                    event,
                    EventName::SteerTempUnavailable | EventName::SteerTempUnavailableSilent
                ) && matches!(category, EventType::SoftDisable | EventType::Warning)
                    && alert.alert_status
                        != openpilot_cereal::log_capnp::selfdrive_state::AlertStatus::Critical
                    && self.steer_warning_fault_frames < 12
                {
                    continue;
                }
                // Keep the notice visible throughout the maneuver, but only request
                // the one-shot chime at the start, never after a later interruption.
                if LANE_NOTICES.contains(event)
                    && (self.silent_lane_notice
                        || self.counters[&u16::from(*event)] as f64 * 0.01 >= 0.2)
                {
                    alert.audible_alert =
                        openpilot_cereal::car_capnp::car_control::h_u_d_control::AudibleAlert::None;
                }
                if self.catalog.is_mici() {
                    let (values, angle_offset_invalid) =
                        presentation(*event, &definition.name, *category);
                    let critical = alert.alert_status
                        == openpilot_cereal::log_capnp::selfdrive_state::AlertStatus::Critical;
                    crate::alert_presentation::apply_text(
                        &mut alert,
                        &definition.name,
                        *category,
                        &values,
                        critical,
                        angle_offset_invalid,
                    );
                }
                alert.alert_text_1 = translate(&alert.alert_text_1);
                alert.alert_text_2 = alert.alert_text_2.as_deref().map(&mut translate);
                if 0.01 * (self.counters[&u16::from(*event)] + 1) as f64 >= alert.creation_delay {
                    alert.alert_type = format!("{}/{}", definition.name, category.as_str());
                    alert.event_type = Some(*category);
                    alerts.push(alert);
                }
            }
        }
        Ok(alerts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{State, StateMachine};

    #[test]
    fn stock_scc_fault_disables_and_prevents_reentry_on_both_devices() {
        for cause in [
            EventName::StockSccFault,
            EventName::StockSccLeadFrozen,
            EventName::StockSccLeadUnavailable,
            EventName::StockFcaFault,
        ] {
            for mici in [false, true] {
                let mut events = Events::new(Catalog::load(mici).unwrap());
                events.add(cause, false);
                for category in [
                    EventType::Permanent,
                    EventType::ImmediateDisable,
                    EventType::NoEntry,
                ] {
                    assert!(events.contains(category));
                }
                let mut machine = StateMachine {
                    state: State::Enabled,
                    ..Default::default()
                };
                let mut types: Vec<_> = events.categories(cause).map(|c| c.category).collect();
                let flags = machine.update(&types);
                assert!(!flags.enabled && !flags.active);
                types.push(EventType::Enable);
                assert!(!machine.update(&types).enabled);
            }
        }
    }

    #[test]
    fn added_and_fixed_catalog_events_resolve_alerts_on_both_devices() {
        const ALL_TYPES: &[EventType] = &[
            EventType::Enable,
            EventType::PreEnable,
            EventType::OverrideLateral,
            EventType::OverrideLongitudinal,
            EventType::NoEntry,
            EventType::Warning,
            EventType::UserDisable,
            EventType::SoftDisable,
            EventType::ImmediateDisable,
            EventType::Permanent,
        ];
        let expected: &[(EventName, &[EventType])] = &[
            (EventName::TeslaTrafficStopWarning, &[EventType::Warning]),
            (
                EventName::TeslaTrafficStopTakeover,
                &[EventType::SoftDisable, EventType::NoEntry],
            ),
            (EventName::ClampSteerActive, &[EventType::Permanent]),
            (EventName::SleepWarning, &[EventType::Permanent]),
            (EventName::AutoOvertake, &[EventType::Warning]),
            (EventName::AutoOvertakeReturn, &[EventType::Warning]),
            (EventName::KeepRightLane, &[EventType::Warning]),
            (EventName::JetlinkFallback, &[EventType::Warning]),
            (EventName::JetlinkSwitching, &[EventType::NoEntry]),
            (EventName::CheckExitLane, &[EventType::Warning]),
            (EventName::CheckRouteGuidance, &[EventType::Warning]),
        ];
        for mici in [false, true] {
            let mut events = Events::new(Catalog::load(mici).unwrap());
            for &(event, categories) in expected {
                events.clear();
                events.add(event, false);
                let actual: Vec<_> = events.categories(event).map(|c| c.category).collect();
                assert_eq!(actual, categories, "mici={mici} event={event:?}");
                let alerts = events
                    .create_alerts(
                        ALL_TYPES,
                        |callback| match callback {
                            Callback::SoftDisableAlert { text } => Ok::<_, ()>(Alert {
                                alert_text_1: "TAKE CONTROL IMMEDIATELY".into(),
                                alert_text_2: Some(text.clone()),
                                ..Alert::default()
                            }),
                            other => panic!("unexpected callback {other:?}"),
                        },
                        |text| text.to_owned(),
                    )
                    .unwrap_or_else(|err| panic!("mici={mici} event={event:?}: {err:?}"));
                assert_eq!(
                    alerts.len(),
                    categories.len(),
                    "mici={mici} event={event:?}"
                );
                if event == EventName::TeslaTrafficStopTakeover {
                    let no_entry = alerts
                        .iter()
                        .find(|a| a.event_type == Some(EventType::NoEntry))
                        .unwrap();
                    if mici {
                        assert_eq!(
                            no_entry.alert_text_1,
                            "Tesla CAN Traffic Signal Lost or Inconsistent"
                        );
                        assert_eq!(
                            no_entry.alert_text_2.as_deref(),
                            Some("오픈파일럿 사용 불가")
                        );
                    } else {
                        assert_eq!(no_entry.alert_text_1, "openpilot Unavailable");
                        assert_eq!(
                            no_entry.alert_text_2.as_deref(),
                            Some("Tesla CAN Traffic Signal Lost or Inconsistent")
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn alerts_catalog_passes_sanity_rules_and_matches_device_fixes() {
        use openpilot_cereal::log_capnp::selfdrive_state::AlertSize;

        for mici in [false, true] {
            let catalog = Catalog::load(mici).unwrap();
            let mut static_count = 0usize;
            for entry in catalog.definitions() {
                for cat in &entry.definitions {
                    let Definition::Static { alert } = &cat.definition else {
                        continue;
                    };
                    static_count += 1;
                    let text2 = alert.wire_text_2().unwrap_or_else(|_| {
                        panic!(
                            "mici={mici} {}/{:?}: null alert_text_2",
                            entry.name, cat.category
                        )
                    });
                    match alert.alert_size {
                        AlertSize::None => {
                            assert!(
                                alert.alert_text_1.is_empty(),
                                "mici={mici} {}/{:?}: AlertSize::None has alert_text_1={:?}",
                                entry.name,
                                cat.category,
                                alert.alert_text_1
                            );
                            assert!(
                                text2.is_empty(),
                                "mici={mici} {}/{:?}: AlertSize::None has alert_text_2={:?}",
                                entry.name,
                                cat.category,
                                text2
                            );
                        }
                        AlertSize::Small => {
                            assert!(
                                !alert.alert_text_1.is_empty(),
                                "mici={mici} {}/{:?}: AlertSize::Small missing alert_text_1",
                                entry.name,
                                cat.category
                            );
                            assert!(
                                text2.is_empty(),
                                "mici={mici} {}/{:?}: AlertSize::Small has alert_text_2={:?}",
                                entry.name,
                                cat.category,
                                text2
                            );
                        }
                        AlertSize::Mid => {
                            assert!(
                                !alert.alert_text_1.is_empty() && !text2.is_empty(),
                                "mici={mici} {}/{:?}: AlertSize::Mid requires non-empty text1 and text2",
                                entry.name,
                                cat.category
                            );
                        }
                        AlertSize::Full => {
                            assert!(
                                !alert.alert_text_1.is_empty(),
                                "mici={mici} {}/{:?}: AlertSize::Full missing alert_text_1",
                                entry.name,
                                cat.category
                            );
                        }
                    }
                    assert!(
                        alert.duration >= 0,
                        "mici={mici} {}/{:?}: negative duration {}",
                        entry.name,
                        cat.category,
                        alert.duration
                    );
                    if !matches!(
                        cat.category,
                        EventType::Warning | EventType::Permanent | EventType::PreEnable
                    ) {
                        assert_eq!(
                            alert.creation_delay, 0.0,
                            "mici={mici} {}/{:?}: non-zero creation_delay",
                            entry.name, cat.category
                        );
                    }
                }
            }
            assert!(static_count > 100);
        }

        let static_alert = |mici: bool, event: EventName, category: EventType| -> Alert {
            let catalog = Catalog::load(mici).unwrap();
            let entry = catalog.get(event).unwrap();
            let def = entry
                .definitions
                .iter()
                .find(|c| c.category == category)
                .unwrap();
            match &def.definition {
                Definition::Static { alert } => alert.clone(),
                other => panic!("expected static alert, got {other:?}"),
            }
        };

        let mici_can = static_alert(true, EventName::PandaCanFault, EventType::NoEntry);
        assert_eq!(
            mici_can.alert_text_1,
            "CAN Controller Fault: Check Connections"
        );
        assert_eq!(mici_can.wire_text_2().unwrap(), "openpilot Unavailable");

        let mici_scc = static_alert(true, EventName::StockSccFault, EventType::NoEntry);
        assert_eq!(mici_scc.alert_text_1, "SCC Controller Fault");
        assert_eq!(mici_scc.wire_text_2().unwrap(), "openpilot Unavailable");

        let tici_steer = static_alert(false, EventName::SteerSaturated, EventType::Warning);
        assert_eq!(tici_steer.alert_size, AlertSize::Mid);

        for (mici, event, category) in [
            (false, EventName::PreLaneChangeLeft, EventType::Warning),
            (false, EventName::PreLaneChangeRight, EventType::Warning),
            (false, EventName::LaneChangeBlocked, EventType::Warning),
            (false, EventName::LaneChange, EventType::Warning),
            (false, EventName::ReverseGear, EventType::Permanent),
            (true, EventName::LaneChange, EventType::Warning),
        ] {
            let alert = static_alert(mici, event, category);
            assert_eq!(alert.alert_size, AlertSize::None);
            assert_eq!(alert.alert_text_1, "");
            assert_eq!(alert.wire_text_2().unwrap(), "");
        }
    }

    #[test]
    fn lane_notice_chime_suppresses_after_200ms_or_when_silent() {
        use openpilot_cereal::car_capnp::car_control::h_u_d_control::AudibleAlert;

        for notice in LANE_NOTICES {
            let mut events = Events::new(Catalog::load(false).unwrap());
            // Counters 0..=19 (< 0.2s) retain the start chime; counter 20 (>= 0.2s) suppresses it.
            for frame in 0..=21 {
                events.clear();
                events.add_lane_change(Some(notice), true);
                let alerts = events
                    .create_alerts(
                        &[EventType::Warning],
                        |_| -> Result<Alert, ()> { unreachable!() },
                        str::to_owned,
                    )
                    .unwrap();
                assert_eq!(alerts.len(), 1);
                let expected = if frame < 20 {
                    AudibleAlert::Prompt
                } else {
                    AudibleAlert::None
                };
                assert_eq!(
                    alerts[0].audible_alert, expected,
                    "notice={notice:?} frame={frame}"
                );
                assert!(!alerts[0].alert_text_1.is_empty());
            }

            // Silent notice suppresses the chime immediately even at counter 0.
            events.clear();
            events.clear(); // reset counter to 0
            events.add_lane_change(Some(notice), false);
            let alerts = events
                .create_alerts(
                    &[EventType::Warning],
                    |_| -> Result<Alert, ()> { unreachable!() },
                    str::to_owned,
                )
                .unwrap();
            assert_eq!(alerts[0].audible_alert, AudibleAlert::None);

            // Clearing resets silent_lane_notice for a fresh audible start.
            events.clear();
            events.clear();
            events.add_lane_change(Some(notice), true);
            let alerts = events
                .create_alerts(
                    &[EventType::Warning],
                    |_| -> Result<Alert, ()> { unreachable!() },
                    str::to_owned,
                )
                .unwrap();
            assert_eq!(alerts[0].audible_alert, AudibleAlert::Prompt);
        }

        // Passing None falls back to EventName::LaneChange.
        let mut events = Events::new(Catalog::load(false).unwrap());
        events.add_lane_change(None, false);
        assert_eq!(events.names(), &[EventName::LaneChange]);
    }

    #[test]
    fn mici_presentation_runs_strictly_before_translate_and_tici_is_unchanged() {
        let tr = |text: &str| {
            if text.is_empty() {
                String::new()
            } else {
                format!("translated:{text}")
            }
        };

        for mici in [false, true] {
            let mut events = Events::new(Catalog::load(mici).unwrap());
            assert_eq!(events.catalog().is_mici(), mici);
            events.add(EventName::Startup, false);
            let alerts = events
                .create_alerts(
                    &[EventType::Permanent],
                    |_| -> Result<Alert, ()> { unreachable!() },
                    tr,
                )
                .unwrap();
            assert_eq!(alerts.len(), 1);
            if mici {
                assert_eq!(
                    alerts[0].alert_text_1,
                    "translated:언제든지 운전대를 잡을 준비를 하세요"
                );
                assert_eq!(alerts[0].alert_text_2.as_deref(), Some(""));
            } else {
                assert_eq!(
                    alerts[0].alert_text_1,
                    "translated:Be ready to take over at any time"
                );
                assert_eq!(
                    alerts[0].alert_text_2.as_deref(),
                    Some("translated:Always keep hands on wheel and eyes on road")
                );
            }

            // Static catalog entries must remain canonical English.
            let raw = events
                .catalog()
                .get(EventName::Startup)
                .unwrap()
                .definitions
                .iter()
                .find(|d| d.category == EventType::Permanent)
                .unwrap();
            let Definition::Static { alert } = &raw.definition else {
                panic!("expected static startup alert");
            };
            assert_eq!(alert.alert_text_1, "Be ready to take over at any time");
        }

        // Verify new alerts and JSON overrides apply on mici only.
        for (event, category, mici_t1, mici_t2, tici_t1, tici_t2) in [
            (
                EventName::CameraFrameRate,
                EventType::NoEntry,
                "카메라 프레임 낮음",
                "기기 재부팅 요구됨",
                "openpilot Unavailable",
                "Camera Frame Rate Low: Reboot Your Device",
            ),
            (
                EventName::JetlinkFallback,
                EventType::Warning,
                "JetLink 연결 끊김",
                "내장 모델로 전환했습니다",
                "JetLink Disconnected",
                "Using Onboard Model",
            ),
            (
                EventName::JetlinkSwitching,
                EventType::NoEntry,
                "JetLink 모델로 전환 중입니다",
                "오픈파일럿 사용 불가",
                "openpilot Unavailable",
                "Switching to JetLink Model",
            ),
            (
                EventName::CheckExitLane,
                EventType::Warning,
                "진출 차로를 미리 확인하세요",
                "",
                "Check Exit Lane",
                "",
            ),
            (
                EventName::CheckRouteGuidance,
                EventType::Warning,
                "경로 안내를 확인하세요",
                "",
                "Check Route Guidance",
                "",
            ),
        ] {
            for mici in [false, true] {
                let mut events = Events::new(Catalog::load(mici).unwrap());
                events.add(event, false);
                let alerts = events
                    .create_alerts(
                        &[category],
                        |_| -> Result<Alert, ()> { unreachable!() },
                        str::to_owned,
                    )
                    .unwrap();
                assert_eq!(alerts.len(), 1, "mici={mici} event={event:?}");
                if mici {
                    assert_eq!(alerts[0].alert_text_1, mici_t1, "event={event:?}");
                    assert_eq!(
                        alerts[0].alert_text_2.as_deref(),
                        Some(mici_t2),
                        "event={event:?}"
                    );
                } else {
                    assert_eq!(alerts[0].alert_text_1, tici_t1, "event={event:?}");
                    assert_eq!(
                        alerts[0].alert_text_2.as_deref(),
                        Some(tici_t2),
                        "event={event:?}"
                    );
                }
            }
        }
    }
}
