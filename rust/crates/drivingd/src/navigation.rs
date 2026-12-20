//! Navigation inputs for internal K-model and external N16 models: carrot's
//! `map_client.MapInput` `navigation` half. Subscribed only while such a
//! graph is connected: navInstructionCarrot is invalid without a route and
//! must not join modeld's ordinary input checks.
use crate::Error;
use openpilot_cereal::{
    car_capnp::car_state,
    log_capnp::{self, event},
};
use openpilot_mapsd::{
    output::{self, DEMAND_PATH},
    unmapped_turn::{
        navigation_hint_command, CameraObservation, CarStateSnapshot, MissingBranchSnapshot,
        RoadEdge, TopicTiming, UnmappedTurn, UnmappedTurnInput,
    },
    vehicle_navi_route::Maneuver,
};
use openpilot_messaging::{
    runtime::SubMaster,
    state::{Options as SubscriberOptions, State, Topic},
};
use openpilot_modeld::navigation::{valhalla_type, MAX_NAVIGATION_DISTANCE_M, NAVIGATION_LEN};
use openpilot_params::Params;
use std::{path::Path, time::Duration};

/// `NavModelCommand`: 1 sends the next maneuver (the original input), 2 sends
/// camera-confirmed unmapped turns only (`UnmappedTurn` + `navMissingBranch`),
/// 3 sends the NOO input v0 (`crate::noo`, only for models trained on it),
/// otherwise the command half stays zero and only the map (mapsd) carries the route.
/// Replays of 117 held-out drives: N16 reads the 47 floats as noise (each
/// command moves the plan 1-3 deg, left and right alike), and nav turns at 4 s
/// went 3.92 -> 3.60 m with desire and 4.11 -> 3.81 m without once zeroed.
const COMMAND_PARAM: &str = "NavModelCommand";

#[derive(Default)]
pub struct NavigationInput {
    subscriber: Option<SubMaster>,
    k_model: bool,
    k_unmapped: Option<UnmappedHint>,
    demand_at: f64,
    params: Option<Params>,
    mode: i64,
    tracker: Tracker,
    unmapped: UnmappedTurn,
}

impl NavigationInput {
    pub fn new(k_model: bool) -> Self {
        Self {
            k_model,
            ..Self::default()
        }
    }

    /// Read the same subscription as N16, but only when the local policy
    /// actually has to answer a frame. This includes same-frame fallback.
    pub(crate) fn k_frame(&self) -> Option<KFrame> {
        if !self.k_model {
            return None;
        }
        let state = &self.subscriber.as_ref()?.state;
        k_frame(
            state,
            self.mode,
            self.k_unmapped,
            crate::clock::monotonic(),
            Path::new(output::PATH),
        )
        .ok()
        .flatten()
    }

    /// Use the same route snapshot that produced this frame's command.
    /// The warp may still cross the map deadline, so carry expiry into IPC preparation.
    pub fn noo_map(&self) -> Option<(u64, u64, Vec<u8>)> {
        let state = &self.subscriber.as_ref()?.state;
        let now = crate::clock::monotonic();
        let topic = state.topic("navInstructionCarrot").ok()?;
        instruction_age(topic, now)?;
        let map = route_image(state, now, Path::new(output::PATH)).ok()??;
        if self.mode == 2
            && self.k_unmapped.is_some_and(|hint| {
                hint.route_id != map.route_id
                    || hint.rendered_ns != map.rendered_ns
                    || !map.is_blank()
            })
        {
            return None;
        }
        let expires = map
            .rendered_ns
            .saturating_add(500_000_000)
            .min(topic.log_mono_time.saturating_add(2_000_000_000))
            .min(((topic.receive_time + 2.) * 1e9) as u64);
        Some((map.route_id, expires, map.image))
    }

    fn read_mode(&mut self) -> i64 {
        if self.params.is_none() {
            self.params = Params::for_runtime().ok();
        }
        self.params
            .as_ref()
            .and_then(|params| params.get(COMMAND_PARAM).ok().flatten())
            .and_then(|value| String::from_utf8_lossy(&value).trim().parse().ok())
            .filter(|mode| matches!(mode, 1 | 2 | 3))
            .unwrap_or(0)
    }

    /// The `NavModelCommand` last read (0 before the first navigation frame).
    pub fn mode(&self) -> i64 {
        self.mode
    }

