//! Track I/O monitoring dispatch, scrollable input/output popover menus with
//! Ableton-style fuzzy type-to-search, and track-header input drop.
use super::*;

const MENU_WIDTH: f32 = 220.0;
const MENU_MAX_HEIGHT: f32 = 280.0;
const MENU_ROW_HEIGHT: f32 = 20.0;
const MENU_HEADER_HEIGHT: f32 = 18.0;
const MENU_SEARCH_HEIGHT: f32 = 20.0;
const MENU_ROW_GAP: f32 = 2.0;
const MENU_CHROME_PADDING: f32 = 10.0;

enum TrackIoMenuRow {
    Header(&'static str),
    Item(TrackIoMenuItem),
}

struct TrackIoMenuItem {
    selector: String,
    search_text: String,
    display_label: String,
    active: bool,
    enabled: bool,
    command: Option<Command>,
}

fn build_menu_rows(project: &Project, track: &Track, kind: TrackIoMenuKind) -> Vec<TrackIoMenuRow> {
    let track_id = track.id();
    let mut rows = Vec::new();
    match kind {
        TrackIoMenuKind::Input => {
            if track.instrument().is_some() {
                rows.push(TrackIoMenuRow::Header("midi input"));
                let current_midi = project
                    .midi_routes()
                    .iter()
                    .find(|r| r.destination() == track_id)
                    .map(|r| r.source());
                let eligible_midi = project
                    .eligible_midi_input_sources(track_id)
                    .unwrap_or_default();
                let local_active = current_midi.is_none();
                rows.push(TrackIoMenuRow::Item(TrackIoMenuItem {
                    selector: "track-io-midi-local".into(),
                    search_text: "local midi".into(),
                    display_label: format!("{} local midi", if local_active { "●" } else { "○" }),
                    active: local_active,
                    enabled: true,
                    command: Some(Command::from(hex_project::RoutingCommand::SetMidiSource {
                        destination: track_id,
                        source: None,
                    })),
                }));
                for candidate in project
                    .tracks()
                    .iter()
                    .filter(|t| t.id() != track_id && !t.is_group())
                {
                    let cid = candidate.id();
                    let allowed = eligible_midi.contains(&cid);
                    let active = current_midi == Some(cid);
                    let name = track_short_label(project, cid);
                    rows.push(TrackIoMenuRow::Item(TrackIoMenuItem {
                        selector: format!("track-io-midi-track-{}", cid.value()),
                        display_label: format!(
                            "{} {name}{}",
                            if active { "●" } else { "○" },
                            if allowed { "" } else { " · cycle" }
                        ),
                        search_text: name,
                        active,
                        enabled: allowed,
                        command: allowed.then_some(Command::from(
                            hex_project::RoutingCommand::SetMidiSource {
                                destination: track_id,
                                source: Some(cid),
                            },
                        )),
                    }));
                }
            }
            rows.push(TrackIoMenuRow::Header("audio input"));
            let eligible_audio = project
                .eligible_audio_input_sources(track_id)
                .unwrap_or_default();
            let active_audio: Vec<RoutingOwner> = project
                .audio_feeds()
                .iter()
                .filter(|f| f.destination() == track_id)
                .map(|f| f.source())
                .collect();
            let ext_active = active_audio.is_empty();
            rows.push(TrackIoMenuRow::Item(TrackIoMenuItem {
                selector: "track-io-audio-none".into(),
                search_text: "ext. in".into(),
                display_label: format!("{} ext. in", if ext_active { "●" } else { "○" }),
                active: ext_active,
                enabled: true,
                command: Some(Command::from(
                    hex_project::RoutingCommand::AssignTrackAudioInput {
                        destination: track_id,
                        source: None,
                    },
                )),
            }));
            for candidate in project.tracks().iter().filter(|t| t.id() != track_id) {
                let owner = RoutingOwner::Track(candidate.id());
                let allowed = eligible_audio.contains(&owner);
                let active = active_audio.contains(&owner)
                    || candidate.output_destination() == TrackOutputDestination::Track(track_id);
                let name = track_short_label(project, candidate.id());
                rows.push(TrackIoMenuRow::Item(TrackIoMenuItem {
                    selector: format!("track-io-audio-track-{}", candidate.id().value()),
                    display_label: format!(
                        "{} {name}{}",
                        if active { "●" } else { "○" },
                        if allowed { "" } else { " · cycle" }
                    ),
                    search_text: name,
                    active,
                    enabled: allowed,
                    command: allowed.then_some(Command::from(
                        hex_project::RoutingCommand::AssignTrackAudioInput {
                            destination: track_id,
                            source: Some(owner),
                        },
                    )),
                }));
            }
            for bus in project.return_tracks() {
                let owner = RoutingOwner::Return(bus.id());
                let allowed = eligible_audio.contains(&owner);
                let active = active_audio.contains(&owner);
                let name = return_short_label(project, bus.id());
                rows.push(TrackIoMenuRow::Item(TrackIoMenuItem {
                    selector: format!("track-io-audio-return-{}", bus.id().value()),
                    display_label: format!(
                        "{} {name}{}",
                        if active { "●" } else { "○" },
                        if allowed { "" } else { " · cycle" }
                    ),
                    search_text: name,
                    active,
                    enabled: allowed,
                    command: allowed.then_some(Command::from(
                        hex_project::RoutingCommand::AssignTrackAudioInput {
                            destination: track_id,
                            source: Some(owner),
                        },
                    )),
                }));
            }
        }
        TrackIoMenuKind::Output => {
            rows.push(TrackIoMenuRow::Header("audio output"));
            let current = track.output_destination();
            let eligible = project
                .eligible_output_destinations(track_id)
                .unwrap_or_default();
            let default_label = if let Some(parent) = track.parent_group() {
                format!("default ({})", track_short_label(project, parent))
            } else {
                "default (main)".to_owned()
            };
            for (selector, label, dest) in [
                (
                    "track-io-out-default".to_owned(),
                    default_label,
                    TrackOutputDestination::Default,
                ),
                (
                    "track-io-out-main".to_owned(),
                    "main".to_owned(),
                    TrackOutputDestination::Main,
                ),
                (
                    "track-io-out-sends-only".to_owned(),
                    "sends only".to_owned(),
                    TrackOutputDestination::SendsOnly,
                ),
            ] {
                let allowed = eligible.contains(&dest);
                let active = current == dest;
                rows.push(TrackIoMenuRow::Item(TrackIoMenuItem {
                    selector,
                    display_label: format!("{} {label}", if active { "●" } else { "○" }),
                    search_text: label,
                    active,
                    enabled: allowed,
                    command: allowed.then_some(Command::from(
                        hex_project::RoutingCommand::SetTrackOutput {
                            track: track_id,
                            destination: dest,
                        },
                    )),
                }));
            }
            for candidate in project.tracks().iter().filter(|t| t.id() != track_id) {
                let dest = TrackOutputDestination::Track(candidate.id());
                let allowed = eligible.contains(&dest);
                let active = current == dest;
                let name = track_short_label(project, candidate.id());
                rows.push(TrackIoMenuRow::Item(TrackIoMenuItem {
                    selector: format!("track-io-out-track-{}", candidate.id().value()),
                    display_label: format!(
                        "{} {name}{}",
                        if active { "●" } else { "○" },
                        if allowed { "" } else { " · cycle" }
                    ),
                    search_text: name,
                    active,
                    enabled: allowed,
                    command: allowed.then_some(Command::from(
                        hex_project::RoutingCommand::SetTrackOutput {
                            track: track_id,
                            destination: dest,
                        },
                    )),
                }));
            }
            for bus in project.return_tracks() {
                let dest = TrackOutputDestination::Return(bus.id());
                let allowed = eligible.contains(&dest);
                let active = current == dest;
                let name = return_short_label(project, bus.id());
                rows.push(TrackIoMenuRow::Item(TrackIoMenuItem {
                    selector: format!("track-io-out-return-{}", bus.id().value()),
                    display_label: format!(
                        "{} {name}{}",
                        if active { "●" } else { "○" },
                        if allowed { "" } else { " · cycle" }
                    ),
                    search_text: name,
                    active,
                    enabled: allowed,
                    command: allowed.then_some(Command::from(
                        hex_project::RoutingCommand::SetTrackOutput {
                            track: track_id,
                            destination: dest,
                        },
                    )),
                }));
            }
        }
    }
    rows
}

fn estimated_menu_height(rows: &[TrackIoMenuRow], has_search: bool) -> f32 {
    let rows_height: f32 = rows
        .iter()
        .map(|row| match row {
            TrackIoMenuRow::Header(_) => MENU_HEADER_HEIGHT,
            TrackIoMenuRow::Item(_) => MENU_ROW_HEIGHT,
        })
        .sum();
    let gaps = rows.len().saturating_sub(1) as f32 * MENU_ROW_GAP;
    let search = if has_search {
        MENU_SEARCH_HEIGHT + 2.0
    } else {
        0.0
    };
    rows_height + gaps + search + MENU_CHROME_PADDING
}

fn enabled_items(rows: &[TrackIoMenuRow]) -> Vec<(usize, &TrackIoMenuItem)> {
    rows.iter()
        .enumerate()
        .filter_map(|(row_index, row)| match row {
            TrackIoMenuRow::Item(item) if item.enabled && item.command.is_some() => {
                Some((row_index, item))
            }
            _ => None,
        })
        .collect()
}

fn active_enabled_row(rows: &[TrackIoMenuRow]) -> Option<(usize, &TrackIoMenuItem)> {
    let enabled = enabled_items(rows);
    enabled
        .iter()
        .copied()
        .find(|(_, item)| item.active)
        .or_else(|| enabled.first().copied())
}

fn resolved_highlighted_row<'a>(
    rows: &'a [TrackIoMenuRow],
    highlighted: Option<&str>,
    searching: bool,
) -> Option<(usize, &'a TrackIoMenuItem)> {
    if let Some(selector) = highlighted {
        return enabled_items(rows)
            .into_iter()
            .find(|(_, item)| item.selector == selector);
    }
    if searching {
        None
    } else {
        active_enabled_row(rows)
    }
}

