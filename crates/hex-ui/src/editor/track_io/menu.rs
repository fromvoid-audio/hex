//! Track I/O monitoring dispatch, input/output popover menus, and header input drop.
use super::*;

impl EditorView {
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
            if self.tracks.io.menu.take().is_some() {
                cx.notify();
            }
            return None;
        }
        let menu = self.tracks.io.menu?;
        if menu.generation != self.project_generation {
            self.tracks.io.menu = None;
            cx.notify();
            return None;
        }
        let state = self.state.as_ref().cloned()?;
        let Some(track) = state.project.track(menu.track).cloned() else {
            self.tracks.io.menu = None;
            cx.notify();
            return None;
        };
        let track_id = track.id();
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
        let menu_width = 210.0_f32;
        let menu_height = 176.0_f32;
        let (left, top) = if let Some(lane) = lane {
            let left = (lane.left + lane.width + 4.0)
                .clamp(4.0, (window_width - menu_width - 4.0).max(4.0));
            let below = lane.top + self.track_height(track_id) + 1.0;
            let top = if below + menu_height <= window_height {
                below
            } else {
                (lane.top - menu_height - 1.0).max(4.0)
            };
            (left, top)
        } else if let Some(anchor) = console_anchor {
            let left =
                f32::from(anchor.origin.x).clamp(4.0, (window_width - menu_width - 4.0).max(4.0));
            let above = f32::from(anchor.origin.y) - menu_height - 4.0;
            let top = if above >= 4.0 {
                above
            } else {
                (f32::from(anchor.bottom()) + 4.0).min((window_height - menu_height - 4.0).max(4.0))
            };
            (left, top)
        } else {
            (
                (window_width - menu_width - 12.0).max(4.0),
                48.0_f32.min((window_height - menu_height).max(4.0)),
            )
        };

        let mut list = div()
            .id("track-io-menu")
            .debug_selector(|| "track-io-menu".into())
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(menu_width))
            .max_h(px(menu_height))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p_1()
            .gap(px(2.0))
            .text_xs()
            .bg(rgb(theme::color_in(&*cx, theme::PaletteRole::Raised)))
            .border_1()
            .border_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Border)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation());

        match menu.kind {
            TrackIoMenuKind::Input => {
                if track.instrument().is_some() {
                    list = list.child(
                        div()
                            .px_1()
                            .text_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Muted)))
                            .child(theme::text("midi input")),
                    );
                    let current_midi = state
                        .project
                        .midi_routes()
                        .iter()
                        .find(|r| r.destination() == track_id)
                        .map(|r| r.source());
                    let eligible_midi = state
                        .project
                        .eligible_midi_input_sources(track_id)
                        .unwrap_or_default();
                    list = list.children([io_menu_item(
                        "track-io-midi-local".into(),
                        format!(
                            "{} local midi",
                            if current_midi.is_none() { "●" } else { "○" }
                        ),
                        true,
                        Some(Command::from(hex_project::RoutingCommand::SetMidiSource {
                            destination: track_id,
                            source: None,
                        })),
                        cx,
                    )]);
                    for candidate in state
                        .project
                        .tracks()
                        .iter()
                        .filter(|t| t.id() != track_id && !t.is_group())
                    {
                        let cid = candidate.id();
                        let allowed = eligible_midi.contains(&cid);
                        let label = format!(
                            "{} {}{}",
                            if current_midi == Some(cid) {
                                "●"
                            } else {
                                "○"
                            },
                            track_short_label(&state.project, cid),
                            if allowed { "" } else { " · cycle" }
                        );
                        list = list.children([io_menu_item(
                            format!("track-io-midi-track-{}", cid.value()),
                            label,
                            allowed,
                            allowed.then_some(Command::from(
                                hex_project::RoutingCommand::SetMidiSource {
                                    destination: track_id,
                                    source: Some(cid),
                                },
                            )),
                            cx,
                        )]);
                    }
                }
                list = list.child(
                    div()
                        .px_1()
                        .text_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Muted)))
                        .child(theme::text("audio input")),
                );
                let eligible_audio = state
                    .project
                    .eligible_audio_input_sources(track_id)
                    .unwrap_or_default();
                let active_audio: Vec<RoutingOwner> = state
                    .project
                    .audio_feeds()
                    .iter()
                    .filter(|f| f.destination() == track_id)
                    .map(|f| f.source())
                    .collect();
                list = list.children([io_menu_item(
                    "track-io-audio-none".into(),
                    format!(
                        "{} ext. in",
                        if active_audio.is_empty() {
                            "●"
                        } else {
                            "○"
                        }
                    ),
                    true,
                    Some(Command::from(
                        hex_project::RoutingCommand::AssignTrackAudioInput {
                            destination: track_id,
                            source: None,
                        },
                    )),
                    cx,
                )]);
                for candidate in state.project.tracks().iter().filter(|t| t.id() != track_id) {
                    let owner = RoutingOwner::Track(candidate.id());
                    let allowed = eligible_audio.contains(&owner);
                    let active = active_audio.contains(&owner)
                        || candidate.output_destination()
                            == TrackOutputDestination::Track(track_id);
                    let label = format!(
                        "{} {}{}",
                        if active { "●" } else { "○" },
                        track_short_label(&state.project, candidate.id()),
                        if allowed { "" } else { " · cycle" }
                    );
                    list = list.children([io_menu_item(
                        format!("track-io-audio-track-{}", candidate.id().value()),
                        label,
                        allowed,
                        allowed.then_some(Command::from(
                            hex_project::RoutingCommand::AssignTrackAudioInput {
                                destination: track_id,
                                source: Some(owner),
                            },
                        )),
                        cx,
                    )]);
                }
                for bus in state.project.return_tracks() {
                    let owner = RoutingOwner::Return(bus.id());
                    let allowed = eligible_audio.contains(&owner);
                    let active = active_audio.contains(&owner);
                    let label = format!(
                        "{} {}{}",
                        if active { "●" } else { "○" },
                        return_short_label(&state.project, bus.id()),
                        if allowed { "" } else { " · cycle" }
                    );
                    list = list.children([io_menu_item(
                        format!("track-io-audio-return-{}", bus.id().value()),
                        label,
                        allowed,
                        allowed.then_some(Command::from(
                            hex_project::RoutingCommand::AssignTrackAudioInput {
                                destination: track_id,
                                source: Some(owner),
                            },
                        )),
                        cx,
                    )]);
                }
            }
            TrackIoMenuKind::Output => {
                list = list.child(
                    div()
                        .px_1()
                        .text_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Muted)))
                        .child(theme::text("audio output")),
                );
                let current = track.output_destination();
                let eligible = state
                    .project
                    .eligible_output_destinations(track_id)
                    .unwrap_or_default();
                let default_label = if let Some(parent) = track.parent_group() {
                    format!("default ({})", track_short_label(&state.project, parent))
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
                    list = list.children([io_menu_item(
                        selector,
                        format!("{} {label}", if current == dest { "●" } else { "○" }),
                        allowed,
                        allowed.then_some(Command::from(
                            hex_project::RoutingCommand::SetTrackOutput {
                                track: track_id,
                                destination: dest,
                            },
                        )),
                        cx,
                    )]);
                }
                for candidate in state.project.tracks().iter().filter(|t| t.id() != track_id) {
                    let dest = TrackOutputDestination::Track(candidate.id());
                    let allowed = eligible.contains(&dest);
                    let label = format!(
                        "{} {}{}",
                        if current == dest { "●" } else { "○" },
                        track_short_label(&state.project, candidate.id()),
                        if allowed { "" } else { " · cycle" }
                    );
                    list = list.children([io_menu_item(
                        format!("track-io-out-track-{}", candidate.id().value()),
                        label,
                        allowed,
                        allowed.then_some(Command::from(
                            hex_project::RoutingCommand::SetTrackOutput {
                                track: track_id,
                                destination: dest,
                            },
                        )),
                        cx,
                    )]);
                }
                for bus in state.project.return_tracks() {
                    let dest = TrackOutputDestination::Return(bus.id());
                    let allowed = eligible.contains(&dest);
                    let label = format!(
                        "{} {}{}",
                        if current == dest { "●" } else { "○" },
                        return_short_label(&state.project, bus.id()),
                        if allowed { "" } else { " · cycle" }
                    );
                    list = list.children([io_menu_item(
                        format!("track-io-out-return-{}", bus.id().value()),
                        label,
                        allowed,
                        allowed.then_some(Command::from(
                            hex_project::RoutingCommand::SetTrackOutput {
                                track: track_id,
                                destination: dest,
                            },
                        )),
                        cx,
                    )]);
                }
            }
        }
        Some(
            div()
                .modal_mouse()
                .id("track-io-menu-overlay")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.tracks.io.menu = None;
                        view.focus.focus(window);
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.tracks.io.menu = None;
                        view.focus.focus(window);
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.tracks.io.menu = None;
                        view.focus.focus(window);
                        cx.notify();
                    }),
                )
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(list),
        )
    }
}

