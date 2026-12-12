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
            .when(scroll_sub_px > 0.0, |row| row.ml(px(-scroll_sub_px)))
            .border_b_1()
            .border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )));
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
                let id = track.id();
                let cell = div()
                    .id(("console-append-track", id.value()))
                    .relative()
                    .debug_selector(move || format!("console-append-track-{}", id.value()))
                    .w(px(column_width))
                    .h(px(SCENE_ROW_HEIGHT))
                    .flex_shrink_0()
                    .border_l_1()
                    .border_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Border,
                    )))
                    .flex()
                    .items_center()
                    .px_2()
                    .text_xs()
                    .text_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Muted,
                    )))
                    .child(theme::text("+"));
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
            .flex_shrink_0()
            .px_2()
            .flex()
            .items_center()
            .text_xs()
            .text_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Muted,
            )))
            .child(theme::text("add scene"));
        let main = self.console_scene_drop_surface(main, None, cx);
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
        theme: impl theme::ThemeSource,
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
        Some(self.route_marker(theme, glyph, label, track_id, 0))
    }

    pub(in crate::editor::session_grid) fn route_marker(
        &self,
        theme: impl theme::ThemeSource,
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
            .text_color(rgb(theme::color_in(
                theme,
                theme::PaletteRole::SecondaryText,
            )))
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
