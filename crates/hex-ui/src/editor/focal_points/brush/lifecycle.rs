//! Brush stroke update, commit, cancellation, pending-receipt tracking, and preview overlay.
use super::*;

impl EditorView {
    pub(in crate::editor) fn update_focal_brush(
        &mut self,
        x: f32,
        y: f32,
        modifiers: gpui::Modifiers,
    ) -> bool {
        if !self.focal_brush_held() {
            return false;
        }
        let Some(stroke) = self.interaction.focal_delete.brush_stroke.as_ref() else {
            return false;
        };
        if !x.is_finite() || !y.is_finite() || !self.focal_brush_is_current(stroke) {
            return self.cancel_focal_brush();
        }
        let Some((track, lane)) = self.visible_lane_near_y(y) else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return self.cancel_focal_brush();
        };
        let viewport = stroke.viewport;
        let Some(frame) = crate::editor::seek::pointer_to_frame(x, lane.left, lane.width, viewport)
        else {
            return false;
        };
        let grid = self
            .timeline_nav
            .snap_grid
            .with_platform_modifier(modifiers.secondary());
        let Some(nearest) = state
            .project
            .tempo_map()
            .frame_to_beat(frame)
            .ok()
            .and_then(|beat| grid.snap_beat(&state.project, beat, viewport, lane.width))
        else {
            return false;
        };
        let Some(stroke) = self.interaction.focal_delete.brush_stroke.as_mut() else {
            return false;
        };
        let pointer_delta = f64::from(x - stroke.anchor_x).hypot(f64::from(y - stroke.anchor_y));
        let next_moved = stroke.moved
            || pointer_delta >= DRAG_THRESHOLD_PX
            || track != stroke.anchor_track
            || nearest != stroke.anchor_beat;
        let next_erase = modifiers.alt;
        if stroke.moved == next_moved
            && stroke.end_track == track
            && stroke.end_beat == nearest
            && stroke.erase == next_erase
        {
            return false;
        }
        stroke.moved = next_moved;
        stroke.end_track = track;
        stroke.end_beat = nearest;
        stroke.erase = next_erase;
        true
    }

    pub(in crate::editor) fn finish_focal_brush(
        &mut self,
        x: f32,
        y: f32,
        modifiers: gpui::Modifiers,
    ) -> bool {
        if !self.focal_brush_held() {
            return false;
        }
        self.update_focal_brush(x, y, modifiers);
        let Some(mut stroke) = self.interaction.focal_delete.brush_stroke.take() else {
            self.interaction.focal_delete.consumed_mouse_down = false;
            return true;
        };
        self.interaction.focal_delete.consumed_mouse_down = false;
        self.interaction.suppress_cursor_click = true;
        if !self.focal_brush_is_current(&stroke) {
            return true;
        }
        let Some(preview) = resolve_brush_preview(&stroke) else {
            return true;
        };
        match preview {
            BrushPreview::Paint {
                tracks,
                start,
                end,
                mark_type,
            } => {
                self.remember_active_mark_target(mark_type);
                let submitted = SubmittedBrushCommand::Paint {
                    tracks: tracks.clone(),
                    start,
                    end,
                    mark_type,
                };
                stroke.receipt = Some(Receipt::new(stroke.generation));
                stroke.submitted = Some(submitted);
                self.interaction.focal_delete.brush_stroke = Some(stroke);
                if !self.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::ToggleTrackFocalRange {
                        tracks,
                        start,
                        end,
                        mark_type,
                    },
                ))) {
                    self.retire_pending_focal_brush();
                }
            }
            BrushPreview::Erase { tracks, start, end } => {
                if let Some(&last_track) = tracks.last() {
                    let submitted = SubmittedBrushCommand::Erase {
                        track: last_track,
                        start,
                        end,
                    };
                    stroke.receipt = Some(Receipt::new(stroke.generation));
                    stroke.submitted = Some(submitted);
                    self.interaction.focal_delete.brush_stroke = Some(stroke);
                    let mut last_enqueued = None;
                    for track in tracks {
                        if !self.enqueue(Request::Edit(Command::from(
                            hex_project::TrackCommand::RemoveTrackFocalRange { track, start, end },
                        ))) {
                            break;
                        }
                        last_enqueued = Some(track);
                    }
                    if last_enqueued != Some(last_track) {
                        match last_enqueued {
                            None => {
                                self.retire_pending_focal_brush();
                            }
                            Some(actual_last) => {
                                let updated = SubmittedBrushCommand::Erase {
                                    track: actual_last,
                                    start,
                                    end,
                                };
                                let still_queued = self
                                    .queued_requests()
                                    .any(|request| updated.matches(request));
                                if let Some(active) =
                                    self.interaction.focal_delete.brush_stroke.as_mut()
                                {
                                    active.submitted = Some(updated);
                                }
                                if !still_queued {
                                    self.focal_brush_submitted();
                                }
                            }
                        }
                    }
                }
            }
        }
        true
    }

    pub(in crate::editor) fn cancel_focal_brush(&mut self) -> bool {
        if !self.focal_brush_held() {
            return false;
        }
        self.interaction.focal_delete.consumed_mouse_down = false;
        self.interaction.focal_delete.brush_stroke.take().is_some()
    }

    pub(in crate::editor) fn pending_focal_brush_matches(&self, request: &Request) -> bool {
        self.interaction
            .focal_delete
            .brush_stroke
            .as_ref()
            .is_some_and(|stroke| {
                stroke.receipt.as_ref().is_some_and(Receipt::is_queued)
                    && stroke
                        .submitted
                        .as_ref()
                        .is_some_and(|submitted| submitted.matches(request))
            })
    }

    pub(in crate::editor) fn focal_brush_submitted(&mut self) {
        if let Some(receipt) = self
            .interaction
            .focal_delete
            .brush_stroke
            .as_mut()
            .and_then(|stroke| stroke.receipt.as_mut())
        {
            receipt.submitted(self.worker_requests_pending);
        }
    }

    pub(in crate::editor) fn retire_pending_focal_brush(&mut self) -> bool {
        if self
            .interaction
            .focal_delete
            .brush_stroke
            .as_ref()
            .is_none_or(|stroke| stroke.receipt.is_none())
        {
            return false;
        }
        self.interaction.focal_delete.brush_stroke.take().is_some()
    }

    pub(in crate::editor) fn focal_brush_request_complete(&mut self, event: &Event) {
        if event.project_replaced {
            self.cancel_focal_brush();
        }
        let disposition = self
            .interaction
            .focal_delete
            .brush_stroke
            .as_mut()
            .and_then(|stroke| stroke.receipt.as_mut())
            .map_or(Disposition::Waiting, |receipt| {
                receipt.observe(
                    self.project_generation,
                    event.project_replaced,
                    event.request_complete,
                )
            });
        if disposition != Disposition::Waiting {
            self.retire_pending_focal_brush();
        }
    }

    /// True when a released erase receipt covers `range` on `track`, so the lane
    /// overlay hides the stale canonical range until the worker ACK lands.
    pub(in crate::editor::focal_points) fn focal_brush_pending_erases_range(
        &self,
        track: TrackId,
        range: FocalRange,
    ) -> bool {
        let Some(stroke) = self
            .interaction
            .focal_delete
            .brush_stroke
            .as_ref()
            .filter(|stroke| stroke.has_receipt())
        else {
            return false;
        };
        let Some(BrushPreview::Erase { tracks, start, end }) = resolve_brush_preview(stroke) else {
            return false;
        };
        tracks.contains(&track) && start <= range.start() && range.end() <= end
    }

    /// Live brush preview overlay for `track` during held drags and released
    /// receipt custody.
    pub(in crate::editor) fn focal_brush_preview_overlay(
        &self,
        track: TrackId,
        viewport: Viewport,
        scale_factor: f32,
        theme: impl theme::ThemeSource,
    ) -> Option<AnyElement> {
        let active_theme = theme.active_theme();
        let stroke = self.interaction.focal_delete.brush_stroke.as_ref()?;
        if stroke.receipt.is_none() && !self.focal_brush_is_current(stroke) {
            return None;
        }
        let preview = resolve_brush_preview(stroke)?;
        let (tracks, start, end, is_erase) = match preview {
            BrushPreview::Paint {
                tracks, start, end, ..
            } => (tracks, start, end, false),
            BrushPreview::Erase { tracks, start, end } => (tracks, start, end, true),
        };
        if !tracks.contains(&track) || viewport.length == 0 {
            return None;
        }
        // A released erase hides the erased canonical range directly instead of
        // drawing a highlight box while waiting for the ACK.
        if is_erase && stroke.receipt.is_some() {
            return None;
        }
        let viewport_end = viewport.end()?;
        let tempo = stroke.source.project.tempo_map();
        let start_frame = tempo.beat_to_frame(start).ok()?;
        let end_frame = tempo.beat_to_frame(end).ok()?;
        let visible_start = start_frame.max(viewport.start);
        let visible_end = end_frame.min(viewport_end);
        if visible_start >= visible_end {
            return None;
        }
        let left_frac = (visible_start - viewport.start) as f32 / viewport.length as f32;
        let width_frac = (visible_end - visible_start) as f32 / viewport.length as f32;
        let hairline = 1.0 / scale_factor.max(1.0);
        let label_bg = theme::color_in(active_theme, theme::PaletteRole::Background);

        if is_erase {
            let accent =
                focal_hover_color(theme::color_in(active_theme, theme::PaletteRole::Secondary));
            return Some(
                div()
                    .debug_selector(move || format!("focal-brush-erase-preview-{}", track.value()))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(left_frac))
                    .w(relative(width_frac))
                    .overflow_hidden()
                    .bg(Hsla::from(rgb(accent)).alpha(0.18))
                    .border_1()
                    .border_color(Hsla::from(rgb(accent)).alpha(0.9))
                    .into_any_element(),
            );
        }

        let accent = stroke.accent;
        let label = (!stroke.label.is_empty() && width_frac >= 0.02).then(|| stroke.label.clone());
        Some(
            div()
                .debug_selector(move || format!("focal-brush-preview-{}", track.value()))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left_frac))
                .w(relative(width_frac))
                .overflow_hidden()
                .bg(Hsla::from(rgb(accent)).alpha(0.28))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.5))
                        .bg(rgb(accent)),
                )
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(1.5))
                        .bg(Hsla::from(rgb(accent)).alpha(0.75)),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(px(hairline.max(1.5)))
                        .bg(Hsla::from(rgb(accent)).alpha(0.85)),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(px(hairline.max(1.5)))
                        .bg(Hsla::from(rgb(accent)).alpha(0.85)),
                )
                .when_some(label, |el, name| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(4.0))
                            .left(px(4.0))
                            .max_w(relative(0.92))
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(2.0))
                            .bg(Hsla::from(rgb(label_bg)).alpha(0.68))
                            .text_size(px(9.0))
                            .line_height(px(11.0))
                            .text_color(rgb(accent))
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(theme::text(name)),
                    )
                })
                .into_any_element(),
        )
    }
}
