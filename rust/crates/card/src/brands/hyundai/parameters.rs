use super::{
    bus::Fingerprints,
    detection::{detect, DetectionInput},
    flags, Error,
};
use crate::{
    firmware::Firmware,
    vehicle_params::{self, FinishOptions, TorqueOptions},
};
use capnp::message::{Builder, HeapAllocator};
use num_traits::ToPrimitive;
use openpilot_cereal::car_capnp::car_params::{self, SafetyModel, SteerControlType};
use openpilot_params::Params;

#[derive(Clone, Copy)]
pub struct ParamsInput<'a> {
    pub candidate: &'a str,
    pub fingerprints: &'a Fingerprints,
    pub firmware: &'a [Firmware],
    pub alpha_long: bool,
    pub is_release: bool,
    pub settings: &'a Params,
}

pub fn setting_int(settings: &Params, key: &str) -> Result<i32, Error> {
    match settings.get(key)? {
        Some(bytes) if !bytes.is_empty() => {
            let start = bytes
                .iter()
                .position(|byte| !byte.is_ascii_whitespace())
                .unwrap_or(bytes.len());
            let raw = bytes.get(start..).ok_or(Error::Numeric)?;
            let sign = usize::from(raw.first().is_some_and(|byte| matches!(byte, b'+' | b'-')));
            let digits = raw
                .iter()
                .skip(sign)
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            // Not a number (or out of range) reads as 0 like a missing value;
            // see settings_float::read for why this must not fail card.
            Ok(
                std::str::from_utf8(raw.get(..sign + digits).unwrap_or_default())
                    .ok()
                    .and_then(|text| text.parse().ok())
                    .unwrap_or(0),
            )
        }
        Some(_) | None => Ok(0),
    }
}

