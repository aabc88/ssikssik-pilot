//! Classify Casper EV camera-side SCC and FCA evidence before command substitution.
use openpilot_can::{parser::Parser, Error};
use openpilot_cereal::car_capnp::car_state;
use std::collections::VecDeque;

const FRESH_NS: u64 = 50_000_000; // 50 Hz RX, tolerate one missed observation
const CONFIRM_NS: u64 = 100_000_000;
const LOSS_LIMIT_NS: u64 = 200_000_000;
const WINDOW_NS: u64 = 1_000_000_000;
const REACQUIRE_NS: u64 = 400_000_000;
// Normal no-target evidence required on both sides of an interruption.
const STABLE_EMPTY_NS: u64 = 400_000_000;
const FROZEN_NS: u64 = 1_500_000_000;

#[derive(Clone, Copy)]
struct SccObject {
    status: f64,
    valid: f64,
    dist: f64,
    rel_spd: f64,
    lat_pos: f64,
    counter: f64,
}

#[derive(Debug)]
pub(super) struct CasperSccMonitor {
    now: u64,
    fca_since: Option<u64>,
    last_paired: Option<u64>,
    last_object: u64,
    last_lead: u64,
    counter_stamp: u64,
    last_counter: Option<f64>,
    loss_since: Option<u64>,
    loss_limit: u64,
    losses: VecDeque<(u64, u64)>,
    unavailable: bool,
    empty_since: Option<u64>,
    empty_loss: Option<u64>,
    empty_paired: bool,
    track: Option<(f64, f64, f64)>,
    track_since: u64,
    frozen: bool,
}

impl Default for CasperSccMonitor {
    fn default() -> Self {
        Self::new()
    }
}

fn message_stamp(parser: &Parser, name: &str) -> u64 {
    parser
        .dbc
        .names
        .get(name)
        .and_then(|address| parser.states.get(address))
        .and_then(|state| state.timestamps.back().copied())
        .unwrap_or(0)
}

fn is_fresh(now: u64, stamp: u64) -> bool {
    stamp > 0 && now >= stamp && now - stamp <= FRESH_NS
}

impl CasperSccMonitor {
    pub(super) fn new() -> Self {
        Self {
            now: 0,
            fca_since: None,
            last_paired: None,
            last_object: 0,
            last_lead: 0,
            counter_stamp: 0,
            last_counter: None,
            loss_since: None,
            loss_limit: LOSS_LIMIT_NS,
            losses: VecDeque::new(),
            unavailable: false,
            empty_since: None,
            empty_loss: None,
            empty_paired: false,
            track: None,
            track_since: 0,
            frozen: false,
        }
    }

    fn reset_empty_recovery(&mut self) {
        self.empty_since = None;
        self.empty_loss = None;
        self.empty_paired = false;
    }

    fn update_empty_recovery(
        &mut self,
        stamp: u64,
        obj: SccObject,
        fca_status: f64,
        fca_fail: f64,
        ret: car_state::Reader<'_>,
        eligible: bool,
    ) {
        // Only retire a single, unconfirmed no-target interruption. Never clear
        // the rolling history of a tracked lead, a stale stream or a confirmed fault.
        if !eligible
            || ret.get_stock_scc_fault()
            || ret.get_stock_fca_fault_confirmed()
            || ret.get_stock_scc_lead_unavailable()
            || ret.get_stock_scc_lead_frozen()
            || obj.valid != 0.
            || (fca_status != 2. && fca_status != 3.)
            || (fca_fail != 0. && fca_fail != 3.)
        {
            self.reset_empty_recovery();
            return;
        }

        let raw = (
            obj.status,
            (obj.dist * 10.).round(),
            (obj.rel_spd * 10.).round(),
        );
        if raw == (2., 2047., 2395.) {
            if let Some(since) = self.empty_since.filter(|_| self.loss_since == Some(stamp)) {
                self.empty_loss = (stamp.saturating_sub(since) >= STABLE_EMPTY_NS).then_some(stamp);
                self.empty_paired = false;
            }
            self.empty_since = None;
            self.empty_paired |= fca_fail == 3.;
        } else if raw == (0., 2046., 2394.) {
            if ret.get_stock_fca_fault() {
                self.empty_since = None; // FCA11 can trail SCC11 by one frame
            } else if let Some(since) = self.empty_since {
                if let Some(empty_loss) = self
                    .empty_loss
                    .filter(|_| stamp.saturating_sub(since) >= STABLE_EMPTY_NS)
                {
                    if self.empty_paired
                        && self
                            .losses
                            .back()
                            .is_some_and(|&(begin, _)| begin == empty_loss)
                    {
                        self.losses.pop_back();
                    }
                    self.empty_loss = None;
                }
            } else {
                self.empty_since = Some(stamp);
            }
        } else {
            self.reset_empty_recovery();
        }
    }

