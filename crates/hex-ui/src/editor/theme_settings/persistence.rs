//! Background load/save lifecycle, modal open/cancel/reset, and window-close guards.
use super::EditorView;
use crate::theme;
use gpui::{AppContext, Context, Window};
use hex_preferences::ThemePreferences;

impl EditorView {
    pub(in super::super) fn start_theme_preferences_load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.settings.theme.path.clone() else {
            self.settings.theme.loading = false;
            self.settings.theme.writable = false;
            self.settings.theme.error =
                Some("theme settings unavailable · home directory is unset".into());
            return;
        };
        let generation = self.settings.theme.load_generation;
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    hex_preferences::load_theme_preferences(&path)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.theme_preferences_loaded(generation, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn theme_preferences_loaded(
        &mut self,
        generation: u64,
        result: Result<ThemePreferences, hex_preferences::PreferencesError>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.settings.theme.load_generation {
            return;
        }
        self.settings.theme.loading = false;
        match result {
            Ok(colors) => {
                self.settings.theme.draft = colors;
                if theme::colors_are_legible(colors) {
                    self.settings.theme.before_open = colors;
                    theme::apply_preferences_in(cx, colors);
                } else {
                    self.settings.theme.before_open = theme::preferences_in(&*cx);
                    self.settings.theme.error = Some(
                        "saved theme colors need more contrast; adjust the colors before saving"
                            .into(),
                    );
                }
            }
            Err(error) => {
                self.settings.theme.writable = false;
                self.settings.theme.error = Some(format!(
                    "could not load theme settings · {}",
                    hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
                ));
            }
        }
        if self.settings.theme.open {
            self.create_theme_controls(cx);
        }
    }

    pub(in super::super) fn open_theme_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_strict_blocking_modal() {
            return;
        }
        if self.settings.theme.open {
            self.settings.theme.focus.focus(window);
            return;
        }
        self.close_non_strict_overlays(window, cx);
        self.prepare_controller_settings(cx);
        self.prepare_audio_device_settings(cx);
        self.refresh_audio_input_devices(cx);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.load_vst3_editor_settings(cx);
        self.settings.project_rate.clear_draft();
        self.cancel_project_target_gain_preview(cx);
        self.settings.theme.open = true;
        if self.settings.theme.loading {
            self.settings.theme.error = Some("loading theme settings…".into());
        } else if self.settings.theme.writable
            && theme::colors_are_legible(self.settings.theme.draft)
        {
            self.settings.theme.error = None;
        }
        self.settings.theme.before_open = theme::preferences_in(&*cx);
        if theme::colors_are_legible(self.settings.theme.draft) {
            self.settings.theme.draft = self.settings.theme.before_open;
        }
        if !self.settings.theme.loading {
            self.create_theme_controls(cx);
        }
        self.settings.theme.focus.focus(window);
        cx.notify();
    }

