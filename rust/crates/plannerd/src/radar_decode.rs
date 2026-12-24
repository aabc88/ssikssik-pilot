use crate::{
    lead::Lead,
    radar::{Radar, RadarPoint, RadarSource},
    Error,
};
use openpilot_cereal::{car_capnp::radar_data, log_capnp::radar_state};

pub fn lead(value: radar_state::lead_data::Reader<'_>) -> Lead {
    Lead {
        d_rel: f64::from(value.get_d_rel()),
        y_rel: f64::from(value.get_y_rel()),
        v_rel: f64::from(value.get_v_rel()),
        a_rel: f64::from(value.get_a_rel()),
        v_lead: f64::from(value.get_v_lead()),
        d_path: f64::from(value.get_d_path()),
        v_lat: f64::from(value.get_v_lat()),
        v_lead_k: f64::from(value.get_v_lead_k()),
        a_lead_k: f64::from(value.get_a_lead_k()),
        fcw: value.get_fcw(),
        status: value.get_status(),
        a_lead_tau: f64::from(value.get_a_lead_tau()),
        model_prob: f64::from(value.get_model_prob()),
        radar: value.get_radar(),
        radar_track_id: value.get_radar_track_id(),
        a_lead: f64::from(value.get_a_lead()),
        j_lead: f64::from(value.get_j_lead()),
        score: f64::from(value.get_score()),
        cut_out_time: f64::from(value.get_cut_out_time()),
        cut_out_confidence: f64::from(value.get_cut_out_confidence()),
    }
}

pub fn radar(value: radar_state::Reader<'_>) -> Result<Radar, Error> {
    Ok(Radar {
        lead_one: lead(value.get_lead_one()?),
        lead_two: lead(value.get_lead_two()?),
        lead_left: lead(value.get_lead_left()?),
        lead_right: lead(value.get_lead_right()?),
        leads_left: value.get_leads_left()?.iter().map(lead).collect(),
        leads_right: value.get_leads_right()?.iter().map(lead).collect(),
        lead_cut_in_risk: lead(value.get_lead_cut_in_risk()?),
        cut_in: !value.get_leads_cut_in()?.is_empty(),
        closing_merge: value.get_closing_merge(),
        radar_fault: !healthy(value.get_radar_errors()?),
    })
}

fn point(value: radar_data::radar_point::Reader<'_>) -> RadarPoint {
    RadarPoint {
        track_id: value.get_track_id(),
        measured: value.get_measured(),
        d_rel: f64::from(value.get_d_rel()),
        y_rel: f64::from(value.get_y_rel()),
        v_rel: f64::from(value.get_v_rel()),
        yv_rel: f64::from(value.get_yv_rel()),
        a_rel: f64::from(value.get_a_rel()),
        a_lead: f64::from(value.get_a_lead()),
        j_lead: f64::from(value.get_j_lead()),
        radar_source: RadarSource(match value.get_radar_source() {
            Ok(source) => source.into(),
            Err(capnp::NotInSchema(raw)) => raw,
        }),
        track_state: value.get_track_state(),
    }
}

pub fn points(value: radar_data::Reader<'_>) -> Result<Vec<RadarPoint>, Error> {
    Ok(value.get_points()?.iter().map(point).collect())
}

#[cfg(any(feature = "native-skip-miri", test))]
pub(crate) fn selected_points(
    value: radar_data::Reader<'_>,
    radar: &Radar,
) -> Result<[Option<RadarPoint>; 2], Error> {
    let tracks = value.get_points()?;
    let selected = crate::fast_radar::select_points(radar, tracks.iter(), |p| p.get_track_id());
    Ok(selected.map(|item| item.map(point)))
}