    /// Feed the published `modelV2` event to `UnmappedTurn` when `NavModelCommand == 2`.
    pub fn observe_camera(&mut self, event: event::Reader<'_>) {
        if self.mode != 2 {
            return;
        }
        let Ok(event::Which::ModelV2(Ok(model))) = event.which() else {
            return;
        };
        let lane_change_off = model
            .get_meta()
            .ok()
            .and_then(|meta| meta.get_lane_change_state().ok())
            .is_some_and(|state| state == log_capnp::LaneChangeState::Off);
        let road_edges = model
            .get_road_edges()
            .ok()
            .map(|edges| {
                edges
                    .iter()
                    .map(|edge| RoadEdge {
                        x: edge
                            .get_x()
                            .ok()
                            .map(|xs| xs.iter().map(f64::from).collect())
                            .unwrap_or_default(),
                        y: edge
                            .get_y()
                            .ok()
                            .map(|ys| ys.iter().map(f64::from).collect())
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let road_edge_stds = model
            .get_road_edge_stds()
            .ok()
            .map(|stds| stds.iter().map(f64::from).collect())
            .unwrap_or_default();
        self.unmapped.observe(&CameraObservation {
            valid: event.get_valid(),
            timestamp_eof_ns: model.get_timestamp_eof(),
            lane_change_off,
            road_edges,
            road_edge_stds,
        });
    }
}

fn topic_timing(topic: &Topic) -> TopicTiming {
    TopicTiming {
        valid: topic.seen && topic.valid,
        log_mono_time_ns: topic.log_mono_time,
        recv_time: topic.receive_time,
    }
}

impl NavigationInput {
    /// Zeros unless `wanted` and a fresh (< 2 s) valid instruction exists;
    /// with `NavModelCommand` 2 runs `UnmappedTurn` against `navMissingBranch`;
    /// with `NavModelCommand` 3 the NOO vector `noo` gives it instead.
    pub fn update(
        &mut self,
        wanted: bool,
        noo_v8: bool,
        speed: f64,
        bus: Option<&State>,
        noo: impl FnOnce() -> [f32; NAVIGATION_LEN],
    ) -> Result<[f32; NAVIGATION_LEN], Error> {
        self.k_unmapped = None;
        if !wanted && !self.k_model {
            self.subscriber = None;
            self.tracker = Tracker::default();
            self.unmapped.reset();
            return Ok([0.; NAVIGATION_LEN]);
        }
        let now = crate::clock::monotonic();
        if now - self.demand_at >= 1. {
            self.demand_at = now;
            let _ = std::fs::write(DEMAND_PATH, b"1");
            self.mode = self.read_mode();
        }
        if self.mode != 2 {
            self.unmapped.reset();
        }
        if !matches!(self.mode, 1 | 2) && !self.k_model && !noo_v8 {
            self.subscriber = None;
            self.tracker = Tracker::default();
            return Ok(if self.mode == 3 {
                noo()
            } else {
                [0.; NAVIGATION_LEN]
            });
        }
        let subscriber = match &mut self.subscriber {
            Some(subscriber) => subscriber,
            None => self.subscriber.insert(SubMaster::for_runtime(
                &["navInstructionCarrot", "navRoute", "navMissingBranch"],
                SubscriberOptions::default(),
            )?),
        };
        subscriber.update(Duration::ZERO)?;
        if !matches!(self.mode, 1 | 2) || (!wanted && self.mode != 2) {
            self.tracker = Tracker::default();
            return Ok(if wanted && self.mode == 3 {
                noo()
            } else {
                [0.; NAVIGATION_LEN]
            });
        }
        if self.mode == 2 {
            self.tracker = Tracker::default();
            let now = crate::clock::monotonic();
            let hint = update_unmapped(
                &mut self.unmapped,
                bus,
                &subscriber.state,
                now,
                speed,
                Path::new(output::PATH),
            )?;
            if self.k_model || noo_v8 {
                self.k_unmapped = hint;
            }
            return Ok(if wanted {
                hint.map_or([0.; NAVIGATION_LEN], |hint| hint.linear)
            } else {
                [0.; NAVIGATION_LEN]
            });
        }
        let topic = subscriber.state.topic("navInstructionCarrot")?;
        let now = crate::clock::monotonic();
        let Some(age) = instruction_age(topic, now) else {
            self.tracker = Tracker::default();
            return Ok([0.; NAVIGATION_LEN]);
        };
        let event::Which::NavInstructionCarrot(instruction) = topic.event()?.which()? else {
            self.tracker = Tracker::default();
            return Ok([0.; NAVIGATION_LEN]);
        };
        let maneuvers = instruction?.get_all_maneuvers()?;

        let mut steps = Vec::with_capacity(maneuvers.len() as usize);
        for maneuver in maneuvers.iter() {
            let cmd = valhalla_type(
                maneuver.get_type()?.to_str().unwrap_or(""),
                maneuver.get_modifier()?.to_str().unwrap_or(""),
            );
            steps.push((cmd.unwrap_or(0), f64::from(maneuver.get_distance())));
        }
        let route = subscriber.state.topic("navRoute")?;
        let route = if route.seen && route.valid {
            match route.event()?.which()? {
                event::Which::NavRoute(r) => Some(r?.get_carrot_route_id()),
                _ => None,
            }
        } else {
            None
        };
        // The map only extends the arrival window. Avoid reading the image
        // on ordinary approach frames or for tight right turns.
        let crossing = steps.first().is_some_and(|&(cmd, raw)| {
            cmd > 6 && !matches!(cmd, 10 | 11) && (raw == 0. || raw < speed * age)
        });
        let mapped = crossing
            && route.is_some_and(|id| {
                id != 0
                    && output::read(Path::new(output::PATH)).is_some_and(|m| {
                        m.valid
                            && m.route_id == id
                            && (0. ..0.5).contains(&(now - m.rendered_ns as f64 * 1e-9))
                    })
            });
        Ok(self.tracker.update(route, now, speed, age, mapped, &steps))
    }
}

// Model input order is part of the compiled QCOM contract.
pub(crate) const K_PACKED: usize = 12 + output::MAP_BYTES + NAVIGATION_LEN;

pub(crate) struct KFrame {
    image: Option<Vec<u8>>,
    command: [f32; NAVIGATION_LEN],
}

impl KFrame {
    /// Clear absent or expired data on every frame. A fresh map replaces turn
    /// and keep-lane hints, but never suppresses the lane-change pulse.
    pub(crate) fn pack(frame: Option<&Self>, bytes: &mut [u8], desire: i32) -> i32 {
        let (map, nav) = bytes[12 * 4..].split_at_mut(output::MAP_BYTES * 4);
        let Some(frame) = frame else {
            map.fill(0);
            nav.fill(0);
            return desire;
        };
        for (dst, value) in nav.chunks_exact_mut(4).zip(frame.command) {
            dst.copy_from_slice(&value.to_ne_bytes());
        }
        let Some(image) = &frame.image else {
            map.fill(0);
            return desire;
        };
        for (dst, &pixel) in map.chunks_exact_mut(4).zip(image) {
            dst.copy_from_slice(&f32::from(pixel).to_ne_bytes());
        }
        if matches!(desire, 1 | 2 | 5 | 6) {
            0
        } else {
            desire
        }
    }
}

// JetLink can fail after a newer map has arrived. Keep the command bound
// to the exact blank map approved by navMissingBranch and UnmappedTurn.
#[derive(Clone, Copy)]
struct UnmappedHint {
    route_id: u64,
    rendered_ns: u64,
    linear: [f32; NAVIGATION_LEN],
}

impl UnmappedHint {
    fn k_command(self, map: &output::Map) -> [f32; NAVIGATION_LEN] {
        if map.route_id != self.route_id || map.rendered_ns != self.rendered_ns || !map.is_blank() {
            return [0.; NAVIGATION_LEN];
        }
        let mut command = self.linear;
        command[NAVIGATION_LEN - 1] = command[NAVIGATION_LEN - 1].ln_1p();
        command
    }
}

fn k_frame(
    nav: &State,
    mode: i64,
    unmapped: Option<UnmappedHint>,
    now: f64,
    path: &Path,
) -> Result<Option<KFrame>, Error> {
    let topic = nav.topic("navInstructionCarrot")?;
    if instruction_age(topic, now).is_none() {
        return Ok(None);
    }
    let event::Which::NavInstructionCarrot(instruction) = topic.event()?.which()? else {
        return Ok(None);
    };
    let instruction = instruction?;
    let command = if mode == 1 {
        openpilot_modeld::navigation::k_navigation(
            instruction.get_maneuver_type()?.to_str().unwrap_or(""),
            instruction.get_maneuver_modifier()?.to_str().unwrap_or(""),
            f64::from(instruction.get_maneuver_distance()),
        )
    } else {
        [0.; NAVIGATION_LEN]
    };
    let map = route_image(nav, now, path)?;
    let command = match (mode, unmapped, map.as_ref()) {
        (2, Some(hint), Some(map)) => hint.k_command(map),
        _ => command,
    };
    Ok(Some(KFrame {
        image: map.map(|m| m.image),
        command,
    }))
}

fn route_image(nav: &State, now: f64, path: &Path) -> Result<Option<output::Map>, Error> {
    let route = nav.topic("navRoute")?;
    let route_id = if route.seen && route.valid {
        match route.event()?.which()? {
            event::Which::NavRoute(r) => r?.get_carrot_route_id(),
            _ => 0,
        }
    } else {
        0
    };
    let map = (route_id != 0)
        .then(|| output::read(path))
        .flatten()
        .filter(|map| {
            map.valid
                && map.route_id == route_id
                && map.rendered_ns != 0
                && (0. ..0.5).contains(&(now - map.rendered_ns as f64 * 1e-9))
        });
    Ok(map)
}

fn update_unmapped(
    unmapped: &mut UnmappedTurn,
    bus: Option<&State>,
    nav: &State,
    now: f64,
    speed: f64,
    map_path: &Path,
) -> Result<Option<UnmappedHint>, Error> {
    let Some(bus) = bus else {
        unmapped.reset();
        return Ok(None);
    };
    let inst_topic = nav.topic("navInstructionCarrot")?;
    if !inst_topic.seen
        || !inst_topic.valid
        || !(0.0..2.0).contains(&(now - inst_topic.receive_time))
    {
        unmapped.reset();
        return Ok(None);
    }
    let event::Which::NavInstructionCarrot(instruction) = inst_topic.event()?.which()? else {
        unmapped.reset();
        return Ok(None);
    };
    let maneuvers = instruction?.get_all_maneuvers()?;
    let first_maneuver = if maneuvers.is_empty() {
        None
    } else {
        let first = maneuvers.get(0);
        Some(Maneuver {
            maneuver_type: first.get_type()?.to_str().unwrap_or("").to_owned(),
            modifier: first.get_modifier()?.to_str().unwrap_or("").to_owned(),
            distance: f64::from(first.get_distance()),
        })
    };

    let route_topic = nav.topic("navRoute")?;
    let (route_id, route_coords_len) = if route_topic.seen {
        match route_topic.event()?.which()? {
            event::Which::NavRoute(route) => {
                let route = route?;
                (
                    if route_topic.valid {
                        route.get_carrot_route_id()
                    } else {
                        0
                    },
                    route.get_coordinates()?.len() as usize,
                )
            }
            _ => (0, 0),
        }
    } else {
        (0, 0)
    };

    let branch_topic = nav.topic("navMissingBranch")?;
    let missing_branch = if branch_topic.seen && branch_topic.valid {
        match branch_topic.event()?.which()? {
            event::Which::NavMissingBranch(branch) => {
                let branch = branch?;
                MissingBranchSnapshot {
                    valid: true,
                    route_id: branch.get_route_id(),
                    map_mono_time_ns: branch.get_map_mono_time(),
                    turn_info: branch.get_turn_info(),
                }
            }
            _ => MissingBranchSnapshot::default(),
        }
    } else {
        MissingBranchSnapshot::default()
    };

    let car_topic = bus.topic("carState")?;
    let car_snapshot = if car_topic.seen {
        match car_topic.event()?.which()? {
            event::Which::CarState(cs) => {
                let cs = cs?;
                CarStateSnapshot {
                    can_valid: cs.get_can_valid(),
                    gear_drive: cs.get_gear_shifter() == Ok(car_state::GearShifter::Drive),
                    v_ego: f64::from(cs.get_v_ego()),
                    yaw_rate: f64::from(cs.get_yaw_rate()),
                    steering_pressed: cs.get_steering_pressed(),
                    left_blinker: cs.get_left_blinker(),
                    right_blinker: cs.get_right_blinker(),
                    left_blindspot: cs.get_left_blindspot(),
                    right_blindspot: cs.get_right_blindspot(),
                    vehicle_navi_turn_source: cs.get_vehicle_navi_turn_source(),
                    vehicle_navi_turn_display_type: cs.get_vehicle_navi_turn_display_type(),
                    vehicle_navi_turn_info: cs.get_vehicle_navi_turn_info(),
                    vehicle_navi_turn_distance: f64::from(cs.get_vehicle_navi_turn_distance()),
                    vehicle_navi_turn_distance_unconfirmed: cs
                        .get_vehicle_navi_turn_distance_unconfirmed(),
                    vehicle_navi_curve_route_state: cs.get_vehicle_navi_curve_route_state(),
                    vehicle_navi_controlled_access_road: cs
                        .get_vehicle_navi_controlled_access_road(),
                    vehicle_navi_right_branch_confirmed: cs
                        .get_vehicle_navi_right_branch_confirmed(),
                    vehicle_navi_stock_tbt_mono_time_ns: cs.get_vehicle_navi_stock_tbt_mono_time(),
                }
            }
            _ => CarStateSnapshot::default(),
        }
    } else {
        CarStateSnapshot::default()
    };

    let cm_topic = bus.topic("carrotMan")?;
    let (vehicle_navi_available, external_route_active) = if cm_topic.seen {
        match cm_topic.event()?.which()? {
            event::Which::CarrotMan(cm) => {
                let cm = cm?;
                (
                    cm.get_vehicle_navi_available(),
                    cm.get_external_route_active(),
                )
            }
            _ => (false, false),
        }
    } else {
        (false, false)
    };

    let (map_ns, blank) = match output::read(map_path) {
        Some(map) => {
            let nav_map_valid = map.valid
                && route_topic.seen
                && route_topic.valid
                && route_id != 0
                && map.route_id == route_id
                && (0.0..0.5).contains(&(now - map.rendered_ns as f64 * 1e-9));
            (map.rendered_ns, nav_map_valid && map.is_blank())
        }
        None => (0, false),
    };

    let input = UnmappedTurnInput {
        nav_instruction_timing: topic_timing(inst_topic),
        car_state_timing: topic_timing(car_topic),
        carrot_man_timing: topic_timing(cm_topic),
        nav_route_timing: topic_timing(route_topic),
        nav_route_coordinates_len: route_coords_len,
        vehicle_navi_available,
        external_route_active,
        car_state: &car_snapshot,
        first_maneuver: first_maneuver.as_ref(),
        missing_branch: &missing_branch,
    };

    if unmapped.update(&input, now, route_id, map_ns, blank) {
        if let Some(step) = first_maneuver.as_ref() {
            if let Some((cmd, ratio)) = navigation_hint_command(
                &step.modifier,
                step.distance,
                speed,
                now - inst_topic.receive_time,
            ) {
                let mut out = [0.; NAVIGATION_LEN];
                out[cmd] = 1.;
                out[NAVIGATION_LEN - 1] = ratio;
                return Ok(Some(UnmappedHint {
                    route_id,
                    rendered_ns: map_ns,
                    linear: out,
                }));
            }
        }
    }
    Ok(None)
}

#[derive(Default)]
struct Arrival {
    command: usize,
    start: f64,
    moving: f64,
    distance: f64,
}

/// Mirror NavigationInputTracker. Only an approach on the same route may
/// justify repeating a zero-distance command. Distance arithmetic stays f64
/// up to the final model input, including the 0 m and 3000 m boundaries.
#[derive(Default)]
pub struct Tracker {
    route: Option<u64>,
    last: Option<f64>,
    approach: Option<(usize, f64)>,
    arrival: Option<Arrival>,
}

fn vector(command: usize, distance: f64) -> [f32; NAVIGATION_LEN] {
    let mut out = [0.; NAVIGATION_LEN];
    out[command] = 1.;
    out[NAVIGATION_LEN - 1] = (distance / 100.) as f32;
    out
}

impl Tracker {
    pub fn update(
        &mut self,
        route: Option<u64>,
        now: f64,
        speed: f64,
        age: f64,
        mapped: bool,
        steps: &[(usize, f64)],
    ) -> [f32; NAVIGATION_LEN] {
        if self.route != route || self.last.is_some_and(|t| !(0. ..2.).contains(&(now - t))) {
            *self = Self::default();
        }
        self.route = route;
        let dt = now - self.last.replace(now).unwrap_or(now);
        let speed = if speed.is_finite() { speed.max(0.) } else { 0. };
        let traveled = speed * age;
        let limit = f64::from(MAX_NAVIGATION_DISTANCE_M);
        let upcoming = || {
            steps.iter().skip(1).find_map(|&(cmd, raw)| {
                let d = raw - traveled;
                (raw > 0. && (7..NAVIGATION_LEN - 1).contains(&cmd) && (0. ..=limit).contains(&d))
                    .then(|| vector(cmd, d))
            })
        };
        let fallback = || upcoming().unwrap_or([0.; NAVIGATION_LEN]);
        let Some(&(cmd, raw)) = steps.first().filter(|&&(c, d)| {
            (7..NAVIGATION_LEN - 1).contains(&c) && (0. ..=limit + traveled).contains(&d)
        }) else {
            *self = Self::default();
            return fallback();
        };
        let same_arrival = self.arrival.as_ref().is_some_and(|a| a.command == cmd);
        if !same_arrival && self.approach.map(|p| p.0) != Some(cmd) {
            self.approach = None;
            self.arrival = None;
        }
        if raw > 0. && raw >= traveled {
            self.approach = (raw <= 60.).then_some((cmd, now));
            if raw > 2. {
                self.arrival = None;
            }
            return vector(cmd, raw - traveled);
        }
        let city = matches!(cmd, 10 | 11 | 14 | 15);
        if !city {
            if let Some(next) = upcoming() {
                self.arrival = None;
                return next;
            }
        }
        let approached = self
            .approach
            .is_some_and(|(c, t)| c == cmd && (same_arrival || (0. ..=5.).contains(&(now - t))));
        if !(approached || (raw > 0. && raw <= 60.)) {
            self.arrival = None;
            return fallback();
        }
        if !same_arrival {
            self.arrival = Some(Arrival {
                command: cmd,
                start: now,
                moving: 0.,
                distance: (traveled - raw).max(0.),
            });
        }
        let Some(a) = self.arrival.as_mut() else {
            return fallback();
        };
        if speed >= 0.5 {
            a.moving += dt;
            if same_arrival {
                a.distance += speed * dt;
            }
        }
        let (meters, seconds) = if mapped && !matches!(cmd, 10 | 11) {
            (35., 6.)
        } else {
            (20., 4.)
        };
        if !(city && speed > 60. / 3.6)
            && a.distance <= meters
            && a.moving <= seconds
            && (0. ..=60.).contains(&(now - a.start))
        {
            return vector(cmd, 0.);
        }
        fallback()
    }
}

fn instruction_age(topic: &openpilot_messaging::state::Topic, now: f64) -> Option<f64> {
    if !topic.seen || !topic.valid {
        return None;
    }
    crate::bus::publication_age(topic, now).filter(|age| (0. ..2.).contains(age))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn k_map_and_command_expire_independently_and_do_not_leak_on_fallback() {
        use openpilot_messaging::state::Options;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("map");
        let mut state =
            State::new(&["navInstructionCarrot", "navRoute"], Options::default()).unwrap();
        let mut msg = capnp::message::Builder::new_default();
        let mut ev = msg.init_root::<event::Builder<'_>>();
        ev.set_valid(true);
        ev.set_log_mono_time(10_000_000_000);
        let mut inst = ev.init_nav_instruction_carrot();
        inst.set_maneuver_type("arrive");
        inst.set_maneuver_modifier("left");
        inst.set_maneuver_distance(100.);
        let mut route = capnp::message::Builder::new_default();
        let mut ev = route.init_root::<event::Builder<'_>>();
        ev.set_valid(true);
        ev.set_log_mono_time(10_000_000_000);
        ev.init_nav_route().set_carrot_route_id(123);
        state
            .update(
                10.,
                &[
                    capnp::serialize::write_message_to_words(&msg),
                    capnp::serialize::write_message_to_words(&route),
                ],
            )
            .unwrap();
        let write_map = |id| {
            output::write(
                &path,
                &output::Map {
                    route_id: id,
                    rendered_ns: 10_000_000_000,
                    valid: true,
                    image: vec![255; output::MAP_BYTES],
                },
            )
            .unwrap()
        };
        let read = |mode, now| k_frame(&state, mode, None, now, &path).unwrap();
        write_map(124);
        assert!(read(1, 10.1).unwrap().image.is_none());
        write_map(123);
        let mut bytes = vec![0; K_PACKED * 4];
        let float = |bytes: &[u8], index: usize| {
            f32::from_ne_bytes(bytes[index * 4..][..4].try_into().unwrap())
        };
        for mode in [0, 2, 3] {
            let frame = read(mode, 10.1).unwrap();
            assert!(frame.image.is_some());
            assert_eq!(frame.command, [0.; NAVIGATION_LEN]);
        }
        let frame = read(1, 10.1).unwrap();
        for desire in [1, 2, 5, 6] {
            assert_eq!(KFrame::pack(Some(&frame), &mut bytes, desire), 0);
        }
        for desire in [3, 4] {
            assert_eq!(KFrame::pack(Some(&frame), &mut bytes, desire), desire);
        }
        assert_eq!(float(&bytes, 12), 255.);
        assert_eq!(float(&bytes, 12 + output::MAP_BYTES + 6), 1.);
        assert_eq!(float(&bytes, K_PACKED - 1), std::f32::consts::LN_2);
        assert_eq!(KFrame::pack(read(1, 10.5).as_ref(), &mut bytes, 1), 1);
        assert_eq!(float(&bytes, 12), 0.);
        assert_eq!(float(&bytes, K_PACKED - 1), std::f32::consts::LN_2);
        assert_eq!(KFrame::pack(read(1, 12.).as_ref(), &mut bytes, 2), 2);
        assert!(bytes.iter().all(|&v| v == 0));
    }

    #[test]
    fn instruction_age_rejects_queued_future_or_unstamped_messages() {
        use openpilot_messaging::state::{Options, State};

        let make_inst = |log_mono_time: u64| {
            let mut msg = capnp::message::Builder::new_default();
            let mut ev = msg.init_root::<event::Builder<'_>>();
            ev.set_valid(true);
            ev.set_log_mono_time(log_mono_time);
            let _ = ev.init_nav_instruction_carrot();
            capnp::serialize::write_message_to_words(&msg)
        };

        let mut state = State::new(&["navInstructionCarrot"], Options::default()).unwrap();
        state.update(11.5, &[make_inst(10_000_000_000)]).unwrap();
        // Normal fresh message (published 1.6s ago, received 0.1s ago).
        let age = instruction_age(state.topic("navInstructionCarrot").unwrap(), 11.6).unwrap();
        assert!((age - 1.6).abs() < 1e-9);
        // Queued message (published 2.1s ago, even though received 0.1s ago) is rejected.
        state.update(12.0, &[make_inst(10_000_000_000)]).unwrap();
        assert!(instruction_age(state.topic("navInstructionCarrot").unwrap(), 12.1).is_none());
        // Future published timestamp or missing timestamp is rejected.
        state.update(12.05, &[make_inst(13_000_000_000)]).unwrap();
        assert!(instruction_age(state.topic("navInstructionCarrot").unwrap(), 12.1).is_none());
        state.update(12.08, &[make_inst(0)]).unwrap();
        assert!(instruction_age(state.topic("navInstructionCarrot").unwrap(), 12.1).is_none());
    }

    #[test]
    fn switching_to_noo_drops_the_previous_arrival() {
        let mut input = NavigationInput {
            demand_at: crate::clock::monotonic(),
            mode: 3,
            ..Default::default()
        };
        input
            .tracker
            .update(Some(1), 0., 3., 0., false, &[(15, 1.)]);
        let sent = input
            .update(true, false, 3., None, || [0.5; NAVIGATION_LEN])
            .unwrap();
        assert_eq!(sent, [0.5; NAVIGATION_LEN]);
        assert_eq!(
            input
                .tracker
                .update(Some(1), 0.1, 3., 0., false, &[(15, 0.)])[15],
            0.
        );
    }

    #[test]
    fn only_a_recent_approach_on_this_route_can_hold_zero() {
        let mut t = Tracker::default();
        let mut turn = |r, now, d| t.update(Some(r), now, 3., 0., false, &[(15, d)])[15];
        assert_eq!(turn(1, 0., 0.), 0.);
        assert_eq!(turn(1, 0.1, 1.), 1.);
        assert_eq!(turn(1, 0.2, 0.), 1.);
        assert_eq!(turn(2, 0.3, 0.), 0.);
        assert_eq!(turn(2, 0.4, 1.), 1.);
        assert_eq!(turn(2, 2.5, 0.), 0.);
    }

    #[test]
    fn a_map_can_extend_left_turns_but_not_tight_right_turns() {
        for (cmd, mapped, held) in [(15, true, 1.), (15, false, 0.), (10, true, 0.)] {
            let mut t = Tracker::default();
            t.update(Some(1), 0., 5., 0., mapped, &[(cmd, 2.)]);
            for i in 1..=5 {
                let nav = t.update(
                    Some(1),
                    f64::from(i),
                    5.,
                    0.,
                    mapped,
                    &[(cmd, 0.), (22, 100.)],
                );
                if i == 5 {
                    assert_eq!(nav[cmd], held);
                    assert_eq!(nav[22], 1. - held);
                }
            }
        }
    }

    #[test]
    fn nav_model_command_mode2_emits_unmapped_turn_only_on_blank_map_with_missing_branch() {
        use openpilot_messaging::state::{Options, State};

        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "nav-mode").unwrap();
        params.put(COMMAND_PARAM, b"2").unwrap();
        let mut input = NavigationInput {
            params: Some(params),
            ..Default::default()
        };
        assert_eq!(input.read_mode(), 2);
        input.mode = 2;

        let map_path = dir.path().join("carrot-nav-map");
        let map_ns = 10_000_000_000_u64;
        output::write(
            &map_path,
            &output::Map {
                route_id: 123,
                rendered_ns: map_ns,
                valid: true,
                image: vec![0; output::MAP_BYTES],
            },
        )
        .unwrap();

        let mut bus = State::new(&["carState", "carrotMan"], Options::default()).unwrap();
        let mut nav = State::new(
            &["navInstructionCarrot", "navRoute", "navMissingBranch"],
            Options::default(),
        )
        .unwrap();

        let publish = |bus: &mut State, nav: &mut State, now: f64, dist: f64| {
            let stamp_ns = ((now - 0.01) * 1e9) as u64;
            let recv = now - 0.01;
            let mut cs_msg = capnp::message::Builder::new_default();
            {
                let mut ev = cs_msg.init_root::<event::Builder<'_>>();
                ev.set_valid(true);
                ev.set_log_mono_time(stamp_ns);
                let mut cs = ev.init_car_state();
                cs.set_can_valid(true);
                cs.set_gear_shifter(car_state::GearShifter::Drive);
                cs.set_v_ego(4.0);
                cs.set_yaw_rate(0.0);
                cs.set_right_blinker(true);
                cs.set_vehicle_navi_turn_source(1);
                cs.set_vehicle_navi_turn_display_type(0x43);
                cs.set_vehicle_navi_turn_info(2);
                cs.set_vehicle_navi_curve_route_state(1);
                cs.set_vehicle_navi_turn_distance(dist as f32);
                cs.set_vehicle_navi_stock_tbt_mono_time(((now - 0.1) * 1e9) as u64);
            }
            let mut cm_msg = capnp::message::Builder::new_default();
            {
                let mut ev = cm_msg.init_root::<event::Builder<'_>>();
                ev.set_valid(true);
                ev.set_log_mono_time(stamp_ns);
                let mut cm = ev.init_carrot_man();
                cm.set_vehicle_navi_available(true);
                cm.set_external_route_active(false);
            }
            bus.update(
                recv,
                &[
                    capnp::serialize::write_message_to_words(&cs_msg),
                    capnp::serialize::write_message_to_words(&cm_msg),
                ],
            )
            .unwrap();

            let mut inst_msg = capnp::message::Builder::new_default();
            {
                let mut ev = inst_msg.init_root::<event::Builder<'_>>();
                ev.set_valid(true);
                ev.set_log_mono_time(stamp_ns);
                let inst = ev.init_nav_instruction_carrot();
                let mut ms = inst.init_all_maneuvers(1);
                let mut m0 = ms.reborrow().get(0);
                m0.set_type("turn");
                m0.set_modifier("right");
                m0.set_distance(dist as f32);
            }
            let mut route_msg = capnp::message::Builder::new_default();
            {
                let mut ev = route_msg.init_root::<event::Builder<'_>>();
                ev.set_valid(true);
                ev.set_log_mono_time(stamp_ns);
                let mut route = ev.init_nav_route();
                route.set_carrot_route_id(123);
            }
            let mut branch_msg = capnp::message::Builder::new_default();
            {
                let mut ev = branch_msg.init_root::<event::Builder<'_>>();
                ev.set_valid(true);
                ev.set_log_mono_time(stamp_ns);
                let mut branch = ev.init_nav_missing_branch();
                branch.set_route_id(123);
                branch.set_map_mono_time(map_ns);
                branch.set_turn_info(2);
            }
            nav.update(
                recv,
                &[
                    capnp::serialize::write_message_to_words(&inst_msg),
                    capnp::serialize::write_message_to_words(&route_msg),
                    capnp::serialize::write_message_to_words(&branch_msg),
                ],
            )
            .unwrap();
        };

        let make_camera = |now: f64| {
            let mut msg = capnp::message::Builder::new_default();
            {
                let mut ev = msg.init_root::<event::Builder<'_>>();
                ev.set_valid(true);
                let mut m = ev.init_model_v2();
                m.set_timestamp_eof(((now - 0.04) * 1e9) as u64);
                m.reborrow()
                    .init_meta()
                    .set_lane_change_state(log_capnp::LaneChangeState::Off);
                m.reborrow()
                    .set_road_edge_stds(&[0.4_f32, 0.4_f32][..])
                    .unwrap();
                let mut edges = m.init_road_edges(2);
                let xs: Vec<f32> = (0..33).map(|k| k as f32).collect();
                for (idx, offset) in [(0_u32, -3.0_f32), (1_u32, 3.0_f32)] {
                    let ys: Vec<f32> = (0..33)
                        .map(|k| offset + 0.025 * (k as f32).powi(2))
                        .collect();
                    let mut edge = edges.reborrow().get(idx);
                    edge.set_x(&xs[..]).unwrap();
                    edge.set_y(&ys[..]).unwrap();
                }
            }
            msg
        };

        for step in 0..101 {
            let now = 4.99 + step as f64 * 0.05;
            let dist = 30.0 - step as f64 * 0.2;
            publish(&mut bus, &mut nav, now, dist);
            let out = update_unmapped(&mut input.unmapped, Some(&bus), &nav, now, 4.0, &map_path)
                .unwrap();
            assert!(out.is_none(), "step={step}");
            let cam = make_camera(now);
            input.observe_camera(cam.get_root_as_reader().unwrap());
        }

        // At 9.8 m with blank map + matching navMissingBranch, right-turn command fires once.
        publish(&mut bus, &mut nav, 10.05, 9.8);
        let hint = update_unmapped(&mut input.unmapped, Some(&bus), &nav, 10.05, 4.0, &map_path)
            .unwrap()
            .unwrap();
        let out = hint.linear;
        assert_eq!(out[10], 1.0);
        assert!((out[NAVIGATION_LEN - 1] - 0.0976).abs() < 1e-4);

        let k = k_frame(&nav, 2, Some(hint), 10.05, &map_path)
            .unwrap()
            .unwrap();
        assert_eq!(k.command[10], 1.);
        assert!((k.command[46] - 0.0976_f32.ln_1p()).abs() < 1e-4);
        assert!((out[46] - 0.0976).abs() < 1e-4);

        // JetLink failed after the command was approved. Even a fresh, blank
        // replacement on the same route must not inherit that command.
        output::write(
            &map_path,
            &output::Map {
                route_id: 123,
                rendered_ns: map_ns + 60_000_000,
                valid: true,
                image: vec![0; output::MAP_BYTES],
            },
        )
        .unwrap();
        let replaced = k_frame(&nav, 2, Some(hint), 10.07, &map_path)
            .unwrap()
            .unwrap();
        assert!(replaced.image.is_some());
        assert_eq!(replaced.command, [0.; NAVIGATION_LEN]);

        // Non-blank rendered map must fail closed immediately.
        output::write(
            &map_path,
            &output::Map {
                route_id: 123,
                rendered_ns: map_ns,
                valid: true,
                image: vec![1; output::MAP_BYTES],
            },
        )
        .unwrap();
        let cam = make_camera(10.05);
        input.observe_camera(cam.get_root_as_reader().unwrap());
        publish(&mut bus, &mut nav, 10.10, 9.6);
        let blocked =
            update_unmapped(&mut input.unmapped, Some(&bus), &nav, 10.10, 4.0, &map_path).unwrap();
        assert!(blocked.is_none());
        assert_eq!(
            k_frame(&nav, 2, Some(hint), 10.10, &map_path)
                .unwrap()
                .unwrap()
                .command,
            [0.; NAVIGATION_LEN]
        );
    }
}
