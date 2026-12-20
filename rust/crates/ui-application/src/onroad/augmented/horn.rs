//! Optional display of predicted driver horn use. This never raises an alert.
use crate::{
    context::Context,
    paint::{self, color},
    state::messages,
};
use openpilot_messaging::state::State;
use openpilot_ui_framework::{
    draw::Draw,
    geometry::{Point, Rect},
    text::Font,
    text_layout, Error,
};

fn current(sm: &State, started_frame: i64, now: f64) -> Option<(String, f32)> {
    let topic = sm.topic("modelV2").ok()?;
    if !topic.valid
        || !topic.alive
        || topic.receive_frame <= started_frame
        || !(0.0..0.15).contains(&(now - topic.receive_time))
    {
        return None;
    }
    let model = messages::model(sm).ok()?;
    if model.get_parallax_head().ok()?.is_empty()
        || model.get_action().ok()?.get_parallax_mode() == 0
    {
        return None;
    }
    let requests = model.get_model_requests().ok()?;
    let times = requests.get_t().ok()?;
    let probs = requests.get_horn_probs().ok()?;
    if times.len() != probs.len() || times.is_empty() {
        return None;
    }

    let mut parts = Vec::with_capacity(3);
    let mut high = 0.0_f32;
    for (target, label) in [(0., "now"), (2., "2s"), (4., "4s")] {
        for (t, p) in times.iter().zip(probs.iter()) {
            if (t - target).abs() < 0.001 && (0.0..=1.0).contains(&p) {
                let percent = 100. * f64::from(p);
                let precision = usize::from(p < 0.1);
                parts.push(format!("{label} {percent:.precision$}%"));
                high = high.max(p);
                break;
            }
        }
    }
    (!parts.is_empty()).then(|| (format!("horn {}", parts.join(" · ")), high))
}

pub(super) fn draw(context: &Context, rect: Rect, draw: &mut dyn Draw) -> Result<(), Error> {
    let ui = context.ui.borrow();
    let size = (rect.width / 42.)
        .floor()
        .clamp(if context.big { 0. } else { 16. }, 30.);
    if !ui.started || !ui.slow.parallax_horn || size < 16. {
        return Ok(());
    }
    let messages = context.messages.borrow();
    let sm = &messages.state;
    let Some((text, high)) = current(sm, ui.started_frame, (context.now_monotonic)()) else {
        return Ok(());
    };
    let font = Font::Medium;
    let width = text_layout::measure(draw, font, &text, f64::from(size), 0.).x;
    if width + 20. > rect.width {
        return Ok(());
    }
    // Keep the compact HUD's existing PX status at y + 30 visible.
    let x = rect.x + (rect.width - width) / 2.;
    let y = rect.y + if context.big { 10. } else { 52. };
    draw.rounded(
        Rect {
            x: x - 10.,
            y: y - 5.,
            width: width + 20.,
            height: size + 10.,
        },
        0.5,
        color(0, 0, 0, 110),
    )?;
    paint::text(
        draw,
        Point { x, y },
        paint::Text {
            value: &text,
            font,
            size: f64::from(size),
            spacing: 0.,
            color: color(255, 255, 255, if high >= 0.05 { 242 } else { 166 }),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::log_capnp::event;

    fn sample(valid: bool, head: &str, mode: u8, probs: &[f32]) -> State {
        let mut msg = capnp::message::Builder::new_default();
        let mut ev = msg.init_root::<event::Builder>();
        ev.set_valid(valid);
        let mut model = ev.init_model_v2();
        model.set_parallax_head(head);
        model.reborrow().init_action().set_parallax_mode(mode);
        let mut requests = model.init_model_requests();
        requests.set_t(&[0., 2., 4., 6., 8., 10.][..]).unwrap();
        requests.set_horn_probs(probs).unwrap();
        let mut sm = State::new(&["modelV2"], Default::default()).unwrap();
        sm.update(9.95, &[]).unwrap();
        sm.update(10., &[capnp::serialize::write_message_to_words(&msg)])
            .unwrap();
        sm
    }

    #[test]
    fn horn_requires_fresh_valid_forecast_from_this_drive() {
        let probs = &[0.012, 0.1, 0.25, 0.6, 0.7, 1.];
        let sm = sample(true, "V4.1.3", 2, probs);
        assert_eq!(
            current(&sm, 0, 10.01),
            Some(("horn now 1.2% · 2s 10% · 4s 25%".into(), 0.25))
        );
        assert!(current(&sm, 1, 10.).is_none());
        assert!(current(&sm, 0, 9.99).is_none());
        assert!(current(&sm, 0, 10.16).is_none());
        for (valid, head, mode) in [(false, "V4.1.3", 2), (true, "", 2), (true, "V4.1.3", 0)] {
            assert!(current(&sample(valid, head, mode, probs), 0, 10.).is_none());
        }
    }

    #[test]
    fn horn_ignores_unavailable_and_malformed_predictions() {
        for probs in [
            &[][..],
            &[0., 1.],
            &[-1.; 6],
            &[f32::NAN, -1., 2., 1., 1., 1.],
        ] {
            assert!(current(&sample(true, "V4.1.3", 1, probs), 0, 10.).is_none());
        }
    }
}
