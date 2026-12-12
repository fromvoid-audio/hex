//! Global waveform threshold line preference and settings control.
//! Defaults to `-6.0` dBFS and persists off UI/audio callbacks via `hex-preferences`.
use super::EditorView;
use crate::theme;
use gpui::{AppContext, Context, Div, Entity, Subscription, div, prelude::*, px};
use hex_preferences::{
    DEFAULT_WAVEFORM_THRESHOLD_DBFS, MAX_WAVEFORM_THRESHOLD_DBFS, MIN_WAVEFORM_THRESHOLD_DBFS,
    WaveformThresholdPreferences,
};
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlKind,
    NumericControlPresentation, NumericEventPhase, NumericScale, NumericSpec,
};
use std::path::PathBuf;

struct Binding {
    control: Entity<NumericControl>,
    _subscription: Subscription,
}

pub(super) struct State {
    path: Option<PathBuf>,
    committed: WaveformThresholdPreferences,
    preview: Option<f32>,
    loading: bool,
    saving: bool,
    writable: bool,
    error: Option<String>,
    binding: Option<Binding>,
}

impl State {
    pub(super) fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            committed: WaveformThresholdPreferences::default(),
            preview: None,
            loading: true,
            saving: false,
            writable: true,
            error: None,
            binding: None,
        }
    }

    /// Active threshold in dBFS, honoring any live drag/save preview over committed state.
    pub(super) fn active_threshold_dbfs(&self) -> f32 {
        self.preview.unwrap_or(self.committed.threshold_dbfs())
    }

    pub(super) fn numeric_control(&self) -> Option<&Entity<NumericControl>> {
        self.binding.as_ref().map(|binding| &binding.control)
    }
}

