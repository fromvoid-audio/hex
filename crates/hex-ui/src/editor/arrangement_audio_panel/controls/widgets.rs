//! Numeric slider and toggle widget builders for arrangement audio clip controls.
use super::*;

fn pitch_audition(
    view: &EditorView,
    window: ClipWindow,
    value: f64,
) -> Option<hex_session::service::GainEdit> {
    use hex_project::{ClipCommand, ClipEdit};
    use hex_session::service::GainEdit;
    // The live audition path only supports whole clips. Event edits commit on release.
    if window.event.is_some()
        || view.edit_pending()
        || !clip_window_is_current(view, window)
        || value == f64::from(window.pitch_cents)
    {
        return None;
    }
    let command = crate::editor::musical_audio_controls::pitch_command(
        &view.state.as_ref()?.project,
        window.clip,
        value,
        view.selected_clip_count() > 1,
    )
    .ok()?;
    let Request::Edit(Command::Clip(command)) = view
        .resolve_clip_action_scope(Request::Edit(command), false)
        .ok()?
    else {
        return None;
    };
    match *command {
        ClipCommand::SetAudioClipPitch { clip, cents } => Some(GainEdit::Pitch { clip, cents }),
        ClipCommand::EditClips {
            clips,
            edit: ClipEdit::PitchBy { cents },
        } => Some(GainEdit::SelectionPitch {
            clips: clips.into(),
            cents,
        }),
        _ => None,
    }
}

