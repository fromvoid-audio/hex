//! Arrangement view layout, panning, surface framing, and sibling submodule coordination.
use super::EditorView;
use super::browser::BrowserAudioBatch;
use super::drag::BrowserAudioDrag;
use super::viewport::Viewport;
use crate::theme;
use gpui::{Context, Div, ExternalPaths, Window, div, list, point, prelude::*, px, relative, rgb};
use std::sync::Arc;

mod body;
mod main_row;
mod ruler_and_grid;

pub(super) use ruler_and_grid::{ARRANGEMENT_RULER_CONTROL_HEIGHT, BOTTOM_RULER_HEIGHT};
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use ruler_and_grid::{ARRANGEMENT_RULER_HEIGHT, ELAPSED_ROW_HEIGHT};
use ruler_and_grid::{
    ArrangementGridData, loop_guides, timeline_grid_layer, vertical_timeline_guide,
};
/// Visible leading gutter width before frame `0` (bar `1`) in the Arrangement timeline.
pub(super) const LEADING_BUFFER_WIDTH: f32 = 4.0;

/// True when `x` lies inside `[left - LEADING_BUFFER_WIDTH, left + width)` (including the leading buffer).
pub(super) fn timeline_x_in_bounds_or_buffer(x: f32, left: f32, width: f32) -> bool {
    x.is_finite()
        && left.is_finite()
        && width.is_finite()
        && width > 0.0
        && x >= left - LEADING_BUFFER_WIDTH
        && x < left + width
}

/// Clip `bounds` to the active GPUI `content_mask`, returning `bounds` verbatim
/// when already contained so unclipped layout geometry retains bit-exact edges.
pub(super) fn clip_bounds_to_mask(
    bounds: gpui::Bounds<gpui::Pixels>,
    mask: gpui::Bounds<gpui::Pixels>,
) -> gpui::Bounds<gpui::Pixels> {
    if bounds.left() >= mask.left()
        && bounds.top() >= mask.top()
        && bounds.right() <= mask.right()
        && bounds.bottom() <= mask.bottom()
    {
        return bounds;
    }
    bounds.intersect(&mask)
}

/// Intersect `bounds` vertically and on the right with the active GPUI
/// `content_mask`, preserving the left edge so
/// `bounds_or_leading_buffer_contains` still admits the adjacent leading buffer
/// for visible rows while rejecting anything clipped outside a scrollable
/// `list` or `overflow_hidden` panel viewport.
pub(super) fn clip_timeline_hit_bounds(
    bounds: gpui::Bounds<gpui::Pixels>,
    mask: gpui::Bounds<gpui::Pixels>,
) -> gpui::Bounds<gpui::Pixels> {
    if bounds.top() >= mask.top()
        && bounds.bottom() <= mask.bottom()
        && bounds.right() <= mask.right()
        && bounds.right() > mask.left()
    {
        return bounds;
    }
    let top = bounds.top().max(mask.top());
    let bottom = bounds.bottom().min(mask.bottom());
    let right = bounds.right().min(mask.right());
    let width = if right <= mask.left() {
        px(0.0)
    } else {
        (right - bounds.left()).max(px(0.0))
    };
    gpui::Bounds::new(
        point(bounds.left(), top),
        gpui::size(width, (bottom - top).max(px(0.0))),
    )
}

/// True when `position` lies inside `bounds` or its immediately adjacent leading buffer on the left.
pub(super) fn bounds_or_leading_buffer_contains(
    bounds: gpui::Bounds<gpui::Pixels>,
    position: gpui::Point<gpui::Pixels>,
) -> bool {
    let x = f32::from(position.x);
    let y = f32::from(position.y);
    let left = f32::from(bounds.origin.x);
    let width = f32::from(bounds.size.width);
    let top = f32::from(bounds.origin.y);
    let height = f32::from(bounds.size.height);
    timeline_x_in_bounds_or_buffer(x, left, width)
        && y.is_finite()
        && top.is_finite()
        && height.is_finite()
        && height > 0.0
        && y >= top
        && y < top + height
}

