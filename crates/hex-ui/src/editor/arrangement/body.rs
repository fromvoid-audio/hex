//! Scrollable Arrangement track-list body, clip/time-selection overlays, and pointer handlers.
use super::*;
use crate::editor::EditorView;
use crate::theme;
use gpui::{
    Context, Div, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollWheelEvent,
    canvas, div, point, px, rgb,
};

impl EditorView {
    pub(super) fn arrangement_body(
        &self,
        mut body: Div,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        if self
            .interaction
            .time_range_move_gesture
            .as_ref()
            .is_some_and(|gesture| gesture.copy_modifier)
        {
            body = body.cursor(gpui::CursorStyle::DragCopy);
        }
        let mut body = body
            .id("arrangement-content")
            .debug_selector(|| "arrangement-content".to_owned())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.open_arranger_grid_context_menu(event.position, window, cx);
                }),
            );
        let header_width = self.track_header_width();
        let playhead_viewport = self
            .state
            .as_ref()
            .map(|state| self.visible_viewport(state.timeline_frames));
        let playhead_slots = std::rc::Rc::clone(&self.audio_pub.playback_subviews.slots);
        let measure_entity = cx.entity();
        let prepaint_entity = measure_entity.clone();
        body = body.child(
            canvas(
                move |bounds, window, cx| {
                    let mask = window.content_mask().bounds;
                    let visible_bounds = clip_bounds_to_mask(bounds, mask);
                    prepaint_entity.update(cx, |view, _| {
                        view.timeline_caches.arrangement_bounds =
                            Some(crate::editor::drag::LaneBounds {
                                left: f32::from(visible_bounds.origin.x),
                                width: f32::from(visible_bounds.size.width).max(0.0),
                                top: f32::from(visible_bounds.origin.y),
                                height: f32::from(visible_bounds.size.height).max(0.0),
                            });
                        view.timeline_caches.arrangement_bounds_epoch =
                            view.timeline_caches.drag_layout_generation;
                    });
                    if let Some(viewport) = playhead_viewport
                        && let Ok(mut slots) = playhead_slots.try_borrow_mut()
                    {
                        slots.arrangement_body = Some(crate::editor::drag::LaneBounds {
                            left: f32::from(bounds.origin.x),
                            width: f32::from(bounds.size.width),
                            top: f32::from(bounds.origin.y),
                            height: f32::from(bounds.size.height),
                        });
                        slots.arrangement_body_clip = Some(mask);
                        slots.arrangement_header_width = header_width;
                        slots.arrangement_viewport = Some(viewport);
                    }
                },
                move |bounds, _, window, cx| {
                    let mask = window.content_mask().bounds;
                    let hit_bounds = clip_timeline_hit_bounds(bounds, mask);
                    measure_entity.update(cx, |view, cx| {
                        if view.sliding_clip().is_some() && view.focus.is_focused(window) {
                            window.renew_pointer_capture(
                                cx.entity_id(),
                                gpui::CursorStyle::ResizeLeftRight,
                            );
                        }
                        if view.clip_paint_held() && view.focus.is_focused(window) {
                            window.renew_pointer_capture(cx.entity_id(), gpui::CursorStyle::Arrow);
                        }
                        if view.focal_brush_held() && view.focus.is_focused(window) {
                            window.renew_pointer_capture(
                                cx.entity_id(),
                                gpui::CursorStyle::Crosshair,
                            );
                        }
                        view.track_reorder_painted();
                    });
                    let zoom_entity = measure_entity.clone();
                    window.on_mouse_event(move |event: &ScrollWheelEvent, phase, _window, cx| {
                        if !phase.capture()
                            || !bounds_or_leading_buffer_contains(hit_bounds, event.position)
                        {
                            return;
                        }
                        if Self::row_size_wheel(event) {
                            zoom_entity.update(cx, |view, _| view.remember_row_size_scroll());
                            return;
                        }
                        if f32::from(event.position.x)
                            >= f32::from(hit_bounds.origin.x)
                                + (f32::from(hit_bounds.size.width) - header_width).max(0.0)
                        {
                            return;
                        }
                        let delta_y = -f32::from(event.physical_delta().pixel_delta(px(80.0)).y);
                        if !delta_y.is_finite() || delta_y == 0.0 {
                            return;
                        }
                        let view = zoom_entity.read(cx);
                        if view.has_blocking_overlay() {
                            return;
                        }
                        cx.stop_propagation();
                        zoom_entity.update(cx, |view, cx| {
                            if view.has_blocking_overlay() {
                                return;
                            }
                            if view.zoom_timeline_wheel_at(
                                event.position.x,
                                f32::from(hit_bounds.origin.x),
                                (f32::from(hit_bounds.size.width) - header_width).max(0.0),
                                delta_y,
                            ) {
                                cx.notify();
                            }
                        });
                    });
                    let start_entity = measure_entity.clone();
                    let pan_bounds = hit_bounds;
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                        if !phase.capture()
                            || event.button != MouseButton::Middle
                            || !bounds_or_leading_buffer_contains(pan_bounds, event.position)
                            || f32::from(event.position.x)
                                >= f32::from(pan_bounds.origin.x)
                                    + (f32::from(pan_bounds.size.width) - header_width).max(0.0)
                        {
                            return;
                        }
                        let started = start_entity.update(cx, |view, cx| {
                            let started = view.begin_arrangement_pan(
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                            );
                            if started {
                                cx.notify();
                            }
                            started
                        });
                        if started {
                            cx.stop_propagation();
                        }
                    });
                    let move_entity = measure_entity.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if !phase.capture() {
                            return;
                        }
                        if event.pressed_button != Some(MouseButton::Middle) {
                            move_entity.update(cx, |view, cx| {
                                if view.cancel_arrangement_pan() {
                                    cx.notify();
                                }
                            });
                            return;
                        }
                        let moved = move_entity.update(cx, |view, cx| {
                            let moved = view.update_arrangement_pan(
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                            );
                            if moved {
                                cx.notify();
                            }
                            moved
                        });
                        if moved {
                            cx.stop_propagation();
                        }
                    });
                    let up_entity = measure_entity.clone();
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                        if !phase.capture() || event.button != MouseButton::Middle {
                            return;
                        }
                        let canceled = up_entity.update(cx, |view, cx| {
                            let canceled = view.cancel_arrangement_pan();
                            if canceled {
                                cx.notify();
                            }
                            canceled
                        });
                        if canceled {
                            cx.stop_propagation();
                        }
                    });
                    let cursor_down_entity = measure_entity.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if !phase.capture() || event.button != MouseButton::Left {
                            return;
                        }
                        let x = f32::from(event.position.x);
                        let y = f32::from(event.position.y);
                        let started = cursor_down_entity.update(cx, |view, cx| {
                            // Foreground controls own the press while open.
                            if view.has_blocking_overlay()
                                || view.pointer_hits_review_handle(event.position)
                                || view.pointer_hits_main_locator(event.position)
                                || view.pointer_hits_bottom_play_start_marker(
                                    event.position,
                                    event.modifiers,
                                )
                            {
                                return false;
                            }
                            if view.arranged_event_press(event, window, cx) {
                                return true;
                            }
                            if view.cut_at_pointer(event, window, cx) {
                                return true;
                            }
                            if view.interaction.gain_brush.armed.is_some()
                                && view.visible_lane_at(x, y).is_some()
                            {
                                view.begin_gain_brush(x, y, window, cx);
                                return true;
                            }
                            if view.is_mark_brush_mode() {
                                if view.begin_focal_brush(x, y, event.modifiers, &*cx) {
                                    view.focus.focus(window);
                                    if !view.capture_focal_brush(window, cx) {
                                        view.cancel_focal_brush();
                                    }
                                    cx.notify();
                                    return true;
                                }
                                return false;
                            }
                            // Empty space below tracks places a project-level point
                            // cursor immediately on mouse-down and arms a tail drag
                            // that promotes into project-scope range selection if moved.
                            if let Some(lane) = view.painted_arrangement_tail(x, y) {
                                return view.press_empty_arrangement_cursor(
                                    x,
                                    y,
                                    lane,
                                    event.modifiers,
                                    window,
                                    cx,
                                );
                            }
                            if view.pointer_hits_section_launch(x, y)
                                || view.pointer_hits_arrangement_scene_drag(x, y, event.modifiers)
                            {
                                return false;
                            }
                            if view.arrangement_range_override_held() {
                                let started = view.begin_main_time_selection_gesture(
                                    x,
                                    y,
                                    event.modifiers.secondary(),
                                    event.modifiers.shift,
                                ) || view.begin_time_selection_gesture(
                                    x,
                                    y,
                                    event.modifiers.secondary(),
                                    event.modifiers.shift,
                                );
                                if started {
                                    view.focus.focus(window);
                                    view.focus_detail_context(window, cx);
                                    cx.notify();
                                }
                                return started;
                            }
                            if view.begin_section_pointer(
                                x,
                                y,
                                event.click_count == 2,
                                event.modifiers,
                                cx,
                            ) {
                                view.focus.focus(window);
                                if !view.capture_section_drag(window, cx) {
                                    view.cancel_section_pointer();
                                }
                                cx.notify();
                                return true;
                            }
                            view.interaction.option_held = event.modifiers.alt;
                            if view.pointer_hits_priority_clip_control(
                                x,
                                y,
                                event.modifiers.alt,
                                window.scale_factor(),
                            ) {
                                return false;
                            }
                            if event.modifiers.secondary()
                                && event.modifiers.alt
                                && !event.modifiers.shift
                                && (!cfg!(target_os = "macos") || !event.modifiers.control)
                                && view.begin_clip_slide(event, window, cx)
                            {
                                return true;
                            }
                            if event.click_count == 2
                                && let Some((track, _)) = view.visible_lane_at(x, y)
                                && let Some(clip) = view.visible_clip_at_pointer(track, x, y)
                            {
                                view.select_clip_header(track, clip, event.modifiers, window, cx);
                                view.focus.focus(window);
                                return true;
                            }
                            if event.click_count == 2
                                && let Some((track, segment)) =
                                    view.group_head_segment_at(x, y, false)
                                && view.select_group_head_segment(
                                    track,
                                    segment,
                                    event.modifiers.shift,
                                )
                            {
                                view.focus.focus(window);
                                cx.notify();
                                return true;
                            }
                            if event.click_count == 2
                                && !event.modifiers.shift
                                && view.begin_clip_paint(x, y, event.modifiers.secondary())
                            {
                                view.focus.focus(window);
                                if !view.capture_clip_paint(window, cx) {
                                    view.cancel_clip_paint();
                                }
                                cx.notify();
                                return true;
                            }
                            let move_started = (!event.modifiers.shift
                                || view.merge_bounce_armed_before_drag())
                                && (view.begin_main_time_range_move_gesture(x, y)
                                    || view.begin_time_range_move_gesture(x, y));
                            let started = if move_started {
                                if view.group_head_segment_at(x, y, true).is_some() {
                                    view.interaction.suppress_cursor_click = true;
                                }
                                view.update_time_range_copy_modifier(event.modifiers.alt);
                                true
                            } else if let Some((track, segment)) =
                                view.group_head_segment_at(x, y, true)
                                && view.select_group_head_segment(
                                    track,
                                    segment,
                                    event.modifiers.shift,
                                )
                            {
                                if !event.modifiers.shift
                                    && view.begin_time_range_move_gesture(x, y)
                                {
                                    view.interaction.suppress_cursor_click = true;
                                    view.update_time_range_copy_modifier(event.modifiers.alt);
                                }
                                true
                            } else {
                                view.begin_main_time_selection_gesture(
                                    x,
                                    y,
                                    event.modifiers.secondary(),
                                    event.modifiers.shift,
                                ) || view.begin_time_selection_gesture(
                                    x,
                                    y,
                                    event.modifiers.secondary(),
                                    event.modifiers.shift,
                                )
                            };
                            if started {
                                view.focus.focus(window);
                                if !move_started {
                                    view.focus_detail_context(window, cx);
                                }
                                cx.notify();
                            }
                            started
                        });
                        if started {
                            // Selection and time-range move updates invalidate the live owner/overlays only.
                            cx.stop_propagation();
                        }
                    });
                    let cursor_move_entity = measure_entity.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if !phase.capture() {
                            return;
                        }
                        let x = f32::from(event.position.x);
                        let y = f32::from(event.position.y);
                        let changed = cursor_move_entity.update(cx, |view, cx| {
                            if view.focal_brush_held() {
                                let changed = if event.pressed_button == Some(MouseButton::Left) {
                                    view.update_focal_brush(x, y, event.modifiers)
                                } else {
                                    view.cancel_focal_brush()
                                };
                                if changed {
                                    cx.notify();
                                }
                                return changed;
                            }
                            if view.is_mark_brush_mode() {
                                if view.update_focal_brush_hover(x, y) {
                                    cx.notify();
                                }
                                return false;
                            }
                            if view.timeline_nav.sections.held() {
                                let changed = if event.pressed_button == Some(MouseButton::Left) {
                                    view.update_section_pointer(x, y, event.modifiers)
                                } else {
                                    view.cancel_section_pointer()
                                };
                                if changed {
                                    cx.notify();
                                }
                                return changed;
                            }
                            if view.interaction.clip_paint_gesture.is_some() {
                                let changed = if event.pressed_button == Some(MouseButton::Left) {
                                    view.update_clip_paint(x, y, event.modifiers.secondary())
                                } else {
                                    view.cancel_clip_paint()
                                };
                                if changed {
                                    cx.notify();
                                }
                                return changed;
                            }
                            let changed = view.update_time_range_move_gesture(
                                x,
                                y,
                                event.modifiers.secondary(),
                            ) || view.update_time_selection_gesture(
                                x,
                                y,
                                event.modifiers.secondary(),
                            );
                            if changed {
                                if view.device_panel.active
                                    && view.interaction.time_selection_gesture.is_some()
                                {
                                    view.focus_detail_context(window, cx);
                                }
                                cx.notify();
                            }
                            changed
                        });
                        if changed {
                            cx.stop_propagation();
                        }
                    });
                    let cursor_up_entity = measure_entity.clone();
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        if !phase.capture() || event.button != MouseButton::Left {
                            return;
                        }
                        cursor_up_entity.update(cx, |view, cx| {
                            let x = f32::from(event.position.x);
                            let y = f32::from(event.position.y);
                            if view.finish_focal_brush(x, y, event.modifiers) {
                                cx.stop_propagation();
                                cx.notify();
                                return;
                            }
                            if view.finish_focal_delete_mouse_up() {
                                cx.stop_propagation();
                                return;
                            }
                            if view.finish_section_pointer(x, y, event.modifiers) {
                                cx.stop_propagation();
                                cx.notify();
                                return;
                            }
                            if view.finish_clip_paint(x, y, event.modifiers.secondary()) {
                                cx.stop_propagation();
                                cx.notify();
                                return;
                            }
                            view.refresh_time_gesture_modifiers(
                                event.modifiers.secondary(),
                                event.modifiers.alt,
                            );
                            let _ = view.update_time_range_move_gesture(
                                x,
                                y,
                                event.modifiers.secondary(),
                            ) || view.update_time_selection_gesture(
                                x,
                                y,
                                event.modifiers.secondary(),
                            );
                            if view.device_panel.active
                                && view.interaction.time_selection_gesture.is_some()
                            {
                                view.focus_detail_context(window, cx);
                            }
                            let finished = view.finish_time_range_move_gesture()
                                || view.finish_time_selection_gesture();
                            if finished {
                                cx.notify();
                            }
                        });
                    });
                },
            )
            .absolute()
            .inset_0(),
        );
        if let Some(selection) = self.interaction.time_selection.filter(|selection| {
            self.interaction.time_selection_project_scope
                && selection.anchor_frame != selection.end_frame
        }) {
            let owner = cx.entity();
            body = body.child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, cx| {
                        let view = owner.read(cx);
                        let (Some(lane), Some(state)) =
                            (view.painted_arrangement_tail_bounds(), view.state.as_ref())
                        else {
                            return;
                        };
                        let viewport = view.visible_viewport(state.timeline_frames);
                        let (start, end) = (
                            selection.anchor_frame.min(selection.end_frame),
                            selection.anchor_frame.max(selection.end_frame),
                        );
                        let Some(view_end) = viewport.end() else {
                            return;
                        };
                        let start = start.max(viewport.start);
                        let end = end.min(view_end);
                        if start >= end {
                            return;
                        }
                        let (Some(left), Some(right)) =
                            (viewport.fraction(start), viewport.fraction(end))
                        else {
                            return;
                        };
                        let fill = gpui::Background::from(rgb(
                            view.active_time_selection_fill(theme::ActiveTheme::get(cx))
                        ))
                        .opacity(theme::TIME_SELECTION_OPACITY);
                        window.paint_quad(gpui::fill(
                            gpui::Bounds::new(
                                point(px(lane.left + left * lane.width), px(lane.top)),
                                gpui::size(px((right - left) * lane.width), px(lane.height)),
                            ),
                            fill,
                        ));
                    },
                )
                .absolute()
                .inset_0(),
            );
        }
        body = body
            .children(self.arrangement_device_drop_preview(active_theme))
            .children(self.external_audio_preview(active_theme));
        if let Some(drag) = self.browser.active_audio_drag.as_ref()
            && self.browser_sampler_drop_ready(drag, cx).is_ok()
            && let Some(line_y) = self.device_panel.sampler_load.header_insertion_line_y
            && let Some(bounds) = self.timeline_caches.arrangement_bounds
            && line_y >= bounds.top
            && line_y < bounds.top + bounds.height
        {
            body = body.child(
                div()
                    .id("sampler-track-insert-preview")
                    .debug_selector(|| "sampler-track-insert-preview".to_owned())
                    .absolute()
                    .right_0()
                    .top(px((line_y - bounds.top - 1.0).max(0.0)))
                    .w(px(header_width))
                    .h(px(2.0))
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Secondary,
                    ))),
            );
        }
        let insertion_line_y = if self
            .state()
            .is_some_and(|state| state.project.tracks().is_empty())
        {
            None
        } else {
            self.browser
                .pending_sample_drop
                .as_ref()
                .and_then(|drop| drop.insertion_line_y)
                .or_else(|| self.displayed_browser_audio_drag()?.insertion_line_y.get())
                .or_else(|| {
                    self.displayed_clip_drag()
                        .and_then(|drag| drag.insertion_line_y.get())
                })
                .or_else(|| {
                    self.displayed_console_clip_drop()?
                        .insertion
                        .map(|(y, _)| y)
                })
                .or_else(|| self.time_range_move_insertion_line_y())
                .or_else(|| self.browser.saved_line.upgrade()?.get())
        };
        if let Some(line_y) = insertion_line_y
            && let Some(bounds) = self.timeline_caches.arrangement_bounds
        {
            let relative_y = line_y - bounds.top;
            if let Some((_, x)) = self.displayed_console_clip_drop().and_then(|p| p.insertion) {
                body = body.child(
                    div()
                        .id("console-insert-time")
                        .debug_selector(|| "console-insert-time".to_owned())
                        .absolute()
                        .top(px((relative_y - 6.).max(0.)))
                        .left(px(x - bounds.left - 1.))
                        .h(px(12.))
                        .w(px(2.))
                        .bg(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Primary,
                        ))),
                );
            }
            if relative_y.is_finite() && relative_y >= 0.0 && relative_y < bounds.height {
                body = body.child(
                    div()
                        .id("track-insert-preview")
                        .debug_selector(|| "track-insert-preview".to_owned())
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px((relative_y - 1.0).max(0.0)))
                        .h(px(2.0))
                        .bg(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Secondary,
                        )))
                        .children(
                            self.displayed_clip_drag()
                                .filter(|drag| drag.alias_copy())
                                .map(|_| crate::editor::tracks::alias_drag_badge(active_theme)),
                        ),
                );
            }
        }
        if let Some(viewport) = playhead_viewport
            && self.selected_clip.is_some()
        {
            let owner = cx.entity();
            body = body.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let mut lane =
                            clip_timeline_hit_bounds(bounds, window.content_mask().bounds);
                        lane.size.width -= px(header_width);
                        owner.read(cx).clip_selection_edges(viewport, lane).paint(
                            lane,
                            theme::color_in(active_theme, theme::PaletteRole::Primary),
                            window,
                            "clips",
                        );
                    },
                )
                .absolute()
                .inset_0(),
            );
        }
        body.children(
            self.gain_brush_layer(cx)
                .map(|layer| layer.right(px(header_width))),
        )
        .children(
            self.cut_line_layer(cx)
                .map(|layer| layer.right(px(header_width))),
        )
        .children(
            self.arrangement_tool_cursor_layer()
                .map(|layer| layer.right(px(header_width))),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn automation_keeps_the_audio_body_when_double_clicking_a_header(cx: &mut gpui::TestAppContext) {
    use crate::editor::clip_drag_ui_test::upper_rail_owned_fixture;
    use gpui::{Modifiers, VisualTestContext, size};
    let (_files, window, editor) = upper_rail_owned_fixture(cx);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    let id = editor.update(&mut visual, |v, cx| {
        let track = &v.state.as_ref().unwrap().project.tracks()[0];
        let id = track.clips()[0].id();
        v.selected_track = Some(track.id());
        v.selected_clip = Some(id);
        v.toggle_automation_view(cx);
        assert!(v.tracks.automation_view.enabled);
        id
    });
    visual.run_until_parked();
    let selector: &'static str = Box::leak(format!("clip-name-{}", id.value()).into_boxed_str());
    for enabled in [true, false] {
        let position = visual
            .debug_bounds(selector)
            .expect("audio clip header")
            .center();
        visual.simulate_event(MouseDownEvent {
            position,
            button: MouseButton::Left,
            click_count: 2,
            modifiers: Modifiers::default(),
            first_mouse: false,
        });
        visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("arranged-event-header-1-0").is_some(),
            !enabled
        );
        if enabled {
            editor.update(&mut visual, |v, cx| {
                v.toggle_automation_view(cx);
            });
            visual.run_until_parked();
        }
    }
}
