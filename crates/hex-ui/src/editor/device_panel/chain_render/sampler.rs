//! One sampler surface for both track and retained-source instruments.
use super::*;
use crate::editor::sampler_parameter::SAMPLER_INLINE_VALUE_WIDTH;
use hex_devices::sampler::catalog as sampler_catalog;
use hex_devices::sampler::state::{AuthoredMode, SamplerState};
use hex_engine::SamplerParameter::{self, *};
use hex_session::service::SamplerParameterOwner;

/// Compact section tabs exposing all authored sampler parameters within one
/// fixed-height device card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor::device_panel) enum SamplerTab {
    #[default]
    Main,
    Playback,
    Grain,
    Voice,
    Filter,
    Mod,
}

impl SamplerTab {
    const ALL: [Self; 6] = [
        Self::Main,
        Self::Playback,
        Self::Grain,
        Self::Voice,
        Self::Filter,
        Self::Mod,
    ];

    const fn key(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Playback => "playback",
            Self::Grain => "grain",
            Self::Voice => "voice",
            Self::Filter => "filter",
            Self::Mod => "mod",
        }
    }

    const fn label(self) -> &'static str {
        self.key()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor::device_panel) enum SamplerModeLayout {
    Classic,
    OneShot,
    Slice { count: usize },
}

fn sampler_catalog_parameter(
    parameter: SamplerParameter,
) -> Option<hex_lattice_contract::ParameterId> {
    Some(match parameter {
        Gain => sampler_catalog::GAIN,
        Pan => sampler_catalog::PAN,
        Transpose => sampler_catalog::TRANSPOSE,
        DetuneCents => sampler_catalog::DETUNE,
        StartFrame => sampler_catalog::SAMPLE_START,
        EndFrame => sampler_catalog::SAMPLE_END,
        LoopStartFrame => sampler_catalog::LOOP_START,
        LoopEndFrame => sampler_catalog::LOOP_LENGTH,
        AttackMs => sampler_catalog::ATTACK,
        DecayMs => sampler_catalog::DECAY,
        SustainPercent => sampler_catalog::SUSTAIN,
        ReleaseMs => sampler_catalog::RELEASE,
        FilterCutoffHz => sampler_catalog::FILTER_CUTOFF,
        FilterResonance => sampler_catalog::FILTER_RESONANCE,
        LfoRateHz => sampler_catalog::LFO_RATE,
        LfoPitchSemitones => sampler_catalog::LFO_PITCH,
        LfoFilterSemitones => sampler_catalog::LFO_FILTER,
        LfoAmpDepth => sampler_catalog::LFO_AMP,
        _ => return None,
    })
}

pub(in crate::editor::device_panel) fn tab_bar(
    device_id: DeviceId,
    active: SamplerTab,
    cx: &mut Context<EditorView>,
) -> Div {
    let mut row = div().flex().items_center().gap(px(2.)).flex_shrink_0();
    for tab in SamplerTab::ALL {
        let selected = tab == active;
        let mut style = theme::action_style(&*cx);
        if selected {
            style.background = theme::color_in(&*cx, theme::PaletteRole::Secondary);
            style.text = theme::readable_text(style.background, style.text);
        }
        let selector = format!("sampler-tab-{}", tab.key());
        let id = format!("{selector}-{}", device_id.value());
        row = row.child(
            hex_widgets::toggle_action(theme::text(tab.label()), style)
                .id(ElementId::Name(id.into()))
                .debug_selector(move || selector.clone())
                .px(px(5.))
                .h(px(14.))
                .text_size(px(9.))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        view.device_panel.sampler_tabs.insert(device_id, tab);
                        view.focus.focus(window);
                        cx.notify();
                    }),
                ),
        );
    }
    row
}

