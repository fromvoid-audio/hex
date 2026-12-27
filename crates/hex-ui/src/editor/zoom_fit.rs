//! One prior fit viewport per existing view owner, never musical history. Clip
//! changes retire clip-local back state; document replacement retires every view.
use super::{EditorMode, EditorView, Viewport};
use gpui::{Context, Div, Stateful, Window, prelude::*, px};
use hex_project::{BeatTime, ClipId};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Arrange,
    Audio,
    Midi,
}
#[derive(Clone, Copy)]
struct PianoView {
    start: i128,
    span: BeatTime,
    pitch: super::PitchViewport,
    note_fit: bool,
}
pub(super) fn note_rows(low: u8, high: u8) -> Option<super::PitchViewport> {
    let occupied = u16::from(high.checked_sub(low)?) + 1;
    let rows = (occupied + 4).clamp(12, 128) as u8;
    let low = (i16::from(low) - (i16::from(rows) - occupied as i16) / 2)
        .clamp(0, 128 - i16::from(rows)) as u8;
    super::PitchViewport::from_rows(low, rows)
}

fn bounded_piano_view(prior: PianoView, length: u64) -> PianoView {
    let minimum = (BeatTime::ONE.raw() / 16).max(1).min(length.max(1));
    let span = prior
        .span
        .raw()
        .clamp(minimum, super::midi_scene::zoom_limit(length));
    PianoView {
        start: super::midi_scene::clamp_start(prior.start, span),
        span: BeatTime::from_raw(span),
        ..prior
    }
}
struct ArrangeFit {
    generation: u64,
    viewport: Option<Viewport>,
    vertical: Option<super::track_layout::VerticalFitSnapshot>,
}
#[derive(Default)]
pub(super) struct State {
    arrange: Option<ArrangeFit>,
    midi: Option<((u64, ClipId), PianoView)>,
}
impl State {
    pub(super) fn shift_midi_origin(&mut self, generation: u64, clip: ClipId, delta: i128) {
        if let Some((owner, view)) = self.midi.as_mut()
            && *owner == (generation, clip)
        {
            view.start =
                super::midi_scene::clamp_start(view.start.saturating_add(delta), view.span.raw());
        }
    }