pub fn parameters(input: ParamsInput<'_>) -> Result<Builder<HeapAllocator>, Error> {
    let mut message = vehicle_params::baseline(input.candidate)?;
    let platform = vehicle_params::platform(input.candidate)?;
    let mut cp = message.get_root::<car_params::Builder<'_>>()?;
    let mut detection = detect(DetectionInput {
        candidate: input.candidate,
        fingerprints: input.fingerprints,
        flags: cp.reborrow_as_reader().get_flags(),
        has_radar_dbc: platform.dbc_radar.is_some(),
        camera_scc: setting_int(input.settings, "HyundaiCameraSCC")?,
        hda2: setting_int(input.settings, "CanfdHDA2")?,
        radar_tracks: setting_int(input.settings, "EnableRadarTracks")?,
        alpha_long: input.alpha_long,
    });
    if detection.safety_model == SafetyModel::HyundaiCanfd
        && detection.safety_param & flags::safety::CANFD_EV4_ALT2 != 0
        && input.settings.get_bool("AlwaysLateral")?
    {
        detection.safety_param |= flags::safety::CANFD_EV4_ALWAYS_LATERAL;
    }
    if detection.flags & flags::CANFD != 0
        && detection.flags & flags::CAMERA_SCC != 0
        && input.settings.get_bool("HyundaiCanfdClusterDirectTx")?
    {
        detection.flags |= flags::CLUSTER_DIRECT_TX;
        detection.safety_param |= flags::safety::CLUSTER_DIRECT_TX;
    }
    // carrot interface.py (6af3073e3): select the Kick by the observed
    // protocol and harness, never the model name. Runtime CRC/counter/driver
    // checks still precede each new Kick request.
    let ecan_size = |address| super::bus::size(input.fingerprints, detection.bus.ecan, address);
    let kick_setting = input.settings.get_bool("CanfdBlinkerKick")?;
    // CanfdBlinkerKickNoLever (opt-in, Tucson HDA1 11-26): the same stock
    // SPAS contract but no 0x3C1 lever message on ECAN. Never when a lever
    // message exists: then the verified-lever Kick above applies.
    let kick_no_lever = detection.flags & flags::CANFD != 0
        && super::spas::kick_no_lever_with(
            ecan_size,
            detection.bus.ecan,
            detection.flags & flags::CAMERA_SCC != 0,
        )
        && kick_setting
        && input.settings.get_bool("CanfdBlinkerKickNoLever")?;
    // CanfdBlinkerKickNoStock (opt-in, Niro HEV 2nd gen 12-01): no stock
    // SPAS sender on ECAN at all; sent directly with a zero tail, lever not
    // used (isolated like the no-lever Kick).
    let kick_no_stock = detection.flags & flags::CANFD != 0
        && super::spas::kick_no_stock_with(
            ecan_size,
            detection.bus.ecan,
            detection.flags & flags::CAMERA_SCC != 0,
        )
        && kick_setting
        && input.settings.get_bool("CanfdBlinkerKickNoStock")?;
    let kick = detection.flags & flags::CANFD != 0
        && ((super::spas::kick_compatible_with(
            ecan_size,
            detection.bus.ecan,
            detection.flags & flags::CAMERA_SCC != 0,
        ) && kick_setting)
            || kick_no_lever
            || kick_no_stock);
    if kick_no_lever || kick_no_stock {
        detection.ext_flags |= flags::ext::KICK_NO_LEVER;
    } else if kick && super::spas::stalk_address(ecan_size) == Some(super::spas::ALT_STALK) {
        detection.ext_flags |= flags::ext::CANFD_ALT_BLINKER_STALKS;
    }
    if kick_no_stock {
        detection.ext_flags |= flags::ext::KICK_NO_STOCK;
    }
    if detection.flags & flags::CANFD != 0
        && detection.flags & flags::CAMERA_SCC != 0
        && super::bus::size(input.fingerprints, detection.bus.cam, 0x1ea) == Some(32)
    {
        detection.ext_flags |= flags::ext::CANFD_INDICATOR_HOLD;
    }
    // The host SPAS path (CanfdBlinkerControl -> CANFD_SPAS_BLINKERS / 4096) is retired
    // and never enabled. An explicit CanfdBlinkerKick selection clears a leftover value.
    if detection.flags & flags::CANFD != 0
        && kick_setting
        && input.settings.get_bool("CanfdBlinkerControl")?
    {
        input.settings.put_bool("CanfdBlinkerControl", false)?;
    }
    if kick {
        // panda admits the Kick ids only with this flag; CANFD_BLINKER_KICK is 0
        // on this branch so aprk_blinkers owns CAN-FD blinker output.
        detection.safety_param |= flags::safety::CANFD_BLINKER_KICK;
    }
    cp.set_brand("hyundai");
    cp.set_flags(detection.flags);
    // Use the same EV4 safety configuration and fingerprint. finish() adds
    // payload and derives stiffness and inertia from the selected geometry.
    if input.candidate == "KIA_EV4"
        && input.settings.get("CarSelected3")?.as_deref() == Some(b"Kia EV4 GT 2026".as_slice())
    {
        cp.set_mass(1990.);
        cp.set_wheelbase(2.82);
        detection.ext_flags |= flags::ext::EV4_GT;
    }
    cp.set_ext_flags(detection.ext_flags);
    cp.set_alpha_longitudinal_available(true);
    cp.set_enable_bsm(detection.bsm);
    let extra_safety = detection.flags & flags::CANFD != 0 && detection.bus.ecan >= 4;
    let mut configs = cp
        .reborrow()
        .init_safety_configs(if extra_safety { 2 } else { 1 });
    if extra_safety {
        configs
            .reborrow()
            .get(0)
            .set_safety_model(SafetyModel::NoOutput);
    }
    let mut safety = configs.get(u32::from(extra_safety));
    safety.set_safety_model(detection.safety_model);
    safety.set_safety_param(detection.safety_param);
    let center = (f64::from(cp.reborrow_as_reader().get_wheelbase()) * 0.4)
        .to_f32()
        .ok_or(Error::Numeric)?;
    cp.set_center_to_front(center);
    cp.set_steer_actuator_delay(if input.candidate == "KIA_OPTIMA_G4_FL" {
        0.2
    } else {
        0.1
    });
    cp.set_steer_limit_timer(0.4);
    if detection.flags & flags::ANGLE_CONTROL != 0 {
        cp.set_steer_control_type(SteerControlType::Angle);
    } else {
        vehicle_params::configure_torque(
            input.candidate,
            cp.reborrow().get_lateral_tuning(),
            TorqueOptions {
                deadzone_deg: 0.,
                use_steering_angle: true,
            },
        )?;
    }
    cp.set_radar_unavailable(detection.radar_unavailable);
    cp.set_openpilot_longitudinal_control(detection.longitudinal);
    cp.set_radar_time_step(0.05);
    cp.set_pcm_cruise(!detection.longitudinal);
    cp.set_starting_state(false);
    cp.set_v_ego_starting(0.1);
    cp.set_start_accel(1.);
    cp.set_longitudinal_actuator_delay(0.5);
    let mut tuning = cp.reborrow().get_longitudinal_tuning()?;
    tuning.reborrow().init_kp_b_p(1).set(0, 0.);
    tuning.reborrow().init_kp_v(1).set(0, 1.);
    tuning.set_kf(1.);
    // carrot interface.py: only an explicitly enabled, ACC-less classic-CAN
    // adapter with the 0x201 sensor uses the Comma Pedal protocol.
    if let Some(profile) = super::pedal::profile(input.candidate) {
        let fp = input.fingerprints;
        let has = |bus: u8, address: u32| super::bus::size(fp, bus, address).is_some();
        if detection.flags & flags::CC_ONLY_CAR != 0
            && input.settings.get_bool("CommaPedalEnabled")?
            && detection.flags & (flags::CANFD | flags::LEGACY | flags::CAMERA_SCC) == 0
            && super::bus::size(fp, super::pedal::BUS, super::pedal::SENSOR_ADDR) == Some(6)
            && ![0, 2]
                .iter()
                .any(|bus| has(*bus, 0x420) || has(*bus, 0x421))
        {
            detection.flags |= flags::PEDAL_INTERCEPTOR;
            cp.set_flags(detection.flags);
            cp.set_enable_gas_interceptor_d_e_p_r_e_c_a_t_e_d(true);
            cp.set_alpha_longitudinal_available(true);
            cp.set_openpilot_longitudinal_control(true);
            cp.set_pcm_cruise(false);
            cp.set_radar_unavailable(true);
            cp.set_auto_resume_sng(false);
            cp.set_min_enable_speed(profile.min_enable_speed);
            let mut configs = cp.reborrow().get_safety_configs()?;
            let last = configs.len() - 1;
            let mut safety = configs.reborrow().get(last);
            safety.set_safety_param(
                safety.reborrow_as_reader().get_safety_param()
                    | flags::safety::LONG
                    | flags::safety::PEDAL_INTERCEPTOR
                    | profile.safety_profile,
            );
        }
    }
    // Every classic model with a stock CGW1 (0x541) on bus 0 (not with the pedal
    // interceptor, whose panda branch takes one exact safetyParam): set PALISADE_CGW_TEST
    // (32768), and CANFD_SPAS_DIRECT (1024) when CanfdBlinkerKick is on in modes 2/3.
    if detection.flags & (flags::CANFD | flags::PEDAL_INTERCEPTOR) == 0
        && super::bus::contains(input.fingerprints, 0, super::cgw_kick::CGW1)
    {
        let mut extra = flags::safety::PALISADE_CGW_TEST;
        if input.settings.get_bool("CanfdBlinkerKick")?
            && matches!(setting_int(input.settings, "CanfdBlinkerKickMode")?, 2 | 3)
        {
            extra |= flags::safety::CANFD_SPAS_DIRECT;
        }
        let mut configs = cp.reborrow().get_safety_configs()?;
        let last = configs.len() - 1;
        let mut safety = configs.reborrow().get(last);
        safety.set_safety_param(safety.reborrow_as_reader().get_safety_param() | extra);
    }
    vehicle_params::finish(
        cp,
        input.settings,
        FinishOptions {
            firmware: input.firmware,
        },
    )?;
    Ok(message)
}

