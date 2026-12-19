//! Mirror arranger time drags in the clip editor's local clock. Keep focus
//! in the arranger and fit the existing viewport only on release. A wrapped
//! selection can visit disjoint source intervals. In that case fit the whole
//! cycle (or unlooped source) without making unrelated material an editable time selection.
use super::{EditorView, midi_source_controls::SourceValues};
use hex_project::{BeatTime, Clip, MidiClip, TempoMap};

/// Source-beat clip editor range for an Arrangement frame range over a MIDI
/// placement. Only a single contiguous interval is editable.
fn midi_source_range(
    tempo: &TempoMap,
    placement: &MidiClip,
    range: (u64, u64),
) -> Option<(u64, u64)> {
    let start = tempo.beat_to_frame(placement.start()).ok()?;
    let end = tempo
        .beat_to_frame(BeatTime::from_raw(
            placement
                .start()
                .raw()
                .checked_add(placement.arrangement_length().raw())?,
        ))
        .ok()?;
    let elapsed = |frame| {
        if frame <= start {
            return Some(BeatTime::ZERO);
        }
        if frame >= end {
            return Some(placement.arrangement_length());
        }
        let beat = tempo.frame_to_beat(frame).ok()?;
        Some(BeatTime::from_raw(
            beat.raw().saturating_sub(placement.start().raw()),
        ))
    };
    let playback = placement
        .source()
        .playback_for_duration(placement.arrangement_length())
        .and_then(|playback| playback.with_playback_offset(placement.playback_offset()))
        .ok()?;
    let [Some(interval), None] = playback
        .source_ranges_at_elapsed(elapsed(range.0)?..elapsed(range.1)?)
        .ok()?
    else {
        return None;
    };
    Some((interval.start.raw(), interval.end.raw()))
}

/// Root-clock clip editor range for an Arrangement frame range over an audio
/// placement. Only a single contiguous interval is editable.
fn audio_root_range(tempo: &TempoMap, clip: &Clip, range: (u64, u64)) -> Option<(u64, u64)> {
    let projection = hex_project::AudioViewProjection::new(clip, tempo).ok()?;
    let [Some(interval), None] = projection.root_ranges_for_frames(range.0..range.1).ok()? else {
        return None;
    };
    super::audio_event_editor::raw_repeat_range(clip, interval.start, interval.end)
}

impl EditorView {
    /// Whole-clip selection fits the visible detail pane once. The user can
    /// still navigate freely until their next explicit clip selection.
    pub(super) fn fit_clip_editor_to_selected_clip(&mut self) {
        if !self.audio_detail.clip_view_open || self.device_panel.active {
            return;
        }
        let Some(clip) = self.detail_clip_id() else {
            return;
        };
        if let Some(values) = self
            .state
            .as_ref()
            .and_then(|state| SourceValues::for_clip(&state.project, clip))
        {
            self.fit_midi_interval(
                values.active_loop().unwrap_or((0, values.source_length)),
                false,
            );
        } else if self.mode == super::EditorMode::Arrangement {
            self.fit_selected_audio_clip();
        }
    }

    pub(super) fn clear_mirrored_clip_range(&mut self) {
        self.mirror_audio_range(None);
        if self.midi_editor.time_selection.arranger_range {
            self.clear_midi_time_selection();
        }
    }

