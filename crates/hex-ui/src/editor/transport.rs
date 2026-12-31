mod controls;
use super::{EditorMode, EditorView, Stop, ToggleBrowser, TogglePlay, header};
use crate::theme;
pub(in crate::editor) use controls::BROWSER_TOGGLE_GLYPH;
use gpui::{Context, Div, Stateful, Window, div, prelude::*, px, rgb};

const GLOBAL_AUTOMATION_GLYPH: &str = "a";

#[derive(Clone, Copy)]
pub(super) enum TransportIcon {
    Play,
    Pause,
    Stop,
    Record,
    RecordMidi,
    RecordAutomation,
    MidiOverdub,
    CaptureMidi,
    CaptureAutomation,
    Loop,
    SectionAutoplay,
    ProjectSpectrum,
}

impl TransportIcon {
    fn asset(self) -> (&'static str, &'static str) {
        match self {
            Self::Play => ("icons/transport/play.svg", "transport-play-icon"),
            Self::Pause => ("icons/transport/pause.svg", "transport-pause-icon"),
            Self::Stop => ("icons/transport/stop.svg", "transport-stop-icon"),
            Self::Record => ("icons/transport/record.svg", "transport-record-icon"),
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
            Self::Loop => ("icons/transport/loop.svg", "transport-loop-icon"),
            Self::SectionAutoplay => (
                "icons/transport/section-autoplay.svg",
                "transport-section-autoplay-icon",
            ),
            Self::ProjectSpectrum => (
                "icons/browser-place/waveform.svg",
                "project-spectrum-pane-icon",
            ),
        }
    }

    fn size(self) -> f32 {
        match self {
            Self::Play
            | Self::Pause
            | Self::Stop
            | Self::Record
            | Self::Loop
            | Self::SectionAutoplay
            | Self::ProjectSpectrum => 14.0,
            Self::RecordMidi
            | Self::RecordAutomation
            | Self::MidiOverdub
            | Self::CaptureMidi
            | Self::CaptureAutomation => 13.0,
        }
    }
}

