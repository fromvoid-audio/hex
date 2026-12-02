//! Time-range move fragment previews and clip-audition audible marker overlays.
use super::super::*;

impl EditorView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn time_range_move_fragment_overlays(
        &self,
        state: &ViewState,
        track: &Track,
        track_index: usize,
        move_display: Option<&crate::editor::time_selection::TimeRangeMoveDisplay>,
        viewport: Viewport,
        viewport_end: u64,
        grid: &std::rc::Rc<[crate::editor::musical_time::GridLine]>,
        scale_factor: f32,
    ) -> Vec<Div> {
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
                self.timeline_caches
                    .drag_lanes
                    .get(&track_id)
                    .map_or(0.0, |lane| lane.width),
                scale_factor,
                theme::clip_activity_fill(
                    track.color(),
                    fragment.flavor(),
                    false,
                    fragment.active(),
                ),
                &fragment,
                state.waveforms.get(&fragment.asset()),
                viewport,
                viewport_end,
                grid,
                std::rc::Rc::clone(&self.timeline_caches.waveform_geometry_cache),
                format!(
                    "time-move-audio-fragment-{}-{}",
                    track_id.value(),
                    clip.id().value()
                ),
                self.track_body_height(track_id)
                    <= crate::editor::track_layout::HEADER_ONLY_HEIGHT,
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
                self.timeline_caches
                    .drag_lanes
                    .get(&track_id)
                    .map_or(0.0, |lane| lane.width),
                scale_factor,
                theme::clip_activity_fill(track.color(), clip.flavor(), false, clip.active()),
                clip.id(),
                clip.name(),
                clip.active(),
                |start, end, merge| self.loop_note_shapes(&state.project, clip, start, end, merge),
                (selected_start, selected_end),
                (destination_start, destination_end),
                viewport,
                viewport_end,
                grid,
                "time-move-midi-fragment".to_owned(),
                self.track_body_height(track_id)
                    <= crate::editor::track_layout::HEADER_ONLY_HEIGHT,
            );
            if let Some(fragment) = fragment {
                out.push(fragment);
            }
        }
        out
    }

    pub(super) fn audible_clip_move_marker(
        &self,
        track_id: hex_project::TrackId,
        viewport: Viewport,
        scale_factor: f32,
    ) -> Option<Div> {
        if self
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
                .bg(rgb(theme::color(theme::PaletteRole::Primary)))
                .child(
                    div()
                        .debug_selector(|| "clip-audition-audible-label".into())
                        .absolute()
                        .left(px(2.0))
                        .top_0()
                        .px_1()
                        .bg(rgb(theme::color(theme::PaletteRole::Primary)))
                        .text_color(rgb(theme::color(theme::PaletteRole::Background)))
                        .text_xs()
                        .child(theme::text("audible")),
                ),
        )
    }
}
