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
    let authored = if hex_engine::is_empty_sampler_state_on_control(device.state()) {
        None
    } else if let Ok(state) = SamplerState::from_native(device.state()) {
        Some(state)
    } else {
        return div().child(theme::text("sampler state unavailable"));
    };
    let field = |parameter: hex_engine::SamplerParameter| {
        if authored.is_none() {
            empty_field(parameter)
        } else {
            view.sampler_parameter_control(owner, device, parameter, cx)
        }
    };
    let classic = authored
        .as_ref()
        .is_none_or(|s| matches!(s.mode, AuthoredMode::Classic { .. }));
    let controls = controls(field, classic, gain_overlay);
    let (overview, voice_info, status) = if let Some(authored) = authored {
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
        (
            sampler_overview::render(view, owner, device, &name, authored.reverse, cx),
            voice_info,
            status,
        )
    } else {
        let overview = div()
            .debug_selector(|| "source-sampler-empty".into())
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(theme::color_in(
                &**cx,
                theme::PaletteRole::WaveBackground,
            )))
            .child(theme::text("drop a sample here"));
        (
            overview,
            String::from("no sample loaded"),
            "drag from the sample browser",
        )
    };
    compose(controls, overview, voice_info, status)
}

pub(in crate::editor::device_panel) fn empty_field(
    parameter: hex_engine::SamplerParameter,
) -> gpui::AnyElement {
    div()
        .w(px(SAMPLER_INLINE_VALUE_WIDTH))
        .h(px(32.))
        .opacity(0.5)
        .text_size(px(10.))
        .line_height(px(16.))
        .child(div().child(theme::text(parameter.label())))
        .child(div().child(theme::text("—")))
        .into_any_element()
}

pub(in crate::editor::device_panel) fn controls(
    mut field: impl FnMut(hex_engine::SamplerParameter) -> gpui::AnyElement,
    classic: bool,
    gain_overlay: Option<gpui::AnyElement>,
) -> Div {
    let gain = div().relative().child(field(Gain)).children(gain_overlay);
    let group = || div().flex().items_center().gap(px(4.)).flex_shrink_0();
    let voice = group().child(gain).child(field(Transpose));
    let trim = group().child(field(StartFrame)).child(field(EndFrame));
    let looping = classic.then(|| {
        group()
            .children([LoopEnabled, LoopStartFrame, LoopEndFrame, LoopCrossfadeMs].map(&mut field))
    });
    let amp = group().children([AttackMs, DecayMs, SustainPercent, ReleaseMs].map(field));
    div()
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
        .child(amp)
}

pub(in crate::editor::device_panel) fn compose(
    controls: Div,
    overview: Div,
    voice_info: String,
    status: &str,
) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .p(px(4.))
        .gap(px(4.))
        .text_xs()
        .child(overview)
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