    fn reset_track(&mut self) {
        self.track = None;
        self.track_since = 0;
        self.frozen = false;
    }

    fn update_track(&mut self, stamp: u64, obj: SccObject, speed: f64, valid: bool) {
        // A stopped queue or speed-matched lead may legitimately stay constant.
        if speed < 1.0 || stamp.saturating_sub(self.last_lead) > REACQUIRE_NS {
            self.reset_track();
        }
        if valid {
            self.last_lead = stamp;
        }
        if !valid || speed < 1.0 {
            return;
        }

        let key = (obj.dist, obj.rel_spd, obj.lat_pos);
        if self.track != Some(key) {
            self.track = Some(key);
            self.track_since = stamp;
            self.frozen = false;
        }
        let elapsed = stamp.saturating_sub(self.track_since);
        // Allow brief interruptions, but require motion inconsistent with
        // the unchanged range by at least three 0.1 m distance steps.
        if elapsed >= FROZEN_NS && key.1.abs() * (elapsed as f64) * 1e-9 >= 0.3 {
            self.frozen = true;
        }
    }

    fn update_object(&mut self, stamp: u64, obj: SccObject, speed: f64) {
        if stamp <= self.last_object {
            return;
        }
        if self.last_object != 0 && stamp - self.last_object > FRESH_NS {
            self.reset_track();
            self.reset_empty_recovery();
            self.loss_since = None;
        }
        self.last_object = stamp;
        if self.last_counter == Some(obj.counter) {
            return; // repeated payload is a freshness problem, not a measured target
        }
        self.last_counter = Some(obj.counter);
        self.counter_stamp = stamp;
        let dist_tenths = (obj.dist * 10.).round();
        let rel_spd_tenths = (obj.rel_spd * 10.).round();
        let valid = obj.status == 1.
            && obj.valid == 1.
            && (0. ..2046.).contains(&dist_tenths)
            && rel_spd_tenths < 2394.;
        let empty = obj.status == 0. && obj.valid == 0.;
        self.update_track(stamp, obj, speed, valid);

        // Integrate actual SCC11 unavailability, not the offset FCA11 edges.
        // A normal no-target packet ends an outage just as a valid track does.
        if !(valid || empty) {
            if self.loss_since.is_none() {
                self.loss_since = Some(stamp);
                self.loss_limit =
                    if self.last_lead != 0 && stamp.saturating_sub(self.last_lead) <= FRESH_NS {
                        CONFIRM_NS
                    } else {
                        LOSS_LIMIT_NS
                    };
            }
        } else if let Some(since) = self.loss_since.take() {
            self.losses.push_back((since, stamp));
        }

        let cutoff = stamp.saturating_sub(WINDOW_NS);
        while self.losses.front().is_some_and(|&(_, end)| end <= cutoff) {
            self.losses.pop_front();
        }
        let current = self
            .loss_since
            .map_or(0, |since| stamp.saturating_sub(since));
        let past: u64 = self
            .losses
            .iter()
            .map(|&(begin, end)| end.saturating_sub(begin.max(cutoff)))
            .sum();
        let total = current.saturating_add(past);
        self.unavailable = current >= self.loss_limit || total >= LOSS_LIMIT_NS;
    }