fn io_menu_item(
    key: String,
    label: String,
    enabled: bool,
    command: Option<Command>,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let mut item = div()
        .id(ElementId::Name(key.clone().into()))
        .debug_selector(move || key.clone())
        .h(px(18.0))
        .px_1()
        .flex()
        .items_center()
        .truncate()
        .text_color(rgb(theme::color_in(
            active_theme,
            if enabled {
                theme::PaletteRole::Text
            } else {
                theme::PaletteRole::Muted
            },
        )));
    if enabled && let Some(command) = command {
        let hover_bg = rgb(theme::color_in(active_theme, theme::PaletteRole::Hover));
        item = item
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg))
            .on_click(cx.listener(move |view, _, _, cx| {
                cx.stop_propagation();
                view.tracks.io.menu = None;
                device_panel::enqueue_return_edit(view, command.clone(), cx);
                cx.notify();
            }));
    } else {
        item = item.opacity(0.55);
    }
    item.child(theme::text(label))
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
    let epoch = (view.project_generation, state.revision);
    if view.tracks.io.input_bounds_epoch != Some(epoch) {
        return false;
    }
    let Some(destination) = view
        .tracks
        .io
        .input_bounds
        .iter()
        .find_map(|(&track_id, bounds)| bounds.contains(&position).then_some(track_id))
    else {
        return false;
    };
    match evaluate_track_header_input_drop(&state.project, source, destination) {
        Ok(command) => {
            view.tracks.io.menu = None;
            device_panel::enqueue_return_edit(view, command, cx);
            cx.notify();
        }
        Err(reason) => {
            view.error = Some(reason.into());
            cx.notify();
        }
    }
    true
}
