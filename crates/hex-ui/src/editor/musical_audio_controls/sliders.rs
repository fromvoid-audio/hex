//! Rect-fill `FilledSlider` bindings for warp mode parameters, warp markers,
//! and source gain envelope points. Drafts remain local until commit, which
//! dispatches existing canonical `hex-project` commands through the shared
//! clip-detail pending-edit receipt owner.

use super::actions::{self, Action};
mod commands;
use super::{EditorView, theme};
use commands::slider_row;
#[cfg(all(test, not(feature = "ui-test-support")))]
pub(super) use commands::{point_command, warp_param_command};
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