#[cfg(test)]
mod kick_no_lever_tests {
    use super::*;

    /// Tucson HDA1 (cb9c2a66, route 00000441 seg 8): stock SPAS, no 0x3C1.
    fn tucson(lever: Option<usize>) -> Vec<(u8, Vec<(u32, usize)>)> {
        let mut bus0: Vec<(u32, usize)> = vec![
            (0x45, 24), (0x4a, 32), (0x5a, 32), (0x60, 32), (0x65, 32), (0xa0, 24), (0xb0, 32),
            (0xea, 24), (0xfa, 32), (0x105, 32), (0x10a, 32), (0x120, 32), (0x130, 16),
            (0x145, 32), (0x165, 24), (0x16a, 32), (0x175, 24), (0x1aa, 16), (0x1ba, 24),
            (0x1cf, 8), (0x1f5, 32), (0x2b0, 32), (0x386, 8), (0x413, 8), (0x4b9, 8), (0x500, 32),
        ];
        if let Some(size) = lever {
            bus0.push((0x3c1, size));
        }
        let bus2 = vec![
            (0xcb, 24), (0x12a, 16), (0x160, 16), (0x161, 32), (0x162, 32), (0x1a0, 32),
            (0x1b5, 32), (0x1e0, 16), (0x1fa, 32), (0x200, 8),
        ];
        vec![(0, bus0), (1, vec![(0x210, 32)]), (2, bus2)]
    }

