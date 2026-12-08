//! Keyboard hold/tap shortcuts, hit-testing, cancellation, and lane overlays for track marks.
use super::*;

impl EditorView {
    /// Toggle mark brush mode via the `ToggleFocalPoint` action.
    pub(in crate::editor) fn toggle_focal_point(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.focal_key_context_valid(window, cx) {
            return false;
        }
        self.set_mark_brush_active(!self.interaction.focal_delete.brush_active, cx);
        true
    }

    fn focal_key_context_valid(&self, window: &Window, cx: &Context<Self>) -> bool {
        if self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
            || self.gain_numeric_editing(cx)
            || self.interaction.active_clip_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.clip_paint_gesture.is_some()
            || self.timeline_nav.sections.held()
        {
            return false;
        }
        let context = window.context_stack();
        context.iter().any(|key| key.contains("hex_editor"))
            && !context.iter().any(|key| {
                key.contains("hex_text_editing")
                    || key.contains("hex_text_input")
                    || key.contains("hex_browser_search")
                    || key.contains("hex_midi")
                    || key.contains("hex_audio_events")
                    || key.contains("hex_device_selection")
            })
    }

    /// Handle `'` tap-toggle / hold-brush-picker, picker arrow navigation,
    /// mark-type editor modal Enter/Escape, and brush-mode Escape cancellation.
    pub(in crate::editor) fn focal_delete_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.has_strict_blocking_modal() {
            return false;
        }
        if self.interaction.focal_delete.is_editing() {
            if event.keystroke.modifiers == gpui::Modifiers::default() {
                if event.keystroke.key == "enter" {
                    self.commit_mark_type_edit(window, cx);
                    return true;
                }
                if event.keystroke.key == "escape"
                    && !event.is_held
                    && !event.keystroke.modifiers.modified()
                {
                    self.cancel_mark_type_edit(window, cx);
                    return true;
                }
            }
            return false;
        }

        if self.interaction.focal_delete.is_editor_open() {
            if event.keystroke.key == "escape"
                && !event.is_held
                && !event.keystroke.modifiers.modified()
            {
                self.close_mark_type_editor(window, cx);
                return true;
            }
            return false;
        }

        if self.interaction.focal_delete.key_hold.is_some() {
            if event.keystroke.key == "escape"
                && !event.is_held
                && !event.keystroke.modifiers.modified()
            {
                self.interaction.focal_delete.key_hold = None;
                self.focus.focus(window);
                return true;
            }
            if event.keystroke.modifiers == gpui::Modifiers::default() {
                if event.keystroke.key == "up" {
                    return self.step_mark_menu_highlight(-1);
                }
                if event.keystroke.key == "down" {
                    return self.step_mark_menu_highlight(1);
                }
            }
        }

        if event.keystroke.key != "'" || event.keystroke.modifiers != gpui::Modifiers::default() {
            return false;
        }
        if let Some(hold) = &mut self.interaction.focal_delete.key_hold {
            if event.is_held && !hold.picker_open && !hold.committed {
                hold.picker_open = true;
                hold._hold_task = None;
            }
            return true;
        }
        if event.is_held || !self.focal_key_context_valid(window, cx) {
            return false;
        }

