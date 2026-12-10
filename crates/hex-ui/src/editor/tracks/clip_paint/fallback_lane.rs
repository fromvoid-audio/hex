//! Non-canvas fallback track lane clip builder for audio and MIDI clips.
use super::*;

pub(super) struct FallbackClipLane<'a> {
    pub track: &'a Track,
    pub track_id: hex_project::TrackId,
    pub timeline: ClipViewTimeline<'a>,
    pub viewport_end: u64,
    pub exclusions: [Option<(u64, u64)>; 2],
    pub is_committed_edit_view: bool,
}

impl EditorView {
    pub(super) fn build_fallback_clip_contents(
        &self,
        state: &ViewState,
        lane: FallbackClipLane<'_>,
        hides_group_member: impl Fn(hex_project::ClipId) -> bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let FallbackClipLane {
            track,
            track_id,
            timeline,
            viewport_end,
            exclusions,
            is_committed_edit_view,
        } = lane;
        let ClipViewTimeline {
            viewport,
            grid,
            scale_factor,
            caption_rem_size,
        } = timeline;
        let active_theme = theme::ActiveTheme::get(cx);
        let mut clip_area = div().size_full().relative();
        let mut fade_foreground = Vec::new();
        let mut selected_fade_foreground = Vec::new();
        let mut selected_edges = Vec::new();
        let mut bars = narrow_clips::Bars::default();
        for canonical_clip in track.clips() {
            let scope_preview = self.audio_scope_display_clip(canonical_clip, state);
            let clip = scope_preview.as_ref();
            if hides_group_member(clip.id())
                || (!is_committed_edit_view
                    && std::ptr::eq(clip, canonical_clip)
                    && !self.arrangement_clip_visible(clip.id()))
            {
                continue;
            }
            let Some(end) = clip.start().checked_add(clip.duration()) else {
                continue;
            };
            let display = self
                .interaction
                .pending_trim
                .as_ref()
                .and_then(|_| self.audio_trim_display(track_id, Some(clip.id())));
            let display_clip = display.as_ref().map_or(clip, |(_, preview)| preview);
            let Some(display_end) = display_clip.start().checked_add(display_clip.duration())
            else {
                continue;
            };
            if display_clip.start() >= viewport_end || display_end <= viewport.start {
                continue;
            }
            let selected_clip = self.clip_is_selected(clip.id());
            if clip_intersects_exclusions(clip, exclusions) {
                for fragment in clip_fragments_outside(clip, exclusions, state.project.tempo_map())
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
                        std::rc::Rc::clone(&self.timeline_caches.waveform_geometry_cache),
                        format!(
                            "time-move-audio-residual-{}-{}",
                            track_id.value(),
                            fragment.start()
                        ),
                        active_theme,
                    ) {
                        clip_area = clip_area.children([fragment_view]);
                    }
                }
                continue;
            }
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
                &mut bars,
                cx,
            );
            clip_area = clip_area.child(body);
            if selected_clip && let Some(notch) = notch {
                let end = end.min(viewport_end);
                let id = clip.id();
                let active = self.displayed_clip_active(id, clip.active());
                let outline =
                    theme::clip_activity_outline(active_theme, active, theme::PaletteRole::Primary);
                selected_edges.push(
                    crate::editor::clip_boundary::trailing_edge(notch, outline, outline)
                        .debug_selector(move || format!("clip-selected-trailing-{}", id.value()))
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(
                            (end - viewport.start) as f32 / viewport.length as f32,
                        ))
                        .w(px(1.0 / scale_factor.max(1.0))),
                );
            }
            if let Some(foreground) = foreground {
                if self.selected_clip == Some(clip.id()) || self.fade_curve_active(clip.id()) {
                    selected_fade_foreground.push(foreground);
                } else {
                    fade_foreground.push(foreground);
                }
            }
        }
        for canonical_clip in track.midi_clips() {
            let scope_preview = self.midi_scope_display_clip(canonical_clip, state);
            let clip = scope_preview.as_ref();
            let has_scope = !std::ptr::eq(clip, canonical_clip);
            if hides_group_member(clip.id())
                || (!is_committed_edit_view && !self.arrangement_clip_visible(clip.id()))
            {
                continue;
            }
            let (start, end) = if has_scope {
                let tempo = state.project.tempo_map();
                let Ok(start) = tempo.beat_to_frame(clip.start()) else {
                    continue;
                };
                let Some(end) = clip
                    .start()
                    .raw()
                    .checked_add(clip.length().raw())
                    .and_then(|raw| tempo.beat_to_frame(BeatTime::from_raw(raw)).ok())
                else {
                    continue;
                };
                (start, end)
            } else {
                let Some(preview) = state.midi_preview.get(clip.id()) else {
                    continue;
                };
                (preview.frame_start, preview.frame_end)
            };
            let active = self.displayed_clip_active(clip.id(), clip.active());
            if end <= start {
                continue;
            }
            if start >= viewport_end || end <= viewport.start {
                continue;
            }
            if exclusions
                .into_iter()
                .flatten()
                .any(|(exclude_start, exclude_end)| exclude_start < end && exclude_end > start)
            {
                for (fragment_index, interval) in time_fragments_outside(start, end, exclusions)
                    .into_iter()
                    .enumerate()
                {
                    let Some(interval) = interval else {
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
                            self.loop_note_shapes(&state.project, clip, start, end, merge)
                        },
                        format!("time-move-midi-residual-{fragment_index}"),
                        active_theme,
                    );
                    if let Some(fragment) = fragment {
                        clip_area = clip_area.children([fragment]);
                    }
                }
                continue;
            }
            let selected_clip = self.clip_is_selected(clip.id());
            let left = start.max(viewport.start).saturating_sub(viewport.start) as f64
                / viewport.length as f64;
            let width = end
                .min(viewport_end)
                .saturating_sub(start.max(viewport.start)) as f64
                / viewport.length as f64;
            let midi_clip_id = clip.id();
            let visible_start = start.max(viewport.start);
            let visible_end = end.min(viewport_end);
            let trim_preview = self
                .midi_trim_display(track_id, Some(clip.id()))
                .filter(|(original, _)| original.id() == clip.id())
                .map(|(_, preview)| preview);
            let lane_width = self
                .timeline_caches
                .drag_lanes
                .get(&track_id)
                .map_or(0.0, |lane| lane.width);
            let pixel_width = crate::editor::trim::rendered_clip_width(lane_width, width);
            let trim_handles = self.midi_trim_handles(
                state,
                clip,
                (start, end),
                crate::editor::trim::TrimHandleLayout {
                    track: track_id,
                    visible_start,
                    visible_end,
                    clip_width: pixel_width,
                    viewport,
                    scale: scale_factor,
                },
                cx,
            );
            let midi_drag_source =
                self.midi_drag_source(state, track_id, clip, start, end, viewport);
            let header_fill = theme::clip_activity_fill(
                active_theme,
                track.color(),
                clip.flavor(),
                false,
                active,
            );
            let fill =
                theme::arrangement_clip_activity_body_fill(header_fill, selected_clip, active);
            let color = theme::clip_activity_outline(
                active_theme,
                active,
                if selected_clip {
                    theme::PaletteRole::Primary
                } else {
                    theme::PaletteRole::ClipOutline
                },
            );
            let detail_opacity = theme::clip_detail_opacity(active);
            let stroke = 1.0 / scale_factor.max(1.0);
            let narrow = trim_preview.is_none()
                && !self.clip_name_is_editing(midi_clip_id)
                && narrow_clips::is_narrow(pixel_width, scale_factor);
            if narrow {
                bars.push(left..left + width, fill, selected_clip);
            }
            let surface_width = if narrow { 0.0 } else { pixel_width };
            let border = hex_widgets::rectangle_border_width(surface_width) > 0.0;
            let notch = crate::editor::clip_boundary::Notch::new(border && visible_end == end);
            let mut midi = hex_widgets::rectangle_surface(left as f32, width as f32, surface_width)
                .id(("midi-clip", clip.id().value()))
                .debug_selector(|| format!("midi-clip-visual-{}", clip.id().value()))
                .cursor(gpui::CursorStyle::Arrow)
                .opacity(if trim_preview.is_some() { 0.0 } else { 1.0 })
                .left_0()
                .w_full()
                .border_l(px(if border { stroke } else { 0.0 }))
                .border_r(px(0.0))
                .bg(rgb(fill))
                .border_color(rgb(color))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        view.open_clip_context_menu(
                            event.position,
                            track_id,
                            midi_clip_id,
                            window,
                            cx,
                        );
                    }),
                );
            if border || narrow {
                midi = midi
                    .bg(gpui::transparent_black())
                    .border_color(gpui::transparent_black());
            }
            if !narrow
                && self.track_body_height(track_id)
                    > crate::editor::track_layout::HEADER_ONLY_HEIGHT
            {
                midi = midi.children(
                    aligned_clip_grid_layer(
                        active_theme,
                        grid,
                        visible_start,
                        visible_end,
                        1.0 / scale_factor.max(1.0),
                        hex_widgets::rectangle_border_width(pixel_width) > 0.0,
                    )
                    .map(|grid| grid.opacity(detail_opacity)),
                );
                // Every visible repeat's notes come from the playback plan,
                // unsampled; same-pitch notes within one device pixel merge.
                let merge_frames = crate::editor::midi_loop_notes::merge_frames(
                    visible_end.saturating_sub(visible_start),
                    pixel_width,
                    scale_factor,
                );
                let visible = match self.midi_editor.visible_notes.try_borrow_mut() {
                    Ok(mut cache) => cache.get_tiled(
                        &state.project,
                        clip,
                        visible_start,
                        visible_end,
                        merge_frames,
                    ),
                    // Re-entrant build: compute without the cache.
                    Err(_) => crate::editor::midi_loop_notes::visible_notes_tiled(
                        &state.project,
                        clip,
                        visible_start,
                        visible_end,
                        merge_frames,
                    )
                    .ok()
                    .map(std::rc::Rc::new),
                };
                let fit = visible.as_ref().map_or_else(
                    || crate::editor::midi_thumbnail::PitchFit::from_pitches([]),
                    |visible| visible.fit,
                );
                let note_shapes = visible
                    .iter()
                    .flat_map(|visible| visible.intervals.iter())
                    .filter_map(|&(start, end, pitch)| {
                        crate::editor::midi_thumbnail::note_shape(
                            start,
                            end,
                            pitch,
                            visible_start,
                            visible_end,
                        )
                    });
                let note_ink = theme::clip_note_preview_ink(active_theme, fill, active);
                let note_color = gpui::Hsla::from(rgb(note_ink.0)).opacity(note_ink.1);
                let (mut notes, _) =
                    midi_note_body(midi_clip_id, note_shapes, fit, note_color, false);
                // Tileable repeats paint one rasterized period per repeat.
                if let Some(visible) = visible.filter(|visible| visible.tiles.is_some()) {
                    let images = std::rc::Rc::clone(&self.midi_editor.tile_images);
                    let project = std::sync::Arc::clone(&state.project);
                    notes = notes.child(
                        div()
                            .debug_selector(move || {
                                format!("clip-note-tiles-{}", midi_clip_id.value())
                            })
                            .absolute()
                            .inset_0()
                            .child(
                                canvas(
                                    |_, _, _| (),
                                    move |bounds, _, window, _| {
                                        crate::editor::midi_loop_notes::paint_tiles(
                                            window,
                                            &images,
                                            &project,
                                            midi_clip_id,
                                            &visible,
                                            bounds,
                                            (visible_start, visible_end),
                                            note_ink,
                                        );
                                    },
                                )
                                .absolute()
                                .inset_0(),
                            ),
                    );
                }
                midi = midi.child(clip_waveform_body(notes));
            }
            let header = if narrow {
                self.narrow_clip_header(track_id, midi_clip_id, cx)
                    .into_any_element()
            } else if border {
                self.clip_name_header_on_backdrop(
                    crate::editor::clip_name::ClipNameHeader {
                        track: track_id,
                        clip: clip.id(),
                        name: clip.name(),
                        fill: header_fill,
                        active,
                        notched: notch.enabled(),
                    },
                    caption_rem_size.is_some_and(|rem| {
                        crate::editor::clip_name::notched_label_is_clipped(
                            pixel_width,
                            rem,
                            scale_factor,
                        )
                    }),
                    cx,
                )
                .into_any_element()
            } else {
                self.clip_name_header(track_id, clip.id(), clip.name(), header_fill, active, cx)
                    .into_any_element()
            };
            midi = midi.child(header);
            midi = midi.when(!narrow && clip.looping(), |midi| {
                midi.child(
                    loop_handles::midi_markers(
                        clip,
                        None,
                        &state.project,
                        visible_start,
                        visible_end,
                        active_theme,
                    )
                    .opacity(detail_opacity),
                )
            });
            let mut midi_drag_span = None;
            if let Some((payload, lane)) = midi_drag_source {
                let left_border = if border { stroke } else { 0.0 };
                midi_drag_span = Some(std::rc::Rc::clone(&payload.source_span));
                let move_surface = self
                    .clip_drag_surface(
                        payload,
                        ClipDragSurfaceLayout {
                            lane,
                            visible_start,
                            visible_end,
                            source_start_frame: start,
                            source_start_beat: Some(clip.start()),
                            viewport,
                            clip_id: clip.id(),
                        },
                        cx,
                    )
                    .left(px(-left_border
                        + if !trim_handles.is_empty() && visible_start == start {
                            crate::editor::trim::handle_width(pixel_width)
                        } else {
                            0.0
                        }))
                    .right(px(if !trim_handles.is_empty() && visible_end == end {
                        crate::editor::trim::handle_width(pixel_width)
                    } else {
                        0.0
                    }));
                midi = midi.children([move_surface]).children(trim_handles);
            }
            let midi = observe_clip_drag_span(midi, midi_drag_span);
            let framed_clip = if narrow {
                midi.left(relative(left as f32))
                    .w(relative(width as f32))
                    .into_any_element()
            } else if border {
                crate::editor::clip_boundary::backdrop_shell(
                    midi,
                    left as f32,
                    width as f32,
                    crate::editor::clip_boundary::Backdrop {
                        body: fill,
                        header: header_fill,
                        outline: color,
                        hover_outline: color,
                        stroke,
                        header_height: crate::editor::clip_name::CLIP_NAME_HEIGHT,
                        header_gradient: if trim_preview.is_some() {
                            None
                        } else if let Some(values) =
                            self.midi_header_loop_values(clip.id(), state.revision)
                        {
                            crate::editor::clip_header_loop::midi_source(
                                clip,
                                values,
                                state.project.tempo_map(),
                                visible_start..visible_end,
                                pixel_width * scale_factor,
                            )
                        } else {
                            crate::editor::clip_header_loop::midi(
                                clip,
                                None,
                                state.project.tempo_map(),
                                visible_start..visible_end,
                                pixel_width * scale_factor,
                            )
                        },
                        notch: notch.clone(),
                        muted_hatch: !active,
                    },
                    trim_preview.is_none(),
                    move || format!("midi-clip-trailing-{}", midi_clip_id.value()),
                )
                .into_any_element()
            } else {
                clip_boundary_shell(
                    midi,
                    BoundaryShell {
                        left: left as f32,
                        width: width as f32,
                        stroke,
                        color,
                        hover: color,
                        visible: trim_preview.is_none(),
                        native_leading: false,
                        bottom_inset: 0.0,
                    },
                    move || format!("midi-clip-trailing-{}", midi_clip_id.value()),
                )
                .into_any_element()
            };
            clip_area = clip_area.child(framed_clip);
            if selected_clip && !narrow && trim_preview.is_none() {
                let id = clip.id();
                selected_edges.push(
                    crate::editor::clip_boundary::trailing_edge(notch, color, color)
                        .debug_selector(move || {
                            format!("midi-clip-selected-trailing-{}", id.value())
                        })
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(
                            (visible_end - viewport.start) as f32 / viewport.length as f32,
                        ))
                        .w(px(stroke)),
                );
            }
        }
        let clips = clip_area
            .children(fade_foreground)
            .children(selected_fade_foreground)
            .children(selected_edges);
        if let Some(bars) = bars.view(track_id) {
            div().size_full().relative().child(bars).child(clips)
        } else {
            clips
        }
    }
}