    pub(super) fn clear_clip(&mut self) {
        self.midi = None;
    }
}
pub(super) fn interval(a: u64, b: u64, horizon: u64, minimum: u64) -> Option<Viewport> {
    let first = a.min(b).min(horizon);
    let last = a.max(b).min(horizon);
    (last > first && horizon > 0).then(|| {
        Viewport {
            start: first,
            length: (last - first).max(minimum.max(1)).min(horizon),
        }
        .clamp(horizon)
    })
}
impl EditorView {
    fn midi_note_fit(&self) -> Option<PianoView> {
        let source = self.midi_clip()?;
        let length = source.source_length().raw();
        let selected = source
            .notes()
            .iter()
            .any(|note| self.midi_editor.selection.contains(note.id()));
        let mut bounds: Option<(u64, u64, u8, u8)> = None;
        for note in source.notes() {
            if selected && !self.midi_editor.selection.contains(note.id()) {
                continue;
            }
            let start = note.start().raw();
            let end = start.checked_add(note.duration().raw())?;
            let pitch = note.pitch();
            bounds = Some(match bounds {
                Some((a, b, low, high)) => {
                    (a.min(start), b.max(end), low.min(pitch), high.max(pitch))
                }
                None => (start, end, pitch, pitch),
            });
        }
        let Some((start, end, low, high)) = bounds else {
            return Some(PianoView {
                start: 0,
                span: BeatTime::from_raw(length.max(1)),
                pitch: super::PitchViewport::from_rows(54, 12)?,
                note_fit: true,
            });
        };
        // Keep short notes readable and leave a modest margin around longer
        // phrases. Blank viewport space never extends the authored source.
        let minimum = (BeatTime::ONE.raw() / 16).max(1);
        let padding = (end - start).div_ceil(20).max(minimum);
        let time = interval(
            start.saturating_sub(padding),
            end.saturating_add(padding),
            super::midi_scene::zoom_limit(length),
            minimum,
        )?;
        Some(PianoView {
            start: i128::from(time.start),
            span: BeatTime::from_raw(time.length),
            pitch: note_rows(low, high)?,
            note_fit: true,
        })
    }
    fn remember_midi_fit(&mut self) {
        let Some(clip) = self.detail_clip_id() else {
            return;
        };
        let current = PianoView {
            start: self.midi_editor.piano_beat_start,
            span: self.midi_editor.piano_beat_span,
            pitch: self.midi_editor.piano_pitch,
            note_fit: self.midi_editor.piano_pitch_note_fit,
        };
        self.timeline_nav.zoom_fit.midi = Some(((self.project_generation, clip), current));
    }
    /// Manual fit calculation; the caller owns when to retain back state.
    pub(super) fn fit_midi_interval(&mut self, range: (u64, u64), remember: bool) -> bool {
        let Some(length) = self.midi_clip().map(|clip| clip.source_length().raw()) else {
            return false;
        };
        let minimum = (BeatTime::ONE.raw() / 16).max(1).min(length.max(1));
        let Some(viewport) = interval(
            range.0,
            range.1,
            super::midi_scene::zoom_limit(length),
            minimum,
        ) else {
            return false;
        };
        if (
            self.midi_editor.piano_beat_start,
            self.midi_editor.piano_beat_span.raw(),
        ) == (i128::from(viewport.start), viewport.length)
        {
            return false;
        }
        if remember {
            self.remember_midi_fit();
        }
        self.cancel_midi_note_gesture();
        self.midi_editor.piano_zoom_wheel_accum = 0.0;
        self.midi_editor.piano_beat_start = i128::from(viewport.start);
        self.midi_editor.piano_beat_span = BeatTime::from_raw(viewport.length);
        true
    }
    pub(super) fn reconcile_zoom_fit(&mut self) {
        if self
            .timeline_nav
            .zoom_fit
            .arrange
            .as_ref()
            .is_some_and(|prior| prior.generation != self.project_generation)
        {
            self.timeline_nav.zoom_fit.arrange = None;
        }
        if self.timeline_nav.zoom_fit.midi.is_some_and(|(owner, _)| {
            owner.0 != self.project_generation
                || self.detail_clip_id() != Some(owner.1)
                || self.midi_clip().is_none()
        }) {
            self.timeline_nav.zoom_fit.midi = None;
        }
    }
    pub(super) fn zoom_fit_toggle_key(&mut self, window: &Window, cx: &Context<Self>) -> bool {
        if self.track_resize_active()
            || self.recording.computer_keyboard.enabled
            || self.tracks.name.is_editing()
            || self.interaction.clip_name_edit.is_some()
            || self.project_tempo_editing(cx)
            || self.gain_numeric_editing(cx)
            || self.clip_numeric_editing(cx)
            || self.has_blocking_overlay()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.device_panel.preset_dialog_open
            || window
                .context_stack()
                .iter()
                .any(|c| c.contains("hex_text_editing") || c.contains("hex_text_input"))
        {
            return false;
        }
        let target = if self.midi_editor.focus.is_focused(window) {
            Target::Midi
        } else if self.audio_detail.focus.is_focused(window) {
            Target::Audio
        } else if (self.focus.is_focused(window) || self.track_header_focused(window))
            && self.mode == EditorMode::Arrangement
        {
            Target::Arrange
        } else {
            return false;
        };
        self.reconcile_zoom_fit();
        let back = self.zoom_back_available(target);
        self.apply_zoom_fit(target, back)
    }
    fn zoom_back_available(&self, target: Target) -> bool {
        match target {
            Target::Arrange => self
                .timeline_nav
                .zoom_fit
                .arrange
                .as_ref()
                .is_some_and(|prior| prior.generation == self.project_generation),
            Target::Midi => self.timeline_nav.zoom_fit.midi.is_some_and(|(owner, _)| {
                owner.0 == self.project_generation && self.detail_clip_id() == Some(owner.1)
            }),
            Target::Audio => self.event_zoom_back_available(),
        }
    }
    pub(super) fn apply_zoom_fit(&mut self, target: Target, back: bool) -> bool {
        if target == Target::Arrange && self.track_resize_active() {
            return false;
        }
        self.reconcile_zoom_fit();
        if target == Target::Audio {
            return self.event_fit_selection(back);
        }
        if target == Target::Midi {
            let Some(clip) = self.detail_clip_id() else {
                return false;
            };
            let Some(length) = self.midi_clip().map(|c| c.source_length().raw()) else {
                return false;
            };
            let next = if back {
                let Some((owner, prior)) = self.timeline_nav.zoom_fit.midi.take() else {
                    return false;
                };
                if owner != (self.project_generation, clip) {
                    return false;
                }
                bounded_piano_view(prior, length)
            } else {
                let Some(next) = self.midi_note_fit() else {
                    return false;
                };
                if (
                    self.midi_editor.piano_beat_start,
                    self.midi_editor.piano_beat_span,
                    self.midi_editor.piano_pitch,
                ) == (next.start, next.span, next.pitch)
                {
                    return false;
                }
                self.remember_midi_fit();
                next
            };
            self.cancel_midi_note_gesture();
            self.midi_editor.piano_zoom_wheel_accum = 0.0;
            self.midi_editor.piano_beat_start = next.start;
            self.midi_editor.piano_beat_span = next.span;
            self.midi_editor.piano_pitch = next.pitch;
            self.midi_editor.piano_pitch_note_fit = next.note_fit;
            return true;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let current = self.visible_viewport(state.timeline_frames);
        let horizon = if back {
            self.viewport_horizon(state.timeline_frames)
        } else {
            self.normal_navigation_horizon(state.timeline_frames)
        };
        let next = if back {
            let Some(prior) = self.timeline_nav.zoom_fit.arrange.take() else {
                return false;
            };
            if prior.generation != self.project_generation {
                return false;
            }
            // Back is an explicit restoration, rather than scrolling into a
            // retired tail. Retain exactly the saved view when content shrank.
            let viewport = prior
                .viewport
                .map(|viewport| viewport.clamp(horizon.max(viewport.end().unwrap_or(horizon))));
            if let Some(vertical) = prior.vertical {
                self.restore_vertical_fit(vertical);
            }
            viewport
        } else {
            let project = &state.project;
            let audio_range = |c: &hex_project::Clip| {
                c.start()
                    .checked_add(c.duration())
                    .map(|end| (c.start(), end))
            };
            let midi_range = |c: &hex_project::MidiClip| {
                let end =
                    BeatTime::from_raw(c.start().raw().checked_add(c.arrangement_length().raw())?);
                Some((
                    project.tempo_map().beat_to_frame(c.start()).ok()?,
                    project.tempo_map().beat_to_frame(end).ok()?,
                ))
            };
            let clip_range = |id| {
                project
                    .clip(id)
                    .and_then(audio_range)
                    .or_else(|| project.midi_clip(id).and_then(midi_range))
            };
            let automation = self.automation_zoom_range();
            let range = automation
                .map(|(start, end, _)| (start, end))
                .or_else(|| self.selected_time_span())
                .or_else(|| self.selected_clip.and_then(clip_range))
                .or_else(|| {
                    self.timeline_nav.sections.selected.and_then(|id| {
                        let section = project.arrangement_section(id)?;
                        Some((
                            project.tempo_map().beat_to_frame(section.start()).ok()?,
                            project.tempo_map().beat_to_frame(section.end()).ok()?,
                        ))
                    })
                })
                .or_else(|| {
                    project
                        .tracks()
                        .iter()
                        .flat_map(|t| {
                            t.clips()
                                .iter()
                                .filter_map(audio_range)
                                .chain(t.midi_clips().iter().filter_map(midi_range))
                        })
                        .chain(project.arrangement_sections().iter().filter_map(|section| {
                            Some((
                                project.tempo_map().beat_to_frame(section.start()).ok()?,
                                project.tempo_map().beat_to_frame(section.end()).ok()?,
                            ))
                        }))
                        .fold(None, |bounds, (a, b)| {
                            Some(bounds.map_or((a, b), |(first, last): (u64, u64)| {
                                (first.min(a), last.max(b))
                            }))
                        })
                });
            let (a, b) = range.unwrap_or((0, horizon));
            // Explicit fitting can restore an empty selected interval beyond
            // shortened content. Ordinary scrolling still obeys retired bounds.
            let target_horizon = horizon.max(a).max(b);
            let Some(next) = interval(a, b, target_horizon, 1) else {
                return false;
            };
            let members = automation
                .map(|(_, _, track)| track.into_iter().collect())
                .or_else(|| {
                    self.normalized_time_selection()
                        .map(|range| range.tracks().to_vec())
                })
                .unwrap_or_else(|| {
                    let clips: std::collections::BTreeSet<_> =
                        self.selected_clip_ids().into_iter().collect();
                    let owners: Vec<_> = project
                        .tracks()
                        .iter()
                        .filter(|_| !clips.is_empty())
                        .filter(|track| {
                            track.clips().iter().any(|clip| clips.contains(&clip.id()))
                                || track
                                    .midi_clips()
                                    .iter()
                                    .any(|clip| clips.contains(&clip.id()))
                        })
                        .map(|track| track.id())
                        .collect();
                    if !owners.is_empty() {
                        return owners;
                    }
                    let selected = self.selected_track_ids();
                    if selected.is_empty() {
                        project.tracks().iter().map(|track| track.id()).collect()
                    } else {
                        selected
                    }
                });
            let same_horizontal =
                next == current && target_horizon == self.viewport_horizon(state.timeline_frames);
            let vertical = self.capture_vertical_fit();
            let changed_vertical = self.fit_tracks_vertically(&members);
            if same_horizontal && !changed_vertical {
                return false;
            }
            self.timeline_nav.zoom_fit.arrange = Some(ArrangeFit {
                generation: self.project_generation,
                viewport: Some(current),
                vertical,
            });
            Some(next)
        };
        if let Some(next) = next {
            self.install_arranger_navigation(next);
        } else {
            self.clear_retained_navigation();
            self.viewport = None;
        }
        self.interaction.zoom_wheel_accum = 0.0;
        true
    }
    pub(super) fn zoom_fit_button(
        &self,
        target: Target,
        back: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = match (target, back) {
            (Target::Arrange, false) => "arrange-zoom-fit",
            (Target::Arrange, true) => "arrange-zoom-back",
            (Target::Midi, false) => "midi-zoom-fit",
            (Target::Midi, true) => "midi-zoom-back",
            (Target::Audio, false) => "audio-zoom-fit",
            (Target::Audio, true) => "audio-zoom-back",
        };
        let enabled = self.state.is_some()
            && (target != Target::Arrange || self.mode == EditorMode::Arrangement)
            && (!back || self.zoom_back_available(target));
        let generation = self.project_generation;
        let clip = self.detail_clip_id();
        super::waveform::button(
            &*cx,
            if back { "↶" } else { "⤢" },
            if back {
                "zoom back · z"
            } else if target == Target::Arrange {
                "fit time and selected tracks · z"
            } else if target == Target::Midi {
                "fit selected notes or all notes · z"
            } else {
                "fit time selection or clip/content · z"
            },
            (id, 0),
        )
        .debug_selector(move || id.into())
        .opacity(if enabled { 1.0 } else { 0.35 })
        .when(!enabled, |el| el.cursor_default())
        .on_click(cx.listener(move |view, _, window, cx| {
            if !enabled
                || generation != view.project_generation
                || (target != Target::Arrange && clip != view.detail_clip_id())
            {
                return;
            }
            if view.apply_zoom_fit(target, back) {
                cx.notify();
            }
            match target {
                Target::Arrange => view.focus.focus(window),
                Target::Midi => view.midi_editor.focus.focus(window),
                Target::Audio => view.audio_detail.focus.focus(window),
            }
        }))
        .w(px(21.0))
    }
}
#[cfg(all(test, feature = "ui-test-support"))]
#[path = "zoom_fit_ui_tests.rs"]
mod tests;

#[cfg(all(test, not(feature = "ui-test-support")))]
mod unit_tests {
    use super::{Viewport, interval};

    #[test]
    fn fit_interval_normalizes_bounds_and_handles_empty_minimum_and_overflow_limits() {
        assert_eq!(
            interval(9, 3, 12, 1),
            Some(Viewport {
                start: 3,
                length: 6
            })
        );
        assert_eq!(
            interval(0, 1, 16, 4),
            Some(Viewport {
                start: 0,
                length: 4
            })
        );
        assert_eq!(interval(9, 9, 12, 1), None);
        assert_eq!(interval(0, 1, 0, 1), None);
        assert_eq!(
            interval(u64::MAX - 1, u64::MAX, u64::MAX, 8),
            Some(Viewport {
                start: u64::MAX - 8,
                length: 8
            })
        );
    }
}
