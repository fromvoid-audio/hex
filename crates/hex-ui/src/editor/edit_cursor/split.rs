//! Scoped canonical split dispatch for Arrangement clips and time selections.

use crate::editor::{EditorMode, EditorView, trim::MIN_CLIP_BEATS};
use gpui::{Context, Window};
use hex_project::{BeatTime, ClipCommand, ClipId, Command, SplitTarget, Track, TrackId};
use hex_session::service::Request;

const SHORT_SPLIT: &str = "split would make a clip shorter than 1/64";

// Check only pieces created by cuts inside a clip. A range can cut both
// edges of one clip, so its middle must also fit. Never discard split audio.
fn short_piece(start: u64, end: u64, cuts: [u64; 2], short: impl Fn(u64, u64) -> bool) -> bool {
    let mut previous = start;
    for cut in cuts {
        if previous < cut && cut < end {
            if short(previous, cut) {
                return true;
            }
            previous = cut;
        }
    }
    previous != start && short(previous, end)
}

fn split_too_short(
    cx: &gpui::App,
    project: &hex_project::Project,
    tracks: &[TrackId],
    only: Option<ClipId>,
    cuts: [u64; 2],
) -> bool {
    let tempo = project.tempo_map();
    let [Ok(left), Ok(right)] = cuts.map(|frame| tempo.frame_to_beat(frame)) else {
        return true;
    };
    // A cut is addressed in whole frames. A legal 1/64 can round down by
    // part of a frame when converted back to beats. Compare at cursor resolution.
    let short = |clip: ClipId, start: BeatTime, end: u64| {
        let minimum = BeatTime::from_raw(start.raw().saturating_add(MIN_CLIP_BEATS));
        let Ok(limit) = tempo.beat_to_frame(minimum) else {
            return true;
        };
        if end >= limit {
            return false;
        }
        if let Ok(frame) = tempo.beat_to_frame(start) {
            crate::diagnostics::record_short_split(cx, clip, cuts, frame, end, limit);
        }
        true
    };
    tracks
        .iter()
        .filter_map(|id| project.track(*id))
        .any(|track| {
            track.clips().iter().any(|clip| {
                only.is_none_or(|id| id == clip.id())
                    && short_piece(
                        clip.start(),
                        clip.start().saturating_add(clip.duration()),
                        cuts,
                        |a, b| {
                            tempo
                                .frame_to_beat(a)
                                .map_or(true, |start| short(clip.id(), start, b))
                        },
                    )
            }) || track.midi_clips().iter().any(|clip| {
                only.is_none_or(|id| id == clip.id())
                    && short_piece(
                        clip.start().raw(),
                        clip.start().raw().saturating_add(clip.length().raw()),
                        [left.raw(), right.raw()],
                        |a, b| {
                            b - a < MIN_CLIP_BEATS
                                && tempo
                                    .beat_to_frame(BeatTime::from_raw(b))
                                    .map_or(true, |end| {
                                        short(clip.id(), BeatTime::from_raw(a), end)
                                    })
                        },
                    )
            })
        })
}

fn track_has_crossing_clip(track: &Track, frame: u64, beat: Option<BeatTime>) -> bool {
    track.clips().iter().any(|clip| {
        frame > clip.start()
            && clip
                .start()
                .checked_add(clip.duration())
                .is_some_and(|end| frame < end)
    }) || beat.is_some_and(|beat| {
        track.midi_clips().iter().any(|clip| {
            beat > clip.start()
                && clip
                    .start()
                    .raw()
                    .checked_add(clip.length().raw())
                    .is_some_and(|end| beat.raw() < end)
        })
    })
}

impl EditorView {
    fn arrangement_split_command(&self, target: SplitTarget) -> Command {
        let command = if let Some(milliseconds) = self.settings.track_defaults.auto_split_fade_ms()
        {
            ClipCommand::SplitWithAutoFade {
                target,
                milliseconds,
            }
        } else {
            match target {
                SplitTarget::Clip { clip, frame } => ClipCommand::SplitClip { clip, frame },
                SplitTarget::Tracks { tracks, frame } => {
                    ClipCommand::SplitTracksAtFrame { tracks, frame }
                }
                SplitTarget::Range(range) => ClipCommand::SplitTimeRange { range },
            }
        };
        Command::from(command)
    }