    pub(in super::super) fn theme_settings_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.theme.open {
            self.cancel_theme_settings(window, cx);
        }
    }

    pub(in super::super) fn reset_theme_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings.theme.saving {
            return;
        }
        match self.collect_theme_control_drafts(cx) {
            Ok(_) => {
                let defaults = ThemePreferences::default();
                self.settings.theme.draft = defaults;
                theme::apply_preferences_in(cx, defaults);
                self.settings.theme.error = None;
                self.sync_theme_controls(cx);
            }
            Err(error) => {
                self.settings.theme.error = Some(format!("invalid color value · {error}"))
            }
        }
        cx.notify();
    }

    pub(in super::super) fn save_theme_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.project_rate.applying() {
            return;
        }
        if self.settings.theme.loading
            || self.settings.theme.saving
            || !self.settings.theme.writable
        {
            self.settings.theme.error = Some("theme settings cannot be saved".into());
            cx.notify();
            return;
        }
        let colors = match self.collect_theme_control_drafts(cx) {
            Ok(colors) => colors,
            Err(error) => {
                self.settings.theme.error = Some(format!("invalid color value · {error}"));
                cx.notify();
                return;
            }
        };
        if !theme::colors_are_legible(colors) {
            self.settings.theme.error =
                Some("text needs 4.5:1 contrast; accent colors need 3:1 contrast".into());
            cx.notify();
            return;
        }
        self.settings.theme.save_generation = self.settings.theme.save_generation.wrapping_add(1);
        self.settings.theme.pending_save = Some((self.settings.theme.save_generation, colors));
        self.start_theme_save(cx);
        let _ = window;
        cx.notify();
    }

    fn start_theme_save(&mut self, cx: &mut Context<Self>) {
        if self.settings.theme.saving || !self.settings.theme.writable {
            return;
        }
        let Some((generation, colors)) = self.settings.theme.pending_save.take() else {
            return;
        };
        let Some(path) = self.settings.theme.path.clone() else {
            self.settings.theme.writable = false;
            self.settings.theme.error =
                Some("theme settings unavailable · home directory is unset".into());
            return;
        };
        self.settings.theme.saving = true;
        self.settings.theme.saving_colors = Some((generation, colors));
        self.settings.theme.error = Some("saving theme settings…".into());
        let window_handle = self.settings.theme.window;
        let editor_focus = self.focus.clone();
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    hex_preferences::save_theme_preferences(&path, &colors)
                })
                .await;
            let closed = this
                .update(cx, |view, cx| {
                    let closed = view.theme_settings_saved(generation, result, cx);
                    cx.notify();
                    closed
                })
                .unwrap_or(false);
            if closed {
                let _ = cx.update_window(window_handle, move |_, window, _| {
                    editor_focus.focus(window);
                });
            }
        })
        .detach();
    }

    fn theme_settings_saved(
        &mut self,
        generation: u64,
        result: Result<(), hex_preferences::PreferencesError>,
        cx: &mut Context<Self>,
    ) -> bool {
        if generation != self.settings.theme.save_generation {
            return false;
        }
        self.settings.theme.saving = false;
        let saved_colors = self
            .settings
            .theme
            .saving_colors
            .take()
            .filter(|(saved_generation, _)| *saved_generation == generation)
            .map(|(_, colors)| colors);
        if let Some((_, _)) = self.settings.theme.pending_save {
            self.start_theme_save(cx);
            return false;
        }
        match result {
            Ok(()) => {
                if let Some(colors) = saved_colors {
                    if self.settings.theme.draft == colors {
                        self.settings.theme.open = false;
                        self.settings.theme.error = None;
                        self.settings.theme.controls.clear();
                        self.settings.theme.hsb_controls.clear();
                        self.settings.theme.picker = None;
                        self.settings.theme.picker_subscription = None;
                        return true;
                    } else {
                        self.settings.theme.save_generation =
                            self.settings.theme.save_generation.wrapping_add(1);
                        self.settings.theme.pending_save = Some((
                            self.settings.theme.save_generation,
                            self.settings.theme.draft,
                        ));
                        self.start_theme_save(cx);
                    }
                }
            }
            Err(error) => {
                self.settings.theme.error = Some(format!(
                    "could not save theme settings · {}",
                    hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
                ));
            }
        }
        false
    }

    fn settings_numeric_controls(
        &self,
    ) -> impl Iterator<Item = &gpui::Entity<hex_widgets::NumericControl>> {
        self.settings
            .theme
            .numeric_controls()
            .chain(self.settings.project_target_gain.numeric_control())
            .chain(self.settings.track_defaults.numeric_control())
            .chain(self.settings.waveform_threshold.numeric_control())
            .chain(self.settings.silence_removal.numeric_controls())
    }

    pub(in super::super) fn has_active_settings_numeric_control(&self, cx: &gpui::App) -> bool {
        self.settings_numeric_controls().any(|control| {
            let state = control.read(cx);
            state.is_editing() || state.is_interacting()
        })
    }

    pub(super) fn cancel_active_settings_numeric_controls(&self, cx: &mut gpui::App) {
        for control in self.settings_numeric_controls() {
            let active = {
                let state = control.read(cx);
                state.is_editing() || state.is_interacting()
            };
            if active {
                control.update(cx, |control, cx| control.cancel(cx));
            }
        }
    }

    pub(in super::super) fn cancel_theme_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.project_rate.applying() {
            return;
        }
        self.settings.project_rate.clear_draft();
        self.cancel_active_settings_numeric_controls(cx);
        self.cancel_project_target_gain_preview(cx);
        if self.settings.theme.saving {
            self.settings.theme.error = Some("theme save in progress".into());
            cx.notify();
            return;
        }
        theme::apply_preferences_in(cx, self.settings.theme.before_open);
        self.settings.theme.draft = self.settings.theme.before_open;
        self.settings.theme.open = false;
        self.settings.theme.error = None;
        self.settings.theme.controls.clear();
        self.settings.theme.hsb_controls.clear();
        self.settings.theme.picker = None;
        self.settings.theme.picker_subscription = None;
        self.focus.focus(window);
        cx.notify();
    }

    pub(in super::super) fn prepare_theme_window_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.settings.project_rate.applying() {
            return false;
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.settings.theme.vst3_editor.saving {
            return false;
        }
        if self.settings.theme.saving {
            self.settings.theme.error = Some("theme save in progress".into());
            cx.notify();
            return false;
        }
        if self.settings.theme.open {
            theme::apply_preferences_in(cx, self.settings.theme.before_open);
            self.settings.theme.draft = self.settings.theme.before_open;
            self.settings.theme.open = false;
            self.settings.theme.controls.clear();
            self.settings.theme.hsb_controls.clear();
            self.settings.theme.picker = None;
            self.settings.theme.picker_subscription = None;
            self.focus.focus(window);
            cx.notify();
        }
        true
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in super::super) fn mark_theme_save_pending_for_update_test(&mut self) {
        self.settings.theme.saving = true;
    }
}