impl EditorView {
    pub(in crate::editor) fn toggle_track_io_menu(
        &mut self,
        next: TrackIoMenu,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        self.session_grid.send_menu_track = None;
        if self.tracks.io.menu == Some(next) {
            self.close_track_io_menu(window, cx);
            return;
        }
        self.tracks.io.clear_menu();
        self.tracks.io.menu = Some(next);
        self.tracks.io.menu_key = Some(next);
        if let Some(state) = self.state.as_ref()
            && let Some(track) = state.project.track(next.track)
        {
            let rows = build_menu_rows(&state.project, track, next.kind);
            if let Some((row_index, item)) = active_enabled_row(&rows) {
                self.tracks.io.highlighted = Some(item.selector.clone());
                self.tracks.io.scroll.scroll_to_item(row_index);
            }
        }
        let focus = self
            .tracks
            .io
            .focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        focus.focus(window);
        cx.notify();
    }

    pub(super) fn close_track_io_menu(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if self.tracks.io.clear_menu() {
            self.focus.focus(window);
            cx.notify();
        }
    }

    /// Handle keyboard navigation and Ableton-style fuzzy type-to-search while
    /// the Track I/O routing popup is open. Returns `true` when the keystroke
    /// was consumed by an open Track I/O menu.
    pub(in crate::editor) fn handle_track_io_menu_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.tracks.io.menu else {
            return false;
        };
        if menu.generation != self.project_generation
            || (self.mode == EditorMode::Session
                && !self.surfaces.timeline.read(cx).state.mixer_show_io)
        {
            self.close_track_io_menu(window, cx);
            return false;
        }
        let Some(state) = self.state.as_ref().cloned() else {
            self.close_track_io_menu(window, cx);
            return false;
        };
        let Some(track) = state.project.track(menu.track) else {
            self.close_track_io_menu(window, cx);
            return false;
        };

