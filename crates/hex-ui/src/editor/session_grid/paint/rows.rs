//! Session scene row painting: clip/stop/empty cells and scene launch column.

use super::super::*;

impl EditorView {
    pub(in crate::editor::session_grid) fn session_scene_row(
        &mut self,
        index: usize,
        context: SessionRowContext,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let SessionRowContext {
            frame,
            revision,
            generation,
            page,
            route_snapshot,
            routes_ready,
            transport_playing,
            stroke,
            return_width,
            column_width,
            scroll_sub_px,
        } = context;
        let Some(state) = self.state.as_ref() else {
            return div().id(("session-scene-row-empty", index));
        };
        let Some(scene) = state.project.scenes().get(index) else {
            return self.console_append_row(
                &page,
                frame,
                return_width,
                column_width,
                scroll_sub_px,
                cx,
            );
        };
        let scene_id = scene.id();
        let next_scene = state
            .project
            .scenes()
            .get(index + 1)
            .map(|scene| scene.id());
        let active_theme = theme::ActiveTheme::get(cx);
        let selected = self.session_grid.selected_scene == Some(scene_id);
        let mut row = div()
            .w_full()
            .h(px(SCENE_ROW_HEIGHT))
            .flex_shrink_0()
            .flex()
            .when(scroll_sub_px > 0.0, |row| row.ml(px(-scroll_sub_px)))
            .border_b_1()
            .border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )));
        let hierarchy = state
            .project
            .has_group_tracks()
            .then(|| state.project.track_hierarchy().ok())
            .flatten();
        let block = self.selected_cell_block();
        for column in page.displayed_columns() {
            let Some(column) = column else {
                row = row.child(pending_device_column(active_theme, column_width));
                continue;
            };
            let Some(track) = state
                .project
                .tracks()
                .get(column.index)
                .filter(|track| track.id() == column.id)
            else {
                continue;
            };
            let column_width = self.console_track_width(track.id());
            let button_only = column_width == crate::editor::console_mixer_resize::BUTTON_WIDTH;
            let details = column_width >= hex_ui_model::console_mixer_layout::MIN_COLUMN_WIDTH;
            if track.is_drum_pad() {
                row = row.child(pending_device_column(active_theme, column_width));
                continue;
            }
            let track_id = track.id();
            let content = self
                .session_grid
                .cells
                .cell(&state.project, track_id, scene_id);
            let empty = content.is_none();
            let route = self.route_entry_for_track(track_id.value(), route_snapshot, routes_ready);
            let selected_cell = block.as_ref().map_or_else(
                || self.session_grid.selected_cell == Some((track_id, scene_id)),
                |block| block.contains(track_id, scene_id),
            );
            let mut cell = div()
                .id(ElementId::Name(
                    format!("session-cell-{}-{}", track_id.value(), scene_id.value()).into(),
                ))
                .debug_selector(move || {
                    format!("console-cell-{}-{}", track_id.value(), scene_id.value())
                })
                .relative()
                .w(px(column_width))
                .h(px(SCENE_ROW_HEIGHT))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .px_2()
                .when(button_only, |cell| cell.px_0().justify_center())
                .when(!details, |cell| cell.overflow_hidden())
                .border_l_1()
                .border_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Border,
                )))
                .bg(rgb(if selected_cell {
                    theme::color_in(active_theme, theme::PaletteRole::Raised)
                } else {
                    theme::color_in(active_theme, theme::PaletteRole::Background)
                }))
                .text_xs()
                .line_height(px(crate::editor::clip_name::CLIP_NAME_HEIGHT));
            match content {
                Some(SessionCellContent::Midi(clip)) => {
                    let clip_id = clip.id();
                    cell = self.console_clip_drag_source(
                        cell,
                        crate::editor::console_clip_drag::ConsoleClipDrag {
                            generation,
                            revision,
                            source_track: track_id,
                            scene: scene_id,
                            clip: clip_id,
                        },
                        clip.name().to_owned(),
                        track.color(),
                        cx,
                    );
                    let title = clip.name().to_lowercase();
                    let route_markers =
                        cell_route_markers(route, clip_id.value(), transport_playing);
                    let flavor = self.displayed_clip_flavor(clip_id, clip.flavor());
                    let fill = theme::clip_activity_fill(
                        active_theme,
                        track.color(),
                        flavor,
                        selected_cell,
                        clip.active(),
                    );
                    let text =
                        session_clip_text(active_theme, track.color(), flavor, fill, clip.active());
                    cell = cell
                        .gap(px(4.0))
                        .px(px(if button_only { 0. } else { 6. }))
                        .child(session_clip_backdrop(
                            active_theme,
                            Some(clip_id),
                            fill,
                            stroke,
                            clip.active(),
                        ))
                        .text_color(rgb(text))
                        .on_mouse_down(
                            gpui::MouseButton::Right,
                            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                view.open_clip_context_menu(
                                    event.position,
                                    track_id,
                                    clip_id,
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .when(details && self.clip_has_alias(clip_id), |cell| {
                            cell.pr(px(15.0)).children(
                                self.clip_alias_indicator(
                                    clip_id,
                                    fill,
                                    clip.active(),
                                    active_theme,
                                )
                                .map(|badge| badge.right(px(8.0))),
                            )
                        })
                        .child(
                            self.session_icon(
                                active_theme,
                                "▶",
                                "launch midi clip",
                                ElementId::Name(
                                    format!(
                                        "session-launch-cell-{}-{}",
                                        track_id.value(),
                                        scene_id.value()
                                    )
                                    .into(),
                                ),
                                cx.listener(move |view, _, window, cx| {
                                    if view.session_callback_current(revision, generation)
                                        && view.cell_still_contains(
                                            track_id,
                                            scene_id,
                                            CellExpectation::Midi(clip_id),
                                        )
                                        && view.focus_clip_details(window, cx)
                                    {
                                        view.focus.focus(window);
                                        view.advance_selection_intent();
                                        view.select_session_cell(track_id, scene_id);
                                        view.selected_track = Some(track_id);
                                        view.selected_clip = Some(clip_id);
                                        view.launch_clip(
                                            track_id,
                                            clip_id,
                                            revision,
                                            view.session_grid.quantization,
                                        );
                                    }
                                    cx.notify();
                                }),
                            )
                            .size(px(19.0))
                            .debug_selector(move || {
                                format!("launch-midi-{}-{}", track_id.value(), scene_id.value())
                            }),
                        )
                        .when(!button_only, |cell| {
                            if !details {
                                return cell.child(self.clip_name_label(clip_id, &title));
                            }
                            if let Some(notes) = self.console_recording_notes(
                                track_id,
                                scene_id,
                                Some(clip_id),
                                fill,
                                cx,
                            ) {
                                return cell.child(notes);
                            }
                            cell.child(self.clip_name_label(clip_id, &title))
                                .children(self.clip_follow_badge(clip_id, active_theme))
                                .children(self.console_loop_display(
                                    route_markers,
                                    (track_id, scene_id),
                                    text,
                                    self.clip_has_alias(clip_id),
                                    column_width,
                                ))
                        })
                        .children(route_markers.into_iter().flatten().filter(|_| details).map(
                            |marker| {
                                self.route_marker(
                                    marker.glyph,
                                    marker.label,
                                    track_id.value(),
                                    scene_id.value(),
                                )
                            },
                        ))
                        .on_click(cx.listener(
                            move |view, event: &gpui::ClickEvent, window, cx| {
                                if view.session_callback_current(revision, generation)
                                    && view.extend_cell_block(track_id, scene_id, event, window, cx)
                                {
                                    cx.notify();
                                    return;
                                }
                                if view.session_callback_current(revision, generation)
                                    && view.cell_still_contains(
                                        track_id,
                                        scene_id,
                                        CellExpectation::Midi(clip_id),
                                    )
                                    && view.focus_clip_details(window, cx)
                                {
                                    view.focus.focus(window);
                                    view.advance_selection_intent();
                                    view.select_session_midi(track_id, scene_id, clip_id);
                                }
                                cx.notify();
                            },
                        ));
                }
                Some(SessionCellContent::Audio(clip)) => {
                    let clip_id = clip.id();
                    cell = self.console_clip_drag_source(
                        cell,
                        crate::editor::console_clip_drag::ConsoleClipDrag {
                            generation,
                            revision,
                            source_track: track_id,
                            scene: scene_id,
                            clip: clip_id,
                        },
                        clip.name().to_owned(),
                        track.color(),
                        cx,
                    );
                    let route_markers =
                        cell_route_markers(route, clip_id.value(), transport_playing);
                    let flavor = self.displayed_clip_flavor(clip_id, clip.flavor());
                    let fill = theme::clip_activity_fill(
                        active_theme,
                        track.color(),
                        flavor,
                        selected_cell,
                        clip.active(),
                    );
                    let text =
                        session_clip_text(active_theme, track.color(), flavor, fill, clip.active());
                    cell = cell
                        .gap(px(4.0))
                        .px(px(if button_only { 0. } else { 6. }))
                        .child(session_clip_backdrop(
                            active_theme,
                            Some(clip_id),
                            fill,
                            stroke,
                            clip.active(),
                        ))
                        .text_color(rgb(text))
                        .on_mouse_down(
                            gpui::MouseButton::Right,
                            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                view.open_clip_context_menu(
                                    event.position,
                                    track_id,
                                    clip_id,
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .when(details && self.clip_has_alias(clip_id), |cell| {
                            cell.pr(px(15.0)).children(
                                self.clip_alias_indicator(
                                    clip_id,
                                    fill,
                                    clip.active(),
                                    active_theme,
                                )
                                .map(|badge| badge.right(px(8.0))),
                            )
                        })
                        .child(
                            self.session_icon(
                                active_theme,
                                "▶",
                                "launch audio one-shot",
                                ElementId::Name(
                                    format!(
                                        "session-launch-audio-cell-{}-{}",
                                        track_id.value(),
                                        scene_id.value()
                                    )
                                    .into(),
                                ),
                                cx.listener(move |view, _, window, cx| {
                                    if view.session_callback_current(revision, generation)
                                        && view.cell_still_contains(
                                            track_id,
                                            scene_id,
                                            CellExpectation::Audio(clip_id),
                                        )
                                        && view.focus_clip_details(window, cx)
                                    {
                                        view.focus.focus(window);
                                        view.advance_selection_intent();
                                        view.select_session_cell(track_id, scene_id);
                                        view.launch_clip(
                                            track_id,
                                            clip_id,
                                            revision,
                                            view.session_grid.quantization,
                                        );
                                    }
                                    cx.notify();
                                }),
                            )
                            .size(px(19.0))
                            .debug_selector(move || {
                                format!("launch-audio-{}-{}", track_id.value(), scene_id.value())
                            }),
                        )
                        .when(!button_only, |cell| {
                            cell.child(self.clip_name_label(clip_id, clip.name()))
                        })
                        .when(details, |cell| {
                            cell.children(self.clip_follow_badge(clip_id, active_theme))
                                .children(self.console_loop_display(
                                    route_markers,
                                    (track_id, scene_id),
                                    text,
                                    self.clip_has_alias(clip_id),
                                    column_width,
                                ))
                        })
                        .children(route_markers.into_iter().flatten().filter(|_| details).map(
                            |marker| {
                                self.route_marker(
                                    marker.glyph,
                                    marker.label,
                                    track_id.value(),
                                    scene_id.value(),
                                )
                            },
                        ))
                        .on_click(cx.listener(
                            move |view, event: &gpui::ClickEvent, window, cx| {
                                if view.session_callback_current(revision, generation)
                                    && view.extend_cell_block(track_id, scene_id, event, window, cx)
                                {
                                    cx.notify();
                                    return;
                                }
                                if view.session_callback_current(revision, generation)
                                    && view.cell_still_contains(
                                        track_id,
                                        scene_id,
                                        CellExpectation::Audio(clip_id),
                                    )
                                    && view.focus_clip_details(window, cx)
                                {
                                    view.focus.focus(window);
                                    view.advance_selection_intent();
                                    view.select_session_cell(track_id, scene_id);
                                }
                                cx.notify();
                            },
                        ));
                }
                Some(SessionCellContent::Stop) => {
                    cell = cell
                        .text_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Muted,
                        )))
                        .when(!button_only, |cell| cell.child(theme::text("stop")))
                        .child(theme::text("■"))
                        .on_click(cx.listener(
                            move |view, event: &gpui::ClickEvent, window, cx| {
                                if view.session_callback_current(revision, generation)
                                    && view.extend_cell_block(track_id, scene_id, event, window, cx)
                                {
                                    cx.notify();
                                    return;
                                }
                                if view.session_callback_current(revision, generation)
                                    && view.cell_still_contains(
                                        track_id,
                                        scene_id,
                                        CellExpectation::Stop,
                                    )
                                {
                                    view.focus_track_details(window);
                                    view.focus.focus(window);
                                    view.advance_selection_intent();
                                    view.select_session_cell(track_id, scene_id);
                                    view.stop_console_track(track_id, revision);
                                }
                                cx.notify();
                            },
                        ));
                }
                None => {
                    let group = track.is_group();
                    let mut launches = false;
                    let mut colors = Vec::new();
                    if group {
                        cell = cell.when(!button_only, |cell| cell.px(px(5.))).bg(rgb(
                            theme::clip_activity_fill(
                                active_theme,
                                track.color(),
                                hex_project::ClipFlavor::Muted,
                                selected_cell,
                                false,
                            ),
                        ));
                        for child in group_tracks(&state.project, hierarchy.as_ref(), track_id) {
                            let Some(content) =
                                self.session_grid
                                    .cells
                                    .cell(&state.project, child.id(), scene_id)
                            else {
                                continue;
                            };
                            launches = true;
                            let Some((id, flavor)) = group_clip(content) else {
                                continue;
                            };
                            let ink = theme::clip_fill(
                                active_theme,
                                child.color(),
                                self.displayed_clip_flavor(id, flavor),
                                false,
                            );
                            if !colors.contains(&ink) {
                                colors.push(ink);
                            }
                            // The narrow cue fits three distinct colors. The picker
                            // resolves the complete group independently on demand.
                            if button_only || colors.len() == 3 {
                                break;
                            }
                        }
                    }
                    if !colors.is_empty() {
                        cell = cell.on_mouse_down(
                            gpui::MouseButton::Right,
                            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if view.session_callback_current(revision, generation) {
                                    view.pick_group_scene_color(
                                        track_id,
                                        scene_id,
                                        event.position,
                                        window,
                                        cx,
                                    );
                                }
                            }),
                        );
                    }
                    let recording = self.recording_cell() == Some((track_id, scene_id))
                        || self.is_scene_destination(track_id, scene_id);
                    let mut preview = None;
                    if recording && details {
                        let fill = theme::clip_activity_fill(
                            active_theme,
                            track.color(),
                            hex_project::ClipFlavor::default(),
                            selected_cell,
                            true,
                        );
                        preview = self
                            .console_recording_notes(track_id, scene_id, None, fill, cx)
                            .or_else(|| self.console_recording_peaks(track_id, scene_id, fill, cx));
                        if preview.is_some() {
                            cell = cell.gap(px(4.0)).px(px(6.0)).child(session_clip_backdrop(
                                active_theme,
                                None,
                                fill,
                                stroke,
                                true,
                            ));
                        }
                    }
                    cell = cell
                        .text_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Muted,
                        )))
                        .child(if launches {
                            self.group_scene_button(track_id, scene_id, revision, generation, cx)
                                .into_any_element()
                        } else if track.is_group() {
                            theme::text("·").into_any_element()
                        } else if self.cell_records(track) || recording {
                            self.console_record_button(track_id, scene_id, generation, cx)
                                .into_any_element()
                        } else {
                            self.console_stop_button(
                                track_id,
                                format!(
                                    "console-stop-cell-{}-{}",
                                    track_id.value(),
                                    scene_id.value()
                                ),
                                (revision, generation),
                                theme::PaletteRole::Muted,
                                cx,
                            )
                            .into_any_element()
                        })
                        .when(!button_only && !colors.is_empty(), |cell| {
                            let folded = self
                                .timeline_nav
                                .arrangement_focus
                                .projection
                                .folded(track_id);
                            cell.child(group_preview(track_id, scene_id, folded, colors))
                        })
                        .children(preview)
                        .on_click(cx.listener(
                            move |view, event: &gpui::ClickEvent, window, cx| {
                                if view.session_callback_current(revision, generation)
                                    && view.extend_cell_block(track_id, scene_id, event, window, cx)
                                {
                                    cx.notify();
                                    return;
                                }
                                if view.session_callback_current(revision, generation)
                                    && view.cell_still_contains(
                                        track_id,
                                        scene_id,
                                        CellExpectation::Empty,
                                    )
                                {
                                    let create_clip = !group
                                        && event.click_count() == 2
                                        && event.standard_click();
                                    if !create_clip {
                                        view.focus_track_details(window);
                                    }
                                    view.focus.focus(window);
                                    view.advance_selection_intent();
                                    view.select_session_cell(track_id, scene_id);
                                    if create_clip
                                        && view.focus_clip_details(window, cx)
                                        && view.create_session_midi(track_id, scene_id)
                                    {
                                        view.audio_detail.clip_view_open = true;
                                    }
                                }
                                cx.notify();
                            },
                        ));
                }
            }
            // Separate narrow edge hit surfaces select insertion, never replace
            // the cell body. Neighboring edges carry the same stable anchor.
            let top = self.console_insertion_strip(track_id, Some(scene_id), true, scene_id, cx);
            let bottom = self.console_insertion_strip(track_id, next_scene, false, scene_id, cx);
            let cell = cell.when_some(self.cell_feedback(track_id, scene_id), |cell, cue| {
                let text = if details {
                    Some(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.))
                            .debug_selector(move || cue.selector().into())
                            .child(theme::text(cue.label())),
                    )
                } else {
                    None
                };
                let progress = cue.phase().map(|phase| {
                    div()
                        .absolute()
                        .bottom(px(3.))
                        .left(px(2.))
                        .h(px(2.))
                        .w(px((column_width - 4.) * phase))
                        .bg(rgb(theme::color_in(active_theme, theme::PaletteRole::Text)))
                });
                cell.children(text).children(progress)
            });
            let cell = cell.children([top, bottom]);
            let cell = self.console_drop_surface(
                cell,
                hex_session::import_batch::ConsoleDestination::Cell {
                    track: track_id,
                    scene: scene_id,
                },
                cx,
            );
            let cell = self.console_cell_transfer_surface(
                cell,
                ConsoleDestination::Cell {
                    track: track_id,
                    scene: scene_id,
                },
                frame,
                cx,
            );
            let cell = cell.child(self.console_column_edge(
                Some(track_id),
                SessionSceneTarget::Existing(scene_id),
                frame,
                false,
                format!(
                    "console-column-before-{}-{}",
                    track_id.value(),
                    scene_id.value()
                ),
                cx,
            ));
            let cell =
                Self::marquee_cell(cell, (track_id, scene_id), empty, revision, generation, cx);
            let cell = cell.when_some(
                block.as_ref().filter(|b| b.contains(track_id, scene_id)),
                |cell, b| {
                    let side = |draw: bool| px(if draw { 1.0 } else { 0.0 });
                    let single = b.only.is_some();
                    cell.child(
                        div()
                            .absolute()
                            .inset_0()
                            .border_color(rgb(theme::color_in(
                                active_theme,
                                theme::PaletteRole::Primary,
                            )))
                            .border_t(side(single || b.scenes.first() == Some(&scene_id)))
                            .border_b(side(single || b.scenes.last() == Some(&scene_id)))
                            .border_l(side(single || b.tracks.first() == Some(&track_id)))
                            .border_r(side(single || b.tracks.last() == Some(&track_id)))
                            .debug_selector(move || {
                                format!(
                                    "console-selection-{}-{}",
                                    track_id.value(),
                                    scene_id.value()
                                )
                            }),
                    )
                },
            );
            row = row.child(cell);
        }
        let scene_drag_entity = cx.entity();
        let drag_color = scene.timeline().map_or_else(
            || {
                hex_project::ElementColor::TRACK_CHOICES
                    [index % hex_project::ElementColor::TRACK_CHOICES.len()]
            },
            hex_project::SceneTimeline::color,
        );
        let scene_drag_payload = crate::editor::arrangement_sections::ConsoleSceneDrag {
            project_generation: generation,
            revision,
            scene: scene_id,
            row: index,
            name: scene.name().to_owned(),
            color: drag_color,
        };
        let scene_column = div()
            .id(("session-scene", scene_id.value()))
            .relative()
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.open_console_scene_context_menu(
                        event.position,
                        Some(scene_id),
                        window,
                        cx,
                    );
                }),
            )
            .w(px(SCENE_HEADER_WIDTH))
            .flex_shrink_0()
            .px_2()
            .flex()
            .items_center()
            .gap(px(4.0))
            .bg(rgb(if selected {
                theme::color_in(active_theme, theme::PaletteRole::Raised)
            } else {
                theme::color_in(active_theme, theme::PaletteRole::Surface)
            }))
            .text_xs()
            .text_color(rgb(theme::color_in(active_theme, theme::PaletteRole::Text)))
            .child(
                self.session_icon(
                    active_theme,
                    "▶",
                    "launch scene",
                    ("session-launch-scene", scene_id.value()),
                    cx.listener(move |view, _, window, cx| {
                        if view.session_callback_current(revision, generation)
                            && view.focus_empty_details(window, cx)
                        {
                            view.focus.focus(window);
                            view.advance_selection_intent();
                            view.select_session_scene(scene_id);
                            view.launch_scene(scene_id, revision, view.session_grid.quantization);
                        }
                        cx.notify();
                    }),
                )
                .debug_selector(move || format!("console-launch-scene-{}", scene_id.value())),
            )
            .when(
                self.recording_scene() == Some(scene_id)
                    || self
                        .recording
                        .mode
                        .armed_tracks_for(self.project_generation)
                        .nth(1)
                        .is_some(),
                |row| {
                    let active = self.recording_scene() == Some(scene_id);
                    row.child(
                        self.session_icon(
                            active_theme,
                            if active { "■" } else { "●" },
                            if active {
                                "finish armed scene recording"
                            } else {
                                "record armed tracks into this scene"
                            },
                            ("session-record-scene", scene_id.value()),
                            cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                // Finishing the current take must still work while
                                // the recording itself holds the edit lock.
                                let current = view.project_generation == generation
                                    && view.recording_scene() == Some(scene_id);
                                if current
                                    || (view.session_callback_current(revision, generation)
                                        && view.focus_empty_details(window, cx))
                                {
                                    view.focus.focus(window);
                                    view.toggle_scene_recording(scene_id);
                                }
                                cx.notify();
                            }),
                        )
                        .size(px(19.))
                        .text_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Recording,
                        )))
                        .debug_selector(move || {
                            format!("console-record-scene-{}", scene_id.value())
                        }),
                    )
                },
            )
            .child(
                div()
                    .id(("session-scene-select", scene_id.value()))
                    .debug_selector(move || format!("console-scene-menu-{}", scene_id.value()))
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(theme::text(hex_session::service::text::verbatim(
                        scene.name(),
                    )))
                    .on_drag(scene_drag_payload, move |payload, _, _, cx| {
                        let name = payload.name.clone();
                        let color = payload.color;
                        scene_drag_entity.update(cx, |view, cx| {
                            view.begin_console_scene_drag(payload.clone());
                            cx.notify();
                        });
                        cx.new(
                            |_| crate::editor::arrangement_sections::ConsoleSceneDragGhost {
                                name,
                                color,
                            },
                        )
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if view.session_callback_current(revision, generation)
                            && view.focus_empty_details(window, cx)
                        {
                            view.focus.focus(window);
                            view.advance_selection_intent();
                            view.select_session_scene(scene_id);
                        }
                        cx.notify();
                    })),
            );
        let scene_column = scene_column.children(self.scene_lead_in_badge(scene, active_theme));
        let scene_column = match scene.follow_action() {
            hex_project::SceneFollowAction::None => scene_column,
            hex_project::SceneFollowAction::NextScene { after_bars } => scene_column.child(
                div()
                    .id(("session-scene-follow", scene_id.value()))
                    .debug_selector(move || format!("console-scene-follow-{}", scene_id.value()))
                    .flex_shrink_0()
                    .text_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Muted,
                    )))
                    .child(theme::text(format!("↓{after_bars}"))),
            ),
        };
        let morph = self.session_grid.routes.morph(scene_id);
        let scene_column = scene_column.children(morph.map(|percent| {
            div()
                .debug_selector(move || format!("console-scene-morph-{}", scene_id.value()))
                .absolute()
                .left_0()
                .bottom_0()
                .h(px(2.0))
                .w(gpui::relative(f32::from(percent) / 100.0))
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Secondary,
                )))
        }));
        let scene_column = self.console_scene_drop_surface(scene_column, Some(scene_id), cx);
        let scene_column = self.scene_reorder_target(scene_column, Some(index), cx);
        #[cfg(feature = "ui-test-support")]
        let scene_column = scene_column.debug_selector(|| "session-scene-column".into());
        let tail = self.console_column_surface(
            div()
                .id(("console-column-tail", scene_id.value()))
                .debug_selector(move || format!("console-column-tail-{}", scene_id.value()))
                .flex_1()
                .min_w(px(12.0))
                .h_full(),
            page.next,
            SessionSceneTarget::Existing(scene_id),
            frame,
            false,
            cx,
        );
        crate::editor::console_columns::pinned_row(
            row.child(tail),
            return_width,
            scene_column,
            SCENE_ROW_HEIGHT,
        )
        .id(("session-scene-row", scene_id.value()))
    }
}

