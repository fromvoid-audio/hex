//! One sampler surface for both track and retained-source instruments.
use super::*;
use crate::editor::sampler_parameter::SAMPLER_INLINE_VALUE_WIDTH;
use hex_devices::sampler::state::{AuthoredMode, SamplerState};
use hex_engine::SamplerParameter::*;
use hex_session::service::SamplerParameterOwner;

pub(super) fn panel(
    view: &mut EditorView,
    owner: SamplerParameterOwner,
    device: &hex_project::Device,
    gain_overlay: Option<gpui::AnyElement>,
    status: &str,
    cx: &mut Context<EditorView>,
) -> Div {
    let name = view
        .state
        .as_ref()
        .and_then(|s| {
            let reference = device.state().asset_references().first()?;
            s.project
                .assets()
                .find(|a| a.id().value() == reference.asset.value())?
                .path()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "missing sample identity".into());

    let Ok(authored) = SamplerState::from_native(device.state()) else {
        return div().child(theme::text("sampler state unavailable"));
    };
    let classic = matches!(authored.mode, AuthoredMode::Classic { .. });
    let mode = match &authored.mode {
        AuthoredMode::Classic { .. } => "classic",
        AuthoredMode::OneShot { .. } => "one-shot",
        AuthoredMode::Slice { .. } => "slice",
    };
    let gain = view
        .sampler_display_value(owner, device, Gain, cx)
        .unwrap_or(authored.gain);
    let pitch = view
        .sampler_display_value(owner, device, Transpose, cx)
        .unwrap_or(authored.transpose_semitones);
    let gain_db = if gain == 0. {
        "−∞ db".to_owned()
    } else {
        format!("{:+.1} db", 20. * gain.log10())
    };
    let ratio = 2_f64.powf((pitch + authored.detune_cents / 100.) / 12.);
    let direction = if authored.reverse {
        "reverse"
    } else {
        "forward"
    };
    let voice_info = format!(
        "{mode} · {direction} · root midi {} · {ratio:.3}× at root · {gain_db}",
        authored.root_note
    );
    let mut field = |parameter| view.sampler_parameter_control(owner, device, parameter, cx);
    let gain = div().relative().child(field(Gain)).children(gain_overlay);
    let group = || div().flex().items_center().gap(px(4.)).flex_shrink_0();
    let voice = group().child(gain).child(field(Transpose));
    let trim = group().child(field(StartFrame)).child(field(EndFrame));
    let looping = classic.then(|| {
        group()
            .children([LoopEnabled, LoopStartFrame, LoopEndFrame, LoopCrossfadeMs].map(&mut field))
    });
    let amp = group().children([AttackMs, DecayMs, SustainPercent, ReleaseMs].map(field));
    let overview = sampler_overview::render(view, owner, device, &name, cx);
    let controls = div()
        .debug_selector(|| "sampler-controls".into())
        .w_full()
        .flex()
        .items_center()
        .flex_shrink_0()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .pr(px(10.))
                .child(voice)
                .child(trim)
                .children(looping),
        )
        .child(amp);
    div()
        .size_full()
        .flex()
        .flex_col()
        .p(px(4.))
        .gap(px(4.))
        .text_xs()
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .gap(px(6.))
                .child(overview)
                .child(envelope(view, owner, device, cx)),
        )
        .child(controls)
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(10.))
                .line_height(px(12.))
                .flex()
                .justify_between()
                .child(theme::text(voice_info))
                .child(theme::text(status)),
        )
}

// Stage lengths use a compressed time axis so a short attack remains legible
// alongside a long release. Sustain has no fixed duration.
fn envelope_points([attack, decay, sustain, release]: [f64; 4], gated: bool) -> [(f32, f32); 5] {
    let time = |ms: f64| ms.ln_1p() as f32;
    let a = time(attack);
    let d = a + time(decay);
    let hold = d + 4.;
    let total = hold + if gated { time(release) } else { 0. };
    let level = 1. - sustain as f32 / 100.;
    [
        (0., 1.),
        (a / total, 0.),
        (d / total, level),
        (hold / total, level),
        (1., if gated { 1. } else { level }),
    ]
}

fn envelope(
    view: &EditorView,
    owner: SamplerParameterOwner,
    device: &hex_project::Device,
    cx: &Context<EditorView>,
) -> Div {
    use gpui::{PathBuilder, canvas, point};
    use theme::PaletteRole;
    let surface = div()
        .debug_selector(|| "sampler-envelope".into())
        .w(px(4. * SAMPLER_INLINE_VALUE_WIDTH + 12.))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .p(px(5.))
        .bg(rgb(theme::color_in(&**cx, PaletteRole::WaveBackground)));
    let [Ok(a), Ok(d), Ok(s), Ok(r)] = [AttackMs, DecayMs, SustainPercent, ReleaseMs]
        .map(|p| view.sampler_display_value(owner, device, p, cx))
    else {
        return surface.child(theme::text("envelope unavailable"));
    };
    let gated =
        hex_engine::sampler_parameter_active_on_control(ReleaseMs, device.state()).unwrap_or(false);
    let points = envelope_points([a, d, s, r], gated);
    let accent = rgb(theme::color_in(&**cx, PaletteRole::Primary));
    surface
        .child(
            div()
                .flex()
                .justify_between()
                .text_size(px(10.))
                .line_height(px(12.))
                .child(theme::text(if gated {
                    "amp envelope"
                } else {
                    "amp envelope · trigger"
                }))
                .child(theme::text(format!("sustain {s:.1}%"))),
        )
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let positions = points.map(|(x, y)| {
                        point(
                            bounds.left() + px(3.) + (bounds.size.width - px(6.)) * x,
                            bounds.top() + px(5.) + (bounds.size.height - px(10.)) * y,
                        )
                    });
                    let mut line = PathBuilder::stroke(px(1.5));
                    let mut fill = PathBuilder::fill();
                    line.move_to(positions[0]);
                    fill.move_to(positions[0]);
                    for pos in &positions[1..] {
                        line.line_to(*pos);
                        fill.line_to(*pos);
                    }
                    fill.line_to(point(positions[4].x, positions[0].y));
                    fill.close();
                    if let Ok(path) = fill.build() {
                        window.paint_path(path, gpui::Hsla::from(accent).opacity(0.14));
                    }
                    if let Ok(path) = line.build() {
                        window.paint_path(path, accent);
                    }
                    for pos in &positions[1..4] {
                        window.paint_quad(gpui::fill(
                            Bounds::new(*pos - point(px(2.), px(2.)), gpui::size(px(4.), px(4.))),
                            accent,
                        ));
                    }
                },
            )
            .flex_1()
            .w_full(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sampler_envelope_tracks_stage_order_trigger_and_zero_times() {
        let p = envelope_points([2., 500., 25., 60000.], true);
        assert!(p.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert_eq!((p[2].1, p[3].1, p[4].1), (0.75, 0.75, 1.));
        let trigger = envelope_points([0., 0., 100., 200.], false);
        assert_eq!(trigger[1], (0., 0.));
        assert_eq!(trigger[3], (1., 0.));
        assert_eq!(trigger[4], trigger[3]);
    }
}
