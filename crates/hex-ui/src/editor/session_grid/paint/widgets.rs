//! Session grid helper widgets: insertion strips, append row, icons and route markers.

use super::super::*;

impl EditorView {
    pub(in crate::editor::session_grid) fn console_insertion_strip(
        &self,
        track: TrackId,
        before: Option<SceneId>,
        top: bool,
        row: SceneId,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let strip = div()
            .id(ElementId::Name(
                format!("console-insert-{}-{}-{}", track.value(), row.value(), top).into(),
            ))
            .debug_selector(move || {
                if top {
                    format!("console-insert-before-{}-{}", track.value(), row.value())
                } else {
                    format!("console-insert-after-{}-{}", track.value(), row.value())
                }
            })
            .absolute()
            .left_0()
            .right_0()
            .h(px(4.0))
            .when(top, |strip| strip.top_0())
            .when(!top, |strip| strip.bottom_0());
        self.console_drop_surface(strip, ConsoleDestination::InsertScene { track, before }, cx)
    }

    pub(in crate::editor::session_grid) fn console_append_row(
        &self,
        page: &TrackPage,
        frame: ColumnFrame,
        return_width: f32,
        column_width: f32,
        scroll_sub_px: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let mut row = div()
            .w_full()
            .h(px(SCENE_ROW_HEIGHT))
            .flex()
            .flex_shrink_0()
            .when(scroll_sub_px > 0.0, |row| row.ml(px(-scroll_sub_px)));
        if let Some(state) = self.state.as_ref() {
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
                if track.is_drum_pad() {
                    row = row.child(pending_device_column(active_theme, column_width));
                    continue;
                }
                let id = track.id();
                let cell = div()
                    .id(("console-append-track", id.value()))
                    .relative()
                    .debug_selector(move || format!("console-append-track-{}", id.value()))
                    .w(px(column_width))
                    .h(px(SCENE_ROW_HEIGHT))
                    .flex_shrink_0();
                let cell = self.console_drop_surface(
                    cell,
                    ConsoleDestination::InsertScene {
                        track: id,
                        before: None,
                    },
                    cx,
                );
                let cell = cell.child(self.console_column_edge(
                    Some(id),
                    SessionSceneTarget::Insert { before: None },
                    frame,
                    false,
                    format!("console-column-append-before-{}", id.value()),
                    cx,
                ));
                row = row.child(cell);
            }
        }
        let tail = self.console_column_surface(
            div()
                .id("console-column-append-tail")
                .debug_selector(|| "console-column-append-tail".into())
                .flex_1()
                .min_w(px(12.0))
                .h_full(),
            page.next,
            SessionSceneTarget::Insert { before: None },
            frame,
            false,
            cx,
        );
        let main = div()
            .id("console-append-scene-drop")
            .debug_selector(|| "console-append-scene-drop".into())
            .w(px(SCENE_HEADER_WIDTH))
            .flex_shrink_0();
        let main = self.console_scene_drop_surface(main, None, cx);
        let main = self.scene_reorder_target(main, None, cx);
        crate::editor::console_columns::pinned_row(
            row.child(tail),
            return_width,
            main,
            SCENE_ROW_HEIGHT,
        )
        .id("console-append-row")
        .debug_selector(|| "console-append-row".into())
        .on_mouse_down(
            gpui::MouseButton::Right,
            cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                view.open_console_scene_context_menu(event.position, None, window, cx);
            }),
        )
    }

    /// A drop takes the hovered row's position. Moving down inserts after it,
    /// moving up inserts before it. The blank drop area appends to the list.
    pub(in crate::editor::session_grid) fn scene_reorder_target(
        &self,
        header: gpui::Stateful<Div>,
        row: Option<usize>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        use crate::editor::arrangement_sections::ConsoleSceneDrag;
        let Some(state) = self.state.as_ref() else {
            return header;
        };
        let scenes = state.project.scenes();
        let Some(last) = scenes.len().checked_sub(1) else {
            return header;
        };
        let target = row.unwrap_or(last);
        let before = scenes.get(target).map(|scene| scene.id());
        let after = scenes.get(target + 1).map(|scene| scene.id());
        let generation = self.project_generation;
        let revision = state.revision;
        let accent = theme::ActiveTheme::get(cx).color(theme::PaletteRole::Secondary);
        let eligible = move |drag: &ConsoleSceneDrag| {
            drag.project_generation == generation && drag.revision == revision && drag.row != target
        };
        header
            .drag_over::<ConsoleSceneDrag>(move |style, drag, _, _| {
                if !eligible(drag) {
                    style
                } else if row.is_some() && drag.row < target {
                    style.border_b_2().border_color(rgb(accent))
                } else {
                    style.border_t_2().border_color(rgb(accent))
                }
            })
            .on_drop(
                cx.listener(move |view, drag: &ConsoleSceneDrag, window, cx| {
                    if eligible(drag)
                        && view.scene_move_allowed(drag.scene, revision, generation)
                        && !view.has_blocking_overlay()
                        && !view.any_recording_blocks_edits()
                        && view.focus_empty_details(window, cx)
                    {
                        view.focus.focus(window);
                        view.advance_selection_intent();
                        view.select_session_scene(drag.scene);
                        view.enqueue(Request::Edit(Command::from(
                            hex_project::ClipCommand::MoveScene {
                                scene: drag.scene,
                                before: if drag.row < target { after } else { before },
                            },
                        )));
                        cx.notify();
                    }
                }),
            )
    }

    pub(in crate::editor::session_grid) fn session_icon(
        &self,
        theme: impl theme::ThemeSource,
        glyph: &'static str,
        label: &'static str,
        id: impl Into<ElementId>,
        listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> gpui::Stateful<Div> {
        let icon = hex_widgets::action(theme::text(glyph), theme::action_style(theme))
            .id(id)
            .size(px(23.0))
            .text_xs()
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: label.into(),
                })
                .into()
            })
            .on_click(listener);
        #[cfg(feature = "ui-test-support")]
        let icon = icon.debug_selector(move || label.into());
        icon
    }

    pub(in crate::editor::session_grid) fn route_entry_for_track(
        &self,
        track_id: u64,
        snapshot: Option<SessionRouteSnapshot>,
        routes_ready: bool,
    ) -> Option<SessionRouteEntry> {
        let snapshot = snapshot?;
        if !routes_ready {
            return None;
        }
        self.session_grid
            .routes
            .entry_for_track(snapshot, routes_ready, track_id)
    }

    pub(in crate::editor::session_grid) fn route_marker_for_track(
        &self,
        track_id: u64,
        snapshot: Option<SessionRouteSnapshot>,
        routes_ready: bool,
        transport_playing: bool,
    ) -> Option<gpui::Stateful<Div>> {
        let entry = self.route_entry_for_track(track_id, snapshot, routes_ready)?;
        let (glyph, label) = match entry.pending.map(|pending| pending.target) {
            Some(SessionRouteTarget::Arrangement) => ("↩", "arrangement return pending"),
            Some(SessionRouteTarget::Session { .. }) => ("…", "session launch pending"),
            Some(SessionRouteTarget::Silence) => ("■", "track stop pending"),
            None => match entry.owner {
                SessionRouteOwner::Session { .. } if transport_playing => {
                    ("▶", "session route active · transport running")
                }
                SessionRouteOwner::Session { .. } => {
                    ("●", "session route selected · transport stopped")
                }
                SessionRouteOwner::Silence => ("■", "track clips stopped"),
                SessionRouteOwner::Arrangement => return None,
            },
        };
        Some(self.route_marker(glyph, label, track_id, 0))
    }

    /// Room for the repeat count or countdown, with the live display over it.
    /// Only a cell that plays or waits for its launch has one.
    pub(in crate::editor::session_grid) fn console_loop_display(
        &self,
        markers: [Option<crate::editor::session_route_view::CellRouteMarker>; 2],
        (track, scene): (TrackId, SceneId),
        color: u32,
        alias: bool,
        column_width: f32,
    ) -> Vec<gpui::AnyElement> {
        use crate::editor::playback_subviews::{
            CONSOLE_LOOP_LABEL_WIDTH, ConsoleLoopPlace, ConsoleLoopSlot,
        };
        let shown = markers.iter().flatten().count();
        if shown == 0 {
            return Vec::new();
        }
        // The cell's right padding, then one 16 px marker and 4 px gap each.
        let padding = if alias { 15.0 } else { 6.0 };
        let slot = ConsoleLoopSlot {
            track,
            scene,
            color,
            place: ConsoleLoopPlace::Clip {
                label_right: padding + shown as f32 * 20.0,
            },
        };
        vec![
            div()
                .w(px(CONSOLE_LOOP_LABEL_WIDTH))
                .flex_shrink_0()
                .into_any_element(),
            div()
                .absolute()
                .inset_0()
                .child(self.console_loop_slot_or_inline(slot, column_width))
                .into_any_element(),
        ]
    }

    pub(in crate::editor::session_grid) fn route_marker(
        &self,
        glyph: &'static str,
        label: &'static str,
        track: u64,
        scene: u64,
    ) -> gpui::Stateful<Div> {
        div()
            .id(ElementId::Name(
                format!("session-route-{track}-{scene}-{glyph}").into(),
            ))
            .size(px(16.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: label.into(),
                })
                .into()
            })
            .child(theme::text(glyph))
    }
}