        let items = self.mark_menu_items();
        let highlighted = self.active_mark_menu_index(&items);
        let anchor = window.mouse_position();
        self.interaction.focal_delete.hold_generation = self
            .interaction
            .focal_delete
            .hold_generation
            .wrapping_add(1);
        let generation = self.interaction.focal_delete.hold_generation;
        let hold_task = cx.spawn(async move |view, cx| {
            cx.background_executor().timer(HOLD_PICKER_DELAY).await;
            let _ = view.update(cx, |view, cx| {
                if let Some(hold) = &mut view.interaction.focal_delete.key_hold
                    && hold.generation == generation
                    && !hold.picker_open
                    && !hold.committed
                {
                    hold.picker_open = true;
                    hold._hold_task = None;
                    cx.notify();
                }
            });
        });
        self.interaction.focal_delete.key_hold = Some(FocalKeyHold {
            anchor,
            picker_open: false,
            highlighted,
            committed: false,
            generation,
            _hold_task: Some(hold_task),
        });
        true
    }

    pub(in crate::editor) fn focal_delete_key_up(
        &mut self,
        event: &KeyUpEvent,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key != "'" {
            return false;
        }
        let Some(hold) = self.interaction.focal_delete.key_hold.take() else {
            return false;
        };
        if hold.committed || self.mode != EditorMode::Arrangement {
            return true;
        }
        if hold.picker_open {
            let items = self.mark_menu_items();
            let target = items
                .get(hold.highlighted)
                .map(|entry| entry.target)
                .unwrap_or_else(|| self.default_focal_mark_target());
            self.select_mark_brush_target(target, true, cx);
        } else {
            self.set_mark_brush_active(!self.interaction.focal_delete.brush_active, cx);
        }
        true
    }

    /// Cancel transient held key/stroke/hover state (used on blur, deactivate, resize)
    /// without clearing persistent brush mode or an open mark-type editor modal.
    pub(in crate::editor) fn cancel_focal_transient(&mut self) -> bool {
        let stroke_cancelled = self.cancel_focal_brush();
        self.interaction.focal_delete.key_hold.take().is_some()
            || self.interaction.focal_delete.hovered.take().is_some()
            || std::mem::take(&mut self.interaction.focal_delete.consumed_mouse_down)
            || stroke_cancelled
    }

    /// Cancel all focal UI state when leaving Arrangement mode.
    pub(in crate::editor) fn cancel_focal_on_mode_change(&mut self) -> bool {
        let transient = self.cancel_focal_transient();
        let modal = self.interaction.focal_delete.editor_modal.take().is_some();
        let pending = self
            .interaction
            .focal_delete
            .pending_starter_action
            .take()
            .is_some();
        transient || modal || pending
    }

    /// Progressive Escape handling: inline edit -> editor modal -> held `'` ->
    /// active brush stroke -> exit brush mode.
    pub(in crate::editor) fn cancel_focal_for_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.interaction.focal_delete.is_editing() {
            self.cancel_mark_type_edit(window, cx);
            return true;
        }
        if self.interaction.focal_delete.is_editor_open() {
            self.close_mark_type_editor(window, cx);
            return true;
        }
        if self.interaction.focal_delete.key_hold.take().is_some() {
            self.focus.focus(window);
            return true;
        }
        if self.cancel_focal_brush() {
            return true;
        }
        if self.interaction.focal_delete.brush_active {
            self.set_mark_brush_active(false, cx);
            return true;
        }
        false
    }

    /// Hit-test visible Arrangement mark ranges at window pointer `(x, y)`
    /// using the exact lane and viewport geometry rendered by [`Self::focal_lane_overlays`].
    pub(in crate::editor) fn hit_test_focal_range(
        &self,
        x: f32,
        y: f32,
    ) -> Option<FocalRangeTarget> {
        if !self.interaction.focal_delete.show_marks
            || self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
        {
            return None;
        }
        let state = self.state.as_ref()?;
        let viewport = self.visible_viewport(state.timeline_frames);
        let viewport_end = viewport.start.checked_add(viewport.length)?;
        if viewport.length == 0 {
            return None;
        }
        let (track_id, lane) = self.visible_lane_at(x, y)?;
        if lane.width <= 0.0 || lane.height <= 0.0 {
            return None;
        }
        let track = state.project.track(track_id)?;
        let tempo = state.project.tempo_map();
        for &range in track.focal_ranges() {
            if self.focal_brush_pending_erases_range(track_id, range) {
                continue;
            }
            let Ok(start_frame) = tempo.beat_to_frame(range.start()) else {
                continue;
            };
            let Ok(end_frame) = tempo.beat_to_frame(range.end()) else {
                continue;
            };
            let visible_start = start_frame.max(viewport.start);
            let visible_end = end_frame.min(viewport_end);
            if visible_start >= visible_end {
                continue;
            }
            let left_frac = (visible_start - viewport.start) as f32 / viewport.length as f32;
            let width_frac = (visible_end - visible_start) as f32 / viewport.length as f32;
            let left_px = lane.left + left_frac * lane.width;
            let right_px = (left_px + width_frac * lane.width).max(left_px + 2.0);
            if x >= left_px && x <= right_px {
                return Some(FocalRangeTarget {
                    track: track_id,
                    range,
                });
            }
        }
        None
    }

    pub(in crate::editor) fn update_focal_brush_hover(&mut self, x: f32, y: f32) -> bool {
        let next = if self.is_mark_brush_mode() && !self.focal_brush_held() {
            self.hit_test_focal_range(x, y)
        } else {
            None
        };
        if self.interaction.focal_delete.hovered != next {
            self.interaction.focal_delete.hovered = next;
            true
        } else {
            false
        }
    }

    pub(in crate::editor) fn finish_focal_delete_mouse_up(&mut self) -> bool {
        std::mem::take(&mut self.interaction.focal_delete.consumed_mouse_down)
    }

    /// Lane overlays highlighting every visible mark range on `track` in its
    /// mark type's color, covering both clips and empty lane time. Lights up on
    /// hover while mark brush mode is active. Empty when track marks are hidden.
    pub(in crate::editor) fn focal_lane_overlays(
        &self,
        state: &ViewState,
        track: &Track,
        viewport: Viewport,
        scale_factor: f32,
        theme: impl theme::ThemeSource,
    ) -> Vec<AnyElement> {
        let active_theme = theme.active_theme();
        if !self.interaction.focal_delete.show_marks {
            return Vec::new();
        }
        let ranges = track.focal_ranges();
        if ranges.is_empty() || viewport.length == 0 {
            return Vec::new();
        }
        let Some(viewport_end) = viewport.start.checked_add(viewport.length) else {
            return Vec::new();
        };
        let tempo = state.project.tempo_map();
        let brush_mode = self.is_mark_brush_mode();
        let hovered_range = if brush_mode && !self.focal_brush_held() {
            self.interaction
                .focal_delete
                .hovered
                .filter(|target| target.track == track.id())
                .map(|target| target.range)
        } else {
            None
        };
        let track_id = track.id();
        let hairline = 1.0 / scale_factor.max(1.0);
        let label_bg = theme::color_in(active_theme, theme::PaletteRole::Background);

        let mut overlays = Vec::new();
        for (index, &range) in ranges.iter().enumerate() {
            if self.focal_brush_pending_erases_range(track_id, range) {
                continue;
            }
            let Ok(start_frame) = tempo.beat_to_frame(range.start()) else {
                continue;
            };
            let Ok(end_frame) = tempo.beat_to_frame(range.end()) else {
                continue;
            };
            let visible_start = start_frame.max(viewport.start);
            let visible_end = end_frame.min(viewport_end);
            if visible_start >= visible_end {
                continue;
            }
            let left_frac = (visible_start - viewport.start) as f32 / viewport.length as f32;
            let width_frac = (visible_end - visible_start) as f32 / viewport.length as f32;
            let show_left_edge = start_frame >= viewport.start;
            let show_right_edge = end_frame <= viewport_end;
            let mark_type = state.project.mark_type(range.mark_type());
            let accent = mark_type.map_or_else(
                || focal_color(active_theme),
                |mt| theme::element_colors(active_theme, mt.color()).accent,
            );
            let hover_accent = focal_hover_color(accent);
            let is_hovered = hovered_range == Some(range);
            let line_color = if is_hovered { hover_accent } else { accent };
            let wash_alpha = if is_hovered { 0.38 } else { 0.18 };
            let top_bar_height = if is_hovered { 3.5 } else { 2.5 };
            let bottom_rule_height = if is_hovered { 2.5 } else { 1.5 };
            let bottom_rule_alpha = if is_hovered { 1.0 } else { 0.65 };
            let edge_width = if is_hovered { 2.0 } else { hairline };
            let edge_alpha = if is_hovered { 0.95 } else { 0.60 };
            let label = mark_type.map(MarkType::name).filter(|_| width_frac >= 0.02);

            let overlay = div()
                .debug_selector(move || format!("focal-range-{}-{index}", track_id.value()))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left_frac))
                .w(relative(width_frac))
                .overflow_hidden()
                .when(brush_mode, |el| el.cursor_crosshair())
                // Translucent mark-type wash over clips and empty lane time.
                .bg(Hsla::from(rgb(line_color)).alpha(wash_alpha))
                // Bold luminous top accent bar.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(top_bar_height))
                        .bg(rgb(line_color)),
                )
                // Bottom anchor rule.
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(bottom_rule_height))
                        .bg(Hsla::from(rgb(line_color)).alpha(bottom_rule_alpha)),
                )
                .when(show_left_edge, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(px(edge_width))
                            .bg(Hsla::from(rgb(line_color)).alpha(edge_alpha)),
                    )
                })
                .when(show_right_edge, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(edge_width))
                            .bg(Hsla::from(rgb(line_color)).alpha(edge_alpha)),
                    )
                })
                .when_some(label, |el, name| {
                    el.child(
                        div()
                            .debug_selector(move || {
                                format!("focal-range-label-{}-{index}", track_id.value())
                            })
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
                            .text_color(rgb(line_color))
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(theme::text(name)),
                    )
                })
                .when(is_hovered, |el| {
                    el.child(
                        div()
                            .debug_selector(move || {
                                format!("focal-range-hover-{}-{index}", track_id.value())
                            })
                            .absolute()
                            .inset_0()
                            .border_1()
                            .border_color(Hsla::from(rgb(hover_accent)).alpha(0.95)),
                    )
                });
            overlays.push(overlay.into_any_element());
        }
        overlays
    }
}
