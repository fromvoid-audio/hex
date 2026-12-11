//! Theme settings modal overlay, color swatches, and action bindings.
use super::model::{HsbChannel, RgbChannel, ThemeChannel, ThemeRole};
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

    pub(in super::super) fn render_theme_settings(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.settings.theme.open {
            return None;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let colors = self.settings.theme.draft;
        let style = crate::theme::control_style(active_theme);
        let error = self.settings.theme.error.clone();
        let writable = self.settings.theme.writable;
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
                    .text_xs()
                    .text_color(rgb(style.muted))
                    .child(theme::text("track & element colors")),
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
        let audio_output = self.audio_device_settings_row(cx);
        let audio_input = self.audio_input_settings_row(cx);
        let audio_rates = self.project_rate_settings_row(cx);
        let project_target_gain = self.project_target_gain_row(cx);
        let live_mode = self.live_mode_settings_row(cx);
        let start_playback_on_record = self.start_playback_on_record_settings_row(cx);
        let settings = self.audio_import_settings_row(cx);
        let track_defaults = self.track_defaults_row(cx);
        let default_template = self.default_template_settings_row(cx);
        let waveform_threshold = self.waveform_threshold_row(cx);
        let silence_removal = self.silence_removal_settings_row(cx);
        let controls = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(8.0))
            .children([
                audio_output,
                audio_input,
                audio_rates,
                project_target_gain,
                live_mode,
                start_playback_on_record,
                settings,
                track_defaults,
                default_template,
                waveform_threshold,
            ])
            .child(self.controller_input_settings(cx));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let controls = {
            let row = self.vst3_editor_settings_row(cx);
            controls.child(row)
        };
        let controls = controls.child(silence_removal);
        let mut card = div()
            .id("theme settings panel")
            .debug_selector(|| "theme settings panel".into())
            .track_focus(&self.settings.theme.focus)
            .key_context("hex_theme_settings")
            .w(px(560.0))
            .max_w(px(600.0))
            .max_h(gpui::relative(1.0))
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
            .child(
                div()
                    .id("settings preferences scroll")
                    .debug_selector(|| "settings preferences scroll".into())
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(controls),
            )
            .child(div().text_sm().child(theme::text("theme colors")))
            .child(rows)
            .child(element_swatches)
            .child(content);
        if let Some(error) = error {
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
        let save_label = if saving { "saving…" } else { "save" };
        card = card.child(
            div()
                .flex()
                .justify_end()
                .gap(px(4.0))
                .child(self.theme_button(
                    "reset",
                    "reset theme colors",
                    |view, _, cx| view.reset_theme_settings(cx),
                    cx,
                ))
                .child(self.theme_button(
                    "cancel",
                    "cancel theme changes",
                    |view, window, cx| view.cancel_theme_settings(window, cx),
                    cx,
                ))
                .child(
                    self.theme_button(
                        save_label,
                        "save theme settings",
                        |view, window, cx| view.save_theme_settings(window, cx),
                        cx,
                    )
                    .opacity(if writable && !saving { 1.0 } else { 0.45 }),
                ),
        );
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
