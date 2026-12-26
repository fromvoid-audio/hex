//! Arrangement and Main-lane time-selection and move-preview overlays.

use super::*;
use crate::theme;
use gpui::{Context, CursorStyle, Div, Stateful, canvas, div, prelude::*, px, relative, rgb};

impl EditorView {
    /// Height of the area that moves a selected range on `track`, matching
    /// the clip headers or, on a group lane, the overview bar painted there.
    pub(super) fn range_handle_height(&self, track: TrackId, row_height: f32) -> f32 {
        let group = self
            .state
            .as_ref()
            .and_then(|state| state.project.track(track))
            .is_some_and(hex_project::Track::is_group);
        if group {
            block_bar_height(row_height)
        } else {
            header_hit_height(row_height)
        }
    }

    pub(in super::super) fn active_time_selection_fill(
        &self,
        active_theme: theme::ActiveTheme,
    ) -> u32 {
        if self.mute_brush_gesture_active() {
            theme::color_in(active_theme, theme::PaletteRole::WarmAccent)
        } else {
            theme::time_selection_fill(active_theme)
        }
    }

    /// Paint one opaque marker at the true dragged endpoint, above the range's
    /// translucent fill. Reuse the loop rail's checked musical-duration law.
    fn time_selection_binary_marker(
        &self,
        selection: TimeSelection,
        viewport: super::super::viewport::Viewport,
        active_theme: theme::ActiveTheme,
    ) -> Option<Div> {
        if selection.end_frame < viewport.start || selection.end_frame > viewport.end()? {
            return None;
        }
        let region = hex_project::LoopRegion::new(
            selection.anchor_frame.min(selection.end_frame),
            selection.anchor_frame.max(selection.end_frame),
            true,
        )
        .ok()?;
        if !super::super::loop_rail::binary_duration(&self.state.as_ref()?.project, region) {
            return None;
        }
        let marker = div()
            .debug_selector(|| "time-selection-binary-length-marker".into())
            .absolute()
            .top(px(2.0))
            .size(px(5.0))
            .rounded_full()
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Background,
            )));
        Some(if selection.end_frame > selection.anchor_frame {
            marker.right_0()
        } else {
            marker.left_0()
        })
    }

    fn displayed_time_selection(&self) -> Option<TimeSelection> {
        let mut selection = self.interaction.time_selection?;
        if let Some((pending, end)) = self.keyboard_time_copy_preview() {
            selection.anchor_frame = end - pending.source.duration();
            selection.end_frame = end;
        } else if let Some((start, end)) = self.scene_time_preview() {
            selection.anchor_frame = start;
            selection.end_frame = end;
        }
        Some(selection)
    }

    pub(in super::super) fn time_selection_overlay(
        &self,
        track: TrackId,
        rendered_index: usize,
        (first_index, last_index): (usize, usize),
        viewport: super::super::viewport::Viewport,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let active_theme = theme::ActiveTheme::get(cx);
        let raw_selection = self.displayed_time_selection()?;
        let tracks = self.state.as_ref()?.project.tracks();
        // A pending structural preview may display a projected row index.
        // Time-selection anchors still belong to the canonical track order.
        let track_index = if tracks
            .get(rendered_index)
            .is_some_and(|row| row.id() == track)
        {
            rendered_index
        } else {
            tracks.iter().position(|row| row.id() == track)?
        };
        if track_index < first_index || track_index > last_index {
            return None;
        }
        let viewport_end = viewport.end()?;
        let stroke = 1.0 / scale_factor.max(1.0);
        if raw_selection.anchor_frame == raw_selection.end_frame {
            if self.interaction.play_start_at_beginning
                || self.displayed_clip_move_guide_frame(viewport).is_some()
            {
                return None;
            }
            let frame = raw_selection.anchor_frame;
            if frame < viewport.start || frame > viewport_end {
                return None;
            }
            let fraction = viewport.fraction(frame)?;
            if self.uses_sibling_playback_overlay() {
                let slots = std::rc::Rc::clone(&self.audio_pub.playback_subviews.slots);
                let selector = format!("edit-cursor-line-{}", track.value());
                return Some(
                    div()
                        .id(("edit-cursor-line", track.value()))
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(fraction))
                        .w(px(stroke))
                        .child(
                            canvas(
                                move |bounds, window, _| {
                                    if let Ok(mut slots) = slots.try_borrow_mut() {
                                        slots.edit_cursor_lines.push(
                                            super::super::playback_subviews::EditCursorLineSlot {
                                                selector: selector.clone(),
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
            let color = self.edit_cursor_color();
            return Some(
                div()
                    .id(("edit-cursor-line", track.value()))
                    .debug_selector(|| format!("edit-cursor-line-{}", track.value()))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(fraction))
                    .w(px(stroke))
                    .bg(rgb(color)),
            );
        }
        let visible_start = raw_selection
            .anchor_frame
            .min(raw_selection.end_frame)
            .max(viewport.start);
        let visible_end = raw_selection
            .anchor_frame
            .max(raw_selection.end_frame)
            .min(viewport_end);
        if visible_start >= visible_end {
            return None;
        }
        let left =
            (visible_start.saturating_sub(viewport.start)) as f64 / viewport.length.max(1) as f64;
        let width =
            visible_end.saturating_sub(visible_start) as f64 / viewport.length.max(1) as f64;
        let mute_brush = self.mute_brush_gesture_active();
        let range_locked = self
            .normalized_time_selection()
            .is_some_and(|range| self.is_time_range_locked_by_bounce(&range));
        Some(
            div()
                .id(("edit-time-selection", track.value()))
                .debug_selector(|| format!("edit-time-selection-{}", track.value()))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left as f32))
                .w(relative(width as f32))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(rgb(self.active_time_selection_fill(active_theme)))
                        .opacity(theme::TIME_SELECTION_OPACITY)
                        .children((!mute_brush).then(|| {
                            div()
                                .id(("time-selection-handle", track.value()))
                                .debug_selector(|| {
                                    format!("time-selection-handle-{}", track.value())
                                })
                                .absolute()
                                .top_0()
                                .w_full()
                                .h(px(self.range_handle_height(track, self.track_height(track))))
                                .children((!range_locked).then(|| {
                                    let cursor_owner = cx.entity();
                                    canvas(
                                        |bounds, window, _| {
                                            window
                                                .insert_hitbox(bounds, gpui::HitboxBehavior::Normal)
                                        },
                                        move |_, hitbox, window, cx| {
                                            if hitbox.is_hovered(window) {
                                                let position = window.mouse_position();
                                                let cursor = cursor_owner
                                                    .read(cx)
                                                    .time_selection_handle_cursor(
                                                        f32::from(position.x),
                                                        f32::from(position.y),
                                                        scale_factor,
                                                    );
                                                window.set_cursor_style(cursor, &hitbox);
                                            }
                                        },
                                    )
                                    .absolute()
                                    .inset_0()
                                }))
                                .hover(move |style| {
                                    style.bg(rgb(theme::color_in(
                                        active_theme,
                                        theme::PaletteRole::Text,
                                    )))
                                })
                        })),
                )
                .children(
                    if track_index == first_index && !self.interaction.time_selection_project_scope
                    {
                        self.time_selection_binary_marker(raw_selection, viewport, active_theme)
                    } else {
                        None
                    },
                ),
        )
    }

    pub(in super::super) fn main_time_selection_overlay(
        &self,
        viewport: super::super::viewport::Viewport,
        theme: impl theme::ThemeSource,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let active_theme = theme.active_theme();
        if !self.interaction.time_selection_project_scope && self.scene_time_range().is_none() {
            return None;
        }
        let selection = self.displayed_time_selection()?;
        let viewport_end = viewport.end()?;
        if selection.anchor_frame == selection.end_frame {
            if self.interaction.play_start_at_beginning
                || self.displayed_clip_move_guide_frame(viewport).is_some()
            {
                return None;
            }
            let frame = selection.anchor_frame;
            if frame < viewport.start || frame > viewport_end {
                return None;
            }
            let fraction = viewport.fraction(frame)?;
            if self.uses_sibling_playback_overlay() {
                let slots = std::rc::Rc::clone(&self.audio_pub.playback_subviews.slots);
                return Some(
                    div()
                        .id("main-project-edit-cursor")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(fraction))
                        .w(px(1.0))
                        .child(
                            canvas(
                                move |bounds, window, _| {
                                    if let Ok(mut slots) = slots.try_borrow_mut() {
                                        slots.edit_cursor_lines.push(
                                            super::super::playback_subviews::EditCursorLineSlot {
                                                selector: "main-project-edit-cursor".to_owned(),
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
            let color = self.edit_cursor_color();
            return Some(
                div()
                    .id("main-project-edit-cursor")
                    .debug_selector(|| "main-project-edit-cursor".to_owned())
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(fraction))
                    .w(px(1.0))
                    .bg(rgb(color)),
            );
        }
        let visible_start = selection
            .anchor_frame
            .min(selection.end_frame)
            .max(viewport.start);
        let visible_end = selection
            .anchor_frame
            .max(selection.end_frame)
            .min(viewport_end);
        if visible_start >= visible_end {
            return None;
        }
        let left =
            (visible_start.saturating_sub(viewport.start)) as f64 / viewport.length.max(1) as f64;
        let width =
            visible_end.saturating_sub(visible_start) as f64 / viewport.length.max(1) as f64;
        let mute_brush = self.mute_brush_gesture_active();
        Some(
            div()
                .id("main-project-time-selection")
                .debug_selector(|| "main-project-time-selection".to_owned())
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left as f32))
                .w(relative(width as f32))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(rgb(self.active_time_selection_fill(active_theme)))
                        .opacity(theme::TIME_SELECTION_OPACITY)
                        .children((!mute_brush).then(|| {
                            div()
                                .id("main-project-time-selection-handle")
                                .debug_selector(|| "main-project-time-selection-handle".to_owned())
                                .absolute()
                                .top_0()
                                .w_full()
                                .h(relative(SELECTION_HANDLE_FRACTION))
                                .child(main_handle_cursor(cx.entity()))
                                .hover(move |style| {
                                    style.bg(rgb(theme::color_in(
                                        active_theme,
                                        theme::PaletteRole::Text,
                                    )))
                                })
                        })),
                )
                .children(self.time_selection_binary_marker(selection, viewport, active_theme)),
        )
    }

    pub(in super::super) fn time_range_move_preview_overlay(
        &self,
        track: TrackId,
        track_index: usize,
        viewport: super::super::viewport::Viewport,
        theme: impl theme::ThemeSource,
    ) -> Option<Stateful<Div>> {
        let display = self.time_range_move_display()?;
        let preview = display;
        if track_index < preview.destination_first_index
            || track_index > preview.destination_last_index
        {
            return None;
        }
        let viewport_end = viewport.end()?;
        let visible_start = preview.destination_start.max(viewport.start);
        let visible_end = preview.destination_end.min(viewport_end);
        if visible_start >= visible_end {
            return None;
        }
        let left =
            visible_start.saturating_sub(viewport.start) as f64 / viewport.length.max(1) as f64;
        let width =
            visible_end.saturating_sub(visible_start) as f64 / viewport.length.max(1) as f64;
        Some(
            div()
                .id(("time-selection-move-preview", track.value()))
                .debug_selector(|| format!("time-selection-move-preview-{}", track.value()))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left as f32))
                .w(relative(width as f32))
                .bg(rgb(theme::time_selection_fill(theme)))
                .opacity(theme::TIME_SELECTION_PREVIEW_OPACITY)
                .cursor(if preview.copy_modifier {
                    CursorStyle::DragCopy
                } else {
                    CursorStyle::Arrow
                }),
        )
    }

    pub(in super::super) fn time_range_move_insertion_line_y(&self) -> Option<f32> {
        let state = self.state.as_ref()?;
        if let Some(pending) = &self.interaction.pending_time_range_move {
            return match pending.destination {
                PendingTimeRangeDestination::NewTracks {
                    before_track,
                    insertion_line_y,
                    ..
                } => self
                    .painted_track_insertion_line(before_track)
                    .or(Some(insertion_line_y)),
                PendingTimeRangeDestination::Existing { .. } => None,
            };
        }
        let gesture = self.interaction.time_range_move_gesture.as_ref()?;
        if gesture.generation != self.project_generation || gesture.revision != state.revision {
            return None;
        }
        match gesture.preview.as_ref()?.destination {
            TimeRangeMoveDestination::NewTracks {
                insertion_line_y, ..
            } => Some(insertion_line_y),
            TimeRangeMoveDestination::ExistingTracks { .. } => None,
        }
    }

    pub(in super::super) fn time_range_move_display(&self) -> Option<TimeRangeMoveDisplay<'_>> {
        let state = self.state.as_ref()?;
        let (source, destination_first_index, destination_last_index, start, end, copy_modifier) =
            if let Some(pending) = &self.interaction.pending_time_range_move {
                // Keyboard copies paint passive fragments above the intact lane.
                // Only pointer moves need exclusions and a drag cursor.
                if pending.keyboard.is_some() {
                    return None;
                }
                let PendingTimeRangeDestination::Existing {
                    range,
                    first_index,
                    last_index,
                } = &pending.destination
                else {
                    return None;
                };
                (
                    &pending.source,
                    *first_index,
                    *last_index,
                    range.start(),
                    range.end(),
                    pending.copy_modifier,
                )
            } else {
                let gesture = self.interaction.time_range_move_gesture.as_ref()?;
                if gesture.generation != self.project_generation
                    || gesture.revision != state.revision
                {
                    return None;
                }
                let preview = gesture.preview.as_ref()?;
                let TimeRangeMoveDestination::ExistingTracks {
                    first_track,
                    last_track,
                    first_index,
                    last_index,
                } = preview.destination
                else {
                    return None;
                };
                if gesture.range.tracks().first() == Some(&first_track)
                    && gesture.range.tracks().last() == Some(&last_track)
                    && gesture.range.start() == preview.start_frame
                {
                    return None;
                }
                (
                    &gesture.range,
                    first_index,
                    last_index,
                    preview.start_frame,
                    preview.end_frame,
                    gesture.copy_modifier,
                )
            };
        let same_rows = state
            .project
            .tracks()
            .get(destination_first_index..=destination_last_index)
            .is_some_and(|rows| {
                rows.iter()
                    .map(|row| row.id())
                    .eq(source.tracks().iter().copied())
            });
        if same_rows && source.start() == start {
            return None;
        }
        Some(TimeRangeMoveDisplay {
            source,
            destination_first_index,
            destination_last_index,
            destination_start: start,
            destination_end: end,
            copy_modifier,
        })
    }
}

/// A hand on Main's selection handle, except where a press resizes a scene.
fn main_handle_cursor(editor: gpui::Entity<EditorView>) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
        move |_, hitbox, window, cx| {
            let position = window.mouse_position();
            let (x, y) = (f32::from(position.x), f32::from(position.y));
            if hitbox.is_hovered(window) && !editor.read(cx).section_edge_hovered(x, y) {
                window.set_cursor_style(CursorStyle::OpenHand, &hitbox);
            }
        },
    )
    .absolute()
    .inset_0()
}
