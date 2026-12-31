//! Multi-clip drag, single-clip drag, browser audio drop previews, and overlap accents.
use super::super::*;

impl EditorView {
    /// Only the held anchor shows timing, even while a released group preview remains.
    pub(super) fn clip_timing_guide(
        &self,
        state: &ViewState,
        track: &Track,
        viewport: Viewport,
        theme: theme::ActiveTheme,
    ) -> Option<Div> {
        let drag = self.interaction.active_clip_drag.as_ref()?;
        let (target, start) = drag.cursor_position()?;
        if target != Some(track.id())
            || !(drag.snap_modifier.get() || drag.snap_grid.is_off())
            || drag.preview.get()?.position == drag.position
            || !self.drag_start_is_current(drag)
        {
            return None;
        }
        // Keep the density chosen for this zoom when snapping is disabled.
        let grid = if drag.snap_grid.is_off() {
            drag.snap_grid.toggled()
        } else {
            drag.snap_grid
        };
        let width = self.timeline_caches.drag_lanes.get(&track.id())?.width;
        let line = grid.snap_frame(&state.project, start, viewport, width)?;
        if line == start {
            return None;
        }
        let other = grid.adjacent_frame(&state.project, start, viewport, width, start > line)?;
        let step = line.abs_diff(other);
        if step == 0 {
            return None;
        }
        let gap = start.abs_diff(line);
        let left = i128::from(start.min(line)) - i128::from(viewport.start);
        Some(
            div()
                .debug_selector(|| "clip-timing-guide".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative((left as f64 / viewport.length as f64) as f32))
                .w(relative((gap as f64 / viewport.length as f64) as f32))
                .bg(crate::editor::timing_gradient::timing_gradient(
                    gap as f32 / step as f32,
                    start < line,
                    theme,
                )),
        )
    }