    /// Reuse the anchor lane during a drag. The clip editor subject is the
    /// clip under the press, even when the pointer extends onto another lane.
    pub(super) fn sync_clip_editor_time_selection(&mut self, fit: bool) {
        let Some(selection) = self.interaction.time_selection else {
            return;
        };
        let Some(track) = selection.anchor_track else {
            return;
        };
        let a = selection.anchor_frame;
        let b = selection.end_frame;
        if a == b {
            self.clear_mirrored_clip_range();
            return;
        }
        let frames = (a.min(b), a.max(b));
        let Some(clip) = self.detail_clip_id() else {
            return;
        };
        let Some(project) = self.state.as_ref().map(|state| &state.project) else {
            return;
        };
        let Some(track) = project.track(track) else {
            return;
        };
        if let Some(placement) = track.midi_clips().iter().find(|c| c.id() == clip) {
            let whole = SourceValues::from_clip(placement)
                .active_loop()
                .unwrap_or((0, placement.source().source_length().raw()));
            let source = midi_source_range(project.tempo_map(), placement, frames);
            if let Some((start, end)) = source {
                if self.midi_time_selection_bounds() != source
                    || !self.midi_editor.time_selection.arranger_range
                {
                    if let Err(error) = self.select_midi_time_range(clip, start, end) {
                        self.error = Some(error.into());
                        return;
                    }
                    self.midi_editor.time_selection.arranger_range = true;
                }
            } else {
                self.clear_mirrored_clip_range();
            }
            if fit {
                self.fit_midi_interval(source.unwrap_or(whole), false);
            }
            return;
        }
        let Some(audio) = track.clips().iter().find(|c| c.id() == clip) else {
            return;
        };
        let root = audio_root_range(project.tempo_map(), audio, frames);
        let viewport = fit.then(|| {
            root.unwrap_or_else(|| {
                let edit = audio.audio_event_root();
                super::audio_event_editor::loop_fit_bounds(&edit)
                    .unwrap_or_else(|| super::audio_event_editor::editor_bounds(&edit))
            })
        });
        self.mirror_audio_range(root);
        if let Some(viewport) = viewport {
            self.fit_audio_interval(viewport, false);
        }
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    use hex_project::{Command, Created, Editor, Project};

    fn beats(quarters: u64) -> BeatTime {
        BeatTime::from_quarters(quarters).unwrap()
    }

    fn editor() -> Editor {
        Editor::new(Project::new(48_000).unwrap(), 8).unwrap()
    }

    /// A 4-beat MIDI placement at beat 1 (24 000 frames at 120 bpm); with
    /// `looping`, its 1-beat source loop repeats four times.
    fn midi(looping: bool) -> (Editor, hex_project::ClipId) {
        let mut editor = editor();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ONE,
                length: beats(4),
            }))
            .unwrap()
        else {
            panic!("clip");
        };
        if looping {
            editor
                .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
                    clip,
                    source_length: BeatTime::ONE,
                    source_start: BeatTime::ZERO,
                    loop_start: BeatTime::ZERO,
                    loop_end: BeatTime::ONE,
                    looping: true,
                    length: beats(4),
                }))
                .unwrap();
        }
        (editor, clip)
    }

    #[test]
    fn midi_selection_maps_through_tempo_into_source_beats_and_clamps_to_the_clip() {
        let (editor, clip) = midi(false);
        let project = editor.project();
        let placement = project.midi_clip(clip).unwrap();
        let tempo = project.tempo_map();
        let frame = |beat: BeatTime| tempo.beat_to_frame(beat).unwrap();
        let half = BeatTime::ONE.raw() / 2;
        // Beats 2..3 on the timeline are source beats 1..2 of a clip at beat 1.
        assert_eq!(
            midi_source_range(tempo, placement, (frame(beats(2)), frame(beats(3)))),
            Some((BeatTime::ONE.raw(), beats(2).raw()))
        );
        // A range starting before the clip clamps to its start.
        assert_eq!(
            midi_source_range(
                tempo,
                placement,
                (0, frame(BeatTime::from_raw(BeatTime::ONE.raw() + half)))
            ),
            Some((0, half))
        );
        assert_eq!(
            midi_source_range(tempo, placement, (0, frame(BeatTime::ONE))),
            None
        );
    }

    #[test]
    fn looped_midi_selection_folds_into_the_loop_or_fits_the_whole_cycle() {
        let (editor, clip) = midi(true);
        let project = editor.project();
        let placement = project.midi_clip(clip).unwrap();
        let tempo = project.tempo_map();
        let frame = |raw: u64| tempo.beat_to_frame(BeatTime::from_raw(raw)).unwrap();
        let one = BeatTime::ONE.raw();
        let quarter = one / 4;
        // The third repeat's middle half folds onto source 0.25..0.75.
        assert_eq!(
            midi_source_range(
                tempo,
                placement,
                (frame(3 * one + quarter), frame(4 * one - quarter))
            ),
            Some((quarter, one - quarter))
        );
        // A wrap must not select unvisited source material.
        assert_eq!(
            midi_source_range(
                tempo,
                placement,
                (frame(2 * one - quarter), frame(2 * one + quarter))
            ),
            None
        );
        assert_eq!(
            midi_source_range(tempo, placement, (frame(2 * one), frame(4 * one + quarter))),
            Some((0, one))
        );
    }

    #[test]
    fn audio_selection_maps_to_root_positions_and_follows_a_looped_placement() {
        let mut editor = editor();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "a".into(),
                path: "missing.wav".into(),
                sample_rate: 48_000,
                frames: 96_000,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        let audio = |editor: &Editor| editor.project().clip(clip).unwrap().clone();
        let tempo = editor.project().tempo_map().clone();
        assert_eq!(
            audio_root_range(&tempo, &audio(&editor), (24_000, 48_000)),
            Some((24_000, 48_000))
        );
        assert_eq!(
            audio_root_range(&tempo, &audio(&editor), (90_000, 200_000)),
            Some((90_000, 96_000)),
            "the range clamps to the placement"
        );
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipLooping {
                clip,
                looping: true,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEndBy {
                clip,
                frames: 96_000,
            }))
            .unwrap();
        let looped = audio(&editor);
        assert_eq!(looped.duration(), 192_000);
        let edit = looped.audio_event_root();
        assert_eq!(
            super::super::audio_event_editor::loop_fit_bounds(&edit),
            Some((0, 96_000))
        );
        assert_eq!(
            audio_root_range(&tempo, &looped, (100_000, 120_000)),
            Some((4_000, 24_000))
        );
        assert_eq!(
            audio_root_range(&tempo, &looped, (90_000, 100_000)),
            None,
            "a selection across the seam has two disjoint pieces"
        );
        assert_eq!(
            audio_root_range(&tempo, &looped, (0, 192_000)),
            Some((0, 96_000))
        );
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests {
    use super::super::clip_drag_ui_test::{audio_project, editor_window, midi_project};
    use super::BeatTime;
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px};
    use std::sync::Arc;

    /// Drag a free (unsnapped) time selection over `fractions` of the lane.
    fn drag(
        visual: &mut VisualTestContext,
        track: hex_project::TrackId,
        fractions: (f32, f32),
        held: impl FnOnce(&mut VisualTestContext),
    ) {
        let lane = visual
            .debug_bounds(Box::leak(
                format!("arrangement-lane-{}", track.value()).into_boxed_str(),
            ))
            .expect("lane");
        let at = |fraction: f32| {
            point(
                lane.origin.x + lane.size.width * fraction,
                lane.origin.y + px(22.0),
            )
        };
        let free = Modifiers {
            platform: true,
            ..Default::default()
        };
        visual.simulate_mouse_down(at(fractions.0), MouseButton::Left, free);
        visual.simulate_mouse_move(at(fractions.1), MouseButton::Left, free);
        visual.run_until_parked();
        held(visual);
        visual.simulate_mouse_up(at(fractions.1), MouseButton::Left, free);
        visual.run_until_parked();
    }

    fn click_header(visual: &mut VisualTestContext, clip: hex_project::ClipId) {
        let header = visual
            .debug_bounds(Box::leak(
                format!("clip-name-{}", clip.value()).into_boxed_str(),
            ))
            .expect("clip header");
        visual.simulate_click(header.center(), Modifiers::default());
        visual.run_until_parked();
    }

    #[gpui::test]
    fn dragged_selection_fits_the_piano_roll_to_the_selected_source_beats(cx: &mut TestAppContext) {
        let (project, source, _, clip) = midi_project();
        let (_, preview) =
            hex_engine::compile::project_with_midi_preview(&project, &Default::default())
                .expect("midi preview");
        let (handle, editor) = editor_window(cx, project, Arc::new(preview));
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        // Lane fractions of the 384 000-frame view: beats 2..3 of a clip at beat 1.
        click_header(&mut visual, clip);
        drag(&mut visual, source, (0.1875, 0.125), |visual| {
            editor.read_with(visual, |view, _| {
                assert_eq!(
                    view.midi_time_selection_bounds(),
                    Some((BeatTime::ONE.raw(), 2 * BeatTime::ONE.raw()))
                );
            });
        });
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.detail_clip_id(), Some(clip));
            let range = view.normalized_time_selection().expect("selection");
            let project = &view.state.as_ref().unwrap().project;
            let expected = super::midi_source_range(
                project.tempo_map(),
                project.midi_clip(clip).unwrap(),
                (range.start(), range.end()),
            )
            .expect("mapped");
            assert!(expected.0 > 0 && expected.1 > expected.0);
            assert_eq!(view.midi_time_selection_bounds(), Some(expected));
            assert_eq!(
                (
                    view.midi_editor.piano_beat_start,
                    view.midi_editor.piano_beat_span.raw()
                ),
                (i128::from(expected.0), expected.1 - expected.0)
            );
        });
        click_header(&mut visual, clip);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_clip, Some(clip));
            assert!(view.midi_time_selection_bounds().is_none());
            assert_eq!(
                (
                    view.midi_editor.piano_beat_start,
                    view.midi_editor.piano_beat_span.raw()
                ),
                (0, 4 * BeatTime::ONE.raw())
            );
        });
        editor.update(&mut visual, |view, cx| {
            assert!(view.fit_midi_interval((BeatTime::ONE.raw(), 2 * BeatTime::ONE.raw()), false));
            cx.notify();
        });
        visual.run_until_parked();
        click_header(&mut visual, clip);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                (
                    view.midi_editor.piano_beat_start,
                    view.midi_editor.piano_beat_span.raw()
                ),
                (0, 4 * BeatTime::ONE.raw())
            );
        });
        editor.update(&mut visual, |view, cx| {
            view.audio_detail.clip_view_open = false;
            assert!(view.fit_midi_interval((BeatTime::ONE.raw(), 2 * BeatTime::ONE.raw()), false));
            cx.notify();
        });
        visual.run_until_parked();
        click_header(&mut visual, clip);
        editor.read_with(&visual, |view, _| {
            assert!(!view.audio_detail.clip_view_open);
            assert_eq!(
                (
                    view.midi_editor.piano_beat_start,
                    view.midi_editor.piano_beat_span.raw()
                ),
                (i128::from(BeatTime::ONE.raw()), BeatTime::ONE.raw())
            );
        });
    }

    #[gpui::test]
    fn dragged_selection_fits_the_audio_editor_to_the_selected_root_range(cx: &mut TestAppContext) {
        let (project, source, _, clip) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        click_header(&mut visual, clip);
        drag(&mut visual, source, (0.0625, 0.125), |visual| {
            assert!(visual.debug_bounds("audio-event-range-handle").is_some());
            visual.update(|window, cx| {
                let view = editor.read(cx);
                assert!(view.focus.is_focused(window));
                assert_eq!(view.audio_loop_time_selection(), Some((24_000, 48_000)));
            });
        });
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.detail_clip_id(), Some(clip));
            let range = view.normalized_time_selection().expect("selection");
            let project = &view.state.as_ref().unwrap().project;
            let audio = project.clip(clip).unwrap();
            let root = audio.audio_event_root();
            let whole = super::super::audio_event_editor::editor_bounds(&root);
            let (from, to) =
                super::audio_root_range(project.tempo_map(), audio, (range.start(), range.end()))
                    .expect("mapped");
            assert!(from > 0);
            assert_eq!(
                view.audio_loop_time_selection(),
                Some((range.start(), range.end()))
            );
            let first = root
                .root_frame_at(whole.0, project.tempo_map())
                .expect("first");
            let viewport = view.event_viewport(&root);
            assert_eq!(
                (viewport.start, viewport.length),
                (
                    root.root_frame_at(from, project.tempo_map()).unwrap() - first,
                    root.root_frame_at(to, project.tempo_map()).unwrap()
                        - root.root_frame_at(from, project.tempo_map()).unwrap()
                )
            );
        });
        click_header(&mut visual, clip);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_clip, Some(clip));
            assert!(view.audio_loop_time_selection().is_none());
            let root = view
                .state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .audio_event_root();
            let viewport = view.event_frame_window(&root);
            assert_eq!((viewport.start, viewport.length), (0, 96_000));
        });
    }

    #[gpui::test]
    fn selecting_audio_in_source_view_fits_its_crop(cx: &mut TestAppContext) {
        use hex_project::{Command, Editor};

        let (project, _, _, clip) = audio_project();
        let mut model = Editor::new(project, 8).unwrap();
        model
            .execute(Command::from(hex_project::ClipCommand::TrimClip {
                clip,
                start: 12_000,
                duration: 48_000,
                source_offset: 12_000,
                source_length: 48_000,
            }))
            .unwrap();
        let (handle, editor) = editor_window(cx, model.project().clone(), Arc::default());
        editor.update(cx, |view, cx| {
            view.audio_detail.event.source_view = true;
            cx.notify();
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        click_header(&mut visual, clip);
        editor.read_with(&visual, |view, _| {
            let viewport = view.audio_source_viewport();
            assert_eq!((viewport.start, viewport.length), (12_000, 48_000));
        });
    }
}