pub(super) fn panel(
    view: &mut EditorView,
    owner: SamplerParameterOwner,
    device: &hex_project::Device,
    editor_state: &hex_lattice_contract::NativeDeviceState,
    modulation_view: Option<&NativeDeviceView>,
    status: &str,
    cx: &mut Context<EditorView>,
) -> Div {
    let authored = if hex_engine::is_empty_sampler_state_on_control(editor_state) {
        None
    } else if let Ok(state) = SamplerState::from_native(editor_state) {
        Some(state)
    } else {
        return div().child(theme::text("sampler state unavailable"));
    };
    let device_id = device.id();
    let tab = view
        .device_panel
        .sampler_tabs
        .get(&device_id)
        .copied()
        .unwrap_or_default();
    let mode_layout = match authored.as_ref().map(|s| &s.mode) {
        None | Some(AuthoredMode::Classic { .. }) => SamplerModeLayout::Classic,
        Some(AuthoredMode::OneShot { .. }) => SamplerModeLayout::OneShot,
        Some(AuthoredMode::Slice { starts, .. }) => {
            let count = view
                .sampler_display_slices(owner, device)
                .map_or(starts.len(), |(_, s)| s.len());
            SamplerModeLayout::Slice { count }
        }
    };
    let controls = {
        let field = |parameter: SamplerParameter| {
            let base = if authored.is_none() {
                empty_field(parameter)
            } else {
                view.sampler_parameter_control(owner, device, parameter, cx)
            };
            let overlay = modulation_view
                .zip(sampler_catalog_parameter(parameter))
                .and_then(|(metadata, catalog_id)| {
                    metadata
                        .parameters
                        .iter()
                        .find(|row| row.descriptor.id == catalog_id)
                })
                .and_then(|target| modulators::target_overlay(view, cx, device_id, target));
            if let Some(overlay) = overlay {
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(base)
                    .child(overlay)
                    .into_any_element()
            } else {
                base
            }
        };
        controls(field, mode_layout, tab)
    };
    let tabs = tab_bar(device_id, tab, cx);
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
        let detune = view
            .sampler_display_value(owner, device, DetuneCents, cx)
            .unwrap_or(authored.detune_cents);
        let ratio = 2_f64.powf((pitch + detune / 100.) / 12.);
        let direction = if authored.reverse {
            "reverse"
        } else {
            "forward"
        };
        let voice_info = format!(
            "{mode} · {direction} · root {} ({}) · {ratio:.3}× · {gain_db}",
            super::super::note_name(authored.root_note),
            authored.root_note
        );
        (
            sampler_overview::render(
                view,
                owner,
                device,
                modulation_view,
                &name,
                authored.reverse,
                cx,
            ),
            voice_info,
            status,
        )
    } else {
        let picker_style = theme::action_style(&*cx);
        let overview = div()
            .debug_selector(|| "source-sampler-empty".into())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .items_center()
            .justify_center()
            .bg(rgb(theme::color_in(
                &**cx,
                theme::PaletteRole::WaveBackground,
            )))
            .child(theme::text("drop a sample here"))
            .child(
                hex_widgets::action(theme::text("load sample…"), picker_style)
                    .id(ElementId::Name(
                        format!("sampler-empty-picker-{}", device_id.value()).into(),
                    ))
                    .debug_selector(|| "sampler-file-picker".into())
                    .px(px(8.))
                    .h(px(20.))
                    .text_size(px(10.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            view.focus.focus(window);
                            view.prompt_sampler_file_picker(owner, device_id, cx);
                        }),
                    ),
            );
        (
            overview,
            String::from("no sample loaded"),
            "drag from browser, finder, or clips",
        )
    };
    compose(controls, overview, Some(tabs), voice_info, status)
}