    fn run(fp: &[(u8, Vec<(u32, usize)>)], kick: bool, no_lever: bool) -> (u16, u32) {
        let temp = tempfile::tempdir().unwrap();
        let settings = Params::open(temp.path(), "d").unwrap();
        settings.put("HyundaiCameraSCC", b"1").unwrap();
        settings.put_bool("CanfdBlinkerKick", kick).unwrap();
        settings.put_bool("CanfdBlinkerKickNoLever", no_lever).unwrap();
        let message = parameters(ParamsInput {
            candidate: "HYUNDAI_TUCSON_4TH_GEN",
            fingerprints: fp,
            firmware: &[],
            alpha_long: false,
            is_release: false,
            settings: &settings,
        })
        .unwrap();
        let cp = message.get_root_as_reader::<car_params::Reader<'_>>().unwrap();
        let configs = cp.get_safety_configs().unwrap();
        (configs.get(configs.len() - 1).get_safety_param(), cp.get_ext_flags())
    }

    const KICK: u16 = flags::safety::CANFD_BLINKER_KICK;
    const NO_LEVER: u32 = flags::ext::KICK_NO_LEVER;

    #[test]
    fn rear_bsm_requires_exact_rear_frame_on_ecan_or_cam() {
        for (bus, addr, len, expected) in [
            (0, 0x1ba, 24, true),
            (2, 0x1ba, 24, true),
            (0, 0x1ba, 32, false),
            (0, 0x1e5, 16, false),
            (1, 0x1ba, 24, false),
        ] {
            let mut fp = tucson(None);
            for (id, frames) in &mut fp {
                frames.retain(|&(a, _)| a != 0x1ba);
                if *id == bus {
                    frames.push((addr, len));
                }
            }
            assert_eq!(
                run(&fp, false, false).1 & flags::ext::CANFD_REAR_BSM != 0,
                expected
            );
        }
    }

    #[test]
    fn a_car_without_a_lever_needs_both_switches() {
        let fp = tucson(None);
        let (param, ext) = run(&fp, true, true);
        assert_eq!(KICK, 0);
        assert_eq!(param & KICK, 0);
        assert_ne!(ext & NO_LEVER, 0);
        for (kick, no_lever) in [(true, false), (false, true), (false, false)] {
            let (param, ext) = run(&fp, kick, no_lever);
            assert_eq!(param & KICK, 0, "{kick} {no_lever}");
            assert_eq!(ext & NO_LEVER, 0, "{kick} {no_lever}");
        }
        let (on, _) = run(&fp, true, true);
        let (off, _) = run(&fp, false, false);
        assert_eq!(on, off, "safetyParam unchanged while CANFD_BLINKER_KICK is 0");
    }