impl EditorView {
    fn pre_roll_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let control = theme::control_style(&*cx);
        let mut style = theme::action_style(&*cx);
        let remaining = self.count_remaining();
        if self.pre_roll_enabled() {
            style = style.with_state_colors(control.accent, control.accent_text);
        }
        self.control_icon_description(
            if remaining.is_none() { "1b" } else { "" },
            "pre-roll-toggle",
            "pre-roll · count one bar before recording".into(),
            style,
            |view, _, _| view.toggle_pre_roll(),
            cx,
        )
        .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
        .when_some(remaining, |button, beats| {
            button.child(
                div()
                    .debug_selector(move || format!("pre-roll-{beats}"))
                    .child(theme::text(beats.to_string())),
            )
        })
    }

    fn automation_toggle_style(
        &self,
        active_theme: theme::ActiveTheme,
    ) -> (&'static str, hex_widgets::ActionStyle) {
        let mut style = theme::action_style(active_theme);
        if self.tracks.automation_view.enabled && self.mode == EditorMode::Arrangement {
            let control = theme::control_style(active_theme);
            (
                "hide automation · a",
                style.with_state_colors(control.accent, control.accent_text),
            )
        } else {
            style.text = active_theme.color(theme::PaletteRole::Muted);
            ("show automation · a", style)
        }
    }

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
        let loop_hint = shortcut!("toggle looping · ", cmd, "+l · w loops selection");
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
        let (automation_hint, automation_style) = self.automation_toggle_style(active_theme);
        let keyboard_description = format!(
            "computer midi keyboard · m · base midi {} · velocity {} · z/x octave · c/v velocity",
            self.recording.computer_keyboard.base_pitch, self.recording.computer_keyboard.velocity
        );
        let field = self.project_tempo_input(tempo_control, cx);
        let tempo_editing = self.tempo_binding_editing(tempo_control.as_ref(), cx);
        let narrow = f32::from(window.viewport_size().width) < header::WIDE_TOOLBAR_MIN_WIDTH;

        let control_palette = theme::control_style(active_theme);
        let tuning_hint = shortcut!("project tuning · ", cmd, "+alt+t");
        let mut tuning_style = theme::action_style(active_theme);
        if self
            .state()
            .is_some_and(|state| state.project.tuning().enabled())
        {
            tuning_style =
                tuning_style.with_state_colors(control_palette.accent, control_palette.accent_text);
        }

        // Left zone: tempo, metronome, quantization, tuning, and input/recording setup.
        let left_zone = div()
            .id("transport-left-zone")
            .debug_selector(|| "transport-left-zone".into())
            .when(
                cfg!(any(target_os = "macos", target_os = "windows")),
                |zone| zone.occlude(),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0()
            .child(field)
            .child(self.transport_metronome_element(cx))
            .child(self.pre_roll_button(cx))
            .children([self.launch_quantization_control(cx)])
            .children([self.input_quantization_control(cx)])
            .child(self.control_icon_description(
                "♯",
                tuning_hint,
                tuning_hint.into(),
                tuning_style,
                |view, window, cx| view.open_tuning(window, cx),
                cx,
            ))
            .child(super::gain_recording::retained_controls(self, cx));

        // Center zone: grouped playback transport, record/capture flags, and position/loop controls.
        let recording_bg = active_theme.color(theme::PaletteRole::Recording);
        let recording_fg = active_theme.color(theme::PaletteRole::Background);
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

        let mut record_style = theme::action_style(active_theme);
        record_style.text = active_theme.color(if self.normal_record_active() {
            theme::PaletteRole::Recording
        } else {
            theme::PaletteRole::Muted
        });
        record_style.hover_text = Some(record_style.text);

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
            .child(self.vector_control(
                TransportIcon::Record,
                "record-toggle",
                self.normal_record_label().into(),
                record_style,
                |view, _, _| view.toggle_normal_record(),
                cx,
            ));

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
            .child(self.transport_automation_mode_control(cx))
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

        let mut section_autoplay_style = theme::action_style(active_theme);
        section_autoplay_style.text = active_theme.color(if self.timeline_nav.section_autoplay {
            theme::PaletteRole::Primary
        } else {
            theme::PaletteRole::Muted
        });
        section_autoplay_style.hover_text = Some(section_autoplay_style.text);

        let position_group = div()
            .id("transport-position-group")
            .debug_selector(|| "transport-position-group".into())
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0()
            .children([self.transport_position_element(cx)])
            .child(self.vector_control(
                TransportIcon::Loop,
                "transport-loop-toggle",
                loop_hint.into(),
                loop_style,
                |view, _, _| view.toggle_loop(),
                cx,
            ))
            .child(self.vector_control(
                TransportIcon::SectionAutoplay,
                "section-autoplay-toggle",
                "scene autoplay and loop · click a scene to launch".into(),
                section_autoplay_style,
                |view, _, _| view.toggle_section_autoplay(),
                cx,
            ));

        let center_zone = div()
            .id("transport-center-zone")
            .debug_selector(|| "transport-center-zone".into())
            .when(
                cfg!(any(target_os = "macos", target_os = "windows")),
                |zone| zone.occlude(),
            )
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
                    GLOBAL_AUTOMATION_GLYPH,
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
            .children(self.reenable_automation_control(cx))
            .children([self.snap_control(cx)])
            .children([self.section_focus_toggle(tempo_editing, cx)])
            .children([self.track_marks_toggle(cx)])
            .children([self.track_tag_filter_control(cx)])
            .children([self.zoom_fit_button(super::zoom_fit::Target::Arrange, false, cx)])
            .children([self.zoom_fit_button(super::zoom_fit::Target::Arrange, true, cx)])
            .children(self.transport_reference_ab_button(cx));

        let mut audio_status = div()
            .id("transport-audio-status")
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .gap(px(2.0))
            .min_w_0()
            .child(self.audio_status_pill(cx));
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
            .child(self.project_spectrum_pane_toggle(cx))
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
        #[cfg(target_os = "macos")]
        let row = row.child(header::drag_backdrop(cx));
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
                .when(
                    cfg!(any(target_os = "macos", target_os = "windows")),
                    |zone| zone.occlude(),
                )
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

#[cfg(all(test, feature = "ui-test-support"))]
mod pre_roll_tests;
