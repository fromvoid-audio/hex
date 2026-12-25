//! Time-range move fragment previews and clip-audition audible marker overlays.
use super::super::*;
use crate::editor::arrangement_clip_index::IndexedClipKind;

impl EditorView {
    pub(super) fn time_range_move_fragment_overlays(
        &self,
        theme: impl theme::ThemeSource,
        state: &ViewState,
        track: &Track,
        track_index: usize,
        move_display: Option<&crate::editor::time_selection::TimeRangeMoveDisplay>,
        timeline: super::RowOverlayTimeline<'_>,
    ) -> Vec<Div> {
        let theme = theme.active_theme();
        let super::RowOverlayTimeline {
            viewport,
            viewport_end,
            grid,
            scale_factor,
        } = timeline;
        let mut out = Vec::new();
        let track_id = track.id();
        let (source_track, source, mut start, end) = if let Some(display) = move_display {
            let Some(offset) = track_index
                .checked_sub(display.destination_first_index)
                .filter(|_| track_index <= display.destination_last_index)
            else {
                return out;
            };
            let Some(source_track) = display
                .source
                .tracks()
                .get(offset)
                .and_then(|id| state.project.track(*id))
            else {
                return out;
            };
            (
                source_track,
                display.source,
                display.destination_start,
                display.destination_end,
            )
        } else if let Some((pending, end)) = self.keyboard_time_copy_preview() {
            // The committed rows replace their preview before the terminal arrives.
            if pending.source_revision != state.revision
                || !pending.source.tracks().contains(&track_id)
            {
                return out;
            }
            (track, &pending.source, pending.source.end(), end)
        } else {
            return out;
        };
        let mut index = self.timeline_caches.arrangement_clip_index.borrow_mut();
        index.ensure_current(self.project_generation, state);
        let Some(row) = index.track(source_track.id()) else {
            return out;
        };
        let lane = |fill| PassiveFragmentLane {
            lane_width: self
                .timeline_caches
                .drag_lanes
                .get(&track_id)
                .map_or(0.0, |lane| lane.width),
            scale: scale_factor,
            fill,
            viewport,
            viewport_end,
            grid,
            header_only: self.track_body_height(track_id)
                <= crate::editor::track_layout::HEADER_ONLY_HEIGHT,
        };
        while start < end && start < viewport_end {
            let destination = start;
            let Some(next) = start
                .checked_add(source.duration())
                .filter(|next| *next > start)
            else {
                break;
            };
            start = next;
            if start <= viewport.start {
                continue;
            }
            // Look up only the visible source interval, but keep the full
            // intersection for accurate fades, clip edges and MIDI geometry.
            let first = source.start() + viewport.start.saturating_sub(destination);
            let last = source.start() + (start.min(viewport_end) - destination);
            for item in row.candidate_slice(first, last) {
                if item.end <= first {
                    continue;
                }
                let selected_start = item.start.max(source.start());
                let selected_end = item.end.min(source.end());
                if selected_start >= selected_end {
                    continue;
                }
                let destination_start = destination + (selected_start - source.start());
                let destination_end = destination + (selected_end - source.start());
                let fragment = match item.kind {
                    IndexedClipKind::Audio(i) => {
                        let Some(clip) = source_track.clips().get(i) else {
                            continue;
                        };
                        let fill = theme::clip_activity_fill(
                            theme,
                            track.color(),
                            clip.flavor(),
                            false,
                            clip.active(),
                        );
                        passive_audio_fragment(
                            lane(fill),
                            PassiveAudioClip {
                                name: clip.name(),
                                active: clip.active(),
                                source_interval: (selected_start, selected_end),
                                timeline_interval: (destination_start, destination_end),
                            },
                            |visible| self.passive_audio_layers(theme, state, clip, visible, fill),
                            format!(
                                "time-move-audio-fragment-{}-{}",
                                track_id.value(),
                                clip.id().value()
                            ),
                            theme,
                        )
                    }
                    IndexedClipKind::Midi(i) => {
                        let Some(clip) = source_track.midi_clips().get(i) else {
                            continue;
                        };
                        passive_midi_fragment(
                            lane(theme::clip_activity_fill(
                                theme,
                                track.color(),
                                clip.flavor(),
                                false,
                                clip.active(),
                            )),
                            PassiveMidiClip {
                                clip_id: clip.id(),
                                name: clip.name(),
                                active: clip.active(),
                                source_interval: (selected_start, selected_end),
                                timeline_interval: (destination_start, destination_end),
                            },
                            |start, end, merge| {
                                self.loop_note_shapes(&state.project, clip, start, end, merge)
                            },
                            "time-move-midi-fragment".to_owned(),
                            theme,
                        )
                    }
                };
                if let Some(fragment) = fragment {
                    out.push(fragment);
                }
            }
        }
        drop(index);
        if let Some(display) = move_display {
            // The drop replaces everything under the moved range. Time the move
            // takes from this track itself is already gone.
            let destination = (
                display.destination_start.max(viewport.start),
                display.destination_end.min(viewport_end),
            );
            let covered = drop_overlap_spans(state, track, destination, None);
            let taken = moved_source(Some(display), track_id).unwrap_or_default();
            out.extend(
                covered
                    .into_iter()
                    .flat_map(|(start, end)| time_fragments_outside(start, end, taken))
                    .flatten()
                    .enumerate()
                    .map(|(index, span)| {
                        drop_overlap_shade(theme, viewport, span)
                            .debug_selector(move || format!("time-move-overlap-{index}"))
                    }),
            );
        }
        out
    }
}
