//! Application import preference and admission-time intent capture. No project
//! mutation or decode lives here; the worker owns the one canonical transaction.
//! Loading blocks the toggle, so a late load cannot overwrite user intent. A
//! toggle becomes active only after its serialized background save succeeds;
//! queued imports retain their previous immutable policy while a save is pending.
use super::EditorView;
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px, rgb};
use hex_preferences::AudioImportPreferences;
use hex_session::{
    import_batch::{AudioBatchDestination, ConsoleDestination},
    import_batch_decode::AudioBatchContext,
    service::Request,
};

mod admission;
pub(super) use admission::State;

impl EditorView {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn set_auto_warp_imports_for_test(&mut self, enabled: bool) {
        self.settings.audio_import.loading = false;
        self.settings.audio_import.preferences.auto_warp_beats = enabled;
    }

    pub(super) fn capture_audio_import_policy(&self, request: Request) -> Result<Request, String> {
        let context = AudioBatchContext {
            project_generation: self.project_generation,
            revision: self.state.as_ref().map_or(0, |state| state.revision),
            active_gesture: self.device_panel.gesture.snapshot().is_some(),
        };
        let group = |id| {
            self.state
                .as_ref()
                .and_then(|s| s.project.track(id))
                .is_some_and(hex_project::Track::is_group)
        };
        // Group drops need the same captured gain and admission as gap drops,
        // including when automatic warp is disabled.
        let request = match request {
            Request::ImportToTrackWithOverwrite { path, track, start } if group(track) => {
                Request::audio_batch(
                    vec![path],
                    AudioBatchDestination::Track { track, start },
                    context,
                )?
                .0
            }
            request => request,
        };
        let mut request = self.settings.audio_import.capture(request, context)?;
        let creates_track = |destination: AudioBatchDestination| match destination {
            AudioBatchDestination::NewTracks { .. }
            | AudioBatchDestination::Console(ConsoleDestination::NewTrack { .. }) => true,
            AudioBatchDestination::Track { track, .. } => group(track),
            _ => false,
        };
        match &mut request {
            Request::ImportAudioBatch {
                destination,
                options,
                ..
            } if creates_track(*destination) => {
                options.new_track_gain = Some(
                    self.settings
                        .track_defaults
                        .captured_gain()
                        .map_err(str::to_owned)?,
                );
            }
            Request::InsertProjectSample {
                destination,
                new_track_gain,
                ..
            } if creates_track(*destination) => {
                *new_track_gain = Some(
                    self.settings
                        .track_defaults
                        .captured_gain()
                        .map_err(str::to_owned)?,
                );
            }
            _ => {}
        }
        match request {
            Request::Import(path) => Ok(Request::ImportToNewTrackWithGain {
                path,
                before_track: None,
                start: 0,
                gain: self
                    .settings
                    .track_defaults
                    .captured_gain()
                    .map_err(str::to_owned)?,
            }),
            Request::ImportToNewTrack {
                path,
                before_track,
                start,
            } => Ok(Request::ImportToNewTrackWithGain {
                path,
                before_track,
                start,
                gain: self
                    .settings
                    .track_defaults
                    .captured_gain()
                    .map_err(str::to_owned)?,
            }),
            request => Ok(request),
        }
    }

    pub(super) fn start_audio_import_preferences_load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.settings.audio_import.path.clone() else {
            self.settings.audio_import.loading = false;
            self.settings.audio_import.writable = false;
            self.settings.audio_import.error =
                Some("audio import settings unavailable · home directory is unset".into());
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
                    hex_preferences::load_audio_import_preferences(&path)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = &mut view.settings.audio_import;
                state.loading = false;
                match result {
                    Ok(preferences) => state.preferences = preferences,
                    Err(error) => {
                        state.writable = false;
                        state.error = Some(format!(
                            "could not load audio import settings · {}",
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

    fn toggle_audio_import_warp(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.settings.audio_import;
        if state.loading || state.saving || !state.writable {
            return;
        }
        let preferences = AudioImportPreferences {
            auto_warp_beats: !state.preferences.auto_warp_beats,
        };
        let Some(path) = state.path.clone() else {
            state.writable = false;
            state.error =
                Some("audio import settings unavailable · home directory is unset".into());
            return;
        };
        state.saving = true;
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
                    hex_preferences::save_audio_import_preferences(&path, preferences)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = &mut view.settings.audio_import;
                state.saving = false;
                match result {
                    Ok(()) => state.preferences = preferences,
                    Err(error) => {
                        state.error = Some(format!(
                            "could not save audio import settings · {}",
                            hex_session::service::text::lowercase_outside_verbatim(
                                &error.to_string()
                            )
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn audio_import_settings_row(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.settings.audio_import;
        let style = super::device_panel::control_style(&*cx);
        let label = if state.loading {
            "auto-warp imported audio to beats · loading…"
        } else if state.saving {
            "auto-warp imported audio to beats · saving…"
        } else if state.preferences.auto_warp_beats {
            "auto-warp imported audio to beats · on"
        } else {
            "auto-warp imported audio to beats · off"
        };
        let mut row = div().flex().flex_col().gap(px(3.0)).child(
            div()
                .id("auto warp imports")
                .debug_selector(|| "auto warp imports".into())
                .text_xs()
                .px(px(4.0))
                .py(px(3.0))
                .border_1()
                .border_color(rgb(style.border))
                .cursor_pointer()
                .on_click(cx.listener(|view, _, _, cx| view.toggle_audio_import_warp(cx)))
                .child(theme::text(label)),
        );
        if let Some(error) = &state.error {
            row = row.child(
                div()
                    .id("audio import settings status")
                    .debug_selector(|| "audio import settings status".into())
                    .text_xs()
                    .child(theme::text(error)),
            );
        }
        row
    }
}
