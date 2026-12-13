//! Global silence-removal tuning preferences and settings panel controls.
//! Persists threshold, minimum silence duration, and lead/trail padding off
//! UI/audio callbacks via `hex-preferences`.
mod preview;
use super::EditorView;
use crate::theme::{self, PaletteRole};
use gpui::{AppContext, Context, Div, Entity, Subscription, div, prelude::*, px, rgb};
use hex_preferences::{
    DEFAULT_MIN_SILENCE_MS, DEFAULT_SILENCE_LEAD_PAD_MS, DEFAULT_SILENCE_THRESHOLD_DBFS,
    DEFAULT_SILENCE_TRAIL_PAD_MS, MAX_SILENCE_LEAD_PAD_MS, MAX_SILENCE_MS,
    MAX_SILENCE_THRESHOLD_DBFS, MAX_SILENCE_TRAIL_PAD_MS, MIN_SILENCE_MS,
    MIN_SILENCE_THRESHOLD_DBFS, SilenceRemovalPreferences,
};
use hex_session::remove_silence::SilenceScanConfig;
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlKind,
    NumericControlPresentation, NumericEventPhase, NumericScale, NumericSpec,
};
pub(super) use preview::Target;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Threshold,
    MinSilence,
    LeadPad,
    TrailPad,
}

struct SilenceSliderSpec {
    id: &'static str,
    label: &'static str,
    field: Field,
    spec: NumericSpec,
    initial: f64,
}

struct Binding {
    control: Entity<NumericControl>,
    _subscription: Subscription,
}

struct Bindings {
    threshold: Binding,
    min_silence: Binding,
    lead_pad: Binding,
    trail_pad: Binding,
}

pub(super) struct State {
    path: Option<PathBuf>,
    committed: SilenceRemovalPreferences,
    pending_save: Option<SilenceRemovalPreferences>,
    loading: bool,
    saving: bool,
    writable: bool,
    error: Option<String>,
    bindings: Option<Bindings>,
    pub(super) preview: Option<preview::Preview>,
}

impl State {
    pub(super) fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            committed: SilenceRemovalPreferences::default(),
            pending_save: None,
            loading: true,
            saving: false,
            writable: true,
            error: None,
            bindings: None,
            preview: None,
        }
    }

    pub(super) fn active_preferences(&self) -> SilenceRemovalPreferences {
        self.pending_save.unwrap_or(self.committed)
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn is_ready(&self) -> bool {
        !self.loading && !self.saving
    }

    /// Convert current silence-removal preferences into a `SilenceScanConfig`
    /// for `Request::RemoveClipSilence`.
    pub(super) fn active_scan_config(&self) -> SilenceScanConfig {
        let prefs = self.active_preferences();
        SilenceScanConfig {
            threshold_dbfs: prefs.threshold_dbfs(),
            min_silence_ms: prefs.min_silence_ms(),
            lead_pad_ms: prefs.lead_pad_ms(),
            trail_pad_ms: prefs.trail_pad_ms(),
        }
    }

    pub(super) fn numeric_controls(&self) -> impl Iterator<Item = &Entity<NumericControl>> {
        self.bindings.iter().flat_map(|bindings| {
            [
                &bindings.threshold.control,
                &bindings.min_silence.control,
                &bindings.lead_pad.control,
                &bindings.trail_pad.control,
            ]
        })
    }
}

fn round_ms(value: f64) -> Option<u64> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let rounded = value.round();
    if rounded > u64::MAX as f64 {
        return None;
    }
    Some(rounded as u64)
}