    #[test]
    fn a_car_with_a_lever_keeps_the_verified_lever_kick() {
        let (param, ext) = run(&tucson(Some(8)), true, true);
        assert_eq!(param & 32768, 0, "CANFD_BLINKER_KICK is 0 on CAN-FD");
        assert_eq!(ext & NO_LEVER, 0, "a verified lever: never the no-lever path");
        // 0x3C1 of another size (EV4: 24 bytes): neither path.
        let (param, ext) = run(&tucson(Some(24)), true, true);
        assert_eq!(param & 32768, 0);
        assert_eq!(ext & NO_LEVER, 0);
    }
}

#[cfg(test)]
mod kick_no_stock_tests {
    use super::*;

    /// Niro HEV 2nd gen (c903ce87, route 00000942 seg 20): no 0x165/0x16A,
    /// no lever message (bus 1 0x3A5-0x3C4 are 24-byte radar tracks).
    fn niro(stock_spas: bool) -> Vec<(u8, Vec<(u32, usize)>)> {
        let mut bus0: Vec<(u32, usize)> = vec![
            (0x4a, 32), (0x60, 32), (0x65, 32), (0x70, 32), (0xa0, 24), (0xea, 24), (0xfa, 32),
            (0x105, 32), (0x10a, 32), (0x120, 32), (0x145, 32), (0x175, 24), (0x1aa, 16),
            (0x1cf, 8), (0x2b0, 32), (0x413, 8),
        ];
        if stock_spas {
            bus0.extend([(0x165, 24), (0x16a, 32)]);
        }
        let bus1 = (0x3a5..=0x3c4).map(|a| (a, 24)).collect();
        let bus2 = vec![
            (0x11a, 16), (0x12a, 16), (0x160, 16), (0x1a0, 32), (0x1b5, 32), (0x1e0, 16),
            (0x1fa, 32), (0x200, 8),
        ];
        vec![(0, bus0), (1, bus1), (2, bus2)]
    }

    fn run(fp: &[(u8, Vec<(u32, usize)>)], kick: bool, no_stock: bool) -> (u16, u32, bool) {
        let temp = tempfile::tempdir().unwrap();
        let settings = Params::open(temp.path(), "d").unwrap();
        settings.put("HyundaiCameraSCC", b"1").unwrap();
        settings.put_bool("CanfdBlinkerKick", kick).unwrap();
        settings.put_bool("CanfdBlinkerKickNoStock", no_stock).unwrap();
        settings.put_bool("CanfdBlinkerControl", true).unwrap();
        let message = parameters(ParamsInput {
            candidate: "KIA_NIRO_HEV_2ND_GEN",
            fingerprints: fp,
            firmware: &[],
            alpha_long: false,
            is_release: false,
            settings: &settings,
        })
        .unwrap();
        let cp = message.get_root_as_reader::<car_params::Reader<'_>>().unwrap();
        let configs = cp.get_safety_configs().unwrap();
        (
            configs.get(configs.len() - 1).get_safety_param(),
            cp.get_ext_flags(),
            settings.get_bool("CanfdBlinkerControl").unwrap(),
        )
    }

    const KICK: u16 = flags::safety::CANFD_BLINKER_KICK;
    const LEASE: u16 = flags::safety::CANFD_SPAS_BLINKERS;
    const NO_STOCK: u32 = flags::ext::KICK_NO_STOCK;
    const NO_LEVER: u32 = flags::ext::KICK_NO_LEVER;

    #[test]
    fn a_car_without_stock_spas_gets_the_kick_with_both_switches() {
        let fp = niro(false);
        let (param, ext, lease_setting) = run(&fp, true, true);
        assert_eq!(KICK, 0);
        assert_eq!(param & LEASE, 0, "retired 4096 lease flag is never set");
        assert!(!lease_setting, "CanfdBlinkerControl switched off for the Kick");
        assert_eq!(ext & (NO_STOCK | NO_LEVER), NO_STOCK | NO_LEVER);
        for (kick, no_stock) in [(true, false), (false, true)] {
            let (param, ext, lease_after) = run(&fp, kick, no_stock);
            assert_eq!(param & LEASE, 0, "retired 4096 lease flag never set: {kick} {no_stock}");
            assert_eq!(ext & NO_STOCK, 0, "{kick} {no_stock}");
            assert_eq!(lease_after, !kick, "CanfdBlinkerKick clears CanfdBlinkerControl unconditionally");
        }
    }