impl EditorView {
    pub(super) fn start_waveform_threshold_load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.settings.waveform_threshold.path.clone() else {
            self.settings.waveform_threshold.loading = false;
            self.settings.waveform_threshold.writable = false;
            self.settings.waveform_threshold.error =
                Some("waveform threshold unavailable · home directory is unset".into());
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
                    hex_preferences::load_waveform_threshold_preferences(&path)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = &mut view.settings.waveform_threshold;
                state.loading = false;
                match result {
                    Ok(preferences) => state.committed = preferences,
                    Err(error) => {
                        state.writable = false;
                        state.error = Some(format!(
                            "could not load waveform threshold · {}",
                            hex_session::service::text::lowercase_outside_verbatim(
                                &error.to_string()
                            )
                        ));
                    }
                }
                view.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn preview_waveform_threshold(&mut self, value: f64, cx: &mut Context<Self>) {
        let Ok(preferences) = WaveformThresholdPreferences::new(value as f32) else {
            return;
        };
        self.settings.waveform_threshold.preview = Some(preferences.threshold_dbfs());
        self.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
    }

    fn cancel_waveform_threshold_preview(&mut self, cx: &mut Context<Self>) {
        if self.settings.waveform_threshold.preview.take().is_some() {
            self.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
        }
    }

    fn save_waveform_threshold(&mut self, value: f64, cx: &mut Context<Self>) {
        let state = &mut self.settings.waveform_threshold;
        if state.loading || state.saving || !state.writable {
            state.preview = None;
            return;
        }
        let Ok(preferences) = WaveformThresholdPreferences::new(value as f32) else {
            state.preview = None;
            self.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
            return;
        };
        if preferences == state.committed {
            state.preview = None;
            self.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
            return;
        }
        let Some(path) = state.path.clone() else {
            state.writable = false;
            state.preview = None;
            state.error = Some("waveform threshold unavailable · home directory is unset".into());
            self.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
            return;
        };
        state.saving = true;
        state.preview = Some(preferences.threshold_dbfs());
        state.error = None;
        self.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    hex_preferences::save_waveform_threshold_preferences(&path, preferences)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = &mut view.settings.waveform_threshold;
                state.saving = false;
                state.preview = None;
                match result {
                    Ok(()) => state.committed = preferences,
                    Err(error) => {
                        state.error = Some(format!(
                            "could not save waveform threshold · {}",
                            hex_session::service::text::lowercase_outside_verbatim(
                                &error.to_string()
                            )
                        ))
                    }
                }
                view.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn waveform_threshold_row(&mut self, cx: &mut Context<Self>) -> Div {
        let style = theme::control_style(&*cx);
        if self.settings.waveform_threshold.binding.is_none() {
            let config = NumericSpec::new(
                f64::from(MIN_WAVEFORM_THRESHOLD_DBFS),
                f64::from(MAX_WAVEFORM_THRESHOLD_DBFS),
                f64::from(DEFAULT_WAVEFORM_THRESHOLD_DBFS),
                NumericScale::Linear,
                1,
                Some("db"),
            )
            .and_then(|spec| {
                NumericControlConfig::new(
                    "waveform-threshold",
                    theme::text("waveform threshold · db"),
                    NumericControlKind::HorizontalSlider,
                    spec,
                    f64::from(self.settings.waveform_threshold.active_threshold_dbfs()),
                    style,
                )
            });
            if let Ok(config) = config {
                let control = cx.new(|cx| {
                    NumericControl::from_config(
                        cx,
                        config
                            .with_presentation(NumericControlPresentation::FilledSlider)
                            .with_strict_numeric_text()
                            .with_revert_invalid_on_blur(),
                    )
                });
                let subscription = cx.subscribe(
                    &control,
                    |view, _, event: &NumericControlEvent, cx| match event.phase {
                        NumericEventPhase::Begin => {}
                        NumericEventPhase::Change => {
                            view.preview_waveform_threshold(event.value, cx);
                        }
                        NumericEventPhase::Cancel => {
                            view.cancel_waveform_threshold_preview(cx);
                        }
                        NumericEventPhase::Commit => {
                            view.save_waveform_threshold(event.value, cx);
                        }
                    },
                );
                self.settings.waveform_threshold.binding = Some(Binding {
                    control,
                    _subscription: subscription,
                });
            }
        }
        let state = &self.settings.waveform_threshold;
        let mut row = div().flex().flex_col().gap(px(3.0));
        if let Some(binding) = &state.binding {
            let active = state.active_threshold_dbfs();
            binding.control.update(cx, |control, cx| {
                let _ = control.set_external_style(style, cx);
                control.set_enabled(!state.loading && !state.saving && state.writable, cx);
                let _ = control.set_external_value(f64::from(active), cx);
            });
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .w(px(190.0))
                            .text_xs()
                            .child(theme::text("waveform threshold")),
                    )
                    .child(div().flex_1().children([binding.control.clone()])),
            );
        }
        let status = state.error.as_deref().unwrap_or(if state.loading {
            "loading waveform threshold…"
        } else if state.saving {
            "saving waveform threshold…"
        } else {
            ""
        });
        row.child(
            div()
                .min_h(px(14.0))
                .text_xs()
                .debug_selector(|| "waveform-threshold-status".into())
                .child(theme::text(status)),
        )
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
                !view.settings.waveform_threshold.loading
                    && !view.settings.waveform_threshold.saving
            }) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "waveform threshold worker timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[gpui::test]
    fn waveform_threshold_defaults_to_minus_six_previews_live_and_persists(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.0), px(800.0)));
        wait(&editor, &mut visual);

        editor.update(&mut visual, |view, cx| {
            let (wf, _) = view.project_insight_data(Instant::now());
            assert_eq!(wf.threshold_dbfs, Some(-6.0));
            view.settings.theme.open = true;
            cx.notify();
        });
        crate::editor::theme_settings::click_tab(&mut visual, "settings-tab-appearance");
        assert!(visual.debug_bounds("waveform-threshold-status").is_some());

        // Live preview updates waveform data immediately and cancel reverts it.
        editor.update(&mut visual, |view, cx| {
            view.preview_waveform_threshold(-12.0, cx);
            let (wf, _) = view.project_insight_data(Instant::now());
            assert_eq!(wf.threshold_dbfs, Some(-12.0));
            view.cancel_waveform_threshold_preview(cx);
            let (wf, _) = view.project_insight_data(Instant::now());
            assert_eq!(wf.threshold_dbfs, Some(-6.0));

            // Commit saves to disk and updates committed threshold.
            view.save_waveform_threshold(-9.0, cx);
        });
        wait(&editor, &mut visual);
        editor.update(&mut visual, |view, _| {
            assert_eq!(
                view.settings.waveform_threshold.active_threshold_dbfs(),
                -9.0
            );
            let (wf, _) = view.project_insight_data(Instant::now());
            assert_eq!(wf.threshold_dbfs, Some(-9.0));
            let path = view.settings.waveform_threshold.path.as_ref().unwrap();
            let loaded = hex_preferences::load_waveform_threshold_preferences(path).unwrap();
            assert_eq!(loaded.threshold_dbfs(), -9.0);
        });
    }
}
