//! Time-range move fragment previews and clip-audition audible marker overlays.
use super::super::*;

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
        let Some(display) = move_display else {
            return out;
        };
        let Some(destination_offset) = track_index
            .checked_sub(display.destination_first_index)
            .filter(|_| track_index <= display.destination_last_index)
        else {
            return out;
        };
        let Some(source_track_id) = display.source.tracks().get(destination_offset) else {
            return out;
        };
        let Some(source_track) = state.project.track(*source_track_id) else {
            return out;
        };
        for clip in source_track.clips() {
            let Some((selected_start, selected_end)) =
                clip_intersection(clip, (display.source.start(), display.source.end()))
            else {
                continue;
            };
            let Some(destination_start) = display
                .destination_start
                .checked_add(selected_start - display.source.start())
            else {
                continue;
            };
            let Ok(fragment) = hex_project::preview_clip_fragment_with_tempo(
                clip,
                selected_start,
                selected_end,
                destination_start,
                state.project.tempo_map(),
            ) else {
                continue;
            };
            if let Some(fragment_view) = passive_audio_fragment(
                PassiveFragmentLane {
                    lane_width: self
                        .timeline_caches
                        .drag_lanes
                        .get(&track_id)
                        .map_or(0.0, |lane| lane.width),
                    scale: scale_factor,
                    fill: theme::clip_activity_fill(
                        theme,
                        track.color(),
                        fragment.flavor(),
                        false,
                        fragment.active(),
                    ),
                    viewport,
                    viewport_end,
                    grid,
                    header_only: self.track_body_height(track_id)
                        <= crate::editor::track_layout::HEADER_ONLY_HEIGHT,
                },
                &fragment,
                state.waveforms.get(&fragment.asset()),
                std::rc::Rc::clone(&self.timeline_caches.waveform_geometry_cache),
                format!(
                    "time-move-audio-fragment-{}-{}",
                    track_id.value(),
                    clip.id().value()
                ),
                theme,
            ) {
                out.push(fragment_view);
            }
        }
        for clip in source_track.midi_clips() {
            let Some(preview) = state.midi_preview.get(clip.id()) else {
                continue;
            };
            let selected_start = preview.frame_start.max(display.source.start());
            let selected_end = preview.frame_end.min(display.source.end());
            if selected_start >= selected_end {
                continue;
            }
            let Some(destination_start) = display
                .destination_start
                .checked_add(selected_start - display.source.start())
            else {
                continue;
            };
            let Some(destination_end) =
                destination_start.checked_add(selected_end - selected_start)
            else {
                continue;
            };
            let fragment = passive_midi_fragment(
                PassiveFragmentLane {
                    lane_width: self
                        .timeline_caches
                        .drag_lanes
                        .get(&track_id)
                        .map_or(0.0, |lane| lane.width),
                    scale: scale_factor,
                    fill: theme::clip_activity_fill(
                        theme,
                        track.color(),
                        clip.flavor(),
                        false,
                        clip.active(),
                    ),
                    viewport,
                    viewport_end,
                    grid,
                    header_only: self.track_body_height(track_id)
                        <= crate::editor::track_layout::HEADER_ONLY_HEIGHT,
                },
                PassiveMidiClip {
                    clip_id: clip.id(),
                    name: clip.name(),
                    active: clip.active(),
                    source_interval: (selected_start, selected_end),
                    timeline_interval: (destination_start, destination_end),
                },
                |start, end, merge| self.loop_note_shapes(&state.project, clip, start, end, merge),
                "time-move-midi-fragment".to_owned(),
                theme,
            );
            if let Some(fragment) = fragment {
                out.push(fragment);
            }
        }
        out
    }

    pub(super) fn audible_clip_move_marker(
        &self,
        theme: impl theme::ThemeSource,
        track_id: hex_project::TrackId,
        viewport: Viewport,
        scale_factor: f32,
    ) -> Option<Div> {
        let theme = theme.active_theme();
        if self
            .interaction
            .applied_clip_preview
            .is_none_or(|(_, applied)| applied.destination.existing_track() != Some(track_id))
        {
            return None;
        }
        let (_, frame) = self.audible_clip_move_anchor()?;
        let position = viewport.fraction(frame)?;
        Some(
            div()
                .debug_selector(|| "clip-audition-audible-marker".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(position))
                .w(px(1.0 / scale_factor.max(1.0)))
                .bg(rgb(theme::color_in(theme, theme::PaletteRole::Primary)))
                .child(
                    div()
                        .debug_selector(|| "clip-audition-audible-label".into())
                        .absolute()
                        .left(px(2.0))
                        .top_0()
                        .px_1()
                        .bg(rgb(theme::color_in(theme, theme::PaletteRole::Primary)))
                        .text_color(rgb(theme::color_in(theme, theme::PaletteRole::Background)))
                        .text_xs()
                        .child(theme::text("audible")),
                ),
        )
    }
}