    #[test]
    fn retired_canfd_blinker_control_never_sets_4096_or_spas_flag() {
        let temp = tempfile::tempdir().unwrap();
        let settings = Params::open(temp.path(), "d").unwrap();
        settings.put("HyundaiCameraSCC", b"1").unwrap();
        settings.put_bool("CanfdBlinkerControl", true).unwrap();
        settings.put_bool("CanfdBlinkerKick", false).unwrap();
        let message = parameters(ParamsInput {
            candidate: "KIA_NIRO_HEV_2ND_GEN",
            fingerprints: &niro(true),
            firmware: &[],
            alpha_long: false,
            is_release: false,
            settings: &settings,
        })
        .unwrap();
        let cp = message.get_root_as_reader::<car_params::Reader<'_>>().unwrap();
        let configs = cp.get_safety_configs().unwrap();
        let param = configs.get(configs.len() - 1).get_safety_param();
        assert_eq!(cp.get_flags() & flags::CANFD_SPAS_BLINKERS, 0);
        assert_eq!(param & flags::safety::CANFD_SPAS_BLINKERS, 0);
        assert!(settings.get_bool("CanfdBlinkerControl").unwrap());
    }

    #[test]
    fn a_car_with_stock_spas_never_takes_the_no_stock_path() {
        let (_, ext, _) = run(&niro(true), true, true);
        assert_eq!(ext & NO_STOCK, 0);
    }
}

#[cfg(test)]
mod ev4_alt2_tests {
    use super::*;

    fn param(candidate: &str, fp: &Fingerprints, always: bool, camera: i32, hda2: bool) -> u16 {
        let tmp = tempfile::tempdir().unwrap();
        let settings = Params::open(tmp.path(), "d").unwrap();
        settings
            .put("HyundaiCameraSCC", camera.to_string().as_bytes())
            .unwrap();
        settings.put_bool("CanfdHDA2", hda2).unwrap();
        settings.put_bool("AlwaysLateral", always).unwrap();
        let message = parameters(ParamsInput {
            candidate,
            fingerprints: fp,
            firmware: &[],
            alpha_long: false,
            is_release: false,
            settings: &settings,
        })
        .unwrap();
        let cp = message
            .get_root_as_reader::<car_params::Reader<'_>>()
            .unwrap();
        cp.get_safety_configs().unwrap().get(0).get_safety_param()
    }

    #[test]
    fn gt_profile_applies_before_payload_and_preserves_safety() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = Params::open(tmp.path(), "d").unwrap();
        let fp = vec![];
        let read = |value: &[u8]| {
            settings.put("CarSelected3", value).unwrap();
            let msg = parameters(ParamsInput {
                candidate: "KIA_EV4",
                fingerprints: &fp,
                firmware: &[],
                alpha_long: false,
                is_release: false,
                settings: &settings,
            })
            .unwrap();
            let cp = msg.get_root_as_reader::<car_params::Reader<'_>>().unwrap();
            (
                cp.get_mass(),
                cp.get_wheelbase(),
                cp.get_center_to_front(),
                cp.get_ext_flags(),
                cp.get_safety_configs().unwrap().get(0).get_safety_param(),
            )
        };
        let stock = read(b"Kia EV4 2025");
        let gt = read(b"Kia EV4 GT 2026");
        assert_eq!(stock, read(b"MOCK"));
        assert_eq!(stock, read(b"Kia EV4 2025"));
        assert_eq!(stock.0, 1846.);
        assert_eq!((gt.0, gt.1), (2126., 2.82));
        assert!((gt.2 - 1.128).abs() < 1e-5);
        assert_eq!(gt.3 ^ stock.3, flags::ext::EV4_GT);
        assert_eq!(gt.4, stock.4);
    }

    #[test]
    fn ev4_alt2_requires_the_camera_harness_and_exact_frames() {
        let mut fp = vec![
            (0, vec![(0x35, 32), (0x10b, 16), (0x1aa, 16)]),
            (1, vec![(0x110, 32)]),
            (2, vec![(0xcb, 24)]),
        ];
        let ev4 = |fp: &Fingerprints| param("KIA_EV4", fp, true, 1, true);
        let mask = 8192 | 16384;
        assert_eq!(ev4(&fp), 189 | mask);
        assert_eq!(param("KIA_EV4", &fp, false, 1, true), 189 | 8192);
        assert_eq!(param("KIA_EV6", &fp, true, 1, true) & mask, 0);
        for (camera, hda2) in [(0, true), (3, true), (1, false)] {
            assert_eq!(param("KIA_EV4", &fp, true, camera, hda2) & mask, 0);
        }
        for (bus, index) in [(0, 0), (0, 1), (0, 2), (2, 0)] {
            let mut bad = fp.clone();
            bad[bus].1[index].1 = 8;
            assert_eq!(ev4(&bad) & mask, 0);
            bad[bus].1.remove(index);
            assert_eq!(ev4(&bad) & mask, 0);
        }
        for message in [(0x1cf, 8), (0x105, 32)] {
            let mut bad = fp.clone();
            bad[0].1.push(message);
            assert_eq!(ev4(&bad) & mask, 0);
        }
        fp[1].1.clear();
        assert_eq!(ev4(&fp), 61 | mask);
    }
}

