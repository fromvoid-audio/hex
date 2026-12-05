//! Rect-fill `FilledSlider` bindings for warp mode parameters, warp markers,
//! and source gain envelope points. Drafts remain local until commit, which
//! dispatches existing canonical `hex-project` commands through the shared
//! clip-detail pending-edit receipt owner.

use super::actions::{self, Action};
use super::{EditorView, theme};
use gpui::{Context, Div, Entity, FocusHandle, Focusable, Subscription, div, prelude::*, px, rgb};
use hex_project::{BeatTime, ClipId, Command, MAX_SOURCE_GAIN, WarpMode};
use hex_widgets::{
    ControlAvailability, NumericControl, NumericControlConfig, NumericControlEvent,
    NumericControlKind, NumericControlPresentation, NumericEventPhase, NumericScale, NumericSpec,
};
use std::collections::BTreeMap;

/// f64 represents every integer through 2^53 exactly.
const MAX_EXACT_FRAME: u64 = (1_u64 << 53) - 1;
const SOURCE_GAIN_UNITY_F64: f64 = 65_536.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SliderKey {
    Grain,
    Jitter,
    BeatsEnvelope,
    Formants,
    ComplexEnvelope,
    MarkerFrame(usize),
    MarkerBeat(usize),
    EnvelopeFrame(usize),
    EnvelopeGain(usize),
}

struct Binding {
    focus: FocusHandle,
    entity: Entity<NumericControl>,
    _subscription: Subscription,
}

pub(crate) struct RetiredSliders {
    pub(crate) key: Option<(ClipId, u64, u64)>,
    pub(crate) focuses: Vec<(SliderKey, FocusHandle)>,
}

#[derive(Default)]
pub(crate) struct Sliders {
    key: Option<(ClipId, u64, u64)>,
    entries: BTreeMap<SliderKey, Binding>,
}

impl Sliders {
    pub(crate) fn editing(&self, view: &EditorView, cx: &gpui::App) -> bool {
        let current = self.key.is_some_and(|(clip, generation, revision)| {
            view.detail_audio_clip_data()
                .is_some_and(|selection| selection.1 == clip)
                && view.project_generation == generation
                && view
                    .state
                    .as_ref()
                    .is_some_and(|state| state.revision == revision)
        });
        current
            && self
                .entries
                .values()
                .any(|binding| binding.entity.read(cx).is_interacting())
    }

    pub(crate) fn focus(&self, key: SliderKey) -> Option<FocusHandle> {
        self.entries.get(&key).map(|binding| binding.focus.clone())
    }

    pub(crate) fn take_all(&mut self) -> RetiredSliders {
        let key = self.key.take();
        let focuses = std::mem::take(&mut self.entries)
            .into_iter()
            .map(|(slider_key, binding)| (slider_key, binding.focus))
            .collect();
        RetiredSliders { key, focuses }
    }
}

pub(super) struct SliderRowSpec {
    pub(super) id: String,
    pub(super) label: &'static str,
    pub(super) tooltip: &'static str,
    pub(super) spec: NumericSpec,
    pub(super) value: f64,
    pub(super) available: bool,
    pub(super) focused_source: bool,
}

pub(super) fn grain_row(
    view: &mut EditorView,
    clip_id: ClipId,
    grain_ms: u16,
    cx: &mut Context<EditorView>,
) -> Div {
    let value = f64::from(grain_ms.clamp(8, 200));
    let Ok(spec) = NumericSpec::new(8.0, 200.0, value, NumericScale::Linear, 0, Some("ms"))
        .and_then(|s| s.with_keyboard_steps(5.0, 1.0))
        .map(|s| {
            s.with_codec(
                |v| format!("{} ms", v.round() as i64),
                |text| {
                    text.trim()
                        .trim_end_matches("ms")
                        .trim()
                        .parse::<f64>()
                        .ok()
                },
            )
        })
    else {
        return div();
    };
    slider_row(
        view,
        clip_id,
        SliderKey::Grain,
        SliderRowSpec {
            id: "audio-clip-warp-grain".into(),
            label: "grain",
            tooltip: "grain size in milliseconds · drag or click to type",
            spec,
            value,
            available: true,
            focused_source: false,
        },
        cx,
    )
}

