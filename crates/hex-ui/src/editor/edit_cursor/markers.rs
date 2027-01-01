//! Arrangement edit cursor & locked play-start marker and vertical line rendering.

use crate::editor::{EditorView, edit_cursor::EditCursor, playback_subviews, viewport::Viewport};
use crate::theme;
use gpui::{Context, Div, canvas, div, prelude::*, px};

impl EditorView {
    /// Paint the same live range bounds above the loop rail and at the bottom
    /// of Arrangement. No canonical state or pointer-capture ownership changes.
    pub(in crate::editor) fn edit_cursor_markers(
        &self,
        viewport: Viewport,
        edge: hex_widgets::TimeMarkerEdge,
        guide: Option<u64>,
        clip_editor_start: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        use hex_widgets::{TimeMarkerEndpoint as Endpoint, time_position_marker};
        let active_theme = theme::ActiveTheme::get(cx);
        let locked = self.valid_locked_play_start();
        let cursor = self
            .interaction
            .edit_cursor
            .filter(|cursor| cursor.generation == self.project_generation);
        // The cursor and range move with scenes that are still being placed.
        let placed = self.scene_time_preview();
        let cursor = cursor
            .map(|cursor| EditCursor {
                frame: placed.map_or(cursor.frame, |(start, _)| start),
                ..cursor
            })
            .or(locked);
        let reset = self.interaction.play_start_at_beginning
            && guide.is_none()
            && !self.ruler_locked_play_start_drag_active();
        let clip_editor_start =
            clip_editor_start.filter(|_| !reset && guide.is_none() && locked.is_none());
        let selection_start =
            if reset || guide.is_some() || (cursor.is_none() && self.selected_clip.is_none()) {
                None
            } else {
                self.selected_arrangement_play_start()
            };
        let clip_start = selection_start.filter(|_| self.selected_clip.is_some());
        let cursor_frame = cursor
            .map(|cursor| cursor.frame)
            .or(clip_editor_start)
            .or(guide)
            .or(reset.then_some(0))
            .or(clip_start)?;
        let automation_point_cursor =
            self.tracks.automation_view.enabled && self.project_point_cursor().is_some();
        let (start, end) = if automation_point_cursor {
            (cursor_frame, cursor_frame)
        } else if let Some(placed) = placed {
            placed
        } else {
            self.interaction
                .time_selection
                .map_or((cursor_frame, cursor_frame), |selection| {
                    (
                        selection.anchor_frame.min(selection.end_frame),
                        selection.anchor_frame.max(selection.end_frame),
                    )
                })
        };
        let edge_name = match edge {
            hex_widgets::TimeMarkerEdge::Top => "top",
            hex_widgets::TimeMarkerEdge::Bottom => "bottom",
        };
        if locked.is_none()
            && clip_editor_start.is_none()
            && start == end
            && selection_start.is_some()
            && clip_start.is_none()
        {
            return None;
        }
        let mut markers = Vec::new();
        if guide.is_none() && start != end {
            for (frame, endpoint, name) in [
                (start, Endpoint::Start, "start"),
                (end, Endpoint::End, "end"),
            ] {
                if let Some(marker) = viewport.fraction(frame).and_then(|position| {
                    time_position_marker(
                        format!("time-marker-{edge_name}-{name}").into(),
                        position,
                        endpoint,
                        edge,
                        theme::time_position_marker_color(active_theme),
                    )
                }) {
                    markers.push(marker.into_any_element());
                }
            }
        }
        if let Some(frame) = guide
            && let Some(marker) = viewport.fraction(frame).and_then(|position| {
                time_position_marker(
                    format!("clip-move-guide-{edge_name}").into(),
                    position,
                    Endpoint::Point,
                    edge,
                    theme::time_position_marker_color(active_theme),
                )
            })
        {
            markers.push(marker.into_any_element());
        }
        let point_frame = if let Some(locked) = locked {
            Some(locked.frame)
        } else if clip_editor_start.is_some() {
            clip_editor_start
        } else if guide.is_some() || start != end {
            None
        } else if selection_start.is_some() {
            clip_start.map(|_| self.playback_start_frame())
        } else {
            cursor.map(|cursor| cursor.frame)
        };
        if reset
            && let Some(marker) = viewport.fraction(0).and_then(|position| {
                time_position_marker(
                    format!("transport-start-{edge_name}").into(),
                    position,
                    Endpoint::Point,
                    edge,
                    theme::time_position_marker_color(active_theme),
                )
            })
        {
            markers.push(marker.into_any_element());
        }
        let (_, isolated_project_markers) =
            self.isolated_project_point_cursor_display(guide, clip_editor_start);
        if !reset
            && !isolated_project_markers
            && let Some(frame) = point_frame
            && let Some(position) = viewport.fraction(frame)
            && let Some(mut marker) = if locked.is_some() && self.uses_sibling_playback_overlay() {
                if position.is_finite() && (0.0..=1.0).contains(&position) {
                    let slots = std::rc::Rc::clone(&self.audio_pub.playback_subviews.slots);
                    let bottom_entity =
                        (edge == hex_widgets::TimeMarkerEdge::Bottom).then(|| cx.entity());
                    Some(
                        div()
                            .absolute()
                            .left(gpui::relative(position))
                            .ml(px(-5.0))
                            .w(px(10.0))
                            .h(px(hex_widgets::TIME_POSITION_MARKER_HEIGHT))
                            .when(edge == hex_widgets::TimeMarkerEdge::Top, |m| m.top_0())
                            .when(edge == hex_widgets::TimeMarkerEdge::Bottom, |m| {
                                m.bottom_0()
                            })
                            .child(
                                canvas(
                                    move |bounds, window, cx| {
                                        if let Ok(mut slots) = slots.try_borrow_mut() {
                                            slots.locked_markers.push(
                                                playback_subviews::LockedMarkerSlot {
                                                    edge,
                                                    bounds,
                                                    clip_mask: window.content_mask().bounds,
                                                },
                                            );
                                        }
                                        if let Some(entity) = &bottom_entity {
                                            entity
                                                .read(cx)
                                                .interaction
                                                .bottom_play_start_marker_bounds
                                                .set(Some(bounds));
                                        }
                                    },
                                    |_, _, _, _| (),
                                )
                                .absolute()
                                .inset_0(),
                            ),
                    )
                } else {
                    None
                }
            } else {
                time_position_marker(
                    if locked.is_some() {
                        format!("locked-play-start-{edge_name}").into()
                    } else if clip_editor_start.is_some() {
                        format!("clip-editor-play-start-{edge_name}").into()
                    } else {
                        format!("time-marker-{edge_name}-start").into()
                    },
                    position,
                    Endpoint::Point,
                    edge,
                    locked.map_or_else(
                        || theme::time_position_marker_color(active_theme),
                        |point| point.locked_color(active_theme),
                    ),
                )
            }
        {
            if edge == hex_widgets::TimeMarkerEdge::Bottom
                && !(locked.is_some() && self.uses_sibling_playback_overlay())
            {
                let bounds_entity = cx.entity();
                marker = marker.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, _, cx| {
                            bounds_entity
                                .read(cx)
                                .interaction
                                .bottom_play_start_marker_bounds
                                .set(Some(bounds));
                        },
                    )
                    .absolute()
                    .inset_0(),
                );
            }
            markers.push(
                marker
                    .id(if edge == hex_widgets::TimeMarkerEdge::Top {
                        "play-start-lock-top"
                    } else {
                        "play-start-lock-bottom"
                    })
                    .cursor_pointer()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                            let is_locked = view.valid_locked_play_start().is_some();
                            let modifiers_ok = if is_locked {
                                Self::locked_play_start_drag_modifiers(event.modifiers)
                            } else {
                                event.modifiers == gpui::Modifiers::default()
                            };
                            if modifiers_ok {
                                let point =
                                    (f32::from(event.position.x), f32::from(event.position.y));
                                // Arrangement capture saw this press before the marker.
                                // Discard its pending tail drag so the marker can claim it.
                                if view
                                    .interaction
                                    .time_selection_gesture
                                    .as_ref()
                                    .is_some_and(|gesture| {
                                        !gesture.moved && gesture.tail_press == Some(point)
                                    })
                                {
                                    view.interaction.time_selection_gesture = None;
                                }
                                if is_locked {
                                    if view.begin_locked_play_start_drag(
                                        event.position,
                                        event.modifiers,
                                        cx,
                                    ) {
                                        view.focus.focus(window);
                                        cx.notify();
                                    }
                                } else {
                                    let current = clip_editor_start.filter(|frame| {
                                        view.focused_clip_editor_play_start(window) == Some(*frame)
                                    });
                                    if (clip_editor_start.is_none() || current.is_some())
                                        && view.lock_play_start(current, cx)
                                    {
                                        view.focus.focus(window);
                                    }
                                }
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .into_any_element(),
            );
        }
        // Point edits can leave a cursor at a different frame from the lock.
        // Only the locked marker toggles that lock.
        if !reset
            && guide.is_none()
            && start == end
            && let (Some(locked), Some(cursor)) = (locked, cursor)
            && cursor.frame != locked.frame
            && selection_start.is_none()
            && let Some(marker) = viewport.fraction(cursor.frame).and_then(|position| {
                time_position_marker(
                    format!("time-marker-{edge_name}-start").into(),
                    position,
                    Endpoint::Point,
                    edge,
                    theme::time_position_marker_color(active_theme),
                )
            })
        {
            markers.push(marker.into_any_element());
        }
        Some(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(hex_widgets::TIME_POSITION_MARKER_HEIGHT))
                .children(markers),
        )
    }

    pub(in crate::editor) fn edit_cursor_layer(
        &self,
        viewport: Viewport,
        guide: Option<u64>,
        clip_editor_start: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        self.interaction.bottom_play_start_marker_bounds.set(None);
        let markers = self.edit_cursor_markers(
            viewport,
            hex_widgets::TimeMarkerEdge::Bottom,
            guide,
            clip_editor_start,
            cx,
        );
        let active_theme = theme::ActiveTheme::get(cx);
        let (isolated_project_line, _) =
            self.isolated_project_point_cursor_display(guide, clip_editor_start);
        let line = if guide.is_some() {
            None
        } else if self.interaction.play_start_at_beginning
            && !self.ruler_locked_play_start_drag_active()
        {
            Some((
                0,
                theme::time_position_marker_color(active_theme),
                "transport-start-line",
                false,
            ))
        } else if isolated_project_line.is_some() {
            None
        } else {
            self.project_point_cursor().map(|cursor| {
                (
                    self.scene_time_preview()
                        .map_or(cursor.frame, |(start, _)| start),
                    cursor.color(),
                    "project-edit-cursor-line",
                    true,
                )
            })
        };
        let line = line.and_then(|(frame, color, selector, pulsing)| {
            let position = viewport.fraction(frame)?;
            if pulsing && self.uses_sibling_playback_overlay() {
                let slots = std::rc::Rc::clone(&self.audio_pub.playback_subviews.slots);
                return Some(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(gpui::relative(position))
                        .w(px(1.0))
                        .child(
                            canvas(
                                move |bounds, window, _| {
                                    if let Ok(mut slots) = slots.try_borrow_mut() {
                                        slots.edit_cursor_lines.push(
                                            playback_subviews::EditCursorLineSlot {
                                                selector: selector.into(),
                                                bounds,
                                                clip_mask: window.content_mask().bounds,
                                            },
                                        );
                                    }
                                },
                                |_, _, _, _| (),
                            )
                            .absolute()
                            .inset_0(),
                        ),
                );
            }
            Some(
                div()
                    .debug_selector(move || selector.into())
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(gpui::relative(position))
                    .w(px(1.0))
                    .bg(gpui::rgb(color)),
            )
        });
        if markers.is_none() && line.is_none() {
            return None;
        }
        Some(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right(px(self.track_header_width()))
                .debug_selector(|| "edit-cursor-layer".into())
                .children(line)
                .children(markers),
        )
    }
}