impl EditorView {
    fn pick_group_scene_color(
        &mut self,
        group: TrackId,
        scene: SceneId,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let hierarchy = state.project.track_hierarchy().ok();
        let mut targets = std::collections::BTreeSet::new();
        let mut first = None;
        let mut uniform = true;
        for child in group_tracks(&state.project, hierarchy.as_ref(), group) {
            let Some((id, flavor)) = self
                .session_grid
                .cells
                .cell(&state.project, child.id(), scene)
                .and_then(group_clip)
            else {
                continue;
            };
            let anchor = first.get_or_insert((child.id(), id, flavor));
            uniform &= anchor.2 == flavor;
            targets.insert(id);
        }
        if let Some(anchor) = first {
            self.open_group_clip_color_picker(position, anchor, targets, uniform, window, cx);
        }
    }

    fn group_scene_button(
        &self,
        group: hex_project::TrackId,
        scene: hex_project::SceneId,
        revision: u64,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let name = format!("console-launch-group-{}-{}", group.value(), scene.value());
        let selector = name.clone();
        self.session_icon(
            theme::ActiveTheme::get(cx),
            "▶",
            "launch scene in this group",
            ElementId::Name(name.into()),
            cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                if view.session_callback_current(revision, generation) {
                    view.focus_track_details(window);
                    view.focus.focus(window);
                    view.advance_selection_intent();
                    view.select_session_cell(group, scene);
                    view.launch_group_scene(group, scene, revision, view.session_grid.quantization);
                }
                cx.notify();
            }),
        )
        .size(px(19.0))
        .debug_selector(move || selector)
    }
}