        self.tracks.io.sync_menu_state();
        let rows = build_menu_rows(&state.project, track, menu.kind);
        let modified = event.keystroke.modifiers.platform
            || event.keystroke.modifiers.control
            || event.keystroke.modifiers.alt;

        if !modified {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.close_track_io_menu(window, cx);
                    cx.stop_propagation();
                    return true;
                }
                "enter" => {
                    let searching = !self.tracks.io.search.is_empty();
                    let command = resolved_highlighted_row(
                        &rows,
                        self.tracks.io.highlighted.as_deref(),
                        searching,
                    )
                    .and_then(|(_, item)| item.command.clone());
                    if let Some(command) = command {
                        self.tracks.io.clear_menu();
                        self.focus.focus(window);
                        device_panel::enqueue_return_edit(self, command, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return true;
                }
                "down" | "up" => {
                    let enabled = enabled_items(&rows);
                    if !enabled.is_empty() {
                        let searching = !self.tracks.io.search.is_empty();
                        let current_pos = resolved_highlighted_row(
                            &rows,
                            self.tracks.io.highlighted.as_deref(),
                            searching,
                        )
                        .and_then(|(row_idx, _)| {
                            enabled.iter().position(|(idx, _)| *idx == row_idx)
                        });
                        let forward = event.keystroke.key == "down";
                        let next_pos = match current_pos {
                            Some(pos) if forward => (pos + 1) % enabled.len(),
                            Some(pos) => (pos + enabled.len() - 1) % enabled.len(),
                            None if forward => 0,
                            None => enabled.len() - 1,
                        };
                        let (row_index, item) = enabled[next_pos];
                        self.tracks.io.highlighted = Some(item.selector.clone());
                        self.tracks.io.scroll.scroll_to_item(row_index);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return true;
                }
                "backspace" => {
                    let now = cx.background_executor().now();
                    if self.tracks.io.search.pop_char(now) {
                        self.apply_track_io_fuzzy_match(&rows);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return true;
                }
                _ => {}
            }
            if let Some(text) = hex_widgets::printable_keystroke_text(&event.keystroke) {
                let now = cx.background_executor().now();
                if self.tracks.io.search.push_str(text, now) {
                    self.apply_track_io_fuzzy_match(&rows);
                    cx.notify();
                }
                cx.stop_propagation();
                return true;
            }
        }
        cx.stop_propagation();
        true
    }

    fn apply_track_io_fuzzy_match(&mut self, rows: &[TrackIoMenuRow]) {
        if self.tracks.io.search.is_empty() {
            if let Some((row_index, item)) = active_enabled_row(rows) {
                self.tracks.io.highlighted = Some(item.selector.clone());
                self.tracks.io.scroll.scroll_to_item(row_index);
            } else {
                self.tracks.io.highlighted = None;
            }
            return;
        }
        let enabled = enabled_items(rows);
        let matched = hex_widgets::best_fuzzy_match(
            self.tracks.io.search.query(),
            enabled.iter().map(|(_, item)| item.search_text.as_str()),
        );
        if let Some(pos) = matched {
            let (row_index, item) = enabled[pos];
            self.tracks.io.highlighted = Some(item.selector.clone());
            self.tracks.io.scroll.scroll_to_item(row_index);
        } else {
            self.tracks.io.highlighted = None;
        }
    }

    pub(in crate::editor) fn set_track_input_monitoring(
        &mut self,
        track: TrackId,
        mode: InputMonitoring,
        cx: &mut Context<Self>,
    ) {
        if mode == InputMonitoring::Off {
            // Release any live held notes cleanly when disabling monitoring.
            self.release_physical_keys();
        }
        device_panel::enqueue_return_edit(
            self,
            Command::from(hex_project::RoutingCommand::SetTrackInputMonitoring { track, mode }),
            cx,
        );
        cx.notify();
    }

    pub(in crate::editor) fn track_io_menu_overlay(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        if self.mode == EditorMode::Session && !self.surfaces.timeline.read(cx).state.mixer_show_io
        {
            if self.tracks.io.clear_menu() {
                cx.notify();
            }
            return None;
        }
        let menu = self.tracks.io.menu?;
        if menu.generation != self.project_generation {
            self.tracks.io.clear_menu();
            cx.notify();
            return None;
        }
        let state = self.state.as_ref().cloned()?;
        let Some(track) = state.project.track(menu.track).cloned() else {
            self.tracks.io.clear_menu();
            cx.notify();
            return None;
        };
        self.tracks.io.sync_menu_state();
        let track_id = track.id();
        let rows = build_menu_rows(&state.project, &track, menu.kind);
        let searching = !self.tracks.io.search.is_empty();
        let highlighted_selector =
            resolved_highlighted_row(&rows, self.tracks.io.highlighted.as_deref(), searching)
                .map(|(_, item)| item.selector.as_str());

        let lane = if self.mode == EditorMode::Arrangement {
            self.timeline_caches.drag_lanes.get(&track_id).copied()
        } else {
            None
        };
        let console_anchor = if self.mode == EditorMode::Session {
            self.tracks.io.input_bounds.get(&track_id).copied()
        } else {
            None
        };
        let window_bounds = window.bounds();
        let window_width = f32::from(window_bounds.size.width);
        let window_height = f32::from(window_bounds.size.height);
        let menu_width = MENU_WIDTH.min((window_width - 8.0).max(80.0));
        let desired_height = estimated_menu_height(&rows, searching).min(MENU_MAX_HEIGHT);
        let (left, top, max_menu_height) = if let Some(lane) = lane {
            let left = (lane.left + lane.width + 4.0)
                .clamp(4.0, (window_width - menu_width - 4.0).max(4.0));
            let below = lane.top + self.track_height(track_id) + 1.0;
            let space_below = (window_height - below - 4.0).max(0.0);
            let space_above = (lane.top - 5.0).max(0.0);
            if desired_height <= space_below || space_below >= space_above {
                let capped = MENU_MAX_HEIGHT.min(space_below.max(96.0));
                let top = below.min((window_height - capped - 4.0).max(4.0));
                (left, top, capped)
            } else {
                let capped = MENU_MAX_HEIGHT.min(space_above.max(96.0));
                let actual = desired_height.min(capped);
                let top = (lane.top - actual - 1.0).max(4.0);
                (left, top, capped)
            }
        } else if let Some(anchor) = console_anchor {
            let left =
                f32::from(anchor.origin.x).clamp(4.0, (window_width - menu_width - 4.0).max(4.0));
            let space_above = (f32::from(anchor.origin.y) - 8.0).max(0.0);
            let below = f32::from(anchor.bottom()) + 4.0;
            let space_below = (window_height - below - 4.0).max(0.0);
            if desired_height <= space_above || space_above >= space_below {
                let capped = MENU_MAX_HEIGHT.min(space_above.max(96.0));
                let actual = desired_height.min(capped);
                let top = (f32::from(anchor.origin.y) - actual - 4.0).max(4.0);
                (left, top, capped)
            } else {
                let capped = MENU_MAX_HEIGHT.min(space_below.max(96.0));
                let top = below.min((window_height - capped - 4.0).max(4.0));
                (left, top, capped)
            }
        } else {
            let capped = MENU_MAX_HEIGHT.min((window_height - 16.0).max(96.0));
            (
                (window_width - menu_width - 12.0).max(4.0),
                48.0_f32.min((window_height - capped).max(4.0)),
                capped,
            )
        };

        let active_theme = theme::ActiveTheme::get(cx);
        let border_color = rgb(theme::color_in(active_theme, theme::PaletteRole::Border));
        let muted_color = rgb(theme::color_in(active_theme, theme::PaletteRole::Muted));
        let accent_color = rgb(theme::color_in(active_theme, theme::PaletteRole::Primary));

        let mut scroll_list = div()
            .id("track-io-menu-list")
            .debug_selector(|| "track-io-menu-list".into())
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.tracks.io.scroll)
            .flex()
            .flex_col()
            .gap(px(MENU_ROW_GAP));

        for row in &rows {
            match row {
                TrackIoMenuRow::Header(title) => {
                    scroll_list = scroll_list.child(
                        div()
                            .flex_shrink_0()
                            .w_full()
                            .h(px(MENU_HEADER_HEIGHT))
                            .px_1()
                            .flex()
                            .items_center()
                            .text_color(muted_color)
                            .child(theme::text(*title)),
                    );
                }
                TrackIoMenuRow::Item(item) => {
                    let is_highlighted = highlighted_selector == Some(item.selector.as_str());
                    scroll_list = scroll_list.child(io_menu_item(
                        item.selector.clone(),
                        item.display_label.clone(),
                        item.enabled,
                        is_highlighted,
                        item.command.clone(),
                        cx,
                    ));
                }
            }
        }

        let mut popup = div()
            .id("track-io-menu")
            .debug_selector(|| "track-io-menu".into())
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(menu_width))
            .max_h(px(max_menu_height))
            .overflow_hidden()
            .flex()
            .flex_col()
            .p_1()
            .gap(px(2.0))
            .text_xs()
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Raised,
            )))
            .border_1()
            .border_color(border_color)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation());

        if searching {
            let query = self.tracks.io.search.query();
            let search_label = if highlighted_selector.is_some() {
                format!("find · {query}")
            } else {
                format!("find · {query} · no match")
            };
            popup = popup.child(
                div()
                    .debug_selector(|| "track-io-menu-search".into())
                    .flex_shrink_0()
                    .w_full()
                    .h(px(MENU_SEARCH_HEIGHT))
                    .px_1()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(border_color)
                    .text_color(if highlighted_selector.is_some() {
                        accent_color
                    } else {
                        muted_color
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(theme::text(search_label)),
                    ),
            );
        }

        popup = popup.child(scroll_list);

        let menu_focus = self
            .tracks
            .io
            .focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();

        Some(
            div()
                .modal_mouse()
                .id("track-io-menu-overlay")
                .track_focus(&menu_focus)
                .key_context("hex_track_io_menu")
                .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                    view.handle_track_io_menu_key_down(event, window, cx);
                }))
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_track_io_menu(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_track_io_menu(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_track_io_menu(window, cx);
                    }),
                )
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(popup),
        )
    }
}