impl EditorView {
    pub(super) fn start_silence_removal_load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.settings.silence_removal.path.clone() else {
            self.settings.silence_removal.loading = false;
            self.settings.silence_removal.writable = false;
            self.settings.silence_removal.error =
                Some("silence removal settings unavailable · home directory is unset".into());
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
                    hex_preferences::load_silence_removal_preferences(&path)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = &mut view.settings.silence_removal;
                state.loading = false;
                match result {
                    Ok(preferences) => state.committed = preferences,
                    Err(error) => {
                        state.writable = false;
                        state.error = Some(format!(
                            "could not load silence removal settings · {}",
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

    fn commit_silence_removal_field(&mut self, field: Field, value: f64, cx: &mut Context<Self>) {
        let current = self.settings.silence_removal.active_preferences();
        let next = match field {
            Field::Threshold => current.with_threshold_dbfs(value as f32).ok(),
            Field::MinSilence => {
                round_ms(value).and_then(|ms| current.with_min_silence_ms(ms).ok())
            }
            Field::LeadPad => round_ms(value).and_then(|ms| current.with_lead_pad_ms(ms).ok()),
            Field::TrailPad => round_ms(value).and_then(|ms| current.with_trail_pad_ms(ms).ok()),
        };
        if let Some(preferences) = next {
            self.save_silence_removal(preferences, cx);
        }
    }

    fn reset_silence_removal(&mut self, cx: &mut Context<Self>) {
        self.save_silence_removal(SilenceRemovalPreferences::default(), cx);
    }

    pub(super) fn save_silence_removal(
        &mut self,
        preferences: SilenceRemovalPreferences,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.settings.silence_removal;
        if state.loading || state.saving || !state.writable {
            return;
        }
        if preferences == state.committed {
            return;
        }
        let Some(path) = state.path.clone() else {
            state.writable = false;
            state.error =
                Some("silence removal settings unavailable · home directory is unset".into());
            return;
        };
        state.saving = true;
        state.pending_save = Some(preferences);
        state.error = None;
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    hex_preferences::save_silence_removal_preferences(&path, preferences)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = &mut view.settings.silence_removal;
                state.saving = false;
                state.pending_save = None;
                match result {
                    Ok(()) => state.committed = preferences,
                    Err(error) => {
                        state.error = Some(format!(
                            "could not save silence removal settings · {}",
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
        cx.notify();
    }

    fn build_silence_slider(
        slider: SilenceSliderSpec,
        style: hex_widgets::ControlStyle,
        cx: &mut Context<Self>,
    ) -> Option<Binding> {
        let config = NumericControlConfig::new(
            slider.id,
            theme::text(slider.label),
            NumericControlKind::HorizontalSlider,
            slider.spec,
            slider.initial,
            style,
        )
        .ok()?;
        let control = cx.new(|cx| {
            NumericControl::from_config(
                cx,
                config
                    .with_presentation(NumericControlPresentation::FilledSlider)
                    .with_strict_numeric_text()
                    .with_revert_invalid_on_blur(),
            )
        });
        let field = slider.field;
        let subscription =
            cx.subscribe(&control, move |view, _, event: &NumericControlEvent, cx| {
                if event.phase == NumericEventPhase::Commit {
                    view.commit_silence_removal_field(field, event.value, cx);
                }
            });
        Some(Binding {
            control,
            _subscription: subscription,
        })
    }

    pub(super) fn silence_removal_settings_row(&mut self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::control_style(active_theme);
        if self.settings.silence_removal.bindings.is_none() {
            let active = self.settings.silence_removal.active_preferences();
            let threshold = NumericSpec::new(
                f64::from(MIN_SILENCE_THRESHOLD_DBFS),
                f64::from(MAX_SILENCE_THRESHOLD_DBFS),
                f64::from(DEFAULT_SILENCE_THRESHOLD_DBFS),
                NumericScale::Linear,
                1,
                Some("dbfs"),
            )
            .ok()
            .and_then(|spec| {
                Self::build_silence_slider(
                    SilenceSliderSpec {
                        id: "silence-removal-threshold",
                        label: "remove silence sensitivity · dbfs",
                        field: Field::Threshold,
                        spec,
                        initial: f64::from(active.threshold_dbfs()),
                    },
                    style,
                    cx,
                )
            });
            let min_silence = NumericSpec::new(
                MIN_SILENCE_MS as f64,
                MAX_SILENCE_MS as f64,
                DEFAULT_MIN_SILENCE_MS as f64,
                NumericScale::Linear,
                0,
                Some("ms"),
            )
            .ok()
            .and_then(|spec| {
                Self::build_silence_slider(
                    SilenceSliderSpec {
                        id: "silence-removal-min-duration",
                        label: "minimum silence · ms",
                        field: Field::MinSilence,
                        spec,
                        initial: active.min_silence_ms() as f64,
                    },
                    style,
                    cx,
                )
            });
            let lead_pad = NumericSpec::new(
                0.0,
                MAX_SILENCE_LEAD_PAD_MS as f64,
                DEFAULT_SILENCE_LEAD_PAD_MS as f64,
                NumericScale::Linear,
                0,
                Some("ms"),
            )
            .ok()
            .and_then(|spec| {
                Self::build_silence_slider(
                    SilenceSliderSpec {
                        id: "silence-removal-lead-pad",
                        label: "lead pad · ms",
                        field: Field::LeadPad,
                        spec,
                        initial: active.lead_pad_ms() as f64,
                    },
                    style,
                    cx,
                )
            });
            let trail_pad = NumericSpec::new(
                0.0,
                MAX_SILENCE_TRAIL_PAD_MS as f64,
                DEFAULT_SILENCE_TRAIL_PAD_MS as f64,
                NumericScale::Linear,
                0,
                Some("ms"),
            )
            .ok()
            .and_then(|spec| {
                Self::build_silence_slider(
                    SilenceSliderSpec {
                        id: "silence-removal-trail-pad",
                        label: "trail pad · ms",
                        field: Field::TrailPad,
                        spec,
                        initial: active.trail_pad_ms() as f64,
                    },
                    style,
                    cx,
                )
            });
            if let (Some(threshold), Some(min_silence), Some(lead_pad), Some(trail_pad)) =
                (threshold, min_silence, lead_pad, trail_pad)
            {
                self.settings.silence_removal.bindings = Some(Bindings {
                    threshold,
                    min_silence,
                    lead_pad,
                    trail_pad,
                });
            }
        }

        let state = &self.settings.silence_removal;
        let active = state.active_preferences();
        let enabled = !state.loading && !state.saving && state.writable;
        let is_default = active == SilenceRemovalPreferences::default();

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(div().text_xs().child(theme::text("remove silence")))
            .child(
                hex_widgets::action(theme::text("reset"), theme::action_style(active_theme))
                    .id("reset-silence-removal")
                    .debug_selector(|| "reset-silence-removal".into())
                    .h(px(18.0))
                    .px(px(6.0))
                    .border_1()
                    .border_color(rgb(active_theme.color(PaletteRole::Border)))
                    .text_xs()
                    .opacity(if enabled && !is_default { 1.0 } else { 0.45 })
                    .on_click(cx.listener(|view, _, _, cx| view.reset_silence_removal(cx))),
            );

        let mut container = div()
            .debug_selector(|| "silence-removal-settings".into())
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(header)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(style.muted))
                    .child(theme::text("higher sensitivity removes more quiet audio")),
            );

        if let Some(bindings) = &state.bindings {
            let sync = |binding: &Binding, value: f64, cx: &mut Context<Self>| {
                binding.control.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                    control.set_enabled(enabled, cx);
                    let _ = control.set_external_value(value, cx);
                });
            };
            sync(&bindings.threshold, f64::from(active.threshold_dbfs()), cx);
            sync(&bindings.min_silence, active.min_silence_ms() as f64, cx);
            sync(&bindings.lead_pad, active.lead_pad_ms() as f64, cx);
            sync(&bindings.trail_pad, active.trail_pad_ms() as f64, cx);

            let cell = |label: &'static str, control: Entity<NumericControl>| {
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .w(px(88.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(style.muted))
                            .child(theme::text(label)),
                    )
                    .child(div().flex_1().min_w_0().child(control))
            };

            container = container
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(cell("sensitivity", bindings.threshold.control.clone()))
                        .child(cell("min silence", bindings.min_silence.control.clone())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(cell("lead pad", bindings.lead_pad.control.clone()))
                        .child(cell("trail pad", bindings.trail_pad.control.clone())),
                );
        }

        let status = state.error.as_deref().unwrap_or(if state.loading {
            "loading silence removal settings…"
        } else if state.saving {
            "saving silence removal settings…"
        } else {
            ""
        });
        if !status.is_empty() {
            container = container.child(
                div()
                    .min_h(px(14.0))
                    .text_xs()
                    .debug_selector(|| "silence-removal-status".into())
                    .child(theme::text(status)),
            );
        }
        container
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
    use gpui::{TestAppContext, VisualTestContext, size};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn wait(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            visual.run_until_parked();
            if editor.read_with(&*visual, |view, _| {
                !view.settings.silence_removal.loading && !view.settings.silence_removal.saving
            }) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "silence removal settings worker timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[gpui::test]
    fn silence_removal_settings_render_persist_and_reset(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, _, _, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.0), px(800.0)));
        wait(&editor, &mut visual);

        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.settings.silence_removal.active_scan_config(),
                SilenceScanConfig::default()
            );
        });
        visual.simulate_keystrokes("cmd-,");
        crate::editor::theme_settings::click_tab(&mut visual, "settings-tab-editing");
        assert!(visual.debug_bounds("silence-removal-settings").is_some());
        assert!(visual.debug_bounds("reset-silence-removal").is_some());

        let value = visual
            .debug_bounds("silence-removal-threshold-value")
            .unwrap();
        visual.simulate_click(value.center(), gpui::Modifiers::default());
        visual.simulate_input("-42");
        visual.simulate_keystrokes("enter");
        wait(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let state = &view.settings.silence_removal;
            assert_eq!(state.active_scan_config().threshold_dbfs, -42.0);
            let saved =
                hex_preferences::load_silence_removal_preferences(state.path.as_ref().unwrap())
                    .unwrap();
            assert_eq!(saved.threshold_dbfs(), -42.0);
        });