    pub(super) fn publish(
        &mut self,
        parser: &mut Parser,
        register_now: u64,
        mut ret: car_state::Builder<'_>,
    ) -> Result<(), Error> {
        let now = parser.last_update;
        if now < self.now {
            *self = Self::new();
        }
        self.now = now;

        let fca_fail = parser.signal_lazy("FCA11", "FCA_Failinfo", register_now)?;
        let fca_status = parser.signal("FCA11", "FCA_Status")?;
        let fca_vsm_warn = parser.signal("FCA11", "CF_VSM_Warn")?;
        let fca_cmd_act = parser.signal("FCA11", "FCA_CmdAct")?;
        let fca_vsm_dec_cmd_act = parser.signal("FCA11", "CF_VSM_DecCmdAct")?;

        let acc_fail = parser.signal_lazy("SCC12", "ACCFailInfo", register_now)?;
        let acc_mode = parser.signal("SCC12", "ACCMode")?;
        let acc_aeb_fail = parser.signal("SCC12", "AEB_Failinfo")?;
        let acc_takeover_req = parser.signal("SCC12", "TakeOverReq")?;
        let acc_aeb_cmd_act = parser.signal("SCC12", "AEB_CmdAct")?;

        let fca_fault = fca_fail != 0. || fca_status == 3.;
        let scc_fault = acc_fail != 0. || acc_mode == 3.;
        ret.set_stock_fca_fault(fca_fault);
        ret.set_stock_scc_fault(scc_fault);
        ret.set_stock_scc_no_lead_recovery(false);
        ret.set_stock_scc_no_lead_interruption(false);

        // First access registers SCC11 on lazy parsers (e.g. openpilot longitudinal).
        let obj = SccObject {
            status: parser.signal_lazy("SCC11", "ACC_ObjStatus", register_now)?,
            valid: parser.signal("SCC11", "ObjValid")?,
            dist: parser.signal("SCC11", "ACC_ObjDist")?,
            rel_spd: parser.signal("SCC11", "ACC_ObjRelSpd")?,
            lat_pos: parser.signal("SCC11", "ACC_ObjLatPos")?,
            counter: parser.signal("SCC11", "AliveCounterACC")?,
        };
        let stamp = message_stamp(parser, "SCC11");
        let v_ego = f64::from(ret.reborrow_as_reader().get_v_ego());
        self.update_object(stamp, obj, v_ego);
        ret.set_stock_scc_lead_frozen(self.frozen);
        // A short dropout can interrupt recovery but cannot trigger an alert by itself.
        ret.set_stock_scc_lead_invalid(
            self.loss_since.is_some()
                || stamp != self.counter_stamp
                || !is_fresh(now, self.counter_stamp),
        );

        // At shutdown all camera streams can stop together. Leave that to
        // transport validity checks, while still catching a stuck SCC11 alone.
        let fca_stamp = message_stamp(parser, "FCA11");
        let acc_stamp = message_stamp(parser, "SCC12");
        let camera_live =
            is_fresh(now, stamp) || is_fresh(now, acc_stamp) || is_fresh(now, fca_stamp);
        let stalled = stamp > 0 && now.saturating_sub(self.counter_stamp) >= CONFIRM_NS;
        ret.set_stock_scc_lead_unavailable(
            self.unavailable || (stalled && (camera_live || v_ego >= 1.0)),
        );

        // A brief FCA indication does not identify an SCC controller failure.
        // Retain a separate bounded front-safety guard for a persistent fault.
        if !fca_fault {
            self.fca_since = None;
            self.last_paired = None;
        } else if self.fca_since.is_none() {
            self.fca_since = Some(if fca_stamp != 0 { fca_stamp } else { now });
        }

        // FCA11 can trail actual SCC11 recovery by one frame. Only recognize
        // this transition for the observed all-ones unavailable object.
        let fresh = is_fresh(now, self.counter_stamp)
            && is_fresh(now, fca_stamp)
            && is_fresh(now, acc_stamp);
        if fresh
            && fca_fail == 3.
            && obj.status == 2.
            && (obj.dist * 10.).round() == 2047.
            && (obj.rel_spd * 10.).round() == 2395.
        {
            self.last_paired = Some(now);
        }
        let warning = acc_takeover_req != 0.
            || acc_aeb_cmd_act != 0.
            || fca_vsm_warn != 0.
            || fca_cmd_act != 0.
            || fca_vsm_dec_cmd_act != 0.;
        let paired = fresh
            && self
                .last_paired
                .is_some_and(|t| now >= t && now - t <= FRESH_NS)
            && (fca_fail == 0. || fca_fail == 3.)
            && !warning;
        let limit = if paired { LOSS_LIMIT_NS } else { CONFIRM_NS };
        let fca_fault_confirmed = acc_aeb_fail != 0.
            || self
                .fca_since
                .is_some_and(|since| now.saturating_sub(since) >= limit);
        ret.set_stock_fca_fault_confirmed(fca_fault_confirmed);
        self.update_empty_recovery(
            stamp,
            obj,
            fca_status,
            fca_fail,
            ret.reborrow_as_reader(),
            fresh && stamp == self.counter_stamp && !warning,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_can::{dbc::Dbc, packer::Packer, Frame, Packet};
    use std::{path::Path, sync::Arc};

    const MS: u64 = 1_000_000;
    const BASE_NS: u64 = 1_000_000_000;

    #[derive(Clone, Copy)]
    enum TrackState {
        Lead,
        Empty,
        Missing,
    }

    #[derive(Clone, Copy)]
    struct Sample {
        state: TrackState,
        speed: f32,
        distance: f64,
        relative: f64,
        lateral: f64,
        counter: Option<f64>,
        status: f64,
        fail: f64,
        vsm_warn: f64,
        vsm_dec: f64,
        fca_cmd: f64,
        scc_error: f64,
        mode: f64,
        aeb_error: f64,
        aeb_cmd: f64,
        takeover: f64,
        scc11_age_ms: u64,
        send_scc11: bool,
        send_other: bool,
    }

    impl Default for Sample {
        fn default() -> Self {
            Self {
                state: TrackState::Lead,
                speed: 14.0,
                distance: 24.0,
                relative: -1.5,
                lateral: 0.0,
                counter: None,
                status: 2.0,
                fail: 0.0,
                vsm_warn: 0.0,
                vsm_dec: 0.0,
                fca_cmd: 0.0,
                scc_error: 0.0,
                mode: 0.0,
                aeb_error: 0.0,
                aeb_cmd: 0.0,
                takeover: 0.0,
                scc11_age_ms: 0,
                send_scc11: true,
                send_other: true,
            }
        }
    }

    #[derive(Debug)]
    struct Output {
        fca_fault: bool,
        scc_fault: bool,
        fca_confirmed: bool,
        unavailable: bool,
        invalid: bool,
        frozen: bool,
        legacy_recovery: bool,
        legacy_interruption: bool,
    }

    struct Harness {
        dbc: Arc<Dbc>,
        packer: Packer,
        parser: Parser,
        monitor: CasperSccMonitor,
    }

    impl Harness {
        fn new() -> Self {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../opendbc_repo/opendbc/dbc/hyundai_kia_generic.dbc");
            let dbc = Arc::new(Dbc::load(&path).unwrap());
            let packer = Packer::new(dbc.clone());
            let mut parser = Parser::new(dbc.clone(), 2, 0);
            for name in ["FCA11", "SCC11", "SCC12"] {
                parser.add(name, None, false, 0).unwrap();
            }
            Self {
                dbc,
                packer,
                parser,
                monitor: CasperSccMonitor::default(),
            }
        }

        fn step(&mut self, ms: u64, sample: Sample) -> Output {
            let now = BASE_NS + ms * MS;
            let (obj_status, dist, rel_spd) = match sample.state {
                TrackState::Lead => (1.0, sample.distance, sample.relative),
                TrackState::Empty => (0.0, 204.6, 239.4),
                TrackState::Missing => (2.0, 204.7, 239.5),
            };
            let obj_valid = if obj_status == 1.0 { 1.0 } else { 0.0 };
            let counter = sample.counter.unwrap_or(((ms / 20) % 16) as f64);

            let mut pack = |name: &str, values: &[(&str, f64)]| Frame {
                bus: 2,
                address: self.dbc.message(name).unwrap().address,
                data: self.packer.pack(name, values, None).unwrap(),
            };
            let mut now_frames = Vec::new();
            if sample.send_other {
                now_frames.push(pack(
                    "FCA11",
                    &[
                        ("FCA_Status", sample.status),
                        ("FCA_Failinfo", sample.fail),
                        ("CF_VSM_Warn", sample.vsm_warn),
                        ("CF_VSM_DecCmdAct", sample.vsm_dec),
                        ("FCA_CmdAct", sample.fca_cmd),
                    ],
                ));
                now_frames.push(pack(
                    "SCC12",
                    &[
                        ("ACCFailInfo", sample.scc_error),
                        ("ACCMode", sample.mode),
                        ("AEB_Failinfo", sample.aeb_error),
                        ("AEB_CmdAct", sample.aeb_cmd),
                        ("TakeOverReq", sample.takeover),
                    ],
                ));
            }
            let mut packets = Vec::new();
            if sample.send_scc11 {
                let scc11 = pack(
                    "SCC11",
                    &[
                        ("ACC_ObjStatus", obj_status),
                        ("ObjValid", obj_valid),
                        ("ACC_ObjDist", dist),
                        ("ACC_ObjRelSpd", rel_spd),
                        ("ACC_ObjLatPos", sample.lateral),
                        ("AliveCounterACC", counter),
                    ],
                );
                if sample.scc11_age_ms > 0 {
                    packets.push(Packet {
                        mono_time: now.saturating_sub(sample.scc11_age_ms * MS),
                        frames: vec![scc11],
                    });
                } else {
                    now_frames.push(scc11);
                }
            }
            packets.push(Packet {
                mono_time: now,
                frames: now_frames,
            });
            self.parser.update(&packets).unwrap();

            let mut msg = capnp::message::Builder::new_default();
            let mut cs = msg.init_root::<car_state::Builder<'_>>();
            cs.set_v_ego(sample.speed);
            self.monitor.publish(&mut self.parser, now, cs).unwrap();
            let cs = msg.get_root_as_reader::<car_state::Reader<'_>>().unwrap();
            Output {
                fca_fault: cs.get_stock_fca_fault(),
                scc_fault: cs.get_stock_scc_fault(),
                fca_confirmed: cs.get_stock_fca_fault_confirmed(),
                unavailable: cs.get_stock_scc_lead_unavailable(),
                invalid: cs.get_stock_scc_lead_invalid(),
                frozen: cs.get_stock_scc_lead_frozen(),
                legacy_recovery: cs.get_stock_scc_no_lead_recovery(),
                legacy_interruption: cs.get_stock_scc_no_lead_interruption(),
            }
        }
    }

    #[test]
    fn recovery_requires_fresh_valid_scc11_even_without_confirmed_loss() {
        let mut h = Harness::new();
        let empty = || Sample {
            state: TrackState::Empty,
            ..Sample::default()
        };
        assert!(!h.step(0, empty()).invalid);
        assert!(
            !h.step(
                20,
                Sample {
                    status: 3.,
                    ..Sample::default()
                }
            )
            .invalid
        );
        let lost = h.step(
            40,
            Sample {
                state: TrackState::Missing,
                ..Sample::default()
            },
        );
        assert!(lost.invalid && !lost.unavailable);
        assert!(!h.step(60, empty()).invalid);
        assert!(
            h.step(
                80,
                Sample {
                    counter: Some(3.),
                    ..empty()
                }
            )
            .invalid
        );
        assert!(
            h.step(
                140,
                Sample {
                    scc11_age_ms: 60,
                    ..empty()
                }
            )
            .invalid
        );
        assert!(!h.step(160, Sample::default()).invalid);
    }

    #[test]
    fn received_fca_fault_is_separate_from_controller_failure() {
        for (status, fail, expected) in [
            (2.0, 0.0, false),
            (3.0, 0.0, true),
            (2.0, 3.0, true),
            (3.0, 3.0, true),
        ] {
            let mut h = Harness::new();
            let out = h.step(
                0,
                Sample {
                    status,
                    fail,
                    ..Sample::default()
                },
            );
            assert_eq!(out.fca_fault, expected);
            assert!(!out.scc_fault);
            assert!(!out.fca_confirmed);
            assert!(!out.legacy_recovery);
            assert!(!out.legacy_interruption);
        }
    }

    #[test]
    fn scc_fault_is_seen_even_with_normal_fca() {
        for (mode, scc_error) in [(0.0, 1.0), (1.0, 2.0), (0.0, 3.0), (3.0, 0.0)] {
            let mut h = Harness::new();
            let out = h.step(
                0,
                Sample {
                    mode,
                    scc_error,
                    ..Sample::default()
                },
            );
            assert!(out.scc_fault);
            assert!(!out.fca_fault);
        }
    }

    #[test]
    fn persistent_unpaired_fca_and_explicit_aeb_failure() {
        let mut h = Harness::new();
        for ms in (0..=120).step_by(20) {
            let out = h.step(
                ms,
                Sample {
                    fail: 3.0,
                    ..Sample::default()
                },
            );
            assert_eq!(out.fca_confirmed, ms >= 100, "ms={ms}");
            assert!(!out.scc_fault);
        }
        let out = h.step(
            140,
            Sample {
                aeb_error: 1.0,
                ..Sample::default()
            },
        );
        assert!(out.fca_confirmed);
    }

    #[test]
    fn fca_tail_after_recovery_does_not_extend_lead_loss() {
        for (prior, duration) in [(TrackState::Empty, 140), (TrackState::Lead, 80)] {
            let mut h = Harness::new();
            for ms in (0..600).step_by(20) {
                h.step(
                    ms,
                    Sample {
                        state: prior,
                        ..Sample::default()
                    },
                );
            }
            for ms in (600..600 + duration + 60).step_by(20) {
                let offset = ms - 600;
                let out = h.step(
                    ms,
                    Sample {
                        state: if offset < duration {
                            TrackState::Missing
                        } else {
                            prior
                        },
                        fail: if offset < duration { 3.0 } else { 0.0 },
                        status: if offset <= duration { 3.0 } else { 2.0 },
                        ..Sample::default()
                    },
                );
                assert!(!out.scc_fault, "duration={duration} ms={ms}");
                assert!(!out.unavailable, "duration={duration} ms={ms}");
                assert!(!out.fca_confirmed, "duration={duration} ms={ms}");
            }
        }
    }

    #[test]
    fn paired_fca_warning_or_aeb_command_disqualifies_extended_limit() {
        for active in [
            "none", "takeover", "aeb_cmd", "vsm_warn", "fca_cmd", "vsm_dec",
        ] {
            let mut h = Harness::new();
            let mut sample = Sample {
                state: TrackState::Missing,
                fail: 3.0,
                status: 3.0,
                ..Sample::default()
            };
            match active {
                "takeover" => sample.takeover = 1.0,
                "aeb_cmd" => sample.aeb_cmd = 1.0,
                "vsm_warn" => sample.vsm_warn = 1.0,
                "fca_cmd" => sample.fca_cmd = 1.0,
                "vsm_dec" => sample.vsm_dec = 1.0,
                _ => {}
            }
            for ms in (0..=200).step_by(20) {
                let out = h.step(ms, sample);
                let expected = if active == "none" {
                    ms >= 200
                } else {
                    ms >= 100
                };
                assert_eq!(out.fca_confirmed, expected, "active={active} ms={ms}");
            }
        }
    }

    #[test]
    fn persistent_scc_loss_even_without_fca() {
        for (prior, limit) in [(TrackState::Empty, 200), (TrackState::Lead, 100)] {
            let mut h = Harness::new();
            h.step(
                0,
                Sample {
                    state: prior,
                    ..Sample::default()
                },
            );
            for ms in (20..240).step_by(20) {
                let out = h.step(
                    ms,
                    Sample {
                        state: TrackState::Missing,
                        ..Sample::default()
                    },
                );
                assert_eq!(out.unavailable, ms >= limit + 20, "limit={limit} ms={ms}");
            }
        }
    }

    #[test]
    fn rolling_limit_counts_only_scc11_invalid_intervals() {
        let mut h = Harness::new();
        for ms in (0..920).step_by(20) {
            let missing = ms < 60 || (300..360).contains(&ms) || (800..900).contains(&ms);
            let out = h.step(
                ms,
                Sample {
                    state: if missing {
                        TrackState::Missing
                    } else {
                        TrackState::Empty
                    },
                    ..Sample::default()
                },
            );
            assert_eq!(out.unavailable, ms >= 880, "ms={ms}");
        }
    }

    #[test]
    fn recovered_empty_interruptions_do_not_combine() {
        // Two all-ones bursts with a one-frame FCA tail and 560 ms of no target between them.
        let mut h = Harness::new();
        for ms in (0..1800).step_by(20) {
            let missing = (600..700).contains(&ms) || (1260..1380).contains(&ms);
            let fca_active = missing || matches!(ms, 700 | 1380);
            let out = h.step(
                ms,
                Sample {
                    state: if missing {
                        TrackState::Missing
                    } else {
                        TrackState::Empty
                    },
                    fail: if missing { 3.0 } else { 0.0 },
                    status: if fca_active { 3.0 } else { 2.0 },
                    ..Sample::default()
                },
            );
            assert!(!out.unavailable, "ms={ms}");
            assert!(!out.fca_confirmed, "ms={ms}");
            assert_eq!(out.fca_fault, fca_active, "ms={ms}");
        }
    }

    #[test]
    fn loss_history_requires_clean_no_target_evidence() {
        for case in [
            "lead",
            "short_gap",
            "counter",
            "unpaired",
            "scc_error",
            "startup",
            "stale",
            "warning",
            "fca",
            "aeb",
        ] {
            let mut h = Harness::new();
            let start = if case == "startup" { 600 } else { 0 };
            let second = if case == "short_gap" { 1000 } else { 1260 };
            let mut last = None;
            for ms in (start..second + 120).step_by(20) {
                let missing = (600..700).contains(&ms) || ms >= second;
                let state = if missing {
                    TrackState::Missing
                } else if case == "lead" && ms < 600 {
                    TrackState::Lead
                } else {
                    TrackState::Empty
                };
                let counter = if case == "counter" && ms == 900 {
                    Some(((ms / 20 - 1) % 16) as f64)
                } else {
                    None
                };
                last = Some(h.step(
                    ms,
                    Sample {
                        state,
                        fail: if missing && case != "unpaired" {
                            3.0
                        } else {
                            0.0
                        },
                        scc_error: if case == "scc_error" && ms == 900 {
                            1.0
                        } else {
                            0.0
                        },
                        scc11_age_ms: if case == "stale" && ms == 900 { 80 } else { 0 },
                        counter,
                        vsm_warn: if case == "warning" && ms == 660 {
                            1.0
                        } else {
                            0.0
                        },
                        aeb_error: if case == "aeb" && ms == 900 { 1.0 } else { 0.0 },
                        status: if case == "fca" && ms == 900 { 3.0 } else { 2.0 },
                        ..Sample::default()
                    },
                ));
            }
            assert!(last.unwrap().unavailable, "case={case}");
        }
    }

    #[test]
    fn track_loss_uses_last_fresh_lead_not_an_old_track() {
        for (empty_ms, limit) in [(20, 100), (380, 200)] {
            let mut h = Harness::new();
            h.step(0, Sample::default());
            let start = empty_ms + 20;
            for ms in (20..start).step_by(20) {
                h.step(
                    ms,
                    Sample {
                        state: TrackState::Empty,
                        ..Sample::default()
                    },
                );
            }
            for ms in (start..start + limit + 20).step_by(20) {
                let out = h.step(
                    ms,
                    Sample {
                        state: TrackState::Missing,
                        fail: 3.0,
                        ..Sample::default()
                    },
                );
                assert_eq!(
                    out.unavailable,
                    ms >= start + limit,
                    "empty_ms={empty_ms} limit={limit} ms={ms}"
                );
            }
        }
    }

    #[test]
    fn recovery_does_not_clear_confirmed_loss() {
        let mut h = Harness::new();
        for ms in (0..1400).step_by(20) {
            let missing = (600..820).contains(&ms);
            let out = h.step(
                ms,
                Sample {
                    state: if missing {
                        TrackState::Missing
                    } else {
                        TrackState::Empty
                    },
                    fail: if missing { 3.0 } else { 0.0 },
                    ..Sample::default()
                },
            );
            assert_eq!(out.unavailable, ms >= 800, "ms={ms}");
        }
    }

    #[test]
    fn rolling_window_expires_only_elapsed_part_of_old_loss() {
        let mut h = Harness::new();
        for ms in (0..1140).step_by(20) {
            let missing = ms < 120 || ms >= 940;
            let out = h.step(
                ms,
                Sample {
                    state: if missing {
                        TrackState::Missing
                    } else {
                        TrackState::Empty
                    },
                    ..Sample::default()
                },
            );
            assert!(!out.unavailable, "ms={ms}"); // at most 180 ms within any one second
        }
        assert!(
            h.step(
                1140,
                Sample {
                    state: TrackState::Missing,
                    ..Sample::default()
                },
            )
            .unavailable
        );
    }

    #[test]
    fn stale_scc11_and_stationary_camera_shutdown() {
        for (speed, camera_off, expected) in
            [(0.0, true, false), (10.0, true, true), (0.0, false, true)]
        {
            let mut h = Harness::new();
            h.step(
                0,
                Sample {
                    speed,
                    ..Sample::default()
                },
            );
            let out = h.step(
                120,
                Sample {
                    speed,
                    send_scc11: false,
                    send_other: !camera_off,
                    ..Sample::default()
                },
            );
            assert_eq!(out.unavailable, expected, "speed={speed} off={camera_off}");
        }
    }

    #[test]
    fn changed_track_and_clock_restart_clear_stale_evidence() {
        let mut h = Harness::new();
        let mut last = None;
        for ms in (0..1600).step_by(20) {
            last = Some(h.step(ms, Sample::default()));
        }
        assert!(last.unwrap().frozen);
        assert!(!h.step(0, Sample::default()).frozen);
        assert!(!h.step(20, Sample::default()).unavailable);
    }

    #[test]
    fn unchanged_moving_object_across_short_interruptions() {
        for gap in [false, true] {
            let mut h = Harness::new();
            for ms in (0..1800).step_by(20) {
                let state = if gap && (400..460).contains(&ms) {
                    TrackState::Missing
                } else {
                    TrackState::Lead
                };
                let out = h.step(
                    ms,
                    Sample {
                        state,
                        distance: 37.1,
                        relative: 0.3,
                        ..Sample::default()
                    },
                );
                assert_eq!(out.frozen, ms >= 1500, "gap={gap} ms={ms}");
                assert!(!out.scc_fault);
            }
            assert!(
                !h.step(
                    1800,
                    Sample {
                        distance: 37.2,
                        relative: 0.3,
                        ..Sample::default()
                    },
                )
                .frozen
            );
        }
    }

    #[test]
    fn no_freeze_on_stationary_or_changing_data_or_stale_reads() {
        for case in [
            "stopped",
            "same_speed",
            "changed",
            "empty",
            "counter",
            "duplicate",
            "long_gap",
        ] {
            let mut h = Harness::new();
            for ms in (0..2600).step_by(20) {
                let out = h.step(
                    if case == "duplicate" { 0 } else { ms },
                    Sample {
                        speed: if case == "stopped" { 0.0 } else { 15.0 },
                        relative: if case == "same_speed" { 0.0 } else { 1.0 },
                        lateral: if case == "changed" {
                            (ms / 500) as f64
                        } else {
                            0.0
                        },
                        state: if case == "empty"
                            || (case == "long_gap" && (800..1400).contains(&ms))
                        {
                            TrackState::Empty
                        } else {
                            TrackState::Lead
                        },
                        counter: (case == "counter").then_some(1.0),
                        ..Sample::default()
                    },
                );
                assert!(!out.frozen, "case={case} ms={ms}");
                if case == "counter" && ms >= 100 {
                    assert!(out.unavailable, "case={case} ms={ms}");
                }
            }
        }
    }
}
