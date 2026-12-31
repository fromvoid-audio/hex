//! Slider row binding construction and canonical warp/point command builders.
use super::*;

pub(super) fn slider_row(
    view: &mut EditorView,
    clip_id: ClipId,
    slider_key: SliderKey,
    row: SliderRowSpec,
    cx: &mut Context<EditorView>,
) -> Div {
    let Some(state) = view.state.as_ref() else {
        return div();
    };
    let target = view.processing_event(clip_id);
    let key = (clip_id, view.project_generation, state.revision);
    if view.audio_detail.warp_sliders.key != Some(key)
        && (!view.audio_detail.clip_controls.has_pending()
            || view
                .audio_detail
                .warp_sliders
                .key
                .is_none_or(|(c, g, _)| (c, g) != (key.0, key.1)))
    {
        view.retire_warp_sliders();
        view.audio_detail.warp_sliders.key = Some(key);
    }
    let active_theme = theme::ActiveTheme::get(cx);
    let availability = ControlAvailability::for_edit(row.available, view.edit_pending());
    if let std::collections::btree_map::Entry::Vacant(entry) =
        view.audio_detail.warp_sliders.entries.entry(slider_key)
    {
        let Ok(config) = NumericControlConfig::new(
            row.id.clone(),
            theme::text(row.label),
            NumericControlKind::HorizontalSlider,
            row.spec,
            row.value,
            theme::control_style(active_theme),
        ) else {
            return div();
        };
        let entity = cx.new(|cx| {
            NumericControl::from_config(
                cx,
                config
                    .with_command_fine_steps()
                    .with_presentation(NumericControlPresentation::FilledSlider),
            )
        });
        entity.update(cx, |numeric, cx| numeric.set_tab_navigation(true, cx));
        let focused_source = row.focused_source;
        let subscription =
            cx.subscribe(&entity, move |view, _, event: &NumericControlEvent, cx| {
                if event.phase != NumericEventPhase::Commit {
                    return;
                }
                if view.processing_event(clip_id) != target
                    || view.project_generation != key.1
                    || view.edit_pending()
                    || view
                        .state
                        .as_ref()
                        .is_none_or(|state| state.revision != key.2)
                    || view
                        .detail_audio_clip_data()
                        .is_none_or(|selection| selection.1 != clip_id)
                {
                    if !view.audio_detail.clip_controls.has_pending() {
                        view.retire_clip_detail();
                    }
                    cx.notify();
                    return;
                }
                let Some(state) = view.state.as_ref() else {
                    return;
                };
                let multiple = view.selected_clip_count() > 1;
                let result = if focused_source {
                    point_command(&state.project, clip_id, slider_key, event.value)
                } else if let Some(target) = target {
                    target
                        .mode
                        .ok_or(hex_project::Invalid("enable event warp first"))
                        .and_then(|mode| {
                            parameter_action(mode, slider_key, event.value)?
                                .map(|action| actions::event_command(clip_id, target, action))
                                .transpose()
                        })
                } else {
                    warp_param_command(&state.project, clip_id, slider_key, event.value, multiple)
                };
                match result {
                    Ok(Some(command)) => {
                        if focused_source {
                            crate::editor::arrangement_audio_panel::controls::queue_focused_source(
                                view, key.1, command,
                            );
                        } else {
                            crate::editor::arrangement_audio_panel::controls::queue(
                                view, key.1, command,
                            );
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        view.error = Some(error.0.into());
                        view.retire_clip_detail();
                    }
                }
                cx.notify();
            });
        entry.insert(Binding {
            focus: entity.focus_handle(cx),
            entity,
            _subscription: subscription,
        });
    }
    let Some(binding) = view.audio_detail.warp_sliders.entries.get(&slider_key) else {
        return div();
    };
    binding.entity.update(cx, |numeric, cx| {
        numeric.set_availability(availability, cx);
        let _ = numeric.set_external_style(theme::control_style(active_theme), cx);
    });
    let tooltip = row.tooltip;
    let label_id = format!("{}-row-label", row.id);
    div()
        .h(px(20.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .child(
            div()
                .id(gpui::ElementId::Name(label_id.into()))
                .w(px(54.0))
                .flex_shrink_0()
                .truncate()
                .text_xs()
                .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                .tooltip(move |_, cx| {
                    cx.new(|_| crate::editor::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: theme::text(tooltip),
                    })
                    .into()
                })
                .child(theme::text(row.label)),
        )
        .child(div().flex_1().min_w_0().child(binding.entity.clone()))
}

/// Pure typed-command conversion for warp-mode parameter `FilledSlider` commits.
/// Returns `Ok(None)` when the rounded target equals the current value.
pub(in crate::editor::musical_audio_controls) fn warp_param_command(
    project: &hex_project::Project,
    id: ClipId,
    key: SliderKey,
    value: f64,
    multiple: bool,
) -> Result<Option<Command>, hex_project::Invalid> {
    use hex_project::Invalid;
    if !value.is_finite() {
        return Err(Invalid("warp parameter value must be finite"));
    }
    let clip = project
        .editable_audio_clip(id)
        .ok_or(Invalid("audio clip no longer exists"))?;
    let mode = clip
        .audio_edit()
        .and_then(|edit| edit.domain.warp.as_ref())
        .ok_or(Invalid("enable warp to edit its parameters"))?
        .mode;
    let Some(action) = parameter_action(mode, key, value)? else {
        return Ok(None);
    };
    let command = if multiple {
        actions::selection_command(project, id, action)?
    } else {
        actions::command(project, id, action)?
    };
    Ok(Some(command))
}

/// Pure typed-command conversion for focused-source warp marker and source-gain
/// envelope `FilledSlider` commits.
pub(in crate::editor::musical_audio_controls) fn point_command(
    project: &hex_project::Project,
    id: ClipId,
    key: SliderKey,
    value: f64,
) -> Result<Option<Command>, hex_project::Invalid> {
    use hex_project::Invalid;
    if !value.is_finite() {
        return Err(Invalid("point value must be finite"));
    }
    let clip = project
        .editable_audio_clip(id)
        .ok_or(Invalid("audio clip no longer exists"))?;
    match key {
        SliderKey::MarkerFrame(index) => {
            let frame = exact_frame(value)?;
            let current = clip
                .audio_edit()
                .and_then(|edit| edit.domain.warp.as_ref())
                .and_then(|warp| warp.markers.get(index))
                .ok_or(Invalid("warp marker missing"))?
                .source_frame;
            if frame == current {
                return Ok(None);
            }
            actions::set_marker_frame(project, id, index, frame).map(Some)
        }
        SliderKey::MarkerBeat(index) => {
            if value <= 0.0 {
                return Err(Invalid("marker beat must be positive"));
            }
            let raw = (value * BeatTime::ONE.raw() as f64).round();
            if !raw.is_finite() || raw < 1.0 || raw > MAX_EXACT_FRAME as f64 {
                return Err(Invalid("marker beat is out of range"));
            }
            let beat = BeatTime::from_raw(raw as u64);
            let current = clip
                .audio_edit()
                .and_then(|edit| edit.domain.warp.as_ref())
                .and_then(|warp| warp.markers.get(index))
                .ok_or(Invalid("warp marker missing"))?
                .beat;
            if beat == current {
                return Ok(None);
            }
            actions::set_marker_beat(project, id, index, beat).map(Some)
        }
        SliderKey::EnvelopeFrame(index) => {
            let frame = exact_frame(value)?;
            let current = clip
                .audio_edit()
                .and_then(|edit| edit.domain.source_gain.get(index))
                .ok_or(Invalid("source gain point missing"))?
                .frame;
            if frame == current {
                return Ok(None);
            }
            actions::set_envelope_frame(project, id, index, frame).map(Some)
        }
        SliderKey::EnvelopeGain(index) => {
            let max = f64::from(MAX_SOURCE_GAIN) / SOURCE_GAIN_UNITY_F64;
            if !(0.0..=max).contains(&value) {
                return Err(Invalid("source gain is out of range"));
            }
            let gain_q16 = (value * SOURCE_GAIN_UNITY_F64)
                .round()
                .clamp(0.0, f64::from(MAX_SOURCE_GAIN)) as u32;
            let current = clip
                .audio_edit()
                .and_then(|edit| edit.domain.source_gain.get(index))
                .ok_or(Invalid("source gain point missing"))?
                .gain_q16;
            if gain_q16 == current {
                return Ok(None);
            }
            actions::set_envelope_gain(project, id, index, gain_q16).map(Some)
        }
        _ => Err(Invalid("unsupported point slider")),
    }
}

fn exact_frame(value: f64) -> Result<u64, hex_project::Invalid> {
    if !value.is_finite() || !(0.0..=MAX_EXACT_FRAME as f64).contains(&value) {
        return Err(hex_project::Invalid("frame value is out of range"));
    }
    Ok(value.round() as u64)
}

fn parameter_action(
    mode: WarpMode,
    key: SliderKey,
    value: f64,
) -> Result<Option<Action>, hex_project::Invalid> {
    use hex_project::Invalid;
    let action = match (key, mode) {
        (SliderKey::Grain, WarpMode::Tones { grain_ms } | WarpMode::Texture { grain_ms, .. }) => {
            if !(8.0..=200.0).contains(&value) {
                return Err(Invalid("grain size must be within 8..=200 ms"));
            }
            let target = value.round() as i32;
            let delta = target - i32::from(grain_ms);
            if delta == 0 {
                return Ok(None);
            }
            Action::Grain(delta as i16)
        }
        (SliderKey::Jitter, WarpMode::Texture { fluctuation, .. }) => {
            if !(0.0..=100.0).contains(&value) {
                return Err(Invalid("jitter must be within 0..=100%"));
            }
            let target = value.round() as i16;
            let delta = target - i16::from(fluctuation);
            if delta == 0 {
                return Ok(None);
            }
            Action::Fluctuation(delta as i8)
        }
        (SliderKey::BeatsEnvelope, WarpMode::Beats { decay, .. }) => {
            if !(0.0..=100.0).contains(&value) {
                return Err(Invalid("beats envelope must be within 0..=100"));
            }
            let target = value.round() as i16;
            let delta = target - i16::from(decay);
            if delta == 0 {
                return Ok(None);
            }
            Action::Decay(delta as i8)
        }
        (SliderKey::Formants, WarpMode::ComplexPro { formants, .. }) => {
            if !(0.0..=100.0).contains(&value) {
                return Err(Invalid("formants must be within 0..=100%"));
            }
            let target = value.round() as i16;
            let delta = target - i16::from(formants);
            if delta == 0 {
                return Ok(None);
            }
            Action::Formants(delta as i8)
        }
        (SliderKey::ComplexEnvelope, WarpMode::ComplexPro { envelope, .. }) => {
            if !(32.0..=512.0).contains(&value) {
                return Err(Invalid("envelope must be within 32..=512"));
            }
            let target = value.round() as i32;
            let delta = target - i32::from(envelope);
            if delta == 0 {
                return Ok(None);
            }
            Action::Resolution(delta as i16)
        }
        _ => return Err(Invalid("parameter is not active for the current warp mode")),
    };
    Ok(Some(action))
}