pub(super) fn jitter_row(
    view: &mut EditorView,
    clip_id: ClipId,
    fluctuation: u8,
    cx: &mut Context<EditorView>,
) -> Div {
    let value = f64::from(fluctuation.min(100));
    let Ok(spec) = NumericSpec::new(0.0, 100.0, value, NumericScale::Linear, 0, Some("%"))
        .and_then(|s| s.with_keyboard_steps(5.0, 1.0))
        .map(|s| {
            s.with_codec(
                |v| format!("{}%", v.round() as i64),
                |text| text.trim().trim_end_matches('%').trim().parse::<f64>().ok(),
            )
        })
    else {
        return div();
    };
    slider_row(
        view,
        clip_id,
        SliderKey::Jitter,
        SliderRowSpec {
            id: "audio-clip-warp-jitter".into(),
            label: "jitter",
            tooltip: "grain position fluctuation · drag or click to type",
            spec,
            value,
            available: true,
            focused_source: false,
        },
        cx,
    )
}

pub(super) fn beats_envelope_row(
    view: &mut EditorView,
    clip_id: ClipId,
    decay: u8,
    cx: &mut Context<EditorView>,
) -> Div {
    let value = f64::from(decay.min(100));
    let Ok(spec) = NumericSpec::new(0.0, 100.0, value, NumericScale::Linear, 0, None::<&str>)
        .and_then(|s| s.with_keyboard_steps(5.0, 1.0))
        .map(|s| {
            s.with_codec(
                |v| format!("{}", v.round() as i64),
                |text| text.trim().trim_end_matches('%').trim().parse::<f64>().ok(),
            )
        })
    else {
        return div();
    };
    slider_row(
        view,
        clip_id,
        SliderKey::BeatsEnvelope,
        SliderRowSpec {
            id: "audio-clip-beats-envelope".into(),
            label: "envelope",
            tooltip: "transient decay envelope · 0 short, 100 full · drag or click to type",
            spec,
            value,
            available: true,
            focused_source: false,
        },
        cx,
    )
}

pub(super) fn formants_row(
    view: &mut EditorView,
    clip_id: ClipId,
    formants: u8,
    cx: &mut Context<EditorView>,
) -> Div {
    let value = f64::from(formants.min(100));
    let Ok(spec) = NumericSpec::new(0.0, 100.0, value, NumericScale::Linear, 0, Some("%"))
        .and_then(|s| s.with_keyboard_steps(5.0, 1.0))
        .map(|s| {
            s.with_codec(
                |v| format!("{}%", v.round() as i64),
                |text| text.trim().trim_end_matches('%').trim().parse::<f64>().ok(),
            )
        })
    else {
        return div();
    };
    slider_row(
        view,
        clip_id,
        SliderKey::Formants,
        SliderRowSpec {
            id: "audio-clip-warp-formants".into(),
            label: "formants",
            tooltip: "formant preservation amount · drag or click to type",
            spec,
            value,
            available: true,
            focused_source: false,
        },
        cx,
    )
}

pub(super) fn complex_envelope_row(
    view: &mut EditorView,
    clip_id: ClipId,
    envelope: u16,
    cx: &mut Context<EditorView>,
) -> Div {
    let value = f64::from(envelope.clamp(32, 512));
    let Ok(spec) = NumericSpec::new(32.0, 512.0, value, NumericScale::Linear, 0, None::<&str>)
        .and_then(|s| s.with_keyboard_steps(16.0, 1.0))
        .map(|s| {
            s.with_codec(
                |v| format!("{}", v.round() as i64),
                |text| text.trim().parse::<f64>().ok(),
            )
        })
    else {
        return div();
    };
    slider_row(
        view,
        clip_id,
        SliderKey::ComplexEnvelope,
        SliderRowSpec {
            id: "audio-clip-warp-envelope".into(),
            label: "envelope",
            tooltip: "spectral envelope size · drag or click to type",
            spec,
            value,
            available: true,
            focused_source: false,
        },
        cx,
    )
}

