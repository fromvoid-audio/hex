//! Application audio output device, preferred sample rate, and hardware buffer size settings.
//!
//! Filesystem persistence and CPAL output device probing run on `background_executor()`.
//! Applying validated changes saves `audio-device.json` atomically and requests an audio output
//! restart through the existing Session worker (`Request::RestartAudio`), never mutating project
//! documents or undo history.

use super::EditorView;
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px, rgb};
use hex_audio::cpu_meter::CpuSample;
use hex_audio::{OutputDeviceInfo, OutputDevicesSnapshot, buffer_latency_ms};
use hex_preferences::{
    AudioDevicePreferences, SUPPORTED_BUFFER_SIZES, SUPPORTED_SAMPLE_RATES,
    load_audio_device_preferences, save_audio_device_preferences,
};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Acquire;

pub(super) struct State {
    pub path: Option<PathBuf>,
    pub preferences: AudioDevicePreferences,
    pub draft: AudioDevicePreferences,
    pub snapshot: OutputDevicesSnapshot,
    pub probed: bool,
    pub loading: bool,
    pub probing: bool,
    pub saving: bool,
    pub writable: bool,
    pub error: Option<String>,
    pub status: Option<String>,
}

impl State {
    pub(super) fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            preferences: AudioDevicePreferences::default(),
            draft: AudioDevicePreferences::default(),
            snapshot: OutputDevicesSnapshot::default(),
            probed: false,
            loading: true,
            probing: false,
            saving: false,
            writable: true,
            error: None,
            status: None,
        }
    }

    fn can_edit(&self) -> bool {
        !self.loading && !self.saving && self.writable
    }

    pub(super) fn can_apply(&self) -> bool {
        self.can_edit() && self.draft != self.preferences
    }
}

/// Pure validation of a draft audio output preference against the last probed host snapshot.
/// Returns an optional lowercase advisory note (for example when CoreAudio sample-rate conversion
/// will be used), or an explicit lowercase refusal when the chosen device/buffer is unsupported.
pub(crate) fn validate_draft_against_snapshot(
    draft: &AudioDevicePreferences,
    snapshot: &OutputDevicesSnapshot,
    probed: bool,
) -> Result<Option<String>, String> {
    draft.validate().map_err(|error| {
        hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
    })?;

    let target: Option<&OutputDeviceInfo> = match draft.output_device_uid.as_deref() {
        Some(uid) => {
            if let Some(device) = snapshot.find_by_uid(uid) {
                Some(device)
            } else if probed {
                return Err(
                    "selected audio output is unavailable · choose another device or follow system default"
                        .into(),
                );
            } else {
                None
            }
        }
        None => snapshot.default_device(),
    };

    if let (Some(frames), Some(device)) = (draft.buffer_size_frames, target) {
        device.validate_buffer_size(frames)?;
    }

    let advisory = match (draft.sample_rate_hz, target) {
        (Some(rate), Some(device)) if !device.supports_native_sample_rate(rate) => Some(format!(
            "note · {rate} hz is not listed as native on this device · host rate conversion may apply"
        )),
        _ => None,
    };

    Ok(advisory)
}

/// The host callback can differ from both the requested interface buffer and
/// the internal render quantum. Its period uses the rate of that same stream.
fn callback_readout(sample: Option<CpuSample>, requested: Option<u32>) -> String {
    let request = || {
        requested.map_or_else(
            || "device default".to_owned(),
            |frames| format!("requested {frames}"),
        )
    };
    let Some(CpuSample { frames, rate, .. }) = sample else {
        return format!("output inactive · {}", request());
    };
    let Some(ms) = buffer_latency_ms(frames, rate) else {
        return format!("waiting for callback · {}", request());
    };
    let mut label = format!("callback · {frames} frames · {ms:.2} ms at {rate} hz");
    if requested != Some(frames) {
        label.push_str(" · ");
        label.push_str(&request());
    }
    label
}

fn device_button_label(device: &OutputDeviceInfo, duplicate_name: bool) -> String {
    let base = if duplicate_name {
        format!("{} · {}", device.name, device.uid)
    } else {
        device.name.clone()
    };
    if device.is_default {
        format!(
            "{} · default ({} hz)",
            hex_session::service::text::verbatim(&base),
            device.nominal_sample_rate_hz
        )
    } else {
        format!(
            "{} ({} hz)",
            hex_session::service::text::verbatim(&base),
            device.nominal_sample_rate_hz
        )
    }
}

