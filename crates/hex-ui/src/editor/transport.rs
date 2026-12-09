mod controls;
use super::{EditorMode, EditorView, Stop, ToggleBrowser, TogglePlay, header};
use crate::theme;
use gpui::{Context, Div, Stateful, Window, div, prelude::*, px, rgb};

#[derive(Clone, Copy)]
pub(super) enum TransportIcon {
    Play,
    Pause,
    Stop,
    RecordMidi,
    RecordAutomation,
    MidiOverdub,
    CaptureMidi,
    CaptureAutomation,
}

impl TransportIcon {
    fn asset(self) -> (&'static str, &'static str) {
        match self {
            Self::Play => ("icons/transport/play.svg", "transport-play-icon"),
            Self::Pause => ("icons/transport/pause.svg", "transport-pause-icon"),
            Self::Stop => ("icons/transport/stop.svg", "transport-stop-icon"),
            Self::RecordMidi => (
                "icons/transport/record-midi.svg",
                "transport-record-midi-icon",
            ),
            Self::RecordAutomation => (
                "icons/transport/record-automation.svg",
                "transport-record-automation-icon",
            ),
            Self::MidiOverdub => (
                "icons/transport/midi-overdub.svg",
                "transport-midi-overdub-icon",
            ),
            Self::CaptureMidi => (
                "icons/transport/capture-midi.svg",
                "transport-capture-midi-icon",
            ),
            Self::CaptureAutomation => (
                "icons/transport/capture-automation.svg",
                "transport-capture-automation-icon",
            ),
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
        let loop_hint = "toggle looping · cmd+l/cmd+w · l/w set scope or toggle matching scope";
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
            .child(self.transport_metronome_element(cx))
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

        // Center zone: grouped playback transport, record/capture flags, and position/loop controls.
        let control_palette = theme::control_style(active_theme);
        let recording_bg = active_theme.color(theme::PaletteRole::Recording);
        let recording_fg = active_theme.color(theme::PaletteRole::Background);
        let flag_border = control_palette.border;
        let flag_style = |active: bool, active_bg: u32, active_fg: u32| {
            let mut style = theme::action_style(active_theme);
            if active {
                style.with_state_colors(active_bg, active_fg)
            } else {
                style.text = active_theme.color(theme::PaletteRole::Muted);
                style
            }
        };
        let capture_style = |available: bool| {
            let mut style = theme::action_style(active_theme);
            style.text = active_theme.color(if available {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::Muted
            });
            style.hover_text = Some(style.text);
            style
        };

        let playback_group = div()
            .id("transport-playback-group")
            .debug_selector(|| "transport-playback-group".into())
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
            );

        let flag_button = |icon: TransportIcon,
                           selector: &'static str,
                           tooltip: &'static str,
                           active: bool,
                           active_bg: u32,
                           active_fg: u32,
                           handler: fn(&mut EditorView),
                           cx: &mut Context<Self>| {
            self.vector_control(
                icon,
                selector,
                tooltip.into(),
                flag_style(active, active_bg, active_fg),
                move |view, _, _| handler(view),
                cx,
            )
            .border_1()
            .border_color(rgb(if active { active_bg } else { flag_border }))
        };

        let record_flags_group = div()
            .id("transport-record-flags-group")
            .debug_selector(|| "transport-record-flags-group".into())
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0()
            .child(flag_button(
                TransportIcon::RecordMidi,
                "midi-record-toggle",
                self.midi_record_label(),
                self.midi_record_enabled(),
                recording_bg,
                recording_fg,
                Self::toggle_midi_record,
                cx,
            ))
            .child(flag_button(
                TransportIcon::RecordAutomation,
                "automation-record-toggle",
                self.automation_record_label(),
                self.automation_record_enabled(),
                recording_bg,
                recording_fg,
                Self::toggle_automation_record,
                cx,
            ))
            .child(flag_button(
                TransportIcon::MidiOverdub,
                "midi-overdub-toggle",
                self.midi_overdub_label(),
                self.midi_overdub_enabled(),
                control_palette.accent,
                control_palette.accent_text,
                Self::toggle_midi_overdub,
                cx,
            ))
            .child(
                self.vector_control(
                    TransportIcon::CaptureMidi,
                    "capture-midi-toggle",
                    self.capture_midi_label().into(),
                    capture_style(self.has_capturable_midi()),
                    |view, _, cx| view.capture_midi(cx),
                    cx,
                )
                .ml(px(2.0)),
            )
            .child(self.vector_control(
                TransportIcon::CaptureAutomation,
                "capture-automation-toggle",
                self.capture_automation_label().into(),
                capture_style(self.has_capturable_automation()),
                |view, _, cx| view.capture_automation(cx),
                cx,
            ))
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
            }));

        let position_group = div()
            .id("transport-position-group")
            .debug_selector(|| "transport-position-group".into())
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0()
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

        let center_zone = div()
            .id("transport-center-zone")
            .debug_selector(|| "transport-center-zone".into())
            .when(cfg!(target_os = "windows"), |zone| zone.occlude())
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .gap(px(10.0))
            .flex_shrink_0()
            .children([playback_group, record_flags_group, position_group]);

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