pub(super) fn marker_frame_row(
    view: &mut EditorView,
    clip_id: ClipId,
    index: usize,
    frame: u64,
    min: u64,
    max: u64,
    cx: &mut Context<EditorView>,
) -> Div {
    if min > max || max > MAX_EXACT_FRAME {
        return div();
    }
    let clamped = frame.clamp(min, max);
    let step = ((max - min) / 64).max(1) as f64;
    let Ok(spec) = NumericSpec::new(
        min as f64,
        max as f64,
        clamped as f64,
        NumericScale::Linear,
        0,
        Some("f"),
    )
    .and_then(|s| s.with_keyboard_steps(step, 1.0))
    .map(|s| {
        s.with_codec(
            |v| format!("{} f", v.round() as u64),
            |text| {
                text.trim()
                    .trim_end_matches("frames")
                    .trim_end_matches('f')
                    .trim()
                    .parse::<f64>()
                    .ok()
            },
        )
    }) else {
        return div();
    };
    slider_row(
        view,
        clip_id,
        SliderKey::MarkerFrame(index),
        SliderRowSpec {
            id: format!("audio-warp-marker-frame-{index}"),
            label: "src",
            tooltip: "warp marker source frame · drag or click to type",
            spec,
            value: clamped as f64,
            available: min < max,
            focused_source: true,
        },
        cx,
    )
}

pub(super) fn marker_beat_row(
    view: &mut EditorView,
    clip_id: ClipId,
    index: usize,
    beat: BeatTime,
    prev_beat: BeatTime,
    next_beat: Option<BeatTime>,
    cx: &mut Context<EditorView>,
) -> Div {
    let ticks_per_beat = BeatTime::ONE.raw() as f64;
    let min_raw = prev_beat.raw().saturating_add(1);
    let max_raw = match next_beat {
        Some(next) => next.raw().saturating_sub(1),
        None => beat
            .raw()
            .saturating_mul(2)
            .max(
                beat.raw()
                    .saturating_add(BeatTime::ONE.raw().saturating_mul(16)),
            )
            .max(BeatTime::ONE.raw().saturating_mul(32)),
    };
    if min_raw > max_raw {
        return div();
    }
    let min = min_raw as f64 / ticks_per_beat;
    let max = max_raw as f64 / ticks_per_beat;
    let value = (beat.raw().clamp(min_raw, max_raw) as f64) / ticks_per_beat;
    let Ok(spec) = NumericSpec::new(min, max, value, NumericScale::Linear, 3, Some("b"))
        .and_then(|s| s.with_keyboard_steps(0.25, 1.0 / 64.0))
        .map(|s| {
            s.with_codec(
                |v| {
                    let trimmed = format!("{v:.3}");
                    let trimmed = trimmed.trim_end_matches('0').trim_end_matches('.');
                    format!("{trimmed} b")
                },
                |text| {
                    text.trim()
                        .trim_end_matches("beats")
                        .trim_end_matches('b')
                        .trim()
                        .parse::<f64>()
                        .ok()
                },
            )
        })
    else {
        return div();
    };
    slider_row(
        view,
        clip_id,
        SliderKey::MarkerBeat(index),
        SliderRowSpec {
            id: format!("audio-warp-marker-beat-{index}"),
            label: "beat",
            tooltip: "warp marker musical beat · drag or click to type",
            spec,
            value,
            available: min < max,
            focused_source: true,
        },
        cx,
    )
}