pub(crate) fn healthy(errors: radar_data::error::Reader<'_>) -> bool {
    !errors.get_can_error()
        && !errors.get_radar_fault()
        && !errors.get_wrong_config()
        && !errors.get_radar_unavailable_temporary()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoding_only_selected_tracks_still_rejects_duplicate_ids() {
        let mut radar = Radar::default();
        radar.lead_one.radar_track_id = 10;
        radar.lead_two.radar_track_id = 11;
        let mut message = capnp::message::Builder::new_default();
        let mut data = message.init_root::<radar_data::Builder>();
        data.reborrow().init_errors().set_radar_fault(true);
        let mut tracks = data.init_points(5);
        for (i, id) in [10, 11, 42, 10, 10].into_iter().enumerate() {
            let mut point = tracks.reborrow().get(i as u32);
            point.set_track_id(id);
            point.set_measured(true);
            point.set_d_rel(20. + i as f32);
        }
        let reader = message.get_root_as_reader::<radar_data::Reader>().unwrap();
        assert!(!healthy(reader.get_errors().unwrap()));
        let [first, second] = selected_points(reader, &radar).unwrap();
        assert!(first.is_none());
        let lead = second.unwrap();
        assert_eq!((lead.track_id, lead.measured, lead.d_rel), (11, true, 21.));
        radar.lead_one.radar_track_id = 11;
        let both = selected_points(reader, &radar).unwrap();
        assert!(both.iter().all(|p| p.is_some_and(|p| p.track_id == 11)));
    }

    #[test]
    fn radar_decodes_closing_merge_and_overlays_preserve_it() -> Result<(), Error> {
        use crate::{
            fast_radar::{FastInput, FastRadarOverlay},
            stopping_lead::{StopInput, StoppingLeadFilter},
        };

        for expected in [false, true] {
            let mut message = capnp::message::Builder::new_default();
            let mut state = message.init_root::<radar_state::Builder<'_>>();
            state.set_closing_merge(expected);
            let reader = message.get_root_as_reader::<radar_state::Reader<'_>>()?;
            let decoded = radar(reader)?;
            assert_eq!(decoded.closing_merge, expected);
        }

        let mut base = Radar::default();
        base.lead_one.status = true;
        base.lead_one.radar = true;
        base.lead_one.radar_track_id = 7;
        base.lead_one.d_rel = 20.;
        base.lead_one.v_rel = 0.1;
        base.lead_one.v_lead = 0.1;
        base.lead_one.a_lead_tau = 1.5;
        base.closing_merge = true;

        let mut fast = FastRadarOverlay::new(0.);
        fast.observe(&base, 950_000_000, true);
        fast.observe(&base, 1_000_000_000, true);
        let point = RadarPoint {
            track_id: 7,
            measured: true,
            d_rel: 19.9,
            v_rel: 0.1,
            a_lead: -0.5,
            j_lead: -1.0,
            ..RadarPoint::default()
        };
        let fast_input = FastInput {
            ego_speed: 0.,
            radar_mono_ns: 1_000_000_000,
            live_mono_ns: 1_020_000_000,
            radar_valid: true,
            live_valid: true,
        };
        let refreshed = fast.build_selected(&base, [Some(&point), None], fast_input)?;
        assert_eq!(refreshed.lead_mask, 1);
        assert!(refreshed.radar_state.closing_merge);

        let rejected = fast.build_selected(
            &base,
            [Some(&point), None],
            FastInput {
                radar_valid: false,
                ..fast_input
            },
        )?;
        assert!(rejected.radar_state.closing_merge);

        let mut stopping = StoppingLeadFilter::default();
        let stop_input = |ms: u64, active: bool| StopInput {
            stopping: active,
            speed: 0.,
            mono_time_ns: ms * 1_000_000,
            valid: true,
        };
        let passthrough = stopping.update_with_live(&base, stop_input(1000, false), 0, 0)?;
        assert!(passthrough.closing_merge);
        let first = stopping.update_with_live(&base, stop_input(1000, true), 0, 0)?;
        let second = stopping.update_with_live(&base, stop_input(1100, true), 0, 0)?;
        let held =
            stopping.update_with_live(&base, stop_input(1100, true), 1_200_000_000, 1)?;
        assert!(first.closing_merge);
        assert!(second.closing_merge);
        assert_eq!(stopping.held_mask, 1);
        assert!(held.closing_merge);

        // Verify serde default and camelCase round-trip.
        let omitted: Radar = serde_json::from_str("{}").unwrap();
        assert!(!omitted.closing_merge);
        let parsed: Radar = serde_json::from_str(r#"{"closingMerge": true}"#).unwrap();
        assert!(parsed.closing_merge);
        Ok(())
    }

    #[test]
    fn decodes_side_leads_radar_fault_and_point_lateral_and_track_state() -> Result<(), Error> {
        let mut msg = capnp::message::Builder::new_default();
        {
            let mut state = msg.init_root::<radar_state::Builder<'_>>();
            state.reborrow().init_radar_errors().set_can_error(true);
            {
                let mut left = state.reborrow().init_lead_left();
                left.set_status(true);
                left.set_radar_track_id(11);
                left.set_d_rel(22.5);
                left.set_y_rel(3.25);
            }
            {
                let mut right = state.reborrow().init_lead_right();
                right.set_status(true);
                right.set_radar_track_id(12);
                right.set_d_rel(30.0);
                right.set_y_rel(-3.5);
            }
            {
                let mut list = state.reborrow().init_leads_left(1);
                let mut item = list.reborrow().get(0);
                item.set_status(true);
                item.set_radar_track_id(21);
                item.set_d_rel(41.0);
            }
            {
                let mut list = state.reborrow().init_leads_right(2);
                list.reborrow().get(0).set_radar_track_id(31);
                list.reborrow().get(1).set_radar_track_id(32);
            }
        }
        let decoded = radar(msg.get_root_as_reader::<radar_state::Reader<'_>>()?)?;
        assert!(decoded.radar_fault);
        assert!(decoded.lead_left.status);
        assert_eq!(decoded.lead_left.radar_track_id, 11);
        assert!((decoded.lead_left.d_rel - 22.5).abs() < 1e-6);
        assert!((decoded.lead_left.y_rel - 3.25).abs() < 1e-6);
        assert!(decoded.lead_right.status);
        assert_eq!(decoded.lead_right.radar_track_id, 12);
        assert_eq!(decoded.leads_left.len(), 1);
        assert_eq!(decoded.leads_left[0].radar_track_id, 21);
        assert_eq!(decoded.leads_right.len(), 2);
        assert_eq!(decoded.leads_right[1].radar_track_id, 32);

        let mut clean = capnp::message::Builder::new_default();
        let _ = clean.init_root::<radar_state::Builder<'_>>();
        let clean_decoded = radar(clean.get_root_as_reader::<radar_state::Reader<'_>>()?)?;
        assert!(!clean_decoded.radar_fault);

        let mut data_msg = capnp::message::Builder::new_default();
        {
            let data = data_msg.init_root::<radar_data::Builder<'_>>();
            let mut pts = data.init_points(2);
            {
                let mut p0 = pts.reborrow().get(0);
                p0.set_track_id(100);
                p0.set_measured(true);
                p0.set_d_rel(15.0);
                p0.set_y_rel(-2.25);
                p0.set_v_rel(-8.0);
                p0.set_yv_rel(0.25);
                p0.set_track_state(3);
                p0.set_radar_source(radar_data::radar_point::RadarSource::FrontRadar);
            }
            {
                let mut p1 = pts.reborrow().get(1);
                p1.set_track_id(200);
                p1.set_measured(true);
                p1.set_y_rel(1.5);
                p1.set_yv_rel(-0.5);
                p1.set_track_state(2);
                p1.set_radar_source(radar_data::radar_point::RadarSource::Corner235);
            }
        }
        let decoded_pts = points(data_msg.get_root_as_reader::<radar_data::Reader<'_>>()?)?;
        assert_eq!(decoded_pts.len(), 2);
        assert!(decoded_pts[0].radar_source.is_front_radar());
        assert!(!decoded_pts[0].radar_source.is_scc());
        assert!(!decoded_pts[0].radar_source.is_corner235());
        assert!((decoded_pts[0].y_rel - (-2.25)).abs() < 1e-6);
        assert!((decoded_pts[0].yv_rel - 0.25).abs() < 1e-6);
        assert_eq!(decoded_pts[0].track_state, 3);
        assert!(decoded_pts[1].radar_source.is_corner235());
        assert!(decoded_pts[1].radar_source.corner());
        assert!((decoded_pts[1].y_rel - 1.5).abs() < 1e-6);
        assert!((decoded_pts[1].yv_rel - (-0.5)).abs() < 1e-6);
        assert_eq!(decoded_pts[1].track_state, 2);
        Ok(())
    }
}