#[cfg(test)]
mod classic_cgw_tests {
    use super::*;

    /// The IONIQ PHEV's bus 0/1/2 ids (route 00000003 seg 0), sizes as logged.
    fn phev() -> Vec<(u8, Vec<(u32, usize)>)> {
        let bus0 = [
            0x7f, 0x130, 0x140, 0x153, 0x160, 0x220, 0x240, 0x251, 0x340, 0x371, 0x372, 0x381,
            0x386, 0x387, 0x389, 0x38d, 0x394, 0x410, 0x412, 0x420, 0x421, 0x483, 0x48c, 0x495,
            0x49f, 0x4a9, 0x4c9, 0x50a, 0x50b, 0x50c, 0x50e, 0x52a, 0x541, 0x544, 0x54b, 0x553,
            0x559, 0x563, 0x57f, 0x58b, 0x58c, 0x595, 0x596, 0x5a8, 0x5be, 0x5c4, 0x5ff,
        ]
        .map(|a| (a, 8usize))
        .to_vec();
        vec![(0, bus0.clone()), (1, vec![(0x201, 8)]), (2, bus0)]
    }

    fn param(
        candidate: &str,
        fingerprints: &[(u8, Vec<(u32, usize)>)],
        kick: bool,
        kick_mode: i32,
    ) -> u16 {
        let temp = tempfile::tempdir().unwrap();
        let settings = Params::open(temp.path(), "d").unwrap();
        settings.put_bool("CanfdBlinkerKick", kick).unwrap();
        settings
            .put("CanfdBlinkerKickMode", kick_mode.to_string().as_bytes())
            .unwrap();
        let message = parameters(ParamsInput {
            candidate,
            fingerprints,
            firmware: &[],
            alpha_long: false,
            is_release: false,
            settings: &settings,
        })
        .unwrap();
        let cp = message.get_root_as_reader::<car_params::Reader<'_>>().unwrap();
        let configs = cp.get_safety_configs().unwrap();
        configs.get(configs.len() - 1).get_safety_param()
    }

    #[test]
    fn classic_car_with_cgw1_sets_palisade_cgw_test_and_direct_for_modes_2_and_3() {
        let fp = phev();
        let cgw = flags::safety::PALISADE_CGW_TEST;
        let direct = flags::safety::CANFD_SPAS_DIRECT;
        assert_eq!(cgw, 32768);
        assert_eq!(direct, 1024);

        let off = param("HYUNDAI_IONIQ_PHEV", &fp, false, 2);
        assert_ne!(off & cgw, 0);
        assert_eq!(off & direct, 0);

        let mode1 = param("HYUNDAI_IONIQ_PHEV", &fp, true, 1);
        assert_ne!(mode1 & cgw, 0);
        assert_eq!(mode1 & direct, 0);

        for mode in [2, 3] {
            let on = param("HYUNDAI_IONIQ_PHEV", &fp, true, mode);
            assert_ne!(on & cgw, 0, "mode {mode}");
            assert_ne!(on & direct, 0, "mode {mode}");
            assert_eq!(on & !direct, off, "only CANFD_SPAS_DIRECT added in mode {mode}");
        }

        // No CGW1 (0x541) on bus 0: neither bit is set.
        let without: Vec<_> = fp
            .iter()
            .map(|(bus, ids)| (*bus, ids.iter().copied().filter(|(a, _)| *a != 0x541).collect()))
            .collect();
        let no_cgw = param("HYUNDAI_IONIQ_PHEV", &without, true, 2);
        assert_eq!(no_cgw & (cgw | direct), 0);
    }

