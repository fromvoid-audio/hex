//! Application UI scale preference state, background persistence, and Appearance settings row.
use super::EditorView;
use crate::theme::{self, PaletteRole};
use gpui::{Context, Div, div, prelude::*, px, rgb};
use hex_preferences::{SUPPORTED_UI_SCALES, UiScalePreferences};
use std::path::PathBuf;

pub(in crate::editor) struct State {
    path: Option<PathBuf>,
    saved: UiScalePreferences,
    saving: bool,
    writable: bool,
    error: Option<String>,
    save_generation: u64,
}

impl State {
    pub(super) fn new(path: Option<PathBuf>) -> Self {
        Self {
            writable: path.is_some(),
            path,
            saved: UiScalePreferences::default(),
            saving: false,
            error: None,
            save_generation: 0,
        }
    }

    pub(in crate::editor) fn active_scale_percent(&self) -> u16 {
        self.saved.scale_percent()
    }

    pub(in crate::editor) fn active_rem_size_px(&self) -> f32 {
        self.saved.rem_size_px()
    }
}

impl EditorView {
    pub(super) fn start_ui_scale_load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.settings.ui_scale.path.clone() else {
            self.settings.ui_scale.writable = false;
            return;
        };
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    hex_preferences::load_ui_scale_preferences(&path)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(preferences) => {
                        view.settings.ui_scale.saved = preferences;
                        view.settings.ui_scale.error = None;
                    }
                    Err(error) => {
                        view.settings.ui_scale.writable = false;
                        view.settings.ui_scale.error = Some(format!(
                            "could not load ui scale · {}",
                            hex_session::service::text::lowercase_outside_verbatim(
                                &error.to_string()
                            )
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_ui_scale(&mut self, scale_percent: u16, cx: &mut Context<Self>) {
        let Ok(preferences) = UiScalePreferences::new(scale_percent) else {
            return;
        };
        if self.settings.ui_scale.saved == preferences {
            return;
        }
        self.settings.ui_scale.saved = preferences;
        let Some(path) = self
            .settings
            .ui_scale
            .writable
            .then(|| self.settings.ui_scale.path.clone())
            .flatten()
        else {
            cx.notify();
            return;
        };
        self.settings.ui_scale.saving = true;
        self.settings.ui_scale.error = None;
        self.settings.ui_scale.save_generation =
            self.settings.ui_scale.save_generation.wrapping_add(1);
        let generation = self.settings.ui_scale.save_generation;
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    hex_preferences::save_ui_scale_preferences(&path, preferences)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.settings.ui_scale.save_generation != generation {
                    return;
                }
                view.settings.ui_scale.saving = false;
                if let Err(error) = result {
                    view.settings.ui_scale.error = Some(format!(
                        "could not save ui scale · {}",
                        hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
                    ));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn ui_scale_settings_row(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::control_style(active_theme);
        let active = self.settings.ui_scale.active_scale_percent();
        let mut pills = div().flex().items_center().gap(px(4.0));
        for pct in SUPPORTED_UI_SCALES {
            let selected = pct == active;
            let mut action = theme::action_style(active_theme);
            if selected {
                action.background = style.accent;
                action.text = theme::readable_text(style.accent, style.text);
                action.hover_background = action.background;
                action.hover_text = Some(action.text);
            }
            let id = format!("settings-ui-scale-{pct}");
            pills = pills.child(
                hex_widgets::toggle_action(theme::text(format!("{pct}%")), action)
                    .id(gpui::SharedString::from(id.clone()))
                    .debug_selector(move || id.clone())
                    .h(px(22.0))
                    .px(px(7.0))
                    .border_1()
                    .border_color(rgb(if selected {
                        style.accent
                    } else {
                        active_theme.color(PaletteRole::Border)
                    }))
                    .text_xs()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.select_ui_scale(pct, cx);
                    })),
            );
        }
        let mut row = div().flex().flex_col().gap(px(4.0)).child(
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
                        .child(div().text_xs().child(theme::text("ui scale")))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(style.muted))
                                .child(theme::text("scales interface text across windows")),
                        ),
                )
                .child(pills),
        );
        if let Some(error) = self.settings.ui_scale.error.as_ref() {
            row = row.child(
                div()
                    .text_xs()
                    .text_color(rgb(active_theme.color(PaletteRole::Error)))
                    .child(theme::text(error)),
            );
        }
        row
    }
}
