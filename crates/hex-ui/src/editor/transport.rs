use super::{EditorMode, EditorView, Stop, ToggleBrowser, TogglePlay, header};
use crate::theme;
use gpui::{Context, Div, Stateful, Window, div, prelude::*, px, rgb};

#[derive(Clone, Copy)]
enum TransportIcon {
    Play,
    Pause,
    Stop,
}

impl TransportIcon {
    fn asset(self) -> (&'static str, &'static str) {
        match self {
            Self::Play => ("icons/transport/play.svg", "transport-play-icon"),
            Self::Pause => ("icons/transport/pause.svg", "transport-pause-icon"),
            Self::Stop => ("icons/transport/stop.svg", "transport-stop-icon"),
        }
    }
}

impl EditorView {
    pub(super) fn transport(
        &mut self,
        tempo_control: &mut Option<super::tempo_input::Binding>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Relaxed));
        let loop_hint = "toggle looping · cmd+l · l/w set scope or toggle matching scope";
        let loop_enabled = self
            .pending_loop_region()
            .or_else(|| self.state().and_then(|state| state.project.loop_region()))
            .is_some_and(|region| region.enabled());
        let mut loop_style = theme::action_style(active_theme);
        loop_style.text = active_theme.color(if loop_enabled {
            theme::PaletteRole::Primary
        } else {
            theme::PaletteRole::Muted
        });
        loop_style.hover_text = Some(loop_style.text);
        let automation_active =
            self.tracks.automation_view.enabled && self.mode == EditorMode::Arrangement;
        let automation_hint = "automation view · a · all arrangement tracks · track gain";
        let mut automation_style = theme::action_style(active_theme);
        automation_style.text = active_theme.color(theme::PaletteRole::Muted);
        if automation_active {
            let style = theme::control_style(active_theme);
            automation_style.background = style.accent;
            automation_style.text = style.accent_text;
            automation_style.hover_background = style.accent;
            automation_style.hover_text = Some(style.accent_text);
        }
        let output_label = self.output_label();
        let keyboard_description = format!(
            "computer midi keyboard · m · base midi {} · velocity {} · z/x octave · c/v velocity",
            self.recording.computer_keyboard.base_pitch, self.recording.computer_keyboard.velocity
        );
        let field = self.project_tempo_input(tempo_control, cx);
        let tempo_editing = self.tempo_binding_editing(tempo_control.as_ref(), cx);
        let narrow = f32::from(window.viewport_size().width) < header::WIDE_TOOLBAR_MIN_WIDTH;

        // Left zone: tempo, metronome, quantization, tuning, and input/recording setup.
        let left_zone = div()
            .id("transport-left-zone")
            .debug_selector(|| "transport-left-zone".into())
            .when(cfg!(target_os = "windows"), |zone| zone.occlude())
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0()
            .child(field)
            .child(
                self.control_icon_description(
                    "m",
                    "toggle metronome",
                    "toggle metronome · §".into(),
                    theme::action_style(active_theme),
                    |view, _, _| view.toggle_metronome(),
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .opacity(if self.metronome_pending() { 0.45 } else { 1.0 })
                .text_color(rgb(active_theme.color(if self.metronome_enabled() {
                    theme::PaletteRole::Primary
                } else {
                    theme::PaletteRole::Muted
                }))),
            )
            .children([self.launch_quantization_control(cx)])
            .children([self.input_quantization_control(cx)])
            .child(self.control_icon(
                "♯",
                "project tuning · cmd+alt+t",
                |view, window, cx| view.open_tuning(window, cx),
                cx,
            ))
            .child(
                self.control_icon_description(
                    "in",
                    "audio input",
                    format!(
                        "audio input · {}",
                        hex_session::service::text::verbatim(self.recording.audio.input_label())
                    )
                    .into(),
                    theme::action_style(active_theme),
                    |view, window, cx| view.open_audio_input_menu(window, cx),
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .debug_selector(|| "audio-input-picker".into()),
            )
            .child(
                self.control_icon(
                    "mon",
                    if self.recording.audio.software_monitor {
                        "software monitor for armed input · click for hardware"
                    } else {
                        "hardware monitoring · click for software"
                    },
                    |view, _, cx| {
                        view.toggle_software_monitor();
                        cx.notify();
                    },
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .debug_selector(|| "audio-monitor-toggle".into())
                .text_color(rgb(active_theme.color(
                    if self.recording.audio.software_monitor {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Muted
                    },
                ))),
            )
            .child(super::gain_recording::retained_controls(self, cx));

        // Center zone: play/pause, stop, record, position readout, loop toggle, section autoplay.
        let center_zone = div()
            .id("transport-center-zone")
            .debug_selector(|| "transport-center-zone".into())
            .when(cfg!(target_os = "windows"), |zone| zone.occlude())
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0()
            .child(
                self.vector_icon(
                    if playing {
                        TransportIcon::Pause
                    } else {
                        TransportIcon::Play
                    },
                    "play or pause · space · right-click for playback options",
                    |_| TogglePlay,
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                        view.open_playback_options_menu(event.position, window, cx);
                        cx.stop_propagation();
                    }),
                ),
            )
            .child(
                self.vector_icon(
                    TransportIcon::Stop,
                    "stop · escape",
                    |event| Stop {
                        return_to_beginning: event.click_count() >= 2,
                    },
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS)),
            )
            .child(
                self.control_icon_description(
                    "●",
                    "record-toggle",
                    self.normal_record_label().into(),
                    theme::action_style(active_theme),
                    |view, _, cx| {
                        view.toggle_normal_record();
                        cx.notify();
                    },
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .text_color(rgb(active_theme.color(
                    if self.normal_record_active() {
                        theme::PaletteRole::Recording
                    } else {
                        theme::PaletteRole::Muted
                    },
                ))),
            )
            .child(
                self.control_icon_description(
                    "●a",
                    "automation-record-toggle",
                    self.automation_record_label().into(),
                    theme::action_style(active_theme),
                    |view, _, cx| {
                        view.toggle_automation_record();
                        cx.notify();
                    },
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .text_color(rgb(active_theme.color(
                    if self.automation_record_enabled() {
                        theme::PaletteRole::Recording
                    } else {
                        theme::PaletteRole::Muted
                    },
                ))),
            )
            .child(
                self.control_icon_description(
                    "+",
                    "midi-overdub-toggle",
                    self.midi_overdub_label().into(),
                    theme::action_style(active_theme),
                    |view, _, cx| {
                        view.toggle_midi_overdub();
                        cx.notify();
                    },
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .text_color(rgb(active_theme.color(
                    if self.midi_overdub_enabled() {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Muted
                    },
                ))),
            )
            .child(
                self.control_icon_description(
                    "[]",
                    "capture-midi-toggle",
                    self.capture_midi_label().into(),
                    theme::action_style(active_theme),
                    |view, _, cx| {
                        view.capture_midi(cx);
                        cx.notify();
                    },
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .text_color(rgb(active_theme.color(
                    if self.has_capturable_midi() {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Muted
                    },
                ))),
            )
            .child(
                self.control_icon_description(
                    "[a]",
                    "capture-automation-toggle",
                    self.capture_automation_label().into(),
                    theme::action_style(active_theme),
                    |view, _, cx| {
                        view.capture_automation(cx);
                        cx.notify();
                    },
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .text_color(rgb(active_theme.color(
                    if self.has_capturable_automation() {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Muted
                    },
                ))),
            )
            .children(self.midi_editor.recorder.blocks_edits().then(|| {
                self.control_icon(
                    "×",
                    "discard retained midi take",
                    |view, _, cx| {
                        view.discard_midi_take();
                        cx.notify();
                    },
                    cx,
                )
            }))
            .children([self.transport_position_element(cx)])
            .child(
                self.control_icon_description(
                    "↻",
                    loop_hint,
                    loop_hint.into(),
                    loop_style,
                    |view, _, _| view.toggle_loop(),
                    cx,
                )
                .debug_selector(|| "transport-loop-toggle".into())
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS)),
            )
            .child(
                self.control_icon(
                    "▶↻",
                    "section autoplay and loop · click a section to launch",
                    |view, _, _| view.toggle_section_autoplay(),
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .debug_selector(|| "section-autoplay-toggle".into())
                .text_color(rgb(active_theme.color(
                    if self.timeline_nav.section_autoplay {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Muted
                    },
                ))),
            );

        // Right zone: keyboard, automation, snap/filter, audio status/diagnostics, view toggle.
        let right_tools = div()
            .id("transport-right-tools")
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0()
            .child(
                self.control_icon_description(
                    "⌨",
                    "computer midi keyboard",
                    keyboard_description.into(),
                    theme::action_style(active_theme),
                    |view, window, cx| view.toggle_computer_keyboard(window, cx),
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .text_color(rgb(active_theme.color(
                    if self.recording.computer_keyboard.enabled {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Muted
                    },
                ))),
            )
            .child(
                self.control_icon_description(
                    "a",
                    automation_hint,
                    automation_hint.into(),
                    automation_style,
                    |view, _, cx| {
                        view.toggle_automation_view(cx);
                    },
                    cx,
                )
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .debug_selector(|| "automation-view-toggle".into()),
            )
            .child(self.automation_lock_control(cx))
            .child(self.automation_step_control(cx))
            .children(self.has_overridden_device_automation().then(|| {
                self.control_icon(
                    "↻",
                    "re-enable all device automation",
                    |view, _, cx| {
                        view.reenable_device_automation(None, cx);
                    },
                    cx,
                )
                .debug_selector(|| "reenable-device-automation".into())
            }))
            .children([self.snap_control(cx)])
            .children([self.section_focus_toggle(tempo_editing, cx)])
            .children([self.track_marks_toggle(cx)])
            .children([self.track_tag_filter_control(cx)])
            .children([self.zoom_fit_button(super::zoom_fit::Target::Arrange, false, cx)])
            .children([self.zoom_fit_button(super::zoom_fit::Target::Arrange, true, cx)]);

        let mut audio_status = div()
            .id("transport-audio-status")
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .gap(px(2.0))
            .min_w_0()
            .child(self.control_icon(
                "⟳",
                "restart default audio output · stays stopped",
                |view, _, _| view.recover_audio(),
                cx,
            ))
            .child(
                div()
                    .id("audio output status")
                    .debug_selector(|| "audio output status".into())
                    // Keep enough width for 'offline' while bounding long device names.
                    .w(px(150.0))
                    .max_w(px(150.0))
                    .min_w(px(56.0))
                    // Keep a definite wrap width during GPUI's second layout
                    // pass so ellipsis is shaped for the allocated flex width.
                    .line_clamp(1)
                    .text_ellipsis()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .tooltip({
                        let description = theme::text(&output_label);
                        move |_, cx| {
                            cx.new(|_| MiniTooltip {
                                kind: crate::tooltips::Kind::Identification,
                                description: description.clone(),
                            })
                            .into()
                        }
                    })
                    .child(theme::text(&output_label)),
            );
        if self.state().is_none() && self.service.startup_failure().is_none() {
            audio_status = audio_status.child(
                div()
                    .debug_selector(|| "project loading".into())
                    .px_2()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text("loading")),
            );
        }
        audio_status = audio_status
            .child(self.header_diagnostics(cx))
            .child(self.workspace_view_toggle(cx));

        let row = header::toolbar_row(active_theme)
            .relative()
            .children(crate::window_chrome::windows_drag_region(
                window,
                header::TOOLBAR_HEIGHT,
                Some(&self.audio_pub.playback_subviews.window_controls),
            ))
            .h(px(header::toolbar_height(f32::from(
                window.viewport_size().width,
            ))));
        #[cfg(target_os = "windows")]
        let controls = self.windows_caption_controls(window, cx);
        #[cfg(not(target_os = "windows"))]
        let controls = Some(self.window_controls(cx));
        if narrow {
            let top_row = div()
                .id("transport-top-row")
                .w_full()
                .h(px(header::TOOLBAR_HEIGHT))
                .when(cfg!(target_os = "windows"), |row| {
                    row.pr(px(crate::window_chrome::WINDOWS_CAPTION_WIDTH))
                })
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .children([left_zone, center_zone]);
            let bottom_row = div()
                .id("transport-right-zone")
                .debug_selector(|| "transport-right-zone".into())
                .w_full()
                .h(px(header::TOOLBAR_HEIGHT))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .children([right_tools, audio_status]);
            row.flex_col()
                .items_start()
                .children([top_row, bottom_row])
                .children(controls)
        } else {
            let right_zone = div()
                .id("transport-right-zone")
                .debug_selector(|| "transport-right-zone".into())
                .when(cfg!(target_os = "windows"), |zone| zone.occlude())
                .flex()
                .items_center()
                .justify_end()
                .gap(px(4.0))
                .min_w_0()
                .children([right_tools, audio_status]);
            row.when(cfg!(target_os = "windows"), |row| {
                row.pr(px(theme::TITLEBAR_TRAILING_INSET))
            })
            .justify_between()
            .gap(px(6.0))
            .children([left_zone, center_zone, right_zone])
            .children(controls)
        }
    }

    pub(super) fn browser_toggle_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        self.icon("▤", "toggle browser · cmd+alt+b", ToggleBrowser, cx)
            .size(px(18.0))
            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
            .text_color(rgb(active_theme.color(if self.browser.open {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::Muted
            })))
    }

    fn workspace_view_toggle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let (glyph, next, next_name) = match self.mode {
            EditorMode::Arrangement => ("▤", EditorMode::Session, "console view"),
            EditorMode::Session => ("▦", EditorMode::Arrangement, "arrange view"),
        };
        let style = theme::action_style(&*cx);
        self.control_icon_description(
            glyph,
            "workspace-view-toggle",
            theme::text(format!(
                "{} · switch to {next_name} · tab",
                self.workspace_view_name()
            )),
            style,
            move |view, _, _| view.set_mode(next),
            cx,
        )
        .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
    }

    fn header_diagnostics(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0()
            .child(self.midi_activity_indicator(cx))
            .children([self.transport_cpu_meter_element(cx)])
            .child(crate::build_info::editor_label(&*cx))
    }

    #[cfg(not(target_os = "windows"))]
    fn window_controls(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        header::window_controls(active_theme, |control| match control {
            header::TitlebarControl::Close => Box::new(cx.listener(|view, _, window, cx| {
                if view.request_window_close(window, cx) {
                    window.remove_window();
                }
            })),
            header::TitlebarControl::Minimize => {
                Box::new(cx.listener(|_, _, window, _| window.minimize_window()))
            }
            header::TitlebarControl::Fullscreen => {
                Box::new(cx.listener(|_, event: &gpui::ClickEvent, window, _| {
                    if event.modifiers().alt {
                        window.zoom_window();
                    } else {
                        window.toggle_fullscreen();
                    }
                }))
            }
        })
    }

    #[cfg(target_os = "windows")]
    fn windows_caption_controls(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        crate::window_chrome::windows_caption_controls(
            &*cx,
            window,
            header::TOOLBAR_HEIGHT,
            Some(&self.audio_pub.playback_subviews.window_controls),
            Some(Box::new(cx.listener(|view, _, window, cx| {
                if view.request_window_close(window, cx) {
                    window.remove_window();
                }
            }))),
        )
    }

    fn vector_icon<A: gpui::Action>(
        &self,
        icon: TransportIcon,
        description: &'static str,
        action: impl Fn(&gpui::ClickEvent) -> A + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let (path, selector) = icon.asset();
        let style = theme::action_style(&*cx);
        let hover_text = style.hover_text.unwrap_or(style.text);
        hex_widgets::action_surface(style)
            .group(description)
            .rounded_full()
            .child(
                div().debug_selector(move || selector.into()).child(
                    gpui::svg()
                        .path(path)
                        .size(px(14.0))
                        .text_color(rgb(style.text))
                        .group_hover(description, move |style| style.text_color(rgb(hover_text))),
                ),
            )
            .id(description)
            .debug_selector(move || description.into())
            .w(px(header::CONTROL_SIZE))
            .h(px(header::CONTROL_SIZE))
            .text_xs()
            .tooltip(move |_, cx| {
                cx.new(|_| MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: description.into(),
                })
                .into()
            })
            .on_click(cx.listener(move |_, event, window, cx| {
                window.dispatch_action(Box::new(action(event)), cx);
                cx.notify();
            }))
    }

    fn icon(
        &self,
        label: &'static str,
        description: &'static str,
        action: impl gpui::Action,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        self.control_icon(
            label,
            description,
            move |_, window, cx| {
                window.dispatch_action(action.boxed_clone(), cx);
            },
            cx,
        )
    }

    fn control_icon(
        &self,
        label: &'static str,
        description: &'static str,
        handler: impl Fn(&mut EditorView, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let style = theme::action_style(&*cx);
        self.control_icon_description(label, description, description.into(), style, handler, cx)
    }

    fn control_icon_description(
        &self,
        label: &'static str,
        description: &'static str,
        tooltip_description: gpui::SharedString,
        style: hex_widgets::ActionStyle,
        handler: impl Fn(&mut EditorView, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        hex_widgets::action(theme::text(label), style)
            .id(description)
            .debug_selector(move || description.into())
            .w(px(header::CONTROL_SIZE))
            .h(px(header::CONTROL_SIZE))
            .text_xs()
            .tooltip(move |_, cx| {
                cx.new(|_| MiniTooltip {
                    // Dynamic keyboard values and recorder refusal/status text are functional.
                    kind: crate::tooltips::Kind::Identification,
                    description: tooltip_description.clone(),
                })
                .into()
            })
            .on_click(cx.listener(move |view, _, window, cx| {
                handler(view, window, cx);
                cx.notify();
            }))
    }

    fn launch_quantization_control(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        hex_widgets::action(
            theme::text(format!("{} ▾", self.session_grid.quantization.label())),
            theme::action_style(&*cx),
        )
        .id("global-launch-quantization")
        .debug_selector(|| "global-launch-quantization".into())
        .w(px(66.0))
        .h(px(header::CONTROL_SIZE))
        .text_xs()
        .tooltip(|_, cx| {
            cx.new(|_| MiniTooltip {
                kind: crate::tooltips::Kind::control("global launch quantization"),
                description: "global launch quantization · locators, sections and console clips"
                    .into(),
            })
            .into()
        })
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                view.open_launch_quantization_menu(event.position, window, cx);
                cx.stop_propagation();
            }),
        )
    }

    pub(super) fn open_launch_quantization_menu(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        let previous_focus = window.focused(cx);
        focus.focus(window);
        self.interaction.context_menu = Some(crate::context_menu::PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            position,
            icon_grid: None,
            selected: hex_engine::LaunchQuantization::GLOBAL_CHOICES
                .iter()
                .position(|choice| *choice == self.session_grid.quantization)
                .unwrap_or(0),
            focus,
            previous_focus,
            items: hex_engine::LaunchQuantization::GLOBAL_CHOICES
                .into_iter()
                .map(|quantization| crate::context_menu::MenuItem {
                    label: quantization.label(),
                    swatch: None,
                    checked: self.session_grid.quantization == quantization,
                    action: super::context_menu::EditorContextAction::LaunchQuantization {
                        generation: self.project_generation,
                        quantization,
                    },
                })
                .collect(),
        });
        cx.notify();
    }

    fn automation_lock_control(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let locked = self.tracks.automation_view.locked;
        let mut style = theme::action_style(active_theme);
        style.text = active_theme.color(theme::PaletteRole::Muted);
        if locked {
            let accent = theme::control_style(active_theme);
            style.background = accent.accent;
            style.text = accent.accent_text;
            style.hover_background = accent.accent;
            style.hover_text = Some(accent.accent_text);
        }
        let tooltip_description: gpui::SharedString = if locked {
            "automation locked · click to let automation follow clip and time edits".into()
        } else {
            "lock automation · keep automation fixed during clip and time edits".into()
        };
        hex_widgets::action(theme::text("lock"), style)
            .id("automation lock toggle")
            .debug_selector(|| "automation-lock-toggle".to_owned())
            .px(px(6.0))
            .h(px(header::CONTROL_SIZE))
            .text_xs()
            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
            .tooltip(move |_, cx| {
                cx.new(|_| MiniTooltip {
                    kind: crate::tooltips::Kind::control("lock automation"),
                    description: tooltip_description.clone(),
                })
                .into()
            })
            .on_click(cx.listener(|view, _, _, cx| {
                view.toggle_automation_lock(cx);
            }))
    }

    fn automation_step_control(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let step_mode = self.tracks.automation_view.step_mode;
        let mut style = theme::action_style(active_theme);
        style.text = active_theme.color(theme::PaletteRole::Muted);
        if step_mode {
            let accent = theme::control_style(active_theme);
            style.background = accent.accent;
            style.text = accent.accent_text;
            style.hover_background = accent.accent;
            style.hover_text = Some(accent.accent_text);
        }
        let tooltip_description: gpui::SharedString = if step_mode {
            "step automation · drawing 90° step corners · click for smooth curves".into()
        } else {
            "step automation · click to draw 90° step corners instead of smooth curves".into()
        };
        hex_widgets::action(theme::text("step"), style)
            .id("automation step toggle")
            .debug_selector(|| "automation-step-toggle".to_owned())
            .px(px(6.0))
            .h(px(header::CONTROL_SIZE))
            .text_xs()
            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
            .tooltip(move |_, cx| {
                cx.new(|_| MiniTooltip {
                    kind: crate::tooltips::Kind::control("step automation"),
                    description: tooltip_description.clone(),
                })
                .into()
            })
            .on_click(cx.listener(|view, _, _, cx| {
                view.toggle_automation_step_mode(cx);
            }))
    }

    fn snap_control(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        hex_widgets::toggle_action(
            theme::text(self.timeline_nav.snap_grid.label()),
            theme::action_style(&*cx),
        )
        .id("clip move snap grid")
        .debug_selector(|| "arranger-snap-toggle".to_owned())
        .w(px(68.0))
        .h(px(header::CONTROL_SIZE))
        .text_xs()
        .tooltip(|_, cx| {
            cx.new(|_| MiniTooltip {
                kind: crate::tooltips::Kind::control("arranger snap"),
                description: "arranger snap · click to toggle adaptive snapping".into(),
            })
            .into()
        })
        .on_click(cx.listener(|view, _, _, cx| {
            view.toggle_snap_grid();
            cx.notify();
        }))
    }

    pub(super) fn position_label(&self) -> String {
        let frame = self.cursor_position();
        let rate = self
            .state()
            .map_or(48_000_u64, |state| u64::from(state.project.sample_rate()));
        let millis = frame.saturating_mul(1_000) / rate.max(1);
        format!(
            "{}:{:02}.{:03}",
            millis / 60_000,
            (millis / 1_000) % 60,
            millis % 1_000
        )
    }

    fn output_label(&self) -> String {
        self.audio_status().map_or_else(
            || "offline".into(),
            |_| self.audio_label().unwrap_or("audio ready").to_string(),
        )
    }
}

pub(super) struct MiniTooltip {
    pub(super) kind: crate::tooltips::Kind,
    pub(super) description: gpui::SharedString,
}

impl Render for MiniTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::tooltips::view(&self.kind, &self.description, cx)
    }
}