    #[test]
    fn never_on_a_canfd_car() {
        // CAN-FD ids plus an 8-byte 0x541 on bus 0: classic CGW flags are never set.
        let fp = vec![(0, vec![(0x541, 8), (0x1ba, 32), (0x3c1, 8), (0x413, 8)]), (2, vec![])];
        assert_eq!(
            param("HYUNDAI_IONIQ_5_PE", &fp, true, 2)
                & (flags::safety::PALISADE_CGW_TEST | flags::safety::CANFD_SPAS_DIRECT),
            0
        );
    }

    #[test]
    fn genesis_gv80_pe_params_match_measured_topology_and_empty_fp() {
        let temp = tempfile::tempdir().unwrap();
        let settings = Params::open(temp.path(), "d").unwrap();
        settings.put("CanfdHDA2", b"1").unwrap();
        settings.put("HyundaiCameraSCC", b"1").unwrap();
        let mut bus1: Vec<(u32, usize)> = vec![
            (0x100, 32), (0x110, 32), (0x165, 16), (0x230, 8), (0x362, 32), (0x380, 24), (0x3a0, 16),
        ];
        bus1.extend((0x235..0x249).map(|a| (a, 32)));
        let fp = vec![
            (
                0,
                vec![
                    (0x040, 32), (0x1cf, 8), (0x1fa, 32), (0x3a0, 16), (0x3c1, 8),
                    (0x4a3, 8), (0x4b4, 8), (0x4b8, 8), (0x4b9, 8), (0x4be, 8),
                ],
            ),
            (1, bus1),
            (2, vec![(0x0cb, 24), (0x160, 16), (0x1a0, 32), (0x1ea, 32)]),
        ];
        let msg = parameters(ParamsInput {
            candidate: "GENESIS_GV80_PE",
            fingerprints: &fp,
            firmware: &[],
            alpha_long: false,
            is_release: false,
            settings: &settings,
        })
        .unwrap();
        let cp = msg.get_root_as_reader::<car_params::Reader<'_>>().unwrap();
        assert_eq!(cp.get_steer_control_type().unwrap(), SteerControlType::Angle);
        assert_ne!(cp.get_flags() & flags::ANGLE_CONTROL, 0);
        assert_ne!(cp.get_flags() & flags::HDA2, 0);
        assert_ne!(cp.get_flags() & flags::ALT_STEERING, 0);
        assert_ne!(cp.get_flags() & flags::CAMERA_SCC, 0);
        assert_ne!(cp.get_flags() & flags::ALT_GEARS, 0);
        assert_eq!(cp.get_flags() & flags::ALT_BUTTONS, 0);
        assert_ne!(cp.get_ext_flags() & flags::ext::NAVI_CLUSTER, 0);
        assert_ne!(cp.get_ext_flags() & flags::ext::CORNER_235, 0);

        // Empty fingerprint retains ANGLE_CONTROL and torque catalog override.
        settings.put("CanfdHDA2", b"0").unwrap();
        settings.put("HyundaiCameraSCC", b"0").unwrap();
        let empty = parameters(ParamsInput {
            candidate: "GENESIS_GV80_PE",
            fingerprints: &[],
            firmware: &[],
            alpha_long: false,
            is_release: false,
            settings: &settings,
        })
        .unwrap();
        let cp_empty = empty
            .get_root_as_reader::<car_params::Reader<'_>>()
            .unwrap();
        assert_eq!(
            cp_empty.get_steer_control_type().unwrap(),
            SteerControlType::Angle
        );
        assert_ne!(cp_empty.get_flags() & flags::ANGLE_CONTROL, 0);
    }
}