fn session_clip_text(
    theme: theme::ActiveTheme,
    track: hex_project::ElementColor,
    flavor: hex_project::ClipFlavor,
    fill: u32,
    active: bool,
) -> u32 {
    use hex_project::ClipFlavor;
    match flavor {
        ClipFlavor::Muted if active => theme::element_colors(theme, track).muted_text,
        ClipFlavor::Accent if active => theme::element_colors(theme, track).accent_text,
        _ => theme::clip_activity_text(theme, fill, active),
    }
}

/// Use the project subtree even when the visible page omits folded or offscreen children.
fn group_tracks<'a>(
    project: &'a hex_project::Project,
    hierarchy: Option<&hex_project::TrackHierarchy>,
    group: TrackId,
) -> &'a [hex_project::Track] {
    hierarchy
        .and_then(|tree| tree.row(group))
        .and_then(|row| project.tracks().get(row.subtree_range()))
        .unwrap_or_default()
}

fn group_clip(content: &SessionCellContent) -> Option<(ClipId, hex_project::ClipFlavor)> {
    match content {
        SessionCellContent::Audio(c) => Some((c.id(), c.flavor())),
        SessionCellContent::Midi(c) => Some((c.id(), c.flavor())),
        SessionCellContent::Stop => None,
    }
}

fn group_preview(track: TrackId, scene: SceneId, folded: bool, colors: Vec<u32>) -> Div {
    div()
        .debug_selector(move || {
            format!("console-group-preview-{}-{}", track.value(), scene.value())
        })
        .when(folded, |preview| preview.ml(px(4.)).flex_1())
        .when(!folded, |preview| preview.w(px(14.)).flex_shrink_0())
        .h(px(19.))
        .flex()
        .children(colors.into_iter().map(|ink| {
            div()
                .flex_1()
                .h_full()
                .bg(gpui::pattern_slash(rgb(ink).into(), 2.5, 2.5))
        }))
}
