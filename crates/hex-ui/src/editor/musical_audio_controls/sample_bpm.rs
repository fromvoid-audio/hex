//! One local numeric draft; only commit reaches the canonical worker.
use super::*;
use gpui::{Entity, Subscription};
use hex_ui_model::tempo_input_value::{
    BPM_DISPLAY_DECIMALS, MAX_BPM, MIN_BPM, clamp_display_bpm, format_bpm, tempo_value,
};
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlKind,
    NumericControlPresentation, NumericEventPhase, NumericScale, NumericSpec,
};

pub(crate) struct Binding {
    pub(crate) key: (ClipId, u64, u64),
    pub(crate) focus: gpui::FocusHandle,
    entity: Entity<NumericControl>,
    _subscription: Subscription,
}
impl EditorView {
    pub(crate) fn clip_numeric_editing(&self, cx: &Context<Self>) -> bool {
        self.audio_detail.clip_controls.editing(cx) && self.audio_clip_controls_key_is_current()
            || self.audio_detail.warp_sliders.editing(self, cx)
            || self
                .audio_detail
                .sample_bpm_control
                .as_ref()
                .is_some_and(|binding| {
                    self.detail_audio_clip_data()
                        .is_some_and(|selection| selection.1 == binding.key.0)
                        && self.project_generation == binding.key.1
                        && self
                            .state
                            .as_ref()
                            .is_some_and(|state| state.revision == binding.key.2)
                        && binding.entity.read(cx).is_editing()
                })
    }

