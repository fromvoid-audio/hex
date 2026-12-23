//! Tabbed settings overlay, color swatches, and action bindings.
use super::model::{HsbChannel, RgbChannel, SettingsTab, ThemeChannel, ThemeRole};
use super::{EditorView, ThemeSettingsEscape};
use crate::theme::{self, PaletteRole};
use gpui::{Context, Div, Stateful, Window, div, prelude::*, px, rgb};

impl EditorView {
    fn theme_role_swatch(
        &self,
        role: ThemeRole,
        height: f32,
        colors: hex_preferences::ThemePreferences,
        style: hex_widgets::ControlStyle,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let color = role.color(colors);
        let selected = role == self.settings.theme.selected_role;
        let id = format!("theme-role-{}", role.name());
        div()
            .id(gpui::SharedString::from(id.clone()))
            .debug_selector(move || id.clone())
            .flex_1()
            .h(px(height))
            .px(px(4.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .border_1()
            .border_color(rgb(if selected { style.accent } else { style.border }))
            .bg(rgb(color.packed()))
            .hover(|hover| hover.border_color(rgb(style.accent)))
            .text_xs()
            .text_color(rgb(theme::readable_text(color.packed(), style.text)))
            .on_click(cx.listener(move |view, _, _, cx| view.select_theme_role(role, cx)))
            .child(theme::text(role.name()))
    }

    fn appearance_settings(&mut self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let colors = self.settings.theme.draft;
        let style = crate::theme::control_style(active_theme);
        let saving = self.settings.theme.saving;
        let mut rows = div().flex().gap(px(6.0));
        for role in ThemeRole::CORE {
            rows = rows.child(self.theme_role_swatch(role, 24.0, colors, style, cx));
        }
        let mut element_row_one = div().flex().gap(px(4.0));
        for role in ThemeRole::ELEMENTS_ROW_ONE {
            element_row_one =
                element_row_one.child(self.theme_role_swatch(role, 20.0, colors, style, cx));
        }
        let mut element_row_two = div().flex().gap(px(4.0));
        for role in ThemeRole::ELEMENTS_ROW_TWO {
            element_row_two =
                element_row_two.child(self.theme_role_swatch(role, 20.0, colors, style, cx));
        }
        let element_swatches = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(style.muted))
                    .child(theme::text("track & element colors"))
                    .child(
                        self.theme_button(
                            "auto balance",
                            "auto balance palette",
                            |view, _, cx| view.balance_palette(cx),
                            cx,
                        )
                        .when(saving, |button| button.opacity(0.45)),
                    ),
            )
            .child(element_row_one)
            .child(element_row_two);
        let role = self.settings.theme.selected_role;
        let color = role.color(colors);
        let hex = format!("#{:02x}{:02x}{:02x}", color.red, color.green, color.blue);
        let mut controls = div().flex().gap(px(4.0));
        for component in RgbChannel::ALL {
            let channel = ThemeChannel::new(role, component);
            if let Some(control) = self.settings.theme.controls.get(&channel) {
                control.entity.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                    control.set_enabled(!saving, cx);
                    let _ = control.set_external_value(f64::from(channel.get(colors)), cx);
                });
                controls = controls.child(
                    div()
                        .flex_1()
                        .min_w(px(72.0))
                        .h(px(26.0))
                        .child(control.entity.clone()),
                );
            }
        }
        let mut element = div().flex().flex_col().gap(px(4.0));
        for channel in HsbChannel::ALL {
            if let Some(control) = self.settings.theme.hsb_controls.get(&channel) {
                control.entity.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                    control.set_enabled(!saving, cx);
                });
                element = element.child(div().h(px(24.0)).child(control.entity.clone()));
            }
        }
        let picker = self.settings.theme.picker.clone();
        let control = picker.map_or_else(
            || div().w(px(180.0)).h(px(132.0)),
            |entity| div().child(entity.clone()),
        );
        let content = div()
            .flex()
            .items_start()
            .gap(px(10.0))
            .child(control)
            .child(
                div()
                    .flex_1()
                    .min_w(px(300.0))
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_xs()
                            .child(theme::text(role.name()))
                            .child(theme::text(hex)),
                    )
                    .child(element)
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(style.muted))
                            .child(theme::text("rgb")),
                    )
                    .child(controls),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(div().text_sm().child(theme::text("theme colors")))
            .child(rows)
            .child(element_swatches)
            .child(content)
            .child(self.ui_scale_settings_row(cx))
            .child(self.waveform_threshold_row(cx))
    }

    fn select_settings_tab(
        &mut self,
        tab: SettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.theme.tab != tab {
            self.cancel_active_settings_numeric_controls(cx);
            self.settings.theme.tab = tab;
            cx.notify();
        }
        self.settings.theme.focus.focus(window);
    }

    pub(in super::super) fn render_theme_settings(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.settings.theme.open {
            return None;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::control_style(active_theme);
        let tab = self.settings.theme.tab;
        let mut tabs = div().flex().flex_shrink_0().gap(px(4.0));
        let pages = [
            (SettingsTab::Audio, "audio", "settings-tab-audio"),
            (SettingsTab::Playback, "playback", "settings-tab-playback"),
            (SettingsTab::Editing, "editing", "settings-tab-editing"),
            (
                SettingsTab::Midi,
                if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                    "midi & plug-ins"
                } else {
                    "midi"
                },
                "settings-tab-midi",
            ),
            (
                SettingsTab::Appearance,
                "appearance",
                "settings-tab-appearance",
            ),
        ];
        for (page, label, id) in pages {
            let mut action = theme::action_style(active_theme);
            if tab == page {
                action.background = style.accent;
                action.text = theme::readable_text(style.accent, style.text);
                action.hover_background = action.background;
                action.hover_text = Some(action.text);
            }
            tabs = tabs.child(
                hex_widgets::toggle_action(theme::text(label), action)
                    .id(id)
                    .debug_selector(move || id.into())
                    .flex_grow()
                    .h(px(26.0))
                    .text_xs()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.select_settings_tab(page, window, cx)
                    })),
            );
        }
        let page = div().flex().flex_col().flex_shrink_0().gap(px(12.0));
        let controls = match tab {
            SettingsTab::Audio => page.children([
                self.audio_device_settings_row(cx),
                self.audio_input_settings_row(cx),
                self.project_rate_settings_row(cx),
                self.project_target_gain_row(cx),
            ]),
            SettingsTab::Playback => page.children([
                self.live_mode_settings_row(cx),
                self.start_playback_on_record_settings_row(cx),
            ]),
            SettingsTab::Editing => page.children([
                self.silence_removal_settings_row(cx),
                self.audio_import_settings_row(cx),
                self.track_defaults_row(cx),
                self.projects_folder_settings_row(cx),
                self.project_bpm_settings_row(cx),
                self.startup_project_settings_row(cx),
                self.default_template_settings_row(cx),
            ]),
            SettingsTab::Midi => {
                let page = page.child(self.controller_input_settings(cx));
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                let page = page.child(self.vst3_editor_settings_row(cx));
                page
            }
            SettingsTab::Appearance => page.child(self.appearance_settings(cx)),
        };
        let state = &self.settings.theme;
        let saving = state.saving;
        let writable = state.writable;
        let editing_theme = tab == SettingsTab::Appearance || state.draft != state.before_open;
        let mut card = div()
            .id("theme settings panel")
            .debug_selector(|| "theme settings panel".into())
            .track_focus(&self.settings.theme.focus)
            .key_context("hex_theme_settings")
            .on_key_down(
                cx.listener(move |view, event: &gpui::KeyDownEvent, window, cx| {
                    if !view.settings.theme.focus.is_focused(window)
                        || event.keystroke.modifiers != gpui::Modifiers::default()
                    {
                        return;
                    }
                    let Some(index) = pages.iter().position(|page| page.0 == tab) else {
                        return;
                    };
                    let next = match event.keystroke.key.as_str() {
                        "left" => (index + pages.len() - 1) % pages.len(),
                        "right" => (index + 1) % pages.len(),
                        _ => return,
                    };
                    view.select_settings_tab(pages[next].0, window, cx);
                    cx.stop_propagation();
                }),
            )
            .w(px(620.0))
            .max_w(gpui::relative(0.92))
            .h(px(520.0))
            .max_h(gpui::relative(0.86))
            .p(px(10.0))
            .gap(px(6.0))
            .flex()
            .flex_col()
            .border_1()
            .border_color(rgb(style.border))
            .bg(rgb(style.surface))
            .font_family(theme::FONT_FAMILY)
            .text_color(rgb(style.text))
            .shadow_lg()
            .child(tabs)
            .child(
                div()
                    .id(("settings preferences scroll", tab as usize))
                    .flex_1()
                    .debug_selector(|| "settings preferences scroll".into())
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(controls),
            );
        if let Some(error) = state.error.clone() {
            card = card.child(
                div()
                    .id("theme settings status")
                    .debug_selector(|| "theme settings status".into())
                    .text_xs()
                    .text_color(rgb(theme::readable_text(
                        style.surface,
                        active_theme.color(PaletteRole::Primary),
                    )))
                    .child(theme::text(error)),
            );
        }
        let footer_hint = if editing_theme {
            "theme colors preview live · save theme to keep"
        } else {
            "changes save automatically"
        };
        let mut actions = div().flex().flex_shrink_0().items_center().gap(px(4.0));
        if tab == SettingsTab::Appearance {
            actions = actions.child(self.theme_button(
                "reset theme",
                "reset theme colors",
                |view, _, cx| view.reset_theme_settings(cx),
                cx,
            ));
        }
        actions = actions.child(self.theme_button(
            if editing_theme {
                "cancel theme"
            } else {
                "close"
            },
            "cancel theme changes",
            |view, window, cx| view.cancel_theme_settings(window, cx),
            cx,
        ));
        if editing_theme {
            actions = actions.child(
                self.theme_button(
                    if saving { "saving…" } else { "save theme" },
                    "save theme settings",
                    |view, window, cx| view.save_theme_settings(window, cx),
                    cx,
                )
                .opacity(if writable && !saving { 1.0 } else { 0.45 }),
            );
        }
        let footer = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_2()
            .pt_1()
            .border_t_1()
            .border_color(rgb(style.border))
            .child(
                div()
                    .truncate()
                    .text_size(px(10.5))
                    .text_color(rgb(active_theme.color(PaletteRole::Muted)))
                    .child(theme::text(footer_hint)),
            )
            .child(actions);
        card = card.child(footer);
        Some(
            div()
                .modal_mouse()
                .id("theme settings backdrop")
                .debug_selector(|| "theme settings backdrop".into())
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::modal_backdrop(active_theme))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(card),
        )
    }

    fn project_bpm_settings_row(&self, cx: &mut Context<Self>) -> Div {
        let enabled = self.include_project_bpm();
        let style = theme::control_style(theme::ActiveTheme::get(cx));
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .text_xs()
                    .child(theme::text("include bpm in project names"))
                    .child(
                        div()
                            .text_color(rgb(style.muted))
                            .child(theme::text(if enabled {
                                "song_138/song_138_b1.hex"
                            } else {
                                "song/song_b1.hex"
                            })),
                    ),
            )
            .child(self.theme_button(
                if enabled { "on" } else { "off" },
                "include project bpm",
                |view, _, cx| view.toggle_project_bpm(cx),
                cx,
            ))
    }

    fn projects_folder_settings_row(&self, cx: &mut Context<Self>) -> Div {
        let style = theme::control_style(theme::ActiveTheme::get(cx));
        let folder = self.projects_folder();
        let label = folder.map_or_else(
            || "current browser folder".to_owned(),
            |path| path.display().to_string(),
        );
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .text_xs()
                    .child(theme::text("projects folder"))
                    .child(
                        div()
                            .truncate()
                            .text_color(rgb(style.muted))
                            .child(theme::text(label)),
                    ),
            )
            .child(self.theme_button(
                "choose…",
                "choose projects folder",
                |view, _, cx| view.choose_projects_folder(cx),
                cx,
            ))
            .when(folder.is_some(), |row| {
                row.child(self.theme_button(
                    "clear",
                    "clear projects folder",
                    |view, _, cx| view.set_projects_folder(None, cx),
                    cx,
                ))
            })
    }

    fn startup_project_settings_row(&self, cx: &mut Context<Self>) -> Div {
        let enabled = self
            .settings
            .recent_projects
            .projects
            .open_most_recent_on_startup;
        div()
            .flex()
            .items_center()
            .justify_between()
            .text_xs()
            .child(theme::text("open most recent project on startup"))
            .child(
                self.theme_button(
                    if enabled { "on" } else { "off" },
                    "open most recent project on startup",
                    |view, _, cx| view.toggle_startup_project(cx),
                    cx,
                )
                .when(!self.startup_choice_available(), |button| {
                    button.opacity(0.45)
                }),
            )
    }

    fn default_template_settings_row(&self, cx: &mut Context<Self>) -> Div {
        let style = crate::theme::control_style(theme::ActiveTheme::get(cx));
        let exists = self.persistence.default_template_exists;
        let state_label = if exists {
            "custom template saved"
        } else {
            "blank project"
        };
        let mut reset_button = self.theme_button(
            "reset",
            "reset default template",
            |view, _, cx| {
                if view.persistence.default_template_exists {
                    view.reset_default_template(cx);
                    cx.notify();
                }
            },
            cx,
        );
        if !exists {
            reset_button = reset_button.opacity(0.45);
        }
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(div().text_xs().child(theme::text("default template")))
                    .child(
                        div()
                            .id("default template state")
                            .debug_selector(|| "default template state".into())
                            .text_xs()
                            .text_color(rgb(style.muted))
                            .child(theme::text(state_label)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(self.theme_button(
                        "save current as default",
                        "save default template",
                        |view, _, cx| {
                            view.save_as_default_template(cx);
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(reset_button),
            )
    }

    fn theme_button(
        &self,
        label: &'static str,
        id: &'static str,
        handler: impl Fn(&mut EditorView, &mut Window, &mut Context<EditorView>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        hex_widgets::action(theme::text(label), theme::action_style(active_theme))
            .id(id)
            .debug_selector(move || id.into())
            .h(px(22.0))
            .px(px(7.0))
            .border_1()
            .border_color(rgb(active_theme.color(PaletteRole::Border)))
            .text_xs()
            .on_click(cx.listener(move |view, _, window, cx| handler(view, window, cx)))
    }

    pub(in super::super) fn on_theme_settings_escape_action(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.theme_settings_escape(window, cx);
    }
}

pub(in super::super) fn overlay(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) -> Option<Stateful<Div>> {
    view.render_theme_settings(cx)
}

pub(in super::super) fn handle_escape_action(
    view: &mut EditorView,
    _action: &ThemeSettingsEscape,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    view.on_theme_settings_escape_action(window, cx);
}