impl EditorView {
    pub(super) fn start_audio_device_preferences_load(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.settings.audio_device.path.clone() else {
            self.settings.audio_device.loading = false;
            self.settings.audio_device.writable = false;
            self.settings.audio_device.error =
                Some("audio output settings unavailable · home directory is unset".into());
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
                    load_audio_device_preferences(&path)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = &mut view.settings.audio_device;
                state.loading = false;
                match result {
                    Ok(preferences) => {
                        state.preferences = preferences.clone();
                        state.draft = preferences;
                    }
                    Err(error) => {
                        state.writable = false;
                        state.error = Some(format!(
                            "could not load audio output settings · {}",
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

    pub(super) fn prepare_audio_device_settings(&mut self, cx: &mut Context<Self>) {
        if !self.settings.audio_device.saving {
            self.settings.audio_device.draft = self.settings.audio_device.preferences.clone();
        }
        self.settings.audio_device.status = None;
        if self.settings.audio_device.writable {
            self.settings.audio_device.error = None;
        }
        self.refresh_audio_output_devices(cx);
    }

    pub(super) fn refresh_audio_output_devices(&mut self, cx: &mut Context<Self>) {
        if self.settings.audio_device.probing {
            return;
        }
        self.settings.audio_device.probing = true;
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    {
                        Ok::<OutputDevicesSnapshot, String>(OutputDevicesSnapshot::default())
                    }
                    #[cfg(not(test))]
                    {
                        hex_audio::probe_output_devices_on_control()
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = &mut view.settings.audio_device;
                state.probing = false;
                match result {
                    Ok(snapshot) => {
                        state.snapshot = snapshot;
                        state.probed = true;
                    }
                    Err(error) => {
                        state.error = Some(format!(
                            "could not scan audio outputs · {}",
                            hex_session::service::text::lowercase_outside_verbatim(&error)
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn apply_audio_device_settings(&mut self, cx: &mut Context<Self>) {
        if !self.settings.audio_device.can_apply() {
            return;
        }
        if self.recording.audio.blocks_edits() {
            self.settings.audio_device.error =
                Some("stop recording before changing the audio output device".into());
            cx.notify();
            return;
        }
        let draft = self.settings.audio_device.draft.clone();
        let advisory = match validate_draft_against_snapshot(
            &draft,
            &self.settings.audio_device.snapshot,
            self.settings.audio_device.probed,
        ) {
            Ok(advisory) => advisory,
            Err(reason) => {
                self.settings.audio_device.error = Some(reason);
                cx.notify();
                return;
            }
        };
        let Some(path) = self.settings.audio_device.path.clone() else {
            self.settings.audio_device.writable = false;
            self.settings.audio_device.error =
                Some("audio output settings unavailable · home directory is unset".into());
            cx.notify();
            return;
        };

        self.settings.audio_device.saving = true;
        self.settings.audio_device.error = None;
        self.settings.audio_device.status = Some("saving audio output settings…".into());
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let save_draft = draft.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    save_audio_device_preferences(&path, &save_draft)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.settings.audio_device.saving = false;
                match result {
                    Ok(()) => {
                        view.settings.audio_device.preferences = draft;
                        // Route through full audio recovery so the UI drops its existing
                        // output lease before the worker reopens with the new device/buffer.
                        let before_restart = view.audio_pub.pending_restart_request;
                        view.recover_audio();
                        let restarted = view.audio_pub.pending_restart_request.is_some()
                            && view.audio_pub.pending_restart_request != before_restart;
                        view.settings.audio_device.status = Some(match (restarted, advisory) {
                            (true, Some(note)) => {
                                format!("audio output saved · restarting stream · {note}")
                            }
                            (true, None) => "audio output saved · restarting stream".into(),
                            (false, Some(note)) => {
                                format!("audio output saved · restart failed · {note}")
                            }
                            (false, None) => "audio output saved · restart failed".into(),
                        });
                    }
                    Err(error) => {
                        view.settings.audio_device.status = None;
                        view.settings.audio_device.error = Some(format!(
                            "could not save audio output settings · {}",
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

    pub(super) fn audio_device_settings_row(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let state = &self.settings.audio_device;
        let style = theme::control_style(active_theme);
        let sample = self
            .audio_status()
            .filter(|status| {
                status.interface_sample_rate().is_some()
                    && !status.device_fault.load(Acquire)
                    && !status.shutdown_complete.load(Acquire)
            })
            .map(|status| status.cpu_meter.snapshot());
        let callback_label = callback_readout(sample, state.preferences.buffer_size_frames);
        let interactive = state.can_edit();

        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(div().text_xs().child(theme::text("audio output")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("audio output latency readout")
                            .debug_selector(|| "audio output latency readout".into())
                            .text_xs()
                            .text_color(rgb(style.muted))
                            .child(theme::text(callback_label)),
                    )
                    .child(
                        hex_widgets::action(
                            theme::text(if state.probing {
                                "scanning…"
                            } else {
                                "refresh"
                            }),
                            theme::action_style(active_theme),
                        )
                        .id("refresh audio outputs")
                        .debug_selector(|| "refresh audio outputs".into())
                        .px(px(4.0))
                        .text_xs()
                        .opacity(if state.probing { 0.45 } else { 1.0 })
                        .on_click(
                            cx.listener(|view, _, _, cx| view.refresh_audio_output_devices(cx)),
                        ),
                    ),
            );

        let mut name_counts = std::collections::HashMap::<&str, usize>::new();
        for device in &state.snapshot.devices {
            *name_counts.entry(device.name.as_str()).or_default() += 1;
        }
        let follow_selected = state.draft.output_device_uid.is_none();
        let mut device_buttons = Vec::new();
        device_buttons.push(
            hex_widgets::action(
                theme::text("follow system default"),
                theme::action_style(active_theme),
            )
            .id("audio output follow default")
            .debug_selector(|| "audio output follow default".into())
            .border_1()
            .border_color(rgb(if follow_selected {
                style.accent
            } else {
                style.border
            }))
            .px(px(4.0))
            .text_xs()
            .opacity(if interactive { 1.0 } else { 0.45 })
            .on_click(cx.listener(|view, _, _, cx| {
                if !view.settings.audio_device.loading && !view.settings.audio_device.saving {
                    view.settings.audio_device.draft.output_device_uid = None;
                    view.settings.audio_device.error = None;
                    view.settings.audio_device.status = None;
                    cx.notify();
                }
            })),
        );

        for (index, device) in state.snapshot.devices.iter().enumerate() {
            let uid = device.uid.clone();
            let duplicate = name_counts.get(device.name.as_str()).copied().unwrap_or(0) > 1;
            let label = device_button_label(device, duplicate);
            let selected = state.draft.output_device_uid.as_deref() == Some(uid.as_str());
            let id = format!("audio output device {index}");
            device_buttons.push(
                hex_widgets::action(theme::text(label), theme::action_style(active_theme))
                    .id(gpui::SharedString::from(id.clone()))
                    .debug_selector(move || id.clone())
                    .border_1()
                    .border_color(rgb(if selected { style.accent } else { style.border }))
                    .px(px(4.0))
                    .text_xs()
                    .opacity(if interactive { 1.0 } else { 0.45 })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if !view.settings.audio_device.loading && !view.settings.audio_device.saving
                        {
                            view.settings.audio_device.draft.output_device_uid = Some(uid.clone());
                            view.settings.audio_device.error = None;
                            view.settings.audio_device.status = None;
                            cx.notify();
                        }
                    })),
            );
        }

        if let Some(pinned_uid) = state.draft.output_device_uid.as_deref()
            && state.probed
            && state.snapshot.find_by_uid(pinned_uid).is_none()
        {
            device_buttons.push(
                hex_widgets::action(
                    theme::text(format!(
                        "unavailable · {}",
                        hex_session::service::text::verbatim(pinned_uid)
                    )),
                    theme::action_style(active_theme),
                )
                .id("audio output unavailable pinned")
                .debug_selector(|| "audio output unavailable pinned".into())
                .border_1()
                .border_color(rgb(style.accent))
                .px(px(4.0))
                .text_xs()
                .opacity(0.65),
            );
        }

        let devices_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .children(device_buttons);

        let rate_choices: Vec<Option<u32>> = std::iter::once(None)
            .chain(SUPPORTED_SAMPLE_RATES.into_iter().map(Some))
            .collect();
        let rate_buttons = rate_choices.into_iter().map(|choice| {
            let label = choice.map_or_else(|| "auto".to_owned(), |rate| rate.to_string());
            let selected = state.draft.sample_rate_hz == choice;
            let id = format!("audio output rate {label}");
            hex_widgets::action(theme::text(label), theme::action_style(active_theme))
                .id(gpui::SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .border_1()
                .border_color(rgb(if selected { style.accent } else { style.border }))
                .px(px(4.0))
                .text_xs()
                .opacity(if interactive { 1.0 } else { 0.45 })
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !view.settings.audio_device.loading && !view.settings.audio_device.saving {
                        view.settings.audio_device.draft.sample_rate_hz = choice;
                        view.settings.audio_device.error = None;
                        view.settings.audio_device.status = None;
                        cx.notify();
                    }
                }))
        });
        let rate_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(style.muted))
                    .child(theme::text("output rate")),
            )
            .children(rate_buttons);

        let buffer_choices: Vec<Option<u32>> = std::iter::once(None)
            .chain(SUPPORTED_BUFFER_SIZES.into_iter().map(Some))
            .collect();
        let buffer_buttons = buffer_choices.into_iter().map(|choice| {
            let label = choice.map_or_else(|| "default".to_owned(), |frames| frames.to_string());
            let selected = state.draft.buffer_size_frames == choice;
            let id = format!("audio output buffer {label}");
            hex_widgets::action(theme::text(label), theme::action_style(active_theme))
                .id(gpui::SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .border_1()
                .border_color(rgb(if selected { style.accent } else { style.border }))
                .px(px(4.0))
                .text_xs()
                .opacity(if interactive { 1.0 } else { 0.45 })
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !view.settings.audio_device.loading && !view.settings.audio_device.saving {
                        view.settings.audio_device.draft.buffer_size_frames = choice;
                        view.settings.audio_device.error = None;
                        view.settings.audio_device.status = None;
                        cx.notify();
                    }
                }))
        });
        let buffer_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(style.muted))
                    .child(theme::text("buffer size")),
            )
            .children(buffer_buttons)
            .child(
                hex_widgets::action(
                    theme::text(if state.draft.vst3_stability {
                        "vst3 stability · 256 frames · extra latency"
                    } else {
                        "vst3 stability · off"
                    }),
                    theme::action_style(active_theme),
                )
                .id("vst3 stability")
                .debug_selector(|| "vst3 stability".into())
                .border_1()
                .border_color(rgb(if state.draft.vst3_stability {
                    style.accent
                } else {
                    style.border
                }))
                .px(px(4.0))
                .text_xs()
                .opacity(if interactive { 1.0 } else { 0.45 })
                .on_click(cx.listener(|view, _, _, cx| {
                    let state = &mut view.settings.audio_device;
                    if state.can_edit() {
                        state.draft.vst3_stability = !state.draft.vst3_stability;
                        state.error = None;
                        state.status = None;
                        cx.notify();
                    }
                })),
            )
            .child(
                hex_widgets::action(
                    theme::text(if state.saving {
                        "applying…"
                    } else {
                        "apply audio output"
                    }),
                    theme::action_style(active_theme),
                )
                .id("apply audio output settings")
                .debug_selector(|| "apply audio output settings".into())
                .px(px(5.0))
                .text_xs()
                .opacity(if state.can_apply() { 1.0 } else { 0.45 })
                .on_click(cx.listener(|view, _, _, cx| view.apply_audio_device_settings(cx))),
            );

        div()
            .debug_selector(|| "settings audio output".into())
            .flex()
            .flex_col()
            .gap(px(4.0))
            .children([header, devices_row, rate_row, buffer_row])
            .when_some(state.error.as_deref(), |row, reason| {
                row.child(
                    div()
                        .id("audio output settings error")
                        .debug_selector(|| "audio output settings error".into())
                        .text_xs()
                        .child(theme::text(reason)),
                )
            })
            .when_some(state.status.as_deref(), |row, note| {
                row.child(
                    div()
                        .id("audio output settings status")
                        .debug_selector(|| "audio output settings status".into())
                        .text_xs()
                        .text_color(rgb(style.muted))
                        .child(theme::text(note)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> OutputDevicesSnapshot {
        OutputDevicesSnapshot {
            default_uid: Some("built-in-uid".into()),
            devices: vec![
                OutputDeviceInfo {
                    uid: "built-in-uid".into(),
                    name: "Built-In Output".into(),
                    nominal_sample_rate_hz: 48_000,
                    channels: 2,
                    min_buffer_frames: Some(64),
                    max_buffer_frames: Some(512),
                    supported_sample_rates: vec![44_100, 48_000, 96_000],
                    is_default: true,
                },
                OutputDeviceInfo {
                    uid: "usb-dac-uid".into(),
                    name: "USB Interface".into(),
                    nominal_sample_rate_hz: 96_000,
                    channels: 2,
                    min_buffer_frames: Some(128),
                    max_buffer_frames: Some(1024),
                    supported_sample_rates: vec![48_000, 96_000, 192_000],
                    is_default: false,
                },
            ],
        }
    }

    #[test]
    fn refuses_unavailable_pinned_output_device() {
        let snapshot = sample_snapshot();
        let draft = AudioDevicePreferences {
            output_device_uid: Some("missing-usb-uid".into()),
            sample_rate_hz: None,
            buffer_size_frames: Some(256),
            ..Default::default()
        };
        let error = validate_draft_against_snapshot(&draft, &snapshot, true)
            .expect_err("unavailable pinned UID must be refused");
        assert!(error.contains("unavailable"));
    }

    #[test]
    fn refuses_buffer_size_outside_device_range() {
        let snapshot = sample_snapshot();
        let draft = AudioDevicePreferences {
            output_device_uid: Some("built-in-uid".into()),
            sample_rate_hz: Some(48_000),
            buffer_size_frames: Some(1024),
            ..Default::default()
        };
        let error = validate_draft_against_snapshot(&draft, &snapshot, true)
            .expect_err("1024 frames exceeds built-in 512 frame max");
        assert!(error.contains("outside device range"));
    }

    #[test]
    fn emits_advisory_when_sample_rate_is_not_natively_listed() {
        let snapshot = sample_snapshot();
        let draft = AudioDevicePreferences {
            output_device_uid: Some("usb-dac-uid".into()),
            sample_rate_hz: Some(44_100),
            buffer_size_frames: Some(256),
            ..Default::default()
        };
        let advisory = validate_draft_against_snapshot(&draft, &snapshot, true)
            .expect("conversion advisory is allowed")
            .expect("expected host rate conversion advisory");
        assert!(advisory.contains("44100 hz"));
    }

    #[test]
    fn accepts_native_device_rate_and_buffer_without_advisory() {
        let snapshot = sample_snapshot();
        let draft = AudioDevicePreferences {
            output_device_uid: Some("usb-dac-uid".into()),
            sample_rate_hz: Some(96_000),
            buffer_size_frames: Some(256),
            ..Default::default()
        };
        let advisory = validate_draft_against_snapshot(&draft, &snapshot, true)
            .expect("native configuration must pass");
        assert!(advisory.is_none());
    }

    fn callback(frames: u32, rate: u32) -> CpuSample {
        CpuSample {
            frames,
            rate,
            ..CpuSample::default()
        }
    }

    #[test]
    fn shows_observed_callback_size_and_period_separately_from_the_request() {
        assert_eq!(
            callback_readout(Some(callback(128, 44_100)), Some(128)),
            "callback · 128 frames · 2.90 ms at 44100 hz"
        );
        assert_eq!(
            callback_readout(Some(callback(512, 48_000)), Some(128)),
            "callback · 512 frames · 10.67 ms at 48000 hz · requested 128"
        );
        assert_eq!(
            callback_readout(Some(callback(256, 48_000)), None),
            "callback · 256 frames · 5.33 ms at 48000 hz · device default"
        );
    }

    #[test]
    fn settings_never_estimate_a_callback_from_the_request() {
        for sample in [callback(128, 0), callback(0, 48_000)] {
            assert_eq!(
                callback_readout(Some(sample), None),
                "waiting for callback · device default"
            );
        }
        assert_eq!(
            callback_readout(None, None),
            "output inactive · device default"
        );
        assert_eq!(
            callback_readout(Some(CpuSample::default()), Some(128)),
            "waiting for callback · requested 128"
        );
        assert_eq!(
            callback_readout(None, Some(128)),
            "output inactive · requested 128"
        );
    }

    #[test]
    fn audio_device_state_tracks_dirty_apply_eligibility() {
        let mut state = State::new(None);
        state.loading = false;
        assert!(
            !state.can_apply(),
            "unchanged draft should not enable apply"
        );
        state.draft.buffer_size_frames = Some(256);
        assert!(state.can_apply(), "dirty draft enables apply");
        state.saving = true;
        assert!(!state.can_apply(), "saving disables apply");
    }
}