pub(in crate::editor::arrangement_audio_panel) fn number(
    view: &mut EditorView,
    window: ClipWindow,
    field: Field,
    label: &'static str,
    time_width: Option<f32>,
    cx: &mut Context<EditorView>,
) -> Div {
    sync(view, window);
    let active_theme = theme::ActiveTheme::get(cx);
    if !view.audio_detail.clip_controls.numbers.contains_key(&field) {
        let horizon = view
            .state
            .as_ref()
            .map_or(window.asset_frames, |s| s.timeline_frames);
        let initial = match field {
            Field::Gain => f64::from(window.gain.millidb()) / 1000.,
            Field::Pitch => f64::from(window.pitch_cents),
            _ => value(window, field) as f64,
        };
        let Some(spec) = spec(window, field, horizon) else {
            return div().child(theme::text(format!(
                "{label} · value outside control range"
            )));
        };
        let id = format!("audio-clip-{field:?}").to_lowercase();
        let Ok(config) = NumericControlConfig::new(
            id,
            theme::text(label),
            if field == Field::Pitch {
                NumericControlKind::Knob
            } else {
                NumericControlKind::HorizontalSlider
            },
            spec,
            initial,
            theme::control_style(active_theme),
        ) else {
            return div();
        };
        let entity = cx.new(|cx| {
            NumericControl::from_config(
                cx,
                config
                    .with_presentation(match field {
                        Field::Pitch => NumericControlPresentation::CompactDial,
                        Field::Gain => NumericControlPresentation::FilledSlider,
                        _ => NumericControlPresentation::InlineValue,
                    })
                    .with_command_fine_steps(),
            )
        });
        entity.update(cx, |n, cx| n.set_tab_navigation(true, cx));
        let sub = cx.subscribe(&entity, move |view, _, e: &NumericControlEvent, cx| {
            if field == Field::Pitch {
                match e.phase {
                    NumericEventPhase::Change if e.gesture.is_some() => {
                        let edit = pitch_audition(view, window, e.value);
                        view.audio_detail.clip_controls.pitch_preview =
                            edit.as_ref().map(|_| window);
                        view.set_held_gain_audition(edit);
                    }
                    NumericEventPhase::Cancel => {
                        view.audio_detail.clip_controls.pitch_preview = None;
                        view.set_held_gain_audition(None);
                    }
                    _ => {}
                }
            }
            if field == Field::Gain {
                match e.phase {
                    NumericEventPhase::Change | NumericEventPhase::Commit
                        if clip_window_is_current(view, window)
                            && !view.audio_detail.clip_controls.has_pending()
                            && e.value.is_finite() =>
                    {
                        view.audio_detail.clip_controls.gain_preview =
                            hex_project::ClipGain::new((e.value * 1000.0).round() as i32)
                                .ok()
                                .map(|gain| (window, gain));
                        if e.phase == NumericEventPhase::Change && e.gesture.is_some() {
                            let audition = view.audio_detail.clip_controls.gain_preview.and_then(
                                |(_, gain)| {
                                    view.clip_gain_audition_edit(window.clip, window.gain, gain)
                                },
                            );
                            view.set_held_gain_audition(audition);
                        }
                    }
                    NumericEventPhase::Cancel => {
                        view.audio_detail.clip_controls.gain_preview = None;
                        view.set_held_gain_audition(None);
                    }
                    _ => {}
                }
            }
            let mut cleared_play_start_preview = false;
            if field == Field::PlayStart {
                match e.phase {
                    NumericEventPhase::Change | NumericEventPhase::Commit
                        if clip_window_is_current(view, window)
                            && !view.audio_detail.clip_controls.has_pending()
                            && e.value.is_finite() =>
                    {
                        let had_preview = view.audio_detail.clip_controls.has_play_start_preview();
                        let command = absolute_command(window, Field::PlayStart, e.value, false);
                        view.audio_detail.clip_controls.play_start_preview =
                            command.and_then(|cmd| {
                                let edit =
                                    hex_session::service::PlayStartEdit::from_audio_command(&cmd)?;
                                let preview = view.state.as_ref().and_then(|state| {
                                    let mut editor =
                                        hex_project::Editor::new((*state.project).clone(), 1)
                                            .ok()?;
                                    editor.execute(cmd).ok()?;
                                    editor.project().editable_audio_clip(window.clip).cloned()
                                });
                                Some((window, edit, preview))
                            });
                        cleared_play_start_preview = had_preview
                            && view.audio_detail.clip_controls.play_start_preview.is_none();
                        if e.phase == NumericEventPhase::Change && e.gesture.is_some() {
                            view.sync_held_play_start_audition();
                        }
                    }
                    NumericEventPhase::Cancel => {
                        view.audio_detail.clip_controls.play_start_preview = None;
                        view.sync_held_play_start_audition();
                    }
                    _ => {}
                }
            }
            if e.phase == NumericEventPhase::Commit {
                if !view.edit_pending() && clip_window_is_current(view, window) {
                    let multiple = view.selected_clip_count() > 1;
                    let command = if field == Field::Pitch {
                        if e.value == f64::from(window.pitch_cents) {
                            None
                        } else if let Some(target) = window.event {
                            crate::editor::musical_audio_controls::pitch_cents(e.value)
                                .map_err(|error| view.error = Some(error.0.into()))
                                .ok()
                                .map(|cents| {
                                    hex_project::ClipCommand::EditAudioEvents {
                                        clip: window.clip,
                                        operation: hex_project::AudioEventEdit::SetPitch {
                                            path: target.path(),
                                            cents,
                                        },
                                    }
                                    .into()
                                })
                        } else if let Some(state) = view.state.as_ref() {
                            match crate::editor::musical_audio_controls::pitch_command(
                                &state.project,
                                window.clip,
                                e.value,
                                multiple,
                            ) {
                                Ok(command) => Some(command),
                                Err(error) => {
                                    view.error = Some(error.0.into());
                                    None
                                }
                            }
                        } else {
                            None
                        }
                    } else {
                        absolute_command(window, field, e.value, multiple)
                    };
                    if let Some(command) = command {
                        if matches!(field, Field::Gain | Field::Pitch) {
                            view.finish_gain_audition();
                        } else if field == Field::PlayStart {
                            view.finish_held_play_start_audition();
                        }
                        submit(view, window, command);
                    } else {
                        view.retire_clip_detail();
                        if cleared_play_start_preview {
                            view.sync_held_play_start_audition();
                            view.service.retire_arrangement_play_start_audition();
                        }
                    }
                } else if !view.audio_detail.clip_controls.has_pending() {
                    view.retire_clip_detail();
                    if cleared_play_start_preview {
                        view.sync_held_play_start_audition();
                        view.service.retire_arrangement_play_start_audition();
                    }
                }
            }
            cx.notify();
        });
        view.audio_detail.clip_controls.numbers.insert(
            field,
            Number {
                focus: entity.focus_handle(cx),
                entity,
                _subscription: sub,
            },
        );
    }
    let Some(binding) = view.audio_detail.clip_controls.numbers.get(&field) else {
        return div();
    };
    let available = match field {
        Field::SourceStart => window.source_end > 1,
        Field::SourceEnd => window.asset_frames.saturating_sub(window.source_start) > 1,
        Field::PlayStart => window.source_length > 1,
        Field::Pitch => {
            window.event.is_some()
                || !view
                    .state
                    .as_ref()
                    .and_then(|s| s.project.editable_audio_clip(window.clip))
                    .and_then(|c| c.audio_edit())
                    .is_some_and(|e| {
                        e.domain.warp_enabled
                            && e.domain
                                .warp
                                .as_ref()
                                .is_some_and(|w| w.mode == hex_project::WarpMode::RePitch)
                    })
        }
        _ => true,
    };
    binding.entity.update(cx, |n, cx| {
        if let Some(width) = time_width {
            let _ = n.set_inline_value_width(width, cx);
        }
        n.set_availability(
            hex_widgets::ControlAvailability::for_edit(available, view.edit_pending()),
            cx,
        );
        let _ = n.set_external_style(theme::control_style(active_theme), cx);
    });
    if field == Field::Pitch {
        return div()
            .w(px(hex_widgets::COMPACT_DIAL_WIDTH))
            .h(px(hex_widgets::COMPACT_DIAL_HEIGHT))
            .flex_shrink_0()
            .flex()
            .justify_center()
            .child(binding.entity.clone());
    }
    let caption = div()
        .flex_shrink_0()
        .truncate()
        .text_xs()
        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
        .child(theme::text(label));
    let row = div()
        .h(px(20.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(4.));
    if time_width.is_some() {
        let control = binding.entity.clone();
        return div().child(
            row.id(("clip-time", field as usize))
                .justify_between()
                .child(caption)
                .child(control.clone())
                .tooltip(move |_, cx| {
                    let frames = control.read(cx).value().round() as u64;
                    cx.new(|_| crate::editor::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: theme::text(format!(
                            "{frames} frames · type frames or seconds with s"
                        )),
                    })
                    .into()
                }),
        );
    }
    row.child(caption.min_w(px(34.)))
        .child(div().flex_1().min_w_0().child(binding.entity.clone()))
}
pub(in crate::editor::arrangement_audio_panel) fn toggle(
    view: &mut EditorView,
    window: ClipWindow,
    warp: bool,
    cx: &mut Context<EditorView>,
) -> Div {
    sync(view, window);
    let active_theme = theme::ActiveTheme::get(cx);
    let checked = if warp && let Some(target) = window.event {
        target.enabled
    } else if warp {
        view.state
            .as_ref()
            .and_then(|s| s.project.editable_audio_clip(window.clip))
            .and_then(|c| c.audio_edit())
            .is_some_and(|e| e.domain.warp_enabled)
    } else {
        window.looping()
    };
    if let std::collections::btree_map::Entry::Vacant(entry) =
        view.audio_detail.clip_controls.toggles.entry(warp)
    {
        let label = if warp { "warp" } else { "loop" };
        let Ok(config) = ToggleConfig::new(
            format!("audio-clip-{label}-toggle"),
            theme::text(label),
            checked,
            theme::control_style(active_theme),
        ) else {
            return div();
        };
        let appearance = ToggleAppearance::CompactButton;
        let entity = cx.new(|cx| Toggle::from_config(cx, config.with_appearance(appearance)));
        entity.update(cx, |t, cx| t.set_tab_navigation(true, cx));
        let sub = cx.subscribe(&entity, move |view, _, _: &ToggleChanged, cx| {
            if view.edit_pending() || !clip_window_is_current(view, window) {
                if !view.audio_detail.clip_controls.has_pending() {
                    view.retire_clip_detail();
                }
                cx.notify();
                return;
            }
            let command = if warp {
                match crate::editor::musical_audio_controls::warp_command(view, window.clip) {
                    Ok(command) => Some(command),
                    Err(error) => {
                        view.error = Some(error.0.into());
                        None
                    }
                }
            } else {
                command_for(window, Field::Looping, 1, 1)
            };
            if let Some(command) = command {
                submit(view, window, command);
            } else {
                view.retire_clip_detail();
            }
            cx.notify();
        });
        entry.insert(Switch {
            focus: entity.focus_handle(cx),
            entity,
            _subscription: sub,
        });
    }
    let Some(binding) = view.audio_detail.clip_controls.toggles.get(&warp) else {
        return div();
    };
    binding.entity.update(cx, |t, cx| {
        t.set_availability(
            hex_widgets::ControlAvailability::for_edit(true, view.edit_pending()),
            cx,
        );
        let _ = t.set_external_style(theme::control_style(active_theme), cx);
    });
    let tooltip = if warp && window.event.is_some() {
        "enable or disable warp for this event"
    } else if warp {
        "enable or disable clip warping"
    } else {
        window.loop_tooltip()
    };
    div().child(
        div()
            .id(if warp {
                "audio-warp-owner"
            } else {
                "audio-loop-owner"
            })
            .h(px(20.0))
            .w(px(44.0))
            .flex_shrink_0()
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text(tooltip),
                })
                .into()
            })
            .child(binding.entity.clone()),
    )
}