        // Tune all four parameters and confirm they persist to disk and update active_scan_config.
        editor.update(&mut visual, |view, cx| {
            let custom = SilenceRemovalPreferences::new(-32.5, 220, 25, 90).unwrap();
            view.save_silence_removal(custom, cx);
        });
        wait(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.settings.silence_removal.active_scan_config(),
                SilenceScanConfig {
                    threshold_dbfs: -32.5,
                    min_silence_ms: 220,
                    lead_pad_ms: 25,
                    trail_pad_ms: 90,
                }
            );
            let path = view.settings.silence_removal.path.as_ref().unwrap();
            let loaded = hex_preferences::load_silence_removal_preferences(path).unwrap();
            assert_eq!(loaded.threshold_dbfs(), -32.5);
            assert_eq!(loaded.min_silence_ms(), 220);
            assert_eq!(loaded.lead_pad_ms(), 25);
            assert_eq!(loaded.trail_pad_ms(), 90);
        });

        // Reset restores defaults and persists them.
        editor.update(&mut visual, |view, cx| {
            view.reset_silence_removal(cx);
        });
        wait(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.settings.silence_removal.active_scan_config(),
                SilenceScanConfig::default()
            );
            let path = view.settings.silence_removal.path.as_ref().unwrap();
            let loaded = hex_preferences::load_silence_removal_preferences(path).unwrap();
            assert_eq!(loaded, SilenceRemovalPreferences::default());
        });
    }
}