    pub(in crate::editor) fn split_arrangement_clips(
        &mut self,
        window: &Window,
        cx: &Context<Self>,
    ) {
        if self.mode != EditorMode::Arrangement {
            self.error = Some("split is available in arrangement".into());
            return;
        }
        // Ordinary track headers belong to the same arranger editing scope.
        let arranger_focused = self.focus.is_focused(window) || self.track_header_focused(window);
        if (!arranger_focused && !self.midi_editor.focus.is_focused(window))
            || !self.arrangement_view_change_available(cx)
            || self.device_panel.has_pending_draft(cx)
            || (arranger_focused && self.tracks.automation_view.enabled)
        {
            return;
        }
        if arranger_focused
            && self
                .interaction
                .time_selection
                .is_some_and(|s| s.anchor_frame != s.end_frame)
        {
            let Some(range) = self.content_time_selection() else {
                self.error = Some("time selection is no longer available".into());
                return;
            };
            let Some(state) = &self.state else { return };
            if split_too_short(
                cx,
                &state.project,
                range.tracks(),
                None,
                [range.start(), range.end()],
            ) {
                self.error = Some(SHORT_SPLIT.into());
                return;
            }
            self.cancel_duplicate_chain();
            self.enqueue(Request::Edit(
                self.arrangement_split_command(SplitTarget::Range(range)),
            ));
            return;
        }
        let Some(cursor) = self
            .interaction
            .edit_cursor
            .filter(|cursor| cursor.generation == self.project_generation)
        else {
            self.error = Some("click a track to place the edit cursor".into());
            return;
        };
        let Some(state) = &self.state else {
            return;
        };
        let multi_tracks: Option<Vec<TrackId>> = if self.interaction.time_selection_project_scope {
            Some(
                state
                    .project
                    .tracks()
                    .iter()
                    .map(|track| track.id())
                    .collect(),
            )
        } else if arranger_focused
            && let Some(group) = self.selected_group_lane()
            && cursor.track == Some(group)
        {
            self.group_edit_tracks(group)
        } else if arranger_focused
            && self
                .interaction
                .time_selection
                .is_some_and(|s| s.anchor_frame == cursor.frame && s.end_frame == cursor.frame)
            && let Some((first, last)) = self.time_selection_track_indices()
        {
            let tracks: Vec<TrackId> = state.project.tracks()[first..=last]
                .iter()
                .map(|track| track.id())
                .filter(|id| self.arrangement_track_visible(*id))
                .collect();
            (tracks.len() > 1).then_some(tracks)
        } else {
            None
        };
        if let Some(tracks) = multi_tracks {
            let beat = state.project.tempo_map().frame_to_beat(cursor.frame).ok();
            let has_crossing_clip = tracks
                .iter()
                .filter_map(|id| state.project.track(*id))
                .any(|track| track_has_crossing_clip(track, cursor.frame, beat));
            if !has_crossing_clip {
                self.error = Some("edit cursor must be inside a clip to split".into());
                return;
            }
            if split_too_short(cx, &state.project, &tracks, None, [cursor.frame; 2]) {
                self.error = Some(SHORT_SPLIT.into());
                return;
            }
            self.cancel_duplicate_chain();
            if self.enqueue(Request::Edit(self.arrangement_split_command(
                SplitTarget::Tracks {
                    tracks,
                    frame: cursor.frame,
                },
            ))) {
                self.selected_clip = None;
            }
            return;
        }
        let Some(cursor_track) = cursor.track else {
            self.error = Some("click a track to place the edit cursor for splitting".into());
            return;
        };
        let Some(track) = state.project.track(cursor_track) else {
            self.error = Some("edit cursor track no longer exists".into());
            return;
        };
        let audio = track.clips().iter().filter(|clip| {
            cursor.frame > clip.start()
                && clip
                    .start()
                    .checked_add(clip.duration())
                    .is_some_and(|end| cursor.frame < end)
        });
        let beat = state.project.tempo_map().frame_to_beat(cursor.frame).ok();
        let midi = track.midi_clips().iter().filter(|clip| {
            beat.is_some_and(|beat| {
                beat > clip.start()
                    && clip
                        .start()
                        .raw()
                        .checked_add(clip.length().raw())
                        .is_some_and(|end| beat.raw() < end)
            })
        });
        let mut commands: Vec<(ClipId, Command)> = audio
            .map(|clip| {
                (
                    clip.id(),
                    self.arrangement_split_command(SplitTarget::Clip {
                        clip: clip.id(),
                        frame: cursor.frame,
                    }),
                )
            })
            .chain(midi.filter_map(|clip| {
                beat.map(|beat| {
                    (
                        clip.id(),
                        Command::from(hex_project::MidiCommand::SplitMidiClip {
                            clip: clip.id(),
                            beat,
                        }),
                    )
                })
            }))
            .collect();
        let selected = self
            .selected_clip
            .and_then(|id| commands.iter().position(|(clip, _)| *clip == id))
            .unwrap_or(0);
        if commands.is_empty() {
            self.error = Some("edit cursor must be inside a clip to split".into());
            return;
        }
        let (clip, command) = commands.swap_remove(selected);
        if split_too_short(
            cx,
            &state.project,
            &[cursor_track],
            Some(clip),
            [cursor.frame; 2],
        ) {
            self.error = Some(SHORT_SPLIT.into());
            return;
        }
        self.cancel_duplicate_chain();
        if self.enqueue(Request::Edit(command)) {
            self.selected_clip = Some(clip);
            self.selected_track = Some(cursor_track);
        }
    }
}