    pub(in crate::editor) fn cancel_sample_bpm_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(binding) = &self.audio_detail.sample_bpm_control
            && binding.entity.read(cx).is_editing()
        {
            binding.entity.update(cx, |numeric, cx| numeric.cancel(cx));
        }
    }
}
pub(in crate::editor) fn field(
    view: &mut EditorView,
    id: ClipId,
    cx: &mut Context<EditorView>,
) -> Div {
    let Some(state) = view.state.as_ref() else {
        return div();
    };
    let Some(clip) = state.project.editable_audio_clip(id) else {
        return div();
    };
    let domain = clip.audio_edit().map(|edit| edit.domain.as_ref());
    let availability = hex_widgets::ControlAvailability::for_edit(
        domain.is_some_and(|domain| domain.warp_enabled),
        view.edit_pending(),
    );
    let value = domain
        .and_then(|domain| domain.sample_bpm)
        .unwrap_or_else(|| {
            state.project.tempo_map().tempo_at(
                state
                    .project
                    .tempo_map()
                    .frame_to_beat(clip.start())
                    .unwrap_or(BeatTime::ZERO),
            )
        });
    let value = clamp_display_bpm(value);
    let key = (id, view.project_generation, state.revision);
    if view
        .audio_detail
        .sample_bpm_control
        .as_ref()
        .is_some_and(|binding| {
            binding.key != key
                && (!view.audio_detail.clip_controls.has_pending()
                    || (binding.key.0, binding.key.1) != (key.0, key.1))
        })
    {
        view.retire_sample_bpm_control();
    }
    let active_theme = theme::ActiveTheme::get(cx);
    let binding = if let Some(binding) = view.audio_detail.sample_bpm_control.as_ref() {
        binding
    } else {
        let spec = NumericSpec::new(
            MIN_BPM,
            MAX_BPM,
            value,
            NumericScale::Linear,
            BPM_DISPLAY_DECIMALS,
            Some("bpm"),
        )
        .and_then(|spec| spec.with_keyboard_steps(1.0, 0.1))
        .map(|spec| {
            spec.with_codec(format_bpm, |s| {
                s.trim().trim_end_matches("bpm").trim().parse::<f64>().ok()
            })
        });
        let config = spec.and_then(|spec| {
            NumericControlConfig::new(
                "audio-sample-bpm",
                theme::text("sample bpm"),
                NumericControlKind::HorizontalSlider,
                spec,
                value,
                crate::theme::control_style(active_theme),
            )
        });
        let Ok(config) = config else { return div() };
        let entity = cx.new(|cx| {
            NumericControl::from_config(
                cx,
                config
                    .with_command_fine_steps()
                    .with_presentation(NumericControlPresentation::FilledSlider),
            )
        });
        let subscription =
            cx.subscribe(&entity, move |view, _, event: &NumericControlEvent, cx| {
                if event.phase != NumericEventPhase::Commit {
                    return;
                }
                if view.project_generation != key.1
                    || view.edit_pending()
                    || view
                        .state
                        .as_ref()
                        .is_none_or(|state| state.revision != key.2)
                    || view
                        .detail_audio_clip_data()
                        .is_none_or(|selection| selection.1 != id)
                {
                    return;
                }
                let Ok(tempo) = parse_bpm(event.value) else {
                    return;
                };
                super::super::arrangement_audio_panel::controls::queue(
                    view,
                    key.1,
                    hex_project::Command::from(hex_project::ClipCommand::SetAudioClipSampleBpm {
                        clip: id,
                        tempo,
                    }),
                );
                cx.notify();
            });
        view.audio_detail.sample_bpm_control.insert(Binding {
            key,
            focus: gpui::Focusable::focus_handle(&entity, cx),
            entity,
            _subscription: subscription,
        })
    };
    binding.entity.update(cx, |numeric, cx| {
        numeric.set_availability(availability, cx);
        let _ = numeric.set_external_style(crate::theme::control_style(active_theme), cx);
    });
    div()
        .h(px(20.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .child(
            div()
                .id("audio-sample-bpm-label")
                .w(px(34.0))
                .flex_shrink_0()
                .truncate()
                .text_xs()
                .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                .tooltip(|_, cx| {
                    cx.new(|_| super::super::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: theme::text("original clip tempo used for warping"),
                    })
                    .into()
                })
                .child(theme::text("bpm")),
        )
        .child(div().flex_1().min_w_0().child(binding.entity.clone()))
        .debug_selector(|| "audio-sample-bpm-field".into())
}
fn parse_bpm(value: f64) -> Result<hex_project::Tempo, hex_project::Invalid> {
    tempo_value(value).ok_or(hex_project::Invalid(
        "sample bpm must be finite and within 1..=999.99",
    ))
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    #[test]
    fn bpm_uses_current_bounds_and_rejects_nonfinite_before_integer_conversion() {
        for value in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            0.0,
            -1.0,
            0.999,
            999.991,
            1000.0,
            1000.001,
        ] {
            assert!(parse_bpm(value).is_err());
        }
        for value in [1.0, 60.0, 123.456789, 999.99] {
            assert_eq!(
                parse_bpm(value).unwrap().micro_bpm(),
                (value * 1_000_000.0).round() as u32
            );
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests {
    use super::*;
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use hex_session::service::ViewState;
    use std::sync::Arc;
    #[gpui::test]
    fn sample_bpm_actual_text_input_commits_once_and_escape_cancels(cx: &mut TestAppContext) {
        let (handle, editor, _, clip) =
            super::super::super::clip_view_ui_test::audio_detail_fixture(cx);
        cx.update(hex_widgets::bind_numeric_control_keys);
        editor.update(cx, |view, cx| {
            let old = view.state.as_ref().unwrap();
            let mut model = hex_project::Editor::new((*old.project).clone(), 8).unwrap();
            model
                .execute(command(model.project(), clip, Action::Warp).unwrap())
                .unwrap();
            view.state = Some(Arc::new(ViewState {
                canonical_audio_source: None,
                comparison_audio: None,
                project: Arc::new(model.project().clone()),
                waveforms: old.waveforms.clone(),
                source_overviews: old.source_overviews.clone(),
                audio_clip_waveforms: old.audio_clip_waveforms.clone(),
                midi_preview: old.midi_preview.clone(),
                gain_preview: old.gain_preview.clone(),
                timeline_frames: old.timeline_frames,
                can_undo: true,
                can_redo: false,
                revision: old.revision + 1,
                unsaved: true,
                document_path: None,
            }));
            cx.notify();
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual
            .debug_bounds("audio-sample-bpm-value")
            .expect("visible numeric value");
        visual.simulate_event(gpui::MouseDownEvent {
            position: bounds.center(),
            button: MouseButton::Left,
            click_count: 2,
            modifiers: Modifiers::default(),
            first_mouse: false,
        });
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("nan");
        visual.simulate_keystrokes("enter");
        editor.read_with(cx, |view, _| {
            assert!(view.test_probes.last_enqueued_edit.is_none())
        });
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("1000");
        visual.simulate_keystrokes("enter");
        editor.read_with(cx, |view, _| {
            assert!(view.test_probes.last_enqueued_edit.is_none())
        });
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("60");
        visual.simulate_keystrokes("escape");
        editor.read_with(cx, |view, _| {
            assert!(view.test_probes.last_enqueued_edit.is_none())
        });
        visual.simulate_event(gpui::MouseDownEvent {
            position: bounds.center(),
            button: MouseButton::Left,
            click_count: 2,
            modifiers: Modifiers::default(),
            first_mouse: false,
        });
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("60");
        editor.read_with(cx, |view, _| {
            assert!(
                view.test_probes.last_enqueued_edit.is_none(),
                "draft does not reach worker"
            )
        });
        visual.simulate_keystrokes("enter");
        editor.read_with(cx, |view, _| {
            assert!(matches!(
                view.test_probes
                    .last_enqueued_edit
                    .as_ref()
                    .and_then(hex_project::Command::as_clip),
                Some(hex_project::ClipCommand::SetAudioClipSampleBpm { clip: id, tempo })
                    if *id == clip && tempo.micro_bpm() == 60_000_000
            ))
        });
    }
}