fn io_menu_item(
    key: String,
    label: String,
    enabled: bool,
    highlighted: bool,
    command: Option<Command>,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let hover_bg = rgb(theme::color_in(active_theme, theme::PaletteRole::Hover));
    let accent = rgb(theme::color_in(active_theme, theme::PaletteRole::Primary));
    let mut item = div()
        .id(ElementId::Name(key.clone().into()))
        .debug_selector(move || key.clone())
        .relative()
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .h(px(MENU_ROW_HEIGHT))
        .px_1()
        .flex()
        .items_center()
        .overflow_hidden()
        .when(highlighted && enabled, |style| style.bg(hover_bg))
        .text_color(rgb(theme::color_in(
            active_theme,
            if enabled {
                theme::PaletteRole::Text
            } else {
                theme::PaletteRole::Muted
            },
        )));
    if highlighted && enabled {
        item = item.child(
            div()
                .debug_selector(|| "track-io-menu-highlighted-marker".into())
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(px(2.0))
                .bg(accent),
        );
    }
    if enabled && let Some(command) = command {
        // Input choices highlight just the row. Only output destinations
        // preview a signal path across the mixer.
        if let Some(hex_project::RoutingCommand::SetTrackOutput { track, destination }) =
            command.as_routing()
        {
            let (track, destination) = (*track, *destination);
            item = item.on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                view.hover_output_candidate(track, destination, *hovered, cx);
            }));
        }
        item = item
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg))
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.tracks.io.clear_menu();
                view.focus.focus(window);
                device_panel::enqueue_return_edit(view, command.clone(), cx);
                cx.notify();
            }));
    } else {
        item = item.opacity(0.55);
    }
    item.child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .child(theme::text(label)),
    )
}