impl EditorView {
    pub(super) fn begin_arrangement_pan(&mut self, x: f32, y: f32) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        if self.mode != super::EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.loop_rail_gesture.is_some()
            || self.locked_play_start_drag_active()
            || self.track_resize_active()
            || self.timeline_caches.arrangement_bounds.is_none()
            || !x.is_finite()
            || !y.is_finite()
        {
            return false;
        }
        let Some(bounds) = self.timeline_caches.arrangement_bounds else {
            return false;
        };
        let timeline_width = (bounds.width - self.track_header_width()).max(0.0);
        if timeline_width <= 0.0 {
            return false;
        }
        self.interaction.arrangement_pan = Some(super::ArrangementPan {
            generation: self.project_generation,
            revision: state.revision,
            last_x: x,
            last_y: y,
            timeline_width,
        });
        true
    }

    pub(super) fn update_arrangement_pan(&mut self, x: f32, y: f32) -> bool {
        let Some(mut pan) = self.interaction.arrangement_pan else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            self.interaction.arrangement_pan = None;
            return false;
        };
        if self.mode != super::EditorMode::Arrangement
            || self.project_generation != pan.generation
            || state.revision != pan.revision
        {
            self.interaction.arrangement_pan = None;
            return false;
        }
        if !x.is_finite() || !y.is_finite() {
            self.interaction.arrangement_pan = None;
            return false;
        }
        let dx = x - pan.last_x;
        let dy = y - pan.last_y;
        pan.last_x = x;
        pan.last_y = y;
        if let Some(bounds) = self.timeline_caches.arrangement_bounds {
            let width = (bounds.width - self.track_header_width()).max(0.0);
            if width > 0.0 {
                pan.timeline_width = width;
            }
        }
        self.interaction.arrangement_pan = Some(pan);

        let current = self.visible_viewport(state.timeline_frames);
        let frame_delta = -f64::from(dx) * current.length as f64 / f64::from(pan.timeline_width);
        if frame_delta.is_finite() && frame_delta != 0.0 {
            let frame_delta = frame_delta
                .round()
                .clamp(i128::MIN as f64, i128::MAX as f64) as i128;
            let next =
                current.pan_by_frames(self.viewport_horizon(state.timeline_frames), frame_delta);
            self.viewport = (next != Viewport::fit(self.viewport_horizon(state.timeline_frames)))
                .then_some(next);
        }
        if dy != 0.0 {
            let base_handle = self.tracks.scroll.clone();
            let offset = base_handle.offset();
            let max_offset = base_handle.max_offset();
            let y = (offset.y + px(dy)).clamp(-max_offset.height, px(0.0));
            base_handle.set_offset(point(offset.x, y));
        }
        dx != 0.0 || dy != 0.0
    }

    pub(super) fn cancel_arrangement_pan(&mut self) -> bool {
        if self.interaction.arrangement_pan.take().is_none() {
            return false;
        }
        if let Some(state) = self.state.as_ref() {
            let visible = self.visible_viewport(state.timeline_frames);
            self.install_arranger_navigation(visible);
        }
        true
    }

    pub(super) fn arrangement(
        &mut self,
        routing_open: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let available_width = self.workspace_body_width(window);
        if self
            .tracks
            .layout
            .available_width
            .is_some_and(|previous| previous != available_width)
        {
            self.cancel_track_resize(cx);
            self.tracks.scroll.remeasure();
        }
        self.tracks.layout.available_width = Some(available_width);
        let Some(state) = self.state.as_ref().cloned() else {
            let viewport = Viewport {
                start: 0,
                length: 1,
            };
            let upper = div().flex_1().min_h_0().bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Background,
            )));
            let main = self.main_track_row(
                viewport,
                ArrangementGridData {
                    bands: &[],
                    lines: &[],
                    ruler_ticks: &[],
                },
                routing_open,
                window,
                cx,
            );
            let returns = self.return_tracks_view(cx);
            return self.arrangement_surface(upper, returns, main, None, viewport, cx);
        };
        let locator_state = self
            .locator_display_state()
            .unwrap_or_else(|| Arc::clone(&state));
        let timeline = self
            .arrangement_timeline_state()
            .map_or_else(|| Arc::clone(&state), Arc::clone);
        self.sync_track_layout(state.project.tracks());
        let viewport = self.visible_viewport(state.timeline_frames);
        let clip_move_guide = self.displayed_clip_move_guide_frame(viewport);
        let clip_editor_start = self.focused_clip_editor_play_start(window);
        if let Ok(mut slots) = self.audio_pub.playback_subviews.slots.try_borrow_mut() {
            slots.clip_editor_start_active = clip_editor_start.is_some();
        }
        let aligned = self
            .interaction
            .active_clip_drag
            .as_ref()
            .filter(|drag| drag.viewport() == viewport && self.drag_start_is_current(drag))
            .and_then(|drag| drag.alignment_guide(&state.project))
            .or_else(|| self.timeline_nav.locators.review_alignment_guide())
            .and_then(|(frame, label)| viewport.fraction(frame).map(|x| (x, label)));
        let position = clip_move_guide.and_then(|frame| viewport.fraction(frame));
        let guide_line = (position.is_some() || aligned.is_some()).then(|| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right(px(self.track_header_width()))
                .children(position.map(|position| {
                    vertical_timeline_guide(
                        "clip-move-guide-line",
                        position,
                        theme::time_position_marker_color(active_theme),
                        1.0 / window.scale_factor().max(1.0),
                    )
                }))
                .children(aligned.map(|(x, label)| {
                    vertical_timeline_guide(
                        "clip-alignment-guide",
                        x,
                        theme::color_in(active_theme, theme::PaletteRole::Primary),
                        1.5,
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .when(x < 0.5, |d| d.left_0())
                            .when(x >= 0.5, |d| d.right_0())
                            .px_1()
                            .whitespace_nowrap()
                            .text_xs()
                            .bg(rgb(theme::color_in(
                                active_theme,
                                theme::PaletteRole::Primary,
                            )))
                            .text_color(rgb(theme::color_in(
                                active_theme,
                                theme::PaletteRole::Background,
                            )))
                            .child(theme::text(label)),
                    )
                }))
        });
        let ruler_width =
            (self.workspace_body_width(window) - self.track_header_width() - LEADING_BUFFER_WIDTH)
                .max(0.0);
        if self.tracks.scroll.list.item_count() == 0 {
            let empty_viewport = viewport;
            self.refresh_locators(&locator_state, empty_viewport);
            let grid = super::musical_time::grid_lines(
                &timeline.project,
                empty_viewport,
                ruler_width,
                self.timeline_nav.snap_grid,
            );
            let ruler_ticks =
                super::musical_time::ruler_ticks(&timeline.project, empty_viewport, ruler_width);
            let bands = super::musical_time::adaptive_grid_bands_for_grid(
                &timeline.project,
                empty_viewport,
                ruler_width,
                self.timeline_nav.snap_grid,
            );
            let grid_data = ArrangementGridData {
                bands: &bands,
                lines: &grid,
                ruler_ticks: &ruler_ticks,
            };
            let upper = div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Background,
                )))
                .child(self.ruler(
                    &state,
                    &ruler_ticks,
                    ruler_width,
                    clip_move_guide,
                    clip_editor_start,
                    cx,
                ))
                .children(self.locator_strip(&locator_state, empty_viewport, ruler_width, cx))
                .child(super::loop_rail::view(
                    self,
                    &timeline,
                    empty_viewport,
                    &grid,
                    window,
                    cx,
                ))
                .children([self.arrangement_body(
                    self.decorate_focused_empty_tracks(
                        window.scale_factor(),
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .children([timeline_grid_layer(
                                grid_data,
                                &self.arrangement_focus_tints(),
                                empty_viewport,
                                self.track_header_width(),
                                window.scale_factor(),
                            )])
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .text_color(rgb(theme::color_in(
                                        active_theme,
                                        theme::PaletteRole::Muted,
                                    )))
                                    .child(theme::text(
                                        if self
                                            .timeline_nav
                                            .arrangement_focus
                                            .projection
                                            .all_tracks_hidden()
                                        {
                                            "no clips in selected scenes · q clears scene focus"
                                        } else if self
                                            .timeline_nav
                                            .arrangement_focus
                                            .projection
                                            .tag_filter()
                                            .is_some()
                                            && !state.project.tracks().is_empty()
                                        {
                                            "no tracks match tag filter"
                                        } else {
                                            "no tracks · import audio or add a track"
                                        },
                                    )),
                            )
                            .children([loop_guides(
                                active_theme,
                                &timeline,
                                self,
                                empty_viewport,
                                self.track_header_width(),
                            )])
                            .children([self.locator_lines(
                                empty_viewport,
                                self.track_header_width(),
                                "locator-line",
                                active_theme,
                            )])
                            .children(self.edit_cursor_layer(
                                empty_viewport,
                                clip_move_guide,
                                clip_editor_start,
                                cx,
                            )),
                    ),
                    cx,
                )]);
            let main = self.main_track_row(empty_viewport, grid_data, routing_open, window, cx);
            let returns = self.return_tracks_view(cx);
            let bottom_ruler =
                self.bottom_beat_ruler(empty_viewport, &ruler_ticks, ruler_width, cx);
            return self.arrangement_surface(
                upper,
                returns,
                main.child(bottom_ruler),
                guide_line,
                empty_viewport,
                cx,
            );
        }

        self.refresh_locators(&locator_state, viewport);
        let grid: std::rc::Rc<[super::musical_time::GridLine]> = super::musical_time::grid_lines(
            &timeline.project,
            viewport,
            ruler_width,
            self.timeline_nav.snap_grid,
        )
        .into();
        let ruler_ticks =
            super::musical_time::ruler_ticks(&timeline.project, viewport, ruler_width);
        let bands = super::musical_time::adaptive_grid_bands_for_grid(
            &timeline.project,
            viewport,
            ruler_width,
            self.timeline_nav.snap_grid,
        );
        let rows_viewport = viewport;
        let rows_grid = std::rc::Rc::clone(&grid);
        let selected_rows = self.time_selection_track_indices();
        let track_scale_factor = window.scale_factor();
        let rows_entity = cx.entity();
        let rows = list(self.tracks.scroll.list.clone(), move |index, _, cx| {
            rows_entity
                .update(cx, |this, cx| {
                    if let Some(proposal) = this.arrangement_proposal_at(index) {
                        return match proposal {
                            super::track_proposals::TrackProposal::Device { .. } => {
                                this.proposed_plugin_track_row(cx)
                            }
                            super::track_proposals::TrackProposal::AudioImport(row) => {
                                this.pending_audio_row(row, cx)
                            }
                            super::track_proposals::TrackProposal::Empty(id) => {
                                this.proposed_arrangement_empty_track(&*cx, id)
                            }
                        };
                    }
                    let Some(state) = this.arrangement_rows_state() else {
                        return div();
                    };
                    let Some(index) = this.arrangement_list_track_index(index) else {
                        return div();
                    };
                    let Some(track) = state.project.tracks().get(index) else {
                        return div();
                    };
                    this.track_row(
                        &state,
                        track,
                        index,
                        selected_rows,
                        super::tracks::ClipViewTimeline {
                            viewport: rows_viewport,
                            grid: &rows_grid,
                            scale_factor: track_scale_factor,
                            caption_rem_size: None,
                        },
                        cx,
                    )
                })
                .into_any_element()
        })
        .w_full()
        .flex_1()
        .min_h_0()
        // Scroll past the final real row without inventing a track. A fraction
        // preserves usable track space even in a very short arranger viewport.
        .pb(relative(super::track_layout::BOTTOM_SCROLL_SPACE_RATIO));
        let grid_data = ArrangementGridData {
            bands: &bands,
            lines: &grid,
            ruler_ticks: &ruler_ticks,
        };
        let mut content = div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Background,
            )))
            .children([timeline_grid_layer(
                grid_data,
                &self.arrangement_focus_tints(),
                viewport,
                self.track_header_width(),
                window.scale_factor(),
            )])
            .child(rows);
        content = content.children([loop_guides(
            active_theme,
            &timeline,
            self,
            viewport,
            self.track_header_width(),
        )]);
        content = content.children([self.locator_lines(
            viewport,
            self.track_header_width(),
            "locator-line",
            active_theme,
        )]);
        content = content.children(self.edit_cursor_layer(
            viewport,
            clip_move_guide,
            clip_editor_start,
            cx,
        ));
        content = content.children(self.track_reorder_line(active_theme));
        let upper = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(self.ruler(
                &state,
                &ruler_ticks,
                ruler_width,
                clip_move_guide,
                clip_editor_start,
                cx,
            ))
            .children(self.locator_strip(&locator_state, viewport, ruler_width, cx))
            .child(super::loop_rail::view(
                self, &timeline, viewport, &grid, window, cx,
            ))
            .children([self.arrangement_body(content, cx)])
            .children(super::gain_lane::view(
                self,
                &timeline,
                viewport,
                ruler_width,
                std::rc::Rc::clone(&grid),
                cx,
            ));
        let main = self.main_track_row(viewport, grid_data, routing_open, window, cx);
        let returns = self.return_tracks_view(cx);
        let bottom_ruler = self.bottom_beat_ruler(viewport, &ruler_ticks, ruler_width, cx);
        self.arrangement_surface(
            upper,
            returns,
            main.child(bottom_ruler),
            guide_line,
            viewport,
            cx,
        )
    }

    /// Paint after the body and Main have measured their current-frame bounds.
    /// The shared timeline line spans gain/Return rows without owning any input.
    fn arrangement_playback_layer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.arrangement_playhead_element(cx)
    }

    fn arrangement_surface(
        &mut self,
        upper: Div,
        returns: impl IntoElement,
        main: Div,
        clip_move_guide: Option<Div>,
        viewport: Viewport,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let entity = cx.entity();
        let clip_entity = entity.clone();
        let device_entity = entity.clone();
        let leading_buffer = div()
            .id("arrangement-leading-buffer")
            .debug_selector(|| "arrangement-leading-buffer".into())
            .w(px(LEADING_BUFFER_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Surface,
            )));
        let timeline_column = div()
            .id("arrangement-timeline-column")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(upper.flex_1().min_h_0())
            .child(returns)
            .child(main)
            .child(self.arrangement_playback_layer(cx))
            .children(clip_move_guide)
            .child(self.track_resize_events(cx))
            .children([self.track_reorder_events(cx)])
            .children(self.review_marker_layer(viewport, cx));
        div()
            .debug_selector(|| "arrangement-surface".into())
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_row()
            .children([leading_buffer, timeline_column])
            .on_drag_move::<super::drag::NativeDeviceDrag>(move |event, _, cx| {
                let Some(payload) = event
                    .dragged_item()
                    .downcast_ref::<super::drag::NativeDeviceDrag>()
                else {
                    return;
                };
                let pointer = event.event.position;
                device_entity.update(cx, |view, cx| {
                    view.update_arrangement_device_drop(
                        payload,
                        f32::from(pointer.x),
                        f32::from(pointer.y),
                    );
                    cx.notify();
                });
            })
            .on_drop(cx.listener(
                |view, payload: &super::drag::NativeDeviceDrag, window, cx| {
                    view.drop_arrangement_device(payload, window, cx);
                },
            ))
            .on_drag_move::<super::browser::LibraryDrag>(cx.listener(
                |view, event: &gpui::DragMoveEvent<super::browser::LibraryDrag>, _, cx| {
                    if let Some(drag) = event
                        .dragged_item()
                        .downcast_ref::<super::browser::LibraryDrag>()
                    {
                        view.hover_library_item(
                            drag,
                            event.event.position,
                            event.event.modifiers.secondary(),
                            cx,
                        );
                    }
                },
            ))
            .on_drop(
                cx.listener(|view, drag: &super::browser::LibraryDrag, window, cx| {
                    view.drop_library_item(drag, window, cx)
                }),
            )
            .on_drag_move::<super::browser::SavedTrackDrag>(cx.listener(
                |view, event: &gpui::DragMoveEvent<super::browser::SavedTrackDrag>, _, cx| {
                    if let Some(drag) = event
                        .dragged_item()
                        .downcast_ref::<super::browser::SavedTrackDrag>()
                    {
                        let line = view
                            .saved_track_target(event.event.position)
                            .map(|(_, y)| y);
                        if drag.line.replace(line) != line {
                            cx.notify();
                        }
                    }
                },
            ))
            .on_drop(
                cx.listener(|view, drag: &super::browser::SavedTrackDrag, window, cx| {
                    view.drop_saved_track(drag, window, cx);
                }),
            )
            .on_drag_move::<BrowserAudioBatch>(cx.listener(
                |view, event: &gpui::DragMoveEvent<BrowserAudioBatch>, window, cx| {
                    if let Some(paths) = event
                        .dragged_item()
                        .downcast_ref::<BrowserAudioBatch>()
                        .and_then(|batch| batch.current_paths(view))
                    {
                        view.hover_external_audio(paths, window, cx);
                    }
                },
            ))
            .on_drop(cx.listener(|view, batch: &BrowserAudioBatch, window, cx| {
                if let Some(paths) = batch.current_paths(view) {
                    view.drop_external_paths(paths, window, cx);
                } else {
                    view.interaction.external_audio_hover = None;
                    view.error = Some("audio drop canceled · project or browser changed".into());
                    cx.notify();
                }
            }))
            .on_drag_move::<ExternalPaths>(cx.listener(
                |view, event: &gpui::DragMoveEvent<ExternalPaths>, window, cx| {
                    if let Some(paths) = event.dragged_item().downcast_ref::<ExternalPaths>() {
                        view.hover_external_audio(paths.paths(), window, cx);
                    }
                },
            ))
            .on_drop(cx.listener(|view, paths: &ExternalPaths, window, cx| {
                view.drop_external_paths(paths.paths(), window, cx);
            }))
            .on_drag_move::<BrowserAudioDrag>(move |event, _, cx| {
                let Some(payload) = event.dragged_item().downcast_ref::<BrowserAudioDrag>() else {
                    return;
                };
                let pointer = event.event.position;
                let pointer = (f32::from(pointer.x), f32::from(pointer.y));
                payload.last_pointer.set(Some(pointer));
                payload.snap_modifier.set(event.event.modifiers.secondary());
                let (preview, lane_hovered) = entity.update(cx, |view, _| {
                    view.browser_audio_drop_position(payload, pointer.0, pointer.1)
                });
                payload.preview.set(preview);
                payload.lane_hovered.set(lane_hovered);
                entity.update(cx, |_, cx| cx.notify());
            })
            .on_drop(cx.listener(|view, payload: &BrowserAudioDrag, window, cx| {
                if let Some((before_track, _)) =
                    view.painted_sampler_track_gap(window.mouse_position())
                {
                    view.drop_browser_sample_on_new_track(payload, before_track, cx);
                } else {
                    view.drop_browser_audio(payload, window, cx);
                }
            }))
            // Continue the typed move once per input, even when the source
            // clip leaves the virtualized rows. Child receivers own release.
            .on_drag_move::<super::drag::ClipDrag>(move |event, window, cx| {
                let Some(payload) = event.dragged_item().downcast_ref::<super::drag::ClipDrag>()
                else {
                    return;
                };
                let pointer = event.event.position;
                let pointer = (f32::from(pointer.x), f32::from(pointer.y));
                payload.last_pointer.set(Some(pointer));
                payload.snap_modifier.set(event.event.modifiers.secondary());
                payload.copy_modifier.set(event.event.modifiers.alt);
                let (preview, lane_hovered) = clip_entity.update(cx, |view, _| {
                    view.set_clip_alignment(payload, event.event.modifiers.shift);
                    view.clip_drag_drop_position(payload, pointer.0, pointer.1)
                });
                cx.set_active_drag_cursor_style(
                    super::drag::copy_cursor(payload.copies_clip()),
                    window,
                );
                payload.preview.set(preview);
                payload.lane_hovered.set(lane_hovered);
                clip_entity.update(cx, |view, cx| {
                    #[cfg(test)]
                    {
                        view.test_probes.drag_move_event_count =
                            view.test_probes.drag_move_event_count.saturating_add(1);
                    }
                    view.sync_held_clip_move_audition();
                    cx.notify();
                });
            })
            .on_drop(
                cx.listener(|view, payload: &super::drag::ClipDrag, window, cx| {
                    view.drop_clip_to_new_track(payload, window, cx);
                }),
            )
    }
}
