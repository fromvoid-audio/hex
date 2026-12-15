//! Transport bar secondary controls, window chrome buttons, icons, and labels.
use super::*;

pub(in crate::editor) const BROWSER_TOGGLE_GLYPH: &str = "◧";
pub(in crate::editor) const ARRANGEMENT_VIEW_GLYPH: &str = "▤";
pub(in crate::editor) const CONSOLE_VIEW_GLYPH: &str = "▥";

impl EditorView {
    pub(in crate::editor) fn browser_toggle_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        self.icon(
            BROWSER_TOGGLE_GLYPH,
            "toggle browser · cmd+alt+b",
            ToggleBrowser,
            cx,
        )
        .size(px(18.0))
        .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
        .text_color(rgb(active_theme.color(if self.browser.open {
            theme::PaletteRole::Primary
        } else {
            theme::PaletteRole::Muted
        })))
    }

    pub(super) fn workspace_view_toggle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let (glyph, next, next_name) = match self.mode {
            EditorMode::Arrangement => {
                (ARRANGEMENT_VIEW_GLYPH, EditorMode::Session, "console view")
            }
            EditorMode::Session => (CONSOLE_VIEW_GLYPH, EditorMode::Arrangement, "arrange view"),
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
            move |view, window, _| {
                view.set_mode(next);
                view.focus.focus(window);
            },
            cx,
        )
        .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
    }

    pub(super) fn project_spectrum_pane_toggle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let visible = self.device_panel.project_spectrum.visible;
        let mut style = theme::action_style(active_theme);
        style.text = active_theme.color(if visible {
            theme::PaletteRole::Primary
        } else {
            theme::PaletteRole::Muted
        });
        self.vector_control(
            TransportIcon::ProjectSpectrum,
            "project-spectrum-pane-toggle",
            if visible {
                "hide spectrum and waveform"
            } else {
                "show spectrum and waveform"
            }
            .into(),
            style,
            |view, _, cx| view.toggle_project_spectrum_pane(cx),
            cx,
        )
    }

    pub(super) fn header_diagnostics(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .flex_shrink_0()
            .child(self.midi_activity_indicator(cx))
            .children([self.transport_cpu_meter_element(cx)])
            .child(crate::build_info::editor_label(&*cx))
    }

    #[cfg(not(target_os = "windows"))]
    pub(super) fn window_controls(&self, cx: &mut Context<Self>) -> Stateful<Div> {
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
    pub(super) fn windows_caption_controls(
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

    pub(super) fn vector_icon<A: gpui::Action>(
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
                        .size(px(icon.size()))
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

    pub(super) fn vector_control(
        &self,
        icon: TransportIcon,
        selector: &'static str,
        tooltip_description: gpui::SharedString,
        style: hex_widgets::ActionStyle,
        handler: impl Fn(&mut EditorView, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let (path, icon_selector) = icon.asset();
        let hover_text = style.hover_text.unwrap_or(style.text);
        hex_widgets::action_surface(style)
            .group(selector)
            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
            .child(
                div().debug_selector(move || icon_selector.into()).child(
                    gpui::svg()
                        .path(path)
                        .size(px(icon.size()))
                        .text_color(rgb(style.text))
                        .group_hover(selector, move |style| style.text_color(rgb(hover_text))),
                ),
            )
            .id(selector)
            .debug_selector(move || selector.into())
            .w(px(header::CONTROL_SIZE))
            .h(px(header::CONTROL_SIZE))
            .tooltip(move |_, cx| {
                cx.new(|_| MiniTooltip {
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

    pub(super) fn icon(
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

    pub(super) fn control_icon(
        &self,
        label: &'static str,
        description: &'static str,
        handler: impl Fn(&mut EditorView, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let style = theme::action_style(&*cx);
        self.control_icon_description(label, description, description.into(), style, handler, cx)
    }

    pub(super) fn control_icon_description(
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

    pub(super) fn launch_quantization_control(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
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
                description: "global launch quantization · locators, scenes and console clips"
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

    pub(in crate::editor) fn open_launch_quantization_menu(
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
                    action: crate::editor::context_menu::EditorContextAction::LaunchQuantization {
                        generation: self.project_generation,
                        quantization,
                    },
                })
                .collect(),
        });
        cx.notify();
    }

    pub(super) fn automation_lock_control(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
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

    pub(super) fn automation_step_control(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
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

    pub(super) fn reenable_automation_control(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        if !self.has_overridden_device_automation() {
            return None;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let warm = active_theme.color(theme::PaletteRole::WarmAccent);
        let fg = theme::readable_text(warm, active_theme.color(theme::PaletteRole::Background));
        let style = theme::action_style(active_theme).with_state_colors(warm, fg);
        Some(
            hex_widgets::action(theme::text("↻ re-enable"), style)
                .id("re-enable all device automation")
                .debug_selector(|| "reenable-device-automation".to_owned())
                .px(px(6.0))
                .h(px(header::CONTROL_SIZE))
                .text_xs()
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .tooltip(|_, cx| {
                    cx.new(|_| MiniTooltip {
                        kind: crate::tooltips::Kind::control("re-enable automation"),
                        description:
                            "automation overridden · click to re-enable all device automation"
                                .into(),
                    })
                    .into()
                })
                .on_click(cx.listener(|view, _, _, cx| {
                    view.reenable_device_automation(None, cx);
                })),
        )
    }

    pub(super) fn snap_control(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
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

    pub(in crate::editor) fn position_millis(&self) -> u64 {
        let frame = self.cursor_position();
        let rate = self
            .state()
            .map_or(48_000_u64, |state| u64::from(state.project.sample_rate()));
        frame.saturating_mul(1_000) / rate.max(1)
    }

    pub(in crate::editor) fn format_position_millis(millis: u64) -> String {
        format!(
            "{}:{:02}.{:03}",
            millis / 60_000,
            (millis / 1_000) % 60,
            millis % 1_000
        )
    }

    pub(super) fn output_label(&self) -> String {
        self.audio_status().map_or_else(
            || "offline".into(),
            |_| self.audio_label().unwrap_or("audio ready").to_string(),
        )
    }

    pub(in crate::editor) fn output_sample_rate_label(&self) -> String {
        self.audio
            .as_ref()
            .filter(|audio| audio.status().is_some() && audio.sample_rate > 0)
            .map_or_else(
                || "offline".into(),
                |audio| format_sample_rate(audio.sample_rate),
            )
    }

    pub(super) fn audio_status_pill(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let active = self.audio_status().is_some();
        let label = self.output_sample_rate_label();
        let tooltip_description = if active {
            theme::text(format!(
                "{} · click for audio engine menu",
                self.output_label()
            ))
        } else {
            theme::text("offline · click to restart audio engine")
        };
        let mut style = theme::action_style(active_theme);
        if !active {
            style.text = active_theme.color(theme::PaletteRole::Muted);
            style.hover_text = Some(style.text);
        }
        hex_widgets::action(theme::text(&label), style)
            .id("audio output status")
            .debug_selector(|| "audio output status".into())
            .h(px(header::CONTROL_SIZE))
            .px(px(6.0))
            .text_xs()
            .tooltip(move |_, cx| {
                cx.new(|_| MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: tooltip_description.clone(),
                })
                .into()
            })
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                    view.open_audio_status_menu(event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                    view.open_audio_status_menu(event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
    }

    pub(in crate::editor) fn open_audio_status_menu(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_blocking_overlay() || self.persistence.close_prompt_open {
            return;
        }
        let focus = cx.focus_handle();
        let previous_focus = window.focused(cx);
        focus.focus(window);
        self.interaction.context_menu = Some(crate::context_menu::PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            position,
            icon_grid: None,
            selected: 0,
            focus,
            previous_focus,
            items: vec![crate::context_menu::MenuItem {
                label: "restart audio engine",
                swatch: None,
                checked: false,
                action: crate::editor::context_menu::EditorContextAction::RestartAudioEngine,
            }],
        });
        cx.notify();
    }
}

pub(in crate::editor) fn format_sample_rate(sample_rate: u32) -> String {
    if sample_rate >= 1_000 && sample_rate.is_multiple_of(1_000) {
        format!("{} khz", sample_rate / 1_000)
    } else if sample_rate >= 1_000 && sample_rate.is_multiple_of(100) {
        format!(
            "{}.{} khz",
            sample_rate / 1_000,
            (sample_rate % 1_000) / 100
        )
    } else {
        format!("{sample_rate} hz")
    }
}

#[cfg(test)]
mod glyph_tests {
    use super::{ARRANGEMENT_VIEW_GLYPH, BROWSER_TOGGLE_GLYPH, CONSOLE_VIEW_GLYPH};
    use crate::editor::device_panel::VST3_EDITOR_GLYPH;
    use crate::editor::tracks::{TRACK_GAIN_LANE_GLYPH, TRACK_RETURN_SENDS_GLYPH};
    use crate::editor::transport::GLOBAL_AUTOMATION_GLYPH;

    #[test]
    fn primary_chrome_and_track_glyphs_are_pairwise_distinct() {
        let glyphs = [
            ("browser toggle", BROWSER_TOGGLE_GLYPH),
            ("arrangement view", ARRANGEMENT_VIEW_GLYPH),
            ("console view", CONSOLE_VIEW_GLYPH),
            ("global automation", GLOBAL_AUTOMATION_GLYPH),
            ("track gain lane", TRACK_GAIN_LANE_GLYPH),
            ("track return sends", TRACK_RETURN_SENDS_GLYPH),
            ("vst3 editor", VST3_EDITOR_GLYPH),
        ];
        for (i, (name_a, glyph_a)) in glyphs.iter().enumerate() {
            for (name_b, glyph_b) in &glyphs[i + 1..] {
                assert_ne!(
                    glyph_a, glyph_b,
                    "duplicate icon glyph {glyph_a:?} shared between {name_a} and {name_b}"
                );
            }
        }
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::format_sample_rate;

    #[test]
    fn sample_rate_pill_formats_standard_and_non_standard_rates_compactly() {
        for (rate, expected) in [
            (44_100, "44.1 khz"),
            (48_000, "48 khz"),
            (88_200, "88.2 khz"),
            (96_000, "96 khz"),
            (176_400, "176.4 khz"),
            (192_000, "192 khz"),
            (22_050, "22050 hz"),
            (800, "800 hz"),
        ] {
            assert_eq!(format_sample_rate(rate), expected);
        }
    }
}
