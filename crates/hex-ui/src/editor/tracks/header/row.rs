//! Arrangement track row assembly combining timeline lane, overlays, automation, and header.
use super::super::*;

impl EditorView {
    pub(in crate::editor) fn track_row(
        &mut self,
        state: &ViewState,
        track: &Track,
        track_index: usize,
        selected_rows: Option<(usize, usize)>,
        timeline: ClipViewTimeline<'_>,
        cx: &mut Context<Self>,
    ) -> Div {
        #[cfg(all(test, feature = "ui-test-support"))]
        let _navigation_timer = crate::editor::navigation_metrics::Timer::start(
            crate::editor::navigation_metrics::Stage::Row,
        );
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.track_row_builds = self.track_row_builds.saturating_add(1);
        }
        let ClipViewTimeline {
            viewport,
            grid,
            scale_factor,
            caption_rem_size,
        } = timeline;
        let active_theme = theme::ActiveTheme::get(cx);
        let track_id = track.id();
        use hex_audio::prepared::{SessionRouteOwner, SessionRouteTarget};
        let console = self
            .accepted_session_routes()
            .and_then(|snapshot| {
                let routes = &mut self.session_grid.routes;
                let ready = routes.routes_available(
                    snapshot,
                    &state.project,
                    state.revision,
                    self.project_generation,
                );
                routes.entry_for_track(snapshot, ready, track_id.value())
            })
            .filter(|route| route.owner != SessionRouteOwner::Arrangement)
            .map(|route| crate::editor::track_header_cache::ConsoleOverride {
                stopped: route.owner == SessionRouteOwner::Silence,
                pending: route
                    .pending
                    .is_some_and(|p| p.target == SessionRouteTarget::Arrangement),
            });
        let Some(viewport_end) = viewport.end() else {
            return div().w_full().h(px(self.track_body_height(track_id)));
        };
        let mut clip_area = div()
            .id(("track-lane", track_id.value()))
            .debug_selector(|| format!("arrangement-lane-{}", track_id.value()))
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(self.track_body_height(track_id)))
            .overflow_hidden()
            .when(self.is_mark_brush_mode(), |el| el.cursor_crosshair())
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    if let Some(position) = event.mouse_position() {
                        view.place_edit_cursor(
                            track_id,
                            f32::from(position.x),
                            event.modifiers().secondary(),
                            window,
                            cx,
                        );
                    }
                }),
            );
        let track_selected = self.tracks.selection.contains(track_id);
        if track_selected {
            clip_area = clip_area.child(
                div()
                    .absolute()
                    .inset_0()
                    .debug_selector(move || format!("selected-track-lane-{}", track_id.value()))
                    .bg(
                        gpui::Hsla::from(rgb(theme::track_selection_fill(active_theme)))
                            .alpha(theme::TRACK_SELECTION_OPACITY),
                    ),
            );
        }
        let lane_entity = cx.entity();
        let track_drop_height = self.track_height(track_id);
        clip_area = clip_area.children([canvas(
            move |bounds, _, cx| {
                let lane = LaneBounds {
                    left: f32::from(bounds.origin.x),
                    width: f32::from(bounds.size.width),
                    top: f32::from(bounds.origin.y),
                    height: f32::from(bounds.size.height),
                };
                lane_entity.update(cx, |view, view_cx| {
                    let changed = view
                        .timeline_caches
                        .drag_lanes
                        .insert(track_id, lane)
                        .is_none_or(|old| old.left != lane.left || old.width != lane.width);
                    view.timeline_caches.track_drop_lanes.insert(
                        track_id,
                        LaneBounds {
                            height: track_drop_height,
                            ..lane
                        },
                    );
                    view.timeline_caches
                        .drag_lane_epochs
                        .insert(track_id, view.timeline_caches.drag_layout_generation);
                    if changed {
                        view_cx.notify();
                    }
                });
            },
            |_, _, _, _| (),
        )
        .absolute()
        .inset_0()]);
        let content = self.clip_content_element(
            state,
            track,
            track_index,
            ClipViewTimeline {
                viewport,
                grid,
                scale_factor,
                caption_rem_size,
            },
            cx,
        );
        // The row separator is a background surface. Painting it after the
        // clips would cover their bottom selection stroke at the row boundary.
        clip_area = clip_area.child(
            div()
                .debug_selector(|| format!("lane-separator-{}", track_id.value()))
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(1.0))
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Border,
                ))),
        );
        let bounce_dimmed = self.is_track_bouncing_in_place(track_id);
        if track.is_group() {
            let overview = crate::editor::group_overview::view(self, state, track, viewport);
            clip_area = clip_area.children([if bounce_dimmed {
                div()
                    .absolute()
                    .inset_0()
                    .opacity(crate::editor::bounce_visual::BOUNCE_DIMMED_CLIP_OPACITY)
                    .children([overview])
            } else {
                overview
            }]);
        }
        // Keep the divider out of layout: clips, pointer projection and the Main
        // lane must all use the complete timeline width. Paint beneath clips to
        // preserve their selection stroke at the viewport edge.
        clip_area = clip_area.child(
            div()
                .debug_selector(|| format!("lane-right-divider-{}", track_id.value()))
                .absolute()
                .right_0()
                .top_0()
                .bottom_0()
                .w(px(1.0))
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Border,
                ))),
        );
        // Keep the group cue anchored to the header edge, below clips and their
        // interaction overlays, while the timeline scrolls independently.
        clip_area = clip_area.children(
            self.timeline_nav
                .track_hierarchy_indent
                .ancestors(track_id)
                .iter()
                .enumerate()
                .map(|(depth, &(ancestor, color))| {
                    div()
                        .absolute()
                        .right(px(1.0 + depth as f32 * 2.0))
                        .top_0()
                        .bottom_0()
                        .w(px(2.0))
                        .debug_selector(move || {
                            format!("lane-group-rail-{}-{}", track_id.value(), ancestor.value())
                        })
                        .bg(gpui::Hsla::from(
                            rgb(theme::element_colors(active_theme, color).accent),
                        )
                        .alpha(0.35))
                }),
        );
        clip_area = clip_area.child(
            div()
                .absolute()
                .inset_0()
                .debug_selector(move || format!("arrangement-clip-layer-{}", track_id.value()))
                .opacity(if self.tracks.automation_view.enabled {
                    0.22
                } else if console.is_some() {
                    0.32
                } else if bounce_dimmed {
                    crate::editor::bounce_visual::BOUNCE_DIMMED_CLIP_OPACITY
                } else {
                    1.0
                })
                .child(content)
                .children(self.arranged_event_layers(state, track, viewport, cx)),
        );
        // Lift the whole row above opaque clip bodies, keeping editing and
        // automation overlays at full contrast above the wash.
        if track_selected {
            clip_area = clip_area.child(
                div()
                    .absolute()
                    .inset_0()
                    .debug_selector(move || format!("selected-track-wash-{}", track_id.value()))
                    .bg(gpui::Hsla::from(rgb(0xf1f5f6)).alpha(0.08)),
            );
        }
        self.ensure_group_mute_index(state);
        clip_area = clip_area.children(self.group_output_mute_lane_overlays(
            state,
            track,
            viewport,
            scale_factor,
            active_theme,
        ));
        clip_area = clip_area.children(self.group_head_top_bar_overlays(
            state,
            track,
            viewport,
            scale_factor,
            active_theme,
        ));
        if let Some(overlay) = self.in_place_bounce_lane_overlay(track, viewport, active_theme) {
            clip_area = clip_area.child(overlay);
        }
        let move_display = self
            .time_range_move_display()
            .filter(|_| self.time_range_copy_view().is_none());
        let overlay_timeline = super::RowOverlayTimeline {
            viewport,
            viewport_end,
            grid,
            scale_factor,
        };
        let mut trim_overlays = |only| {
            self.midi_trim_preview_overlay(state, track, only, overlay_timeline, cx)
                .or_else(|| {
                    self.audio_trim_preview_overlay(state, track, only, overlay_timeline, cx)
                })
        };
        if let Some(members) = self.repeat_members(track.id()) {
            clip_area = clip_area.children(members.filter_map(|id| trim_overlays(Some(id))));
        } else if let Some(overlay) = trim_overlays(None) {
            clip_area = clip_area.child(overlay);
        }
        clip_area = clip_area.children(self.group_clip_drag_overlays(
            active_theme,
            state,
            track,
            overlay_timeline,
        ));
        clip_area = clip_area.children(self.single_clip_or_browser_drop_overlays(
            active_theme,
            state,
            track,
            overlay_timeline,
        ));
        clip_area =
            clip_area.children(self.clip_timing_guide(state, track, viewport, active_theme));
        clip_area = clip_area.children(self.focal_lane_overlays(
            state,
            track,
            viewport,
            scale_factor,
            active_theme,
        ));
        if let Some(preview) =
            self.focal_brush_preview_overlay(track_id, viewport, scale_factor, active_theme)
        {
            clip_area = clip_area.child(preview);
        }
        if self.selected_track == Some(track_id) && self.interaction.time_selection.is_some() {
            clip_area = clip_area.child(
                div()
                    .debug_selector(|| format!("time-selection-focus-{}", track_id.value()))
                    .absolute()
                    .inset_0()
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Secondary,
                    )))
                    .opacity(0.035),
            );
        }
        if let Some(preview) = self.clip_paint_overlay(track_id, viewport, active_theme) {
            clip_area = clip_area.child(preview);
        }
        if let Some(selected_rows) = selected_rows
            && let Some(selection) = self.time_selection_overlay(
                track_id,
                track_index,
                selected_rows,
                viewport,
                scale_factor,
                cx,
            )
        {
            clip_area = clip_area.children([selection]);
        }
        if let Some(overlay) = self.bounce_target_lane_overlay(track, viewport, active_theme) {
            clip_area = clip_area.child(overlay);
        }
        if let Some(preview) =
            self.time_range_move_preview_overlay(track_id, track_index, viewport, active_theme)
        {
            clip_area = clip_area.children([preview]);
        }
        clip_area = clip_area.children(self.time_range_move_fragment_overlays(
            active_theme,
            state,
            track,
            track_index,
            move_display.as_ref(),
            overlay_timeline,
        ));
        clip_area = clip_area
            .on_drop(cx.listener(move |view, drag: &ClipDrag, window, cx| {
                view.drop_clip(drag, track_id, window, cx);
            }))
            .on_drop(
                cx.listener(move |view, drag: &drag::BrowserAudioDrag, window, cx| {
                    view.drop_browser_audio(drag, window, cx);
                }),
            )
            .on_drop(cx.listener(move |view, drag: &TrimDrag, window, cx| {
                view.drop_trim(drag, track_id, window, cx);
            }))
            .on_drop(cx.listener(
                move |view, drag: &crate::editor::trim::MidiTrimDrag, _, cx| {
                    view.drop_midi_trim(drag, track_id, cx);
                },
            ));
        if self.writing_track_automation(track_id) {
            clip_area = clip_area.child(
                div()
                    .debug_selector(move || format!("automation-write-{}", track_id.value()))
                    .absolute()
                    .inset_0()
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Recording,
                    )))
                    .opacity(crate::editor::automation_modes::WRITE_TINT_OPACITY),
            );
        }
        if self.tracks.automation_view.enabled {
            // The preview owns only the body. Keep its paint, pointer mapping
            // and hit mask aligned even before a parameter has been chosen.
            let header_height =
                crate::editor::time_selection::header_hit_height(self.track_body_height(track_id));
            let mut body = div()
                .absolute()
                .top(px(header_height))
                .left_0()
                .right_0()
                .bottom_0()
                .overflow_hidden()
                .block_mouse_except_scroll();
            if self.tracks.gain_lane.track == Some(track_id)
                && !self.tracks.automation_view.devices.has_main(
                    crate::editor::device_panel::DevicePanelOwner::Track(track_id),
                )
            {
                body = body.children(crate::editor::gain_lane::inline(
                    self,
                    state,
                    track_id,
                    viewport,
                    std::rc::Rc::clone(grid),
                    cx,
                ));
            }
            body = body.children(crate::editor::device_automation::overlay(
                self,
                state,
                crate::editor::device_panel::DevicePanelOwner::Track(track_id),
                viewport,
                cx,
            ));
            clip_area = clip_area.child(body);
        }
        let header =
            self.track_header_element(state, track, track_index, scale_factor, console, cx);
        let row = div()
            .w_full()
            .h(px(self.track_body_height(track_id)))
            .flex_shrink_0()
            .flex()
            .child(clip_area)
            .child(header)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.open_track_context_menu(event.position, Some(track_id), window, cx);
                }),
            );
        let rows = crate::editor::device_automation::rows(
            self,
            state,
            crate::editor::device_panel::DevicePanelOwner::Track(track_id),
            viewport,
            cx,
        );
        let row = div()
            .on_scroll_wheel(
                cx.listener(move |view, event: &gpui::ScrollWheelEvent, _, cx| {
                    view.resize_row_wheel(Some(track_id), event, cx);
                }),
            )
            .w_full()
            .h(px(self.track_height(track_id)))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(row)
            .child(rows)
            .children(crate::editor::gain_lane::row(
                self,
                state,
                track_id,
                viewport,
                std::rc::Rc::clone(grid),
                cx,
            ));
        self.decorate_focused_track_row(track_index, track_id, scale_factor, row)
    }
}