pub(super) fn envelope_frame_row(
    view: &mut EditorView,
    clip_id: ClipId,
    index: usize,
    frame: u64,
    min: u64,
    max: u64,
    cx: &mut Context<EditorView>,
) -> Div {
    if min > max || max > MAX_EXACT_FRAME {
        return div();
    }
    let clamped = frame.clamp(min, max);
    let step = ((max - min) / 64).max(1) as f64;
    let Ok(spec) = NumericSpec::new(
        min as f64,
        max as f64,
        clamped as f64,
        NumericScale::Linear,
        0,
        Some("f"),
    )
    .and_then(|s| s.with_keyboard_steps(step, 1.0))
    .map(|s| {
        s.with_codec(
            |v| format!("{} f", v.round() as u64),
            |text| {
                text.trim()
                    .trim_end_matches("frames")
                    .trim_end_matches('f')
                    .trim()
                    .parse::<f64>()
                    .ok()
            },
        )
    }) else {
        return div();
    };
    slider_row(
        view,
        clip_id,
        SliderKey::EnvelopeFrame(index),
        SliderRowSpec {
            id: format!("audio-source-gain-frame-{index}"),
            label: "src",
            tooltip: "source gain point frame · drag or click to type",
            spec,
            value: clamped as f64,
            available: min < max,
            focused_source: true,
        },
        cx,
    )
}

pub(super) fn envelope_gain_row(
    view: &mut EditorView,
    clip_id: ClipId,
    index: usize,
    gain_q16: u32,
    cx: &mut Context<EditorView>,
) -> Div {
    let max = f64::from(MAX_SOURCE_GAIN) / SOURCE_GAIN_UNITY_F64;
    let value = (f64::from(gain_q16.min(MAX_SOURCE_GAIN)) / SOURCE_GAIN_UNITY_F64).clamp(0.0, max);
    let Ok(spec) = NumericSpec::new(0.0, max, value, NumericScale::Linear, 2, Some("×"))
        .and_then(|s| s.with_keyboard_steps(0.1, 0.01))
        .map(|s| {
            s.with_codec(
                |v| format!("{v:.2}×"),
                |text| {
                    text.trim()
                        .trim_end_matches(['×', 'x', 'X'])
                        .trim()
                        .parse::<f64>()
                        .ok()
                },
            )
        })
    else {
        return div();
    };
    slider_row(
        view,
        clip_id,
        SliderKey::EnvelopeGain(index),
        SliderRowSpec {
            id: format!("audio-source-gain-level-{index}"),
            label: "gain",
            tooltip: "source gain multiplier · drag or click to type",
            spec,
            value,
            available: true,
            focused_source: true,
        },
        cx,
    )
}

fn slider_row(
    view: &mut EditorView,
    clip_id: ClipId,
    slider_key: SliderKey,
    row: SliderRowSpec,
    cx: &mut Context<EditorView>,
) -> Div {
    let Some(state) = view.state.as_ref() else {
        return div();
    };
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
                if view.project_generation != key.1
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
                } else {
                    warp_param_command(&state.project, clip_id, slider_key, event.value, multiple)
                };
                match result {
                    Ok(Some(command)) => {
                        if focused_source {
                            super::super::arrangement_audio_panel::controls::queue_focused_source(
                                view, key.1, command,
                            );
                        } else {
                            super::super::arrangement_audio_panel::controls::queue(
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
                    cx.new(|_| super::super::transport::MiniTooltip {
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
pub(super) fn warp_param_command(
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
        .clip(id)
        .ok_or(Invalid("audio clip no longer exists"))?;
    let mode = clip
        .audio_edit()
        .and_then(|edit| edit.domain.warp.as_ref())
        .ok_or(Invalid("enable warp to edit its parameters"))?
        .mode;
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
    let command = if multiple {
        actions::selection_command(project, id, action)?
    } else {
        actions::command(project, id, action)?
    };
    Ok(Some(command))
}

/// Pure typed-command conversion for focused-source warp marker and source-gain
/// envelope `FilledSlider` commits.
pub(super) fn point_command(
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
        .clip(id)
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