pub(in crate::editor::device_panel) fn empty_field(
    parameter: SamplerParameter,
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
    mut field: impl FnMut(SamplerParameter) -> gpui::AnyElement,
    mode: SamplerModeLayout,
    tab: SamplerTab,
) -> Div {
    let group = || div().flex().items_center().gap(px(4.)).flex_shrink_0();
    let row = div()
        .debug_selector(|| "sampler-controls".into())
        .w_full()
        .flex()
        .items_center()
        .flex_shrink_0();
    match tab {
        SamplerTab::Main => {
            let voice = group().child(field(Gain)).child(field(Transpose));
            let trim = group().child(field(StartFrame)).child(field(EndFrame));
            let middle = match mode {
                SamplerModeLayout::Classic => Some(group().children(
                    [LoopEnabled, LoopStartFrame, LoopEndFrame, LoopCrossfadeMs].map(&mut field),
                )),
                SamplerModeLayout::OneShot => None,
                SamplerModeLayout::Slice { count } => {
                    let count_text = if count == 1 {
                        "1 slice".to_owned()
                    } else {
                        format!("{count} slices")
                    };
                    Some(
                        group().child(field(SliceBaseNote)).child(
                            div()
                                .debug_selector(|| "sampler-slice-count".into())
                                .w(px(SAMPLER_INLINE_VALUE_WIDTH))
                                .h(px(32.))
                                .text_size(px(10.))
                                .line_height(px(16.))
                                .child(div().child(theme::text("slices")))
                                .child(div().child(theme::text(count_text))),
                        ),
                    )
                }
            };
            let amp = group().children([AttackMs, DecayMs, SustainPercent, ReleaseMs].map(field));
            row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pr(px(10.))
                    .child(voice)
                    .child(trim)
                    .children(middle),
            )
            .child(amp)
        }
        SamplerTab::Grain => row
            .justify_between()
            .child(group().children([GrainEnabled, GrainPosition, GrainSpread].map(&mut field)))
            .child(group().children([GrainSize, GrainDensity, SyncBeats].map(&mut field)))
            .child(group().children([Reverse, Transpose, DetuneCents].map(field))),
        SamplerTab::Playback => row
            .justify_between()
            .child(group().children([Mode, Gate, Reverse, SyncBeats].map(&mut field)))
            .child(group().children([RootNote, DetuneCents, Pan, VelocityAmount].map(&mut field)))
            .child(group().children([FadeInMs, FadeOutMs].map(&mut field)))
            .child(group().children([LoopMode, CrossfadeLaw].map(field))),
        SamplerTab::Voice => {
            row.justify_between()
                .child(group().children(
                    [Voices, VoiceMode, GlideMs, ChokeSelf, PitchBendRange].map(&mut field),
                ))
                .child(group().children([AmpHoldMs, AmpCurve].map(&mut field)))
                .child(group().children([DownPitchInterp, SustainLoopReleaseTail].map(field)))
        }
        SamplerTab::Filter => row
            .justify_between()
            .child(group().children(
                [FilterMode, FilterCutoffHz, FilterResonance, FilterDriveDb].map(&mut field),
            ))
            .child(
                group()
                    .children([FilterKeytrack, FilterVelAmount, FilterEnvAmount].map(&mut field)),
            )
            .child(
                group().children(
                    [
                        FilterAttackMs,
                        FilterDecayMs,
                        FilterSustainPercent,
                        FilterReleaseMs,
                    ]
                    .map(field),
                ),
            ),
        SamplerTab::Mod => {
            row.justify_between()
                .child(group().children(
                    [PitchEnvSemitones, PitchEnvAttackMs, PitchEnvDecayMs].map(&mut field),
                ))
                .child(group().children([LfoShape, LfoRetrigger, LfoRateHz].map(&mut field)))
                .child(
                    group().children(
                        [
                            LfoPitchSemitones,
                            LfoFilterSemitones,
                            LfoAmpDepth,
                            LfoPanDepth,
                            ModWheelDepth,
                        ]
                        .map(field),
                    ),
                )
        }
    }
}

pub(in crate::editor::device_panel) fn compose(
    controls: Div,
    overview: Div,
    tabs: Option<Div>,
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
                .line_height(px(14.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .children(tabs)
                        .child(div().truncate().child(theme::text(voice_info))),
                )
                .child(div().flex_shrink_0().child(theme::text(status))),
        )
}
