//! Controller input menu row, settings panel, and overlay UI controls.
use super::*;

impl EditorView {
    pub(in crate::editor) fn controller_input_is_open(&self) -> bool {
        self.recording.controller_input.menu_focus.is_some()
    }
    pub(in crate::editor) fn close_controller_input_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recording.controller_input.menu_focus = None;
        window.focus(
            self.recording
                .controller_input
                .previous_focus
                .take()
                .as_ref()
                .unwrap_or(&self.focus),
        );
        cx.notify();
    }
    pub(in crate::editor) fn open_controller_input_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.controller_input_is_open() {
            self.close_controller_input_menu(window, cx);
            return;
        }
        if self.has_strict_blocking_modal() {
            return;
        }
        self.close_non_strict_overlays(window, cx);
        self.invalidate_hardware_step();
        self.recording.controller_input.previous_focus = window.focused(cx);
        let focus = cx.focus_handle();
        window.focus(&focus);
        self.recording.controller_input.menu_focus = Some(focus);
        cx.notify();
    }
    /// Global MIDI input activity rect in the top-right toolbar.
    /// Lights up on any incoming channel-voice MIDI packet from the selected port(s)
    /// and clicks through to the MIDI controller input menu.
    pub(in crate::editor) fn midi_activity_indicator(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let lit = self.recording.controller_input.activity.is_lit();
        let enabled = self.recording.controller_input.has_selected_ports();
        let port_summary = if self.recording.controller_input.all_ports
            && !self.recording.controller_input.ports.is_empty()
        {
            "all ports".to_string()
        } else if let Some(port) = &self.recording.controller_input.selected_port {
            hex_session::service::text::verbatim(&port.name)
        } else {
            String::new()
        };
        let description = if !enabled {
            theme::text("midi in off · click to choose a port")
        } else if self.recording.controller_input.connected {
            theme::text(format!("midi in · {port_summary} · click to configure"))
        } else {
            theme::text(format!(
                "midi in · {port_summary} · monitoring · click to configure"
            ))
        };
        let active_theme = theme::ActiveTheme::get(cx);
        let accent = theme::control_style(active_theme).accent;
        let mapping = &self.recording.controller_input.mapping;
        let led = div()
            .id("midi-activity-led")
            .debug_selector(move || {
                if lit {
                    "midi-activity-led-lit".into()
                } else {
                    "midi-activity-led-idle".into()
                }
            })
            .w(px(7.0))
            .h(px(7.0))
            .rounded(px(1.5))
            .border_1()
            .bg(rgb(if lit {
                accent
            } else {
                active_theme.color(theme::PaletteRole::Surface)
            }))
            .border_color(rgb(if lit || mapping.enabled {
                accent
            } else if enabled {
                active_theme.color(theme::PaletteRole::Muted)
            } else {
                active_theme.color(theme::PaletteRole::Border)
            }))
            .when(!enabled && !lit, |el| el.opacity(0.6));
        div()
            .id("midi-activity-indicator")
            .debug_selector(|| "midi-activity-indicator".into())
            .w(px(14.0))
            .h(px(18.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: description.clone(),
                })
                .into()
            })
            .on_click(
                cx.listener(|view, _, window, cx| view.open_controller_input_menu(window, cx)),
            )
            .child(led)
    }

    pub(in crate::editor) fn controller_input_row(&self, cx: &mut Context<Self>) -> Div {
        let connection = if self.recording.controller_input.connected {
            "connected"
        } else if self.recording.controller_input.has_selected_ports()
            && self.recording.controller_input.target.is_some()
        {
            "pending"
        } else {
            "off"
        };
        let monitoring = if self.controller_target_uses_vst3_notes() {
            "hardware notes play the selected vst3 instrument"
        } else if self.recording.controller_input.note_only {
            "hardware notes play the selected instrument"
        } else {
            "hardware notes, pressure, pitch bend and mod wheel for the selected instrument"
        };
        let description = theme::text(format!(
            "controller input {connection} · {monitoring} · click to choose port and channel · hardware notes support piano-roll step entry"
        ));
        let active_theme = theme::ActiveTheme::get(cx);
        let hover_bg = active_theme.color(theme::PaletteRole::Hover);
        div().flex_shrink_0().children([div()
            .id("controller-input-menu")
            .debug_selector(|| "controller-input-menu".into())
            .h(px(18.0))
            .px(px(5.0))
            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(rgb(hover_bg)))
            .text_color(rgb(active_theme.color(
                if self.recording.controller_input.connected {
                    theme::PaletteRole::Primary
                } else {
                    theme::PaletteRole::Muted
                },
            )))
            .child(theme::text("midi"))
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: description.clone(),
                })
                .into()
            })
            .on_click(
                cx.listener(|view, _, window, cx| view.open_controller_input_menu(window, cx)),
            )])
    }
    pub(in crate::editor) fn controller_input_settings(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let status = if self.audio_pub.document_audio_mode
            == hex_session::DocumentAudioMode::VerifiedStreaming
        {
            "unsupported (streaming)"
        } else if self.recording.controller_input.preferences.loading {
            "loading"
        } else if self.recording.controller_input.preferences.saving {
            "saving"
        } else if self.recording.controller_input.preferences.unwritable {
            "settings unavailable"
        } else if self.recording.controller_input.mpe_config().is_err() {
            "invalid mpe zone"
        } else if self.recording.controller_input.mpe_zone.is_some()
            && self.controller_target().is_some()
            && !self.controller_target_supports_mpe_pitch()
        {
            "mpe unsupported on target"
        } else if !self.recording.controller_input.has_selected_ports()
            && (self.recording.controller_input.preferences.value.all_ports
                || !self
                    .recording
                    .controller_input
                    .preferences
                    .value
                    .selected_ports()
                    .is_empty())
        {
            if self
                .recording
                .controller_input
                .preferences
                .value
                .selected_ports()
                .iter()
                .any(|saved| {
                    self.recording
                        .controller_input
                        .ports
                        .iter()
                        .any(|port| port.id == saved.id)
                })
                || (self.recording.controller_input.preferences.value.all_ports
                    && !self.recording.controller_input.ports.is_empty())
            {
                "stopped"
            } else if self.recording.controller_input.preferences.value.all_ports {
                "no midi device connected"
            } else {
                "saved port unavailable"
            }
        } else if self.recording.controller_input.connected {
            "connected"
        } else if self.recording.controller_input.has_selected_ports()
            && self.controller_target().is_none()
        {
            "no active instrument"
        } else if self.recording.controller_input.has_selected_ports() {
            "preparing"
        } else {
            "off"
        };
        let active_theme = theme::ActiveTheme::get(cx);
        let mpe_summary = self.recording.controller_input.mpe_zone_summary();
        div()
            .id("midi-input-settings")
            .debug_selector(|| "midi-input-settings".into())
            .flex()
            .flex_col()
            .gap(px(4.0))
            .text_xs()
            .child(
                div()
                    .id("controller-input-refresh")
                    .debug_selector(|| "controller-input-refresh".into())
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(theme::text(format!("midi input · {status} · refresh ↻")))
                    .on_click(cx.listener(|view, _, _, cx| view.refresh_controller_inputs(cx))),
            )
            .children(self.recording.controller_input.port_selector.clone())
            .children(self.recording.controller_input.channel_selector.clone())
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("midi-auto-map")
                            .debug_selector(|| "midi-auto-map".into())
                            .cursor_pointer()
                            .child(theme::text(
                                if self.recording.controller_input.mapping.enabled {
                                    "auto map · on"
                                } else {
                                    "auto map · off"
                                },
                            ))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.set_auto_mapping(
                                    !view.recording.controller_input.mapping.enabled,
                                );
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("midi-knob-format")
                            .cursor_pointer()
                            .child(theme::text(
                                self.recording.controller_input.mapping.format_label(),
                            ))
                            .on_click(cx.listener(|view, _, _, cx| {
                                let input = &mut view.recording.controller_input;
                                input.mapping.cycle_format();
                                input.clear_mapping();
                                cx.notify();
                            })),
                    ),
            )
            .children(self.recording.controller_input.mpe_zone_selector.clone())
            .children(
                self.recording
                    .controller_input
                    .mpe_zone
                    .is_some()
                    .then(|| self.recording.controller_input.mpe_members_selector.clone())
                    .flatten(),
            )
            .children(
                self.recording
                    .controller_input
                    .mpe_zone
                    .is_some()
                    .then(|| {
                        self.recording
                            .controller_input
                            .mpe_member_bend_selector
                            .clone()
                    })
                    .flatten(),
            )
            .children(
                self.recording
                    .controller_input
                    .mpe_zone
                    .is_some()
                    .then(|| {
                        self.recording
                            .controller_input
                            .mpe_master_bend_selector
                            .clone()
                    })
                    .flatten(),
            )
            .children(mpe_summary.map(|summary| {
                let text = if self.controller_target().is_some()
                    && !self.controller_target_supports_mpe_pitch()
                {
                    format!("{summary} · unsupported on selected instrument")
                } else {
                    summary
                };
                div()
                    .id("controller-input-mpe-summary")
                    .debug_selector(|| "controller-input-mpe-summary".into())
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(text))
            }))
            .children(self.console_pad_rows(cx))
            .children(
                self.recording
                    .controller_input
                    .preferences
                    .error
                    .as_ref()
                    .map(|error| div().text_xs().child(theme::text(error))),
            )
    }
    pub(in crate::editor) fn prepare_controller_settings(&mut self, cx: &mut Context<Self>) {
        if self.recording.controller_input.port_selector.is_none() {
            self.install_controller_selectors(Vec::new(), cx);
        }
        self.refresh_controller_inputs(cx);
    }
    pub(in crate::editor) fn controller_input_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if self.settings.theme.open {
            return None;
        }
        let focus = self.recording.controller_input.menu_focus.as_ref()?;
        let active_theme = theme::ActiveTheme::get(cx);
        let panel = div()
            .id("controller-input-panel")
            .debug_selector(|| "controller-input-panel".into())
            .absolute()
            .bottom(px(24.0))
            .right(px(4.0))
            .w(px(300.0))
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .border_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
            .shadow_md()
            .text_xs()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .child(self.controller_input_settings(cx));
        Some(
            div()
                .modal_mouse()
                .absolute()
                .inset_0()
                .occlude()
                .track_focus(focus)
                .capture_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                    // A selector handles Escape while its own popup is open.
                    // Once closed, Escape dismisses the containing menu even
                    // while that selector retains keyboard focus.
                    let selector_open = [
                        &view.recording.controller_input.port_selector,
                        &view.recording.controller_input.channel_selector,
                        &view.recording.controller_input.mpe_zone_selector,
                        &view.recording.controller_input.mpe_members_selector,
                        &view.recording.controller_input.mpe_member_bend_selector,
                        &view.recording.controller_input.mpe_master_bend_selector,
                    ]
                    .into_iter()
                    .flatten()
                    .any(|selector| selector.read(cx).is_open());
                    if event.keystroke.key.as_str() == "escape"
                        && !event.is_held
                        && !event.keystroke.modifiers.modified()
                        && !selector_open
                    {
                        cx.stop_propagation();
                        view.close_controller_input_menu(window, cx);
                    }
                }))
                .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.keystroke.key.as_str() == "escape"
                        && !event.is_held
                        && !event.keystroke.modifiers.modified()
                    {
                        view.close_controller_input_menu(window, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_controller_input_menu(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_controller_input_menu(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_controller_input_menu(window, cx);
                    }),
                )
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .children([panel]),
        )
    }
}