/// Handle dropping a dragged track header onto another track's input picker.
/// Assigns input ONLY via the same canonical command as menu selection; never
/// reorders, reparents, duplicates, or mutates on invalid/stale/cyclic targets.
pub(in crate::editor) fn drop_track_header_on_input(
    view: &mut EditorView,
    source: TrackId,
    drag_generation: u64,
    position: Point<Pixels>,
    cx: &mut Context<EditorView>,
) -> bool {
    if view.mode != EditorMode::Arrangement || drag_generation != view.project_generation {
        return false;
    }
    let Some(state) = view.state.as_ref() else {
        return false;
    };
    if view.tracks.io.input_bounds_epoch != Some((view.project_generation, state.revision)) {
        return false;
    }
    let Some(destination) = view
        .tracks
        .io
        .input_bounds
        .iter()
        .find_map(|(&track_id, bounds)| {
            (track_id != source && bounds.contains(&position)).then_some(track_id)
        })
    else {
        return false;
    };
    match evaluate_track_header_input_drop(&state.project, source, destination) {
        Ok(command) => {
            view.tracks.io.clear_menu();
            device_panel::enqueue_return_edit(view, command, cx);
            cx.notify();
            true
        }
        Err(reason) => {
            view.error = Some(reason.into());
            cx.notify();
            true
        }
    }
}
