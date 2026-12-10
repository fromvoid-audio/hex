//! Canvas-fast-path track lane clip composition and active interaction overlays.
use super::*;

impl EditorView {
    pub(in crate::editor) fn build_clip_contents(
        &self,
        state: &ViewState,
        track: &Track,
        track_index: usize,
        timeline: ClipViewTimeline<'_>,
        cx: &mut Context<Self>,
    ) -> Div {
        #[cfg(all(test, feature = "ui-test-support"))]
        let _navigation_timer = crate::editor::navigation_metrics::Timer::start(
            crate::editor::navigation_metrics::Stage::ClipModel,
        );
        let ClipViewTimeline {
            viewport,
            grid,
            scale_factor,
            caption_rem_size,
        } = timeline;
        let Some(viewport_end) = viewport.end() else {
            return div().size_full();
        };
        let active_theme = theme::ActiveTheme::get(cx);
        let track_id = track.id();
        let move_display = self
            .time_range_move_display()
            .filter(|_| self.time_range_copy_view().is_none());
        let exclusions = move_exclusions(move_display.as_ref(), track_id, track_index);
        let group_owner = self
            .displayed_clip_drag()
            .filter(|d| !d.copy_modifier.get());
        let group = group_owner.map(|d| d.group.borrow());
        let hides_group_member = |id| {
            group.as_ref().is_some_and(|g| {
                ((g.ids.len() > 1 && !g.previews().is_empty())
                    || self.interaction.pending_clip_move.is_some())
                    && g.ids.binary_search(&id).is_ok()
            })
        };
        // Section focus shows every clip in each visible row. The canonical
        // ID cache cannot yet contain new IDs from a committed copy or paste.
        let is_committed_edit_view = self
            .arrangement_duplicate_view()
            .or_else(|| self.committed_section_copy_view())
            .or_else(|| self.arrangement_paste_view())
            .or_else(|| self.time_range_copy_view())
            .is_some_and(|view| std::ptr::eq(view.as_ref(), state));

        if let Some(snapshot) = self
            .state
            .as_ref()
            .filter(|snapshot| std::ptr::eq(snapshot.as_ref(), state))
            .or_else(|| {
                self.arrangement_duplicate_view()
                    .or_else(|| self.committed_section_copy_view())
                    .or_else(|| self.arrangement_paste_view())
                    .or_else(|| self.time_range_copy_view())
                    .filter(|snapshot| std::ptr::eq(snapshot.as_ref(), state))
            })
            .cloned()
        {
            self.timeline_caches
                .arrangement_clip_index
                .borrow_mut()
                .ensure_current(self.project_generation, &snapshot);

            let has_potential_overlays = exclusions.iter().any(Option::is_some)
                || group.is_some()
                || self.interaction.clip_name_edit.is_some()
                || self.interaction.pending_trim.is_some()
                || self.interaction.active_trim_drag.is_some()
                || self.midi_editor.active_trim_drag.is_some()
                || self.interaction.fade_key_held
                || self.interaction.hovered_fade_clip.is_some()
                || self.interaction.hovered_fade_handle.is_some()
                || self.interaction.active_fade_drag.is_some()
                || self.interaction.pending_fade.is_some()
                || self.interaction.clip_gain.has_displayed()
                || self.audio_detail.clip_controls.gain_preview(self).is_some()
                || self.audio_detail.clip_controls.has_play_start_preview()
                || self.shows_audio_clip_loop_preview()
                || self.shows_midi_clip_loop_preview()
                || self.audio_detail.event.gesture.is_some()
                || self.displayed_arrangement_event_clip().is_some();

            if !has_potential_overlays {
                let canvas = crate::editor::track_lane_canvas::TrackLaneCanvas::new(
                    crate::editor::track_lane_canvas::TrackLaneCanvasSpec {
                        editor: cx.entity(),
                        snapshot,
                        track_id,
                        track_index,
                        viewport,
                        grid: std::rc::Rc::clone(grid),
                        excluded: std::rc::Rc::from([]),
                        is_committed_edit_view,
                    },
                );
                return self.wrap_track_lane_canvas(
                    track_id,
                    viewport,
                    scale_factor,
                    canvas,
                    Vec::new(),
                    cx,
                );
            }

            let mut excluded: Vec<hex_project::ClipId> = Vec::new();
            let mut overlays: Vec<gpui::AnyElement> = Vec::new();
            let mut overlay_fade_foreground = Vec::new();
            let mut overlay_selected_fade_foreground = Vec::new();
            let mut overlay_selected_edges = Vec::new();
            let mut overlay_bars = narrow_clips::Bars::default();

            let visible_entries: Vec<_> = self
                .timeline_caches
                .arrangement_clip_index
                .borrow()
                .track(track_id)
                .map(|idx| idx.candidate_slice(viewport.start, viewport_end).to_vec())
                .unwrap_or_default();

            for entry in visible_entries {
                if entry.end <= viewport.start || entry.start >= viewport_end {
                    continue;
                }
                if hides_group_member(entry.id) {
                    excluded.push(entry.id);
                    continue;
                }
                if !is_committed_edit_view && !self.arrangement_clip_visible(entry.id) {
                    continue;
                }
                match entry.kind {
                    crate::editor::arrangement_clip_index::IndexedClipKind::Audio(i) => {
                        let Some(canonical_clip) = track.clips().get(i) else {
                            continue;
                        };
                        let scope_preview = self.audio_scope_display_clip(canonical_clip, state);
                        let clip = scope_preview.as_ref();
                        let has_scope = !std::ptr::eq(clip, canonical_clip);
                        let has_trim = self
                            .audio_trim_display(track_id, Some(clip.id()))
                            .is_some_and(|(orig, _)| orig.id() == clip.id());
                        let has_exclusions = clip_intersects_exclusions(clip, exclusions);
                        let has_rename = self.clip_name_is_editing(clip.id());
                        let clip_active = self.displayed_clip_active(clip.id(), clip.active());
                        let has_fade_overlay = clip_active
                            && (self.interaction.fade_key_held
                                || self.fade_curve_active(clip.id())
                                || self.interaction.hovered_fade_clip
                                    == Some((self.project_generation, clip.id()))
                                || self
                                    .interaction
                                    .hovered_fade_handle
                                    .and_then(|h| h.in_track(self.project_generation, track_id))
                                    .is_some_and(|(id, _)| id == clip.id())
                                || self.fade_preview(clip.id()).is_some());
                        let has_gain_overlay = self.displayed_clip_gain(clip.id()).is_some()
                            || self.interaction.clip_gain.held();

                        if !(has_scope
                            || has_trim
                            || has_exclusions
                            || has_rename
                            || has_fade_overlay
                            || has_gain_overlay)
                        {
                            continue;
                        }
                        excluded.push(clip.id());
                        if has_exclusions {
                            for fragment in
                                clip_fragments_outside(clip, exclusions, state.project.tempo_map())
                                    .into_iter()
                                    .flatten()
                            {
                                if let Some(fragment_view) = passive_audio_fragment(
                                    PassiveFragmentLane {
                                        lane_width: self
                                            .timeline_caches
                                            .drag_lanes
                                            .get(&track_id)
                                            .map_or(0.0, |lane| lane.width),
                                        scale: scale_factor,
                                        fill: theme::clip_activity_fill(
                                            active_theme,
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
                                    std::rc::Rc::clone(
                                        &self.timeline_caches.waveform_geometry_cache,
                                    ),
                                    format!(
                                        "time-move-audio-residual-{}-{}",
                                        track_id.value(),
                                        fragment.start()
                                    ),
                                    active_theme,
                                ) {
                                    overlays.push(fragment_view.into_any_element());
                                }
                            }
                            continue;
                        }
                        let selected_clip = self.clip_is_selected(clip.id());
                        let (body, foreground, notch) = self.clip_view(
                            state,
                            track_id,
                            clip,
                            ClipViewTimeline {
                                viewport,
                                grid,
                                scale_factor,
                                caption_rem_size,
                            },
                            &mut overlay_bars,
                            cx,
                        );
                        overlays.push(body);
                        if selected_clip
                            && let Some(notch) = notch
                            && let Some(end) = clip.start().checked_add(clip.duration())
                        {
                            let end = end.min(viewport_end);
                            let id = clip.id();
                            let active = self.displayed_clip_active(id, clip.active());
                            let outline = theme::clip_activity_outline(
                                active_theme,
                                active,
                                theme::PaletteRole::Primary,
                            );
                            overlay_selected_edges.push(
                                crate::editor::clip_boundary::trailing_edge(
                                    notch, outline, outline,
                                )
                                .debug_selector(move || {
                                    format!("clip-selected-trailing-{}", id.value())
                                })
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(relative(
                                    (end - viewport.start) as f32 / viewport.length as f32,
                                ))
                                .w(px(1.0 / scale_factor.max(1.0)))
                                .into_any_element(),
                            );
                        }
                        if let Some(foreground) = foreground {
                            if self.selected_clip == Some(clip.id())
                                || self.fade_curve_active(clip.id())
                            {
                                overlay_selected_fade_foreground
                                    .push(foreground.into_any_element());
                            } else {
                                overlay_fade_foreground.push(foreground.into_any_element());
                            }
                        }
                    }
                    crate::editor::arrangement_clip_index::IndexedClipKind::Midi(i) => {
                        let Some(canonical_clip) = track.midi_clips().get(i) else {
                            continue;
                        };
                        let scope_preview = self.midi_scope_display_clip(canonical_clip, state);
                        let clip = scope_preview.as_ref();
                        let has_scope = !std::ptr::eq(clip, canonical_clip);
                        let has_trim = self
                            .midi_trim_display(track_id, Some(clip.id()))
                            .is_some_and(|(orig, _)| orig.id() == clip.id());
                        let has_exclusions = exclusions
                            .into_iter()
                            .flatten()
                            .any(|(es, ee)| es < entry.end && ee > entry.start);
                        let has_rename = self.clip_name_is_editing(clip.id());
                        if !(has_scope || has_trim || has_exclusions || has_rename) {
                            continue;
                        }
                        excluded.push(clip.id());
                        if has_exclusions {
                            let active = self.displayed_clip_active(clip.id(), clip.active());
                            for (fragment_index, interval) in
                                time_fragments_outside(entry.start, entry.end, exclusions)
                                    .into_iter()
                                    .enumerate()
                            {
                                let Some(interval) = interval else {
                                    continue;
                                };
                                if let Some(fragment) = passive_midi_fragment(
                                    PassiveFragmentLane {
                                        lane_width: self
                                            .timeline_caches
                                            .drag_lanes
                                            .get(&track_id)
                                            .map_or(0.0, |lane| lane.width),
                                        scale: scale_factor,
                                        fill: theme::clip_activity_fill(
                                            active_theme,
                                            track.color(),
                                            clip.flavor(),
                                            false,
                                            active,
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
                                        active,
                                        source_interval: interval,
                                        timeline_interval: interval,
                                    },
                                    |start, end, merge| {
                                        self.loop_note_shapes(
                                            &state.project,
                                            clip,
                                            start,
                                            end,
                                            merge,
                                        )
                                    },
                                    format!("time-move-midi-residual-{fragment_index}"),
                                    active_theme,
                                ) {
                                    overlays.push(fragment.into_any_element());
                                }
                            }
                            continue;
                        }
                        // For active MIDI rename, scope or trim preview, mount just that one
                        // clip's live header/shell overlay.
                        if has_rename {
                            let vis_start = entry.start.max(viewport.start);
                            let vis_end = entry.end.min(viewport_end);
                            let left = vis_start.saturating_sub(viewport.start) as f64
                                / viewport.length as f64;
                            let width =
                                vis_end.saturating_sub(vis_start) as f64 / viewport.length as f64;
                            let active = self.displayed_clip_active(clip.id(), clip.active());
                            let header_fill = theme::clip_activity_fill(
                                active_theme,
                                track.color(),
                                clip.flavor(),
                                false,
                                active,
                            );
                            overlays.push(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(relative(left as f32))
                                    .w(relative(width as f32))
                                    .child(self.clip_name_header(
                                        track_id,
                                        clip.id(),
                                        clip.name(),
                                        header_fill,
                                        active,
                                        cx,
                                    ))
                                    .into_any_element(),
                            );
                        } else if has_scope {
                            let tempo = state.project.tempo_map();
                            if let (Ok(start), Some(end)) = (
                                tempo.beat_to_frame(clip.start()),
                                clip.start()
                                    .raw()
                                    .checked_add(clip.length().raw())
                                    .and_then(|raw| {
                                        tempo.beat_to_frame(BeatTime::from_raw(raw)).ok()
                                    }),
                            ) && end > start
                            {
                                let active = self.displayed_clip_active(clip.id(), clip.active());
                                let selected_clip = self.clip_is_selected(clip.id());
                                if let Some(fragment) = passive_midi_fragment(
                                    PassiveFragmentLane {
                                        lane_width: self
                                            .timeline_caches
                                            .drag_lanes
                                            .get(&track_id)
                                            .map_or(0.0, |lane| lane.width),
                                        scale: scale_factor,
                                        fill: theme::clip_activity_fill(
                                            active_theme,
                                            track.color(),
                                            clip.flavor(),
                                            selected_clip,
                                            active,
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
                                        active,
                                        source_interval: (start, end),
                                        timeline_interval: (start, end),
                                    },
                                    |start, end, merge| {
                                        self.loop_note_shapes(
                                            &state.project,
                                            clip,
                                            start,
                                            end,
                                            merge,
                                        )
                                    },
                                    "midi-clip-visual".into(),
                                    active_theme,
                                ) {
                                    overlays.push(fragment.into_any_element());
                                }
                            }
                        } else if has_trim {
                            let vis_start = entry.start.max(viewport.start);
                            let vis_end = entry.end.min(viewport_end);
                            let left = vis_start.saturating_sub(viewport.start) as f64
                                / viewport.length as f64;
                            let width =
                                vis_end.saturating_sub(vis_start) as f64 / viewport.length as f64;
                            let clip_id = clip.id();
                            overlays.push(
                                div()
                                    .id(("midi-trim-source-anchor", clip_id.value()))
                                    .debug_selector(move || {
                                        format!("midi-clip-visual-{}", clip_id.value())
                                    })
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(relative(left as f32))
                                    .w(relative(width as f32))
                                    .into_any_element(),
                            );
                        }
                    }
                }
            }

            if let Some(bars) = overlay_bars.view(track_id) {
                overlays.insert(0, bars.into_any_element());
            }
            overlays.extend(overlay_fade_foreground);
            overlays.extend(overlay_selected_fade_foreground);
            overlays.extend(overlay_selected_edges);

            let canvas = crate::editor::track_lane_canvas::TrackLaneCanvas::new(
                crate::editor::track_lane_canvas::TrackLaneCanvasSpec {
                    editor: cx.entity(),
                    snapshot,
                    track_id,
                    track_index,
                    viewport,
                    grid: std::rc::Rc::clone(grid),
                    excluded: std::rc::Rc::from(excluded),
                    is_committed_edit_view,
                },
            );
            return self.wrap_track_lane_canvas(
                track_id,
                viewport,
                scale_factor,
                canvas,
                overlays,
                cx,
            );
        }
        self.build_fallback_clip_contents(
            state,
            super::fallback_lane::FallbackClipLane {
                track,
                track_id,
                timeline,
                viewport_end,
                exclusions,
                is_committed_edit_view,
            },
            hides_group_member,
            cx,
        )
    }
}