    pub(super) fn group_clip_drag_overlays(
        &self,
        theme: impl theme::ThemeSource,
        state: &ViewState,
        track: &Track,
        timeline: super::RowOverlayTimeline<'_>,
    ) -> Vec<Div> {
        let super::RowOverlayTimeline {
            viewport,
            viewport_end,
            grid,
            scale_factor,
        } = timeline;
        let theme = theme.active_theme();
        let mut out = Vec::new();
        let track_id = track.id();
        // Group metadata is projected once per pointer/modifier/timer update.
        // Render only the members owned by this row; no project/PCM rebuild.
        let Some(drag) = self.displayed_clip_drag() else {
            return out;
        };
        let group = drag.group.borrow();
        if group.ids.len() <= 1 {
            return out;
        }
        let mut overlap_events = Vec::new();
        for (member_index, member) in group
            .previews()
            .iter()
            .enumerate()
            .filter(|(_, p)| p.track == track_id)
        {
            use hex_project::ClipGroupContent;
            let position = match &member.content {
                ClipGroupContent::Audio(c) => ClipPosition::Audio {
                    start: c.start(),
                    duration: c.duration(),
                },
                ClipGroupContent::Midi(c) => ClipPosition::Midi {
                    start: c.start(),
                    length: c.length(),
                },
            };
            let Some(bounds) = drag::preview_for(&state.project, track_id, position) else {
                continue;
            };
            let start = bounds.start_frame.max(viewport.start);
            let end = bounds.end_frame.min(viewport_end);
            if start >= end {
                continue;
            }
            overlap_events.push((start, 1, 0));
            overlap_events.push((end, -1, 0));
            let (flavor, active) = match &member.content {
                ClipGroupContent::Audio(c) => (c.flavor(), c.active()),
                ClipGroupContent::Midi(c) => (c.flavor(), c.active()),
            };
            let id = member.id();
            let left = (start - viewport.start) as f32 / viewport.length as f32;
            let width = (end - start) as f32 / viewport.length as f32;
            let pixel_width = self
                .timeline_caches
                .drag_lanes
                .get(&track_id)
                .map_or(0.0, |lane| lane.width * width);
            let has_border = hex_widgets::rectangle_border_width(pixel_width) > 0.0;
            let fill = theme::clip_activity_fill(theme, track.color(), flavor, false, active);
            let color = theme::clip_activity_outline(theme, active, theme::PaletteRole::Primary);
            let mut overlay = hex_widgets::rectangle_surface(left, width, pixel_width)
                .left_0()
                .w_full()
                .border_l(px(
                    if hex_widgets::rectangle_border_width(pixel_width) > 0.0 {
                        1.0 / scale_factor.max(1.0)
                    } else {
                        0.0
                    },
                ))
                .border_r(px(0.0))
                .debug_selector(move || format!("group-clip-preview-{}", id.value()))
                .border_color(rgb(color))
                .bg(rgb(fill))
                .when(has_border, |overlay| {
                    overlay
                        .bg(gpui::transparent_black())
                        .border_color(gpui::transparent_black())
                })
                .children(
                    aligned_clip_grid_layer(
                        theme,
                        grid,
                        start,
                        end,
                        1.0 / scale_factor.max(1.0),
                        hex_widgets::rectangle_border_width(pixel_width) > 0.0,
                    )
                    .map(|grid| grid.opacity(theme::clip_detail_opacity(active))),
                );
            let source = match &member.content {
                ClipGroupContent::Audio(_) => group
                    .original_audio(&state.project, member_index)
                    .map(ClipPaintSource::Audio),
                ClipGroupContent::Midi(clip) => Some(ClipPaintSource::Midi(clip)),
            };
            if let Some(source) = source
                && let Some(content) = self.clip_drag_content(
                    theme,
                    state,
                    ClipDragContentSpec {
                        source,
                        destination: (bounds.start_frame, bounds.end_frame),
                        visible: (start, end),
                        fill: theme::clip_activity_fill(
                            theme,
                            track.color(),
                            flavor,
                            false,
                            active,
                        ),
                        pixel_width,
                        scale: scale_factor,
                        header_only: self.track_body_height(track_id)
                            <= crate::editor::track_layout::HEADER_ONLY_HEIGHT,
                        on_backdrop: has_border,
                    },
                )
            {
                overlay = overlay.child(content);
            }
            if drag.alias_copy() {
                overlay = overlay.children([alias_drag_badge(theme)]);
            }
            let framed_clip = if has_border {
                crate::editor::clip_boundary::backdrop_shell(
                    overlay,
                    left,
                    width,
                    crate::editor::clip_boundary::Backdrop {
                        body: fill,
                        header: fill,
                        outline: color,
                        hover_outline: color,
                        stroke: 1.0 / scale_factor.max(1.0),
                        header_height: crate::editor::clip_name::CLIP_NAME_HEIGHT,
                        header_gradient: None,
                        notch: crate::editor::clip_boundary::Notch::new(end == bounds.end_frame),
                    },
                    true,
                    move || format!("group-clip-preview-trailing-{}", id.value()),
                )
            } else {
                clip_boundary_shell(
                    overlay,
                    BoundaryShell {
                        left,
                        width,
                        stroke: 1.0 / scale_factor.max(1.0),
                        color,
                        hover: color,
                        visible: true,
                        native_leading: hex_widgets::rectangle_border_width(pixel_width) > 0.0,
                        bottom_inset: 0.0,
                    },
                    move || format!("group-clip-preview-trailing-{}", id.value()),
                )
            };
            out.push(framed_clip);
        }
        if self.interaction.active_clip_drag.is_some() && !overlap_events.is_empty() {
            // Captured member IDs are sorted by the existing selection
            // owner. Originals are protected in BOTH copy/move modes.
            let occupied = track
                .clips()
                .iter()
                .filter_map(|c| {
                    if group.ids.binary_search(&c.id()).is_ok() {
                        return None;
                    }
                    clip_intersection(c, (viewport.start, viewport_end))
                })
                .chain(track.midi_clips().iter().filter_map(|c| {
                    if group.ids.binary_search(&c.id()).is_ok() {
                        return None;
                    }
                    let p = state.midi_preview.get(c.id())?;
                    let (start, end) = (
                        p.frame_start.max(viewport.start),
                        p.frame_end.min(viewport_end),
                    );
                    (start < end).then_some((start, end))
                }));
            for (start, end) in occupied {
                overlap_events.push((start, 0, 1));
                overlap_events.push((end, 0, -1));
            }
            // Passive accents come AFTER all ghosts, with no hit handler.
            for (index, (start, end)) in group_overlap_spans(overlap_events).into_iter().enumerate()
            {
                out.push(
                    div()
                        .debug_selector(move || format!("clip-drop-overlap-{index}"))
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(
                            (start - viewport.start) as f32 / viewport.length as f32,
                        ))
                        .w(relative((end - start) as f32 / viewport.length as f32))
                        .bg(rgb(theme::color_in(theme, theme::PaletteRole::Secondary)))
                        .opacity(0.72),
                );
            }
        }
        out
    }

    pub(super) fn single_clip_or_browser_drop_overlays(
        &self,
        theme: impl theme::ThemeSource,
        state: &ViewState,
        track: &Track,
        timeline: super::RowOverlayTimeline<'_>,
    ) -> Vec<gpui::AnyElement> {
        let super::RowOverlayTimeline {
            viewport,
            viewport_end,
            grid,
            scale_factor,
        } = timeline;
        let theme = theme.active_theme();
        let mut out = Vec::new();
        let track_id = track.id();
        let clip_preview = self
            .displayed_clip_drag()
            .filter(|drag| drag.group.borrow().ids.len() <= 1)
            .and_then(|drag| drag.preview.get())
            .filter(|preview| preview.target_track == track_id);
        let browser_preview = self
            .browser
            .pending_sample_drop
            .as_ref()
            .and_then(|drop| drop.preview)
            .or_else(|| self.displayed_browser_audio_drag()?.preview.get())
            .filter(|preview| preview.target_track == track_id);
        let console_preview = self
            .displayed_console_clip_drop()
            .filter(|p| p.insertion.is_none())
            .map(|p| p.clip)
            .filter(|preview| preview.target_track == track_id);
        if let Some(preview) = clip_preview.or(browser_preview).or(console_preview) {
            let visible_start = preview.start_frame.max(viewport.start);
            let visible_end = preview.end_frame.min(viewport_end);
            if visible_start < visible_end {
                let left = (visible_start - viewport.start) as f64 / viewport.length as f64;
                let width = (visible_end - visible_start) as f64 / viewport.length as f64;
                let pixel_width = self
                    .timeline_caches
                    .drag_lanes
                    .get(&track_id)
                    .map_or(0.0, |lane| {
                        crate::editor::trim::rendered_clip_width(lane.width, width)
                    });
                let has_border = hex_widgets::rectangle_border_width(pixel_width) > 0.0;
                let active = self
                    .displayed_clip_drag()
                    .and_then(|drag| state.project.clip_active(drag.clip))
                    .unwrap_or(true);
                let color = theme::clip_activity_outline(
                    theme,
                    active,
                    if clip_preview.is_some() {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::ClipOutline
                    },
                );
                let fill = theme::clip_activity_fill(
                    theme,
                    track.color(),
                    self.displayed_clip_drag()
                        .and_then(|d| state.project.clip_flavor(d.clip))
                        .unwrap_or_default(),
                    false,
                    active,
                );
                let mut drop_preview =
                    hex_widgets::rectangle_surface(left as f32, width as f32, pixel_width)
                        .left_0()
                        .w_full()
                        .border_l(px(
                            if hex_widgets::rectangle_border_width(pixel_width) > 0.0 {
                                1.0 / scale_factor.max(1.0)
                            } else {
                                0.0
                            },
                        ))
                        .border_r(px(0.0))
                        .id(("clip-drop-preview", track_id.value()))
                        .debug_selector(|| "clip-drop-preview".to_owned())
                        .border_color(rgb(color))
                        .bg(rgb(fill))
                        .when(has_border, |preview| {
                            preview
                                .bg(gpui::transparent_black())
                                .border_color(gpui::transparent_black())
                        })
                        .children(
                            aligned_clip_grid_layer(
                                theme,
                                grid,
                                visible_start,
                                visible_end,
                                1.0 / scale_factor.max(1.0),
                                hex_widgets::rectangle_border_width(pixel_width) > 0.0,
                            )
                            .map(|grid| grid.opacity(theme::clip_detail_opacity(active))),
                        );
                if let Some(drag) = self
                    .displayed_clip_drag()
                    .filter(|_| clip_preview.is_some())
                {
                    let source = state
                        .project
                        .clip(drag.clip)
                        .map(ClipPaintSource::Audio)
                        .or_else(|| {
                            state
                                .project
                                .midi_clip(drag.clip)
                                .map(ClipPaintSource::Midi)
                        });
                    if let Some(source) = source {
                        let fill = theme::clip_activity_fill(
                            theme,
                            track.color(),
                            state.project.clip_flavor(drag.clip).unwrap_or_default(),
                            false,
                            state.project.clip_active(drag.clip).unwrap_or(true),
                        );
                        if let Some(content) = self.clip_drag_content(
                            theme,
                            state,
                            ClipDragContentSpec {
                                source,
                                destination: (preview.start_frame, preview.end_frame),
                                visible: (visible_start, visible_end),
                                fill,
                                pixel_width,
                                scale: scale_factor,
                                header_only: self.track_body_height(track_id)
                                    <= crate::editor::track_layout::HEADER_ONLY_HEIGHT,
                                on_backdrop: has_border,
                            },
                        ) {
                            drop_preview = drop_preview.child(content);
                        }
                    }
                } else if let Some(waveform) = self
                    .browser
                    .pending_sample_drop
                    .as_ref()
                    .and_then(|drop| drop.metadata.clone())
                    .or_else(|| {
                        self.displayed_browser_audio_drag()?
                            .waveform_slot
                            .metadata()
                    })
                    .filter(|metadata| metadata.sample_rate == state.project.sample_rate())
                    .map(|metadata| std::sync::Arc::clone(&metadata.waveform))
                {
                    drop_preview = drop_preview.children([clip_waveform_body(
                        waveform_source_segment_view_cached(
                            waveform,
                            preview.start_frame,
                            visible_start,
                            visible_end,
                            std::rc::Rc::clone(&self.timeline_caches.waveform_geometry_cache),
                            crate::theme::color_in(theme, crate::theme::PaletteRole::Waveform),
                        ),
                    )]);
                }
                if clip_preview.is_some()
                    && self
                        .displayed_clip_drag()
                        .is_some_and(|drag| drag.alias_copy())
                {
                    drop_preview = drop_preview.children([alias_drag_badge(theme)]);
                }
                let framed_clip = (if has_border {
                    crate::editor::clip_boundary::backdrop_shell(
                        drop_preview,
                        left as f32,
                        width as f32,
                        crate::editor::clip_boundary::Backdrop {
                            body: fill,
                            header: fill,
                            outline: color,
                            hover_outline: color,
                            stroke: 1.0 / scale_factor.max(1.0),
                            header_height: crate::editor::clip_name::CLIP_NAME_HEIGHT,
                            header_gradient: None,
                            notch: crate::editor::clip_boundary::Notch::new(
                                visible_end == preview.end_frame,
                            ),
                        },
                        true,
                        || "clip-drop-preview-trailing".into(),
                    )
                } else {
                    clip_boundary_shell(
                        drop_preview,
                        BoundaryShell {
                            left: left as f32,
                            width: width as f32,
                            stroke: 1.0 / scale_factor.max(1.0),
                            color,
                            hover: color,
                            visible: true,
                            native_leading: hex_widgets::rectangle_border_width(pixel_width) > 0.0,
                            bottom_inset: 0.0,
                        },
                        || "clip-drop-preview-trailing".into(),
                    )
                })
                .opacity(if clip_preview.is_some() { 1.0 } else { 0.88 });
                out.push(framed_clip.into_any_element());
                let excluded_clip = self
                    .displayed_clip_drag()
                    .filter(|drag| clip_preview.is_some() && !drag.copies_clip())
                    .map(|drag| drag.clip);
                for (index, (start, end)) in
                    drop_overlap_spans(state, track, (visible_start, visible_end), excluded_clip)
                        .into_iter()
                        .filter(|_| {
                            clip_preview.is_none() || self.interaction.active_clip_drag.is_some()
                        })
                        .enumerate()
                {
                    out.push(
                        drop_overlap_shade(theme, viewport, (start, end))
                            .debug_selector(move || format!("clip-drop-overlap-{index}"))
                            .into_any_element(),
                    );
                }
            }
        } else if let Some((pending_track, start)) = self
            .sample_drop_target()
            .and_then(|destination| match destination {
                drag::BrowserDropDestination::ExistingTrack { track, start } => {
                    Some((track, start))
                }
                _ => None,
            })
            .filter(|(pending_track, _)| *pending_track == track_id)
        {
            let _ = pending_track;
            if start >= viewport.start && start < viewport_end {
                let left = (start - viewport.start) as f64 / viewport.length as f64;
                out.push(
                    div()
                        .id(("browser-drop-pending", track_id.value()))
                        .debug_selector(|| "browser-drop-pending".to_owned())
                        .absolute()
                        .top(px(3.0))
                        .bottom(px(3.0))
                        .left(relative(left as f32))
                        .w(px(2.0))
                        .bg(rgb(theme::color_in(theme, theme::PaletteRole::Secondary)))
                        .into_any_element(),
                );
            }
        } else {
            out.extend(self.pending_audio_clips_for_track(track_id, viewport, theme));
        }
        out
    }
}
