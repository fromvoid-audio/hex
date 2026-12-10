//! Audio input device discovery, settings controls, and software monitoring config.
use super::EditorView;
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px, rgb};
#[cfg(not(test))]
use hex_audio::input_devices::input_devices_on_control;
use hex_audio::input_devices::{InputDevice, InputDeviceId};

fn input_device_display_name(device: &InputDevice, duplicate_name: bool) -> String {
    if duplicate_name {
        format!("{} · {}", device.name, device.id)
    } else {
        device.name.clone()
    }
}

impl EditorView {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn toggle_audio_arm(
        &mut self,
        track: hex_project::TrackId,
        generation: u64,
    ) {
        self.toggle_track_arm(track, generation, false);
    }

    pub(in crate::editor) fn refresh_audio_input_devices(&mut self, cx: &mut Context<Self>) {
        if self.recording.audio.listing_inputs {
            return;
        }
        self.recording.audio.listing_inputs = true;
        self.recording.audio.input_scan_error = None;
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    {
                        Ok::<Vec<InputDevice>, String>(Vec::new())
                    }
                    #[cfg(not(test))]
                    {
                        input_devices_on_control()
                            .map(|snapshot| snapshot.devices().to_vec())
                            .map_err(|error| error.to_string())
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.recording.audio.listing_inputs = false;
                match result {
                    Ok(inputs) => view.apply_scanned_audio_inputs(inputs),
                    Err(error) => {
                        view.recording.audio.input_scan_error = Some(format!(
                            "could not scan audio inputs · {}",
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

    pub(in crate::editor) fn apply_scanned_audio_inputs(&mut self, inputs: Vec<InputDevice>) {
        self.recording.audio.input_devices = inputs;
        self.recording.audio.input_devices_probed = true;
        self.recording.audio.input_scan_error = None;
        if let Some((id, name)) = &self.recording.audio.input
            && !self
                .recording
                .audio
                .input_devices
                .iter()
                .any(|device| &device.id == id)
        {
            self.recording.audio.input_scan_error = Some(format!(
                "selected audio input is unavailable · {}",
                hex_session::service::text::verbatim(name)
            ));
        }
    }

    pub(in crate::editor) fn select_audio_input(
        &mut self,
        id: Option<InputDeviceId>,
        name: gpui::SharedString,
    ) {
        if self.recording.audio.blocks_edits() {
            self.recording.audio.input_scan_error =
                Some("finish audio recording before changing audio input".into());
            self.error = Some("finish audio recording before changing audio input".into());
            return;
        }
        self.recording.audio.input = id.map(|id| (id, name.clone()));
        self.recording.audio.input_scan_error = None;
        self.recording.audio.paused_input.user_changed_target();
        self.error = None;
        self.status = format!(
            "audio input · {}",
            hex_session::service::text::verbatim(&name)
        );
        self.wake_poll();
    }

    pub(in crate::editor) fn set_software_monitor(&mut self, enabled: bool) {
        if self.recording.audio.blocks_edits() {
            let reason = "finish audio recording before changing monitoring";
            self.recording.audio.input_scan_error = Some(reason.into());
            self.error = Some(reason.into());
            return;
        }
        if self.recording.audio.software_monitor == enabled {
            return;
        }
        self.recording.audio.software_monitor = enabled;
        self.recording.audio.input_scan_error = None;
        self.recording.audio.paused_input.user_changed_target();
        self.status = if enabled {
            "software monitoring enabled"
        } else {
            "hardware monitoring during recording"
        }
        .into();
        self.wake_poll();
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn toggle_software_monitor(&mut self) {
        self.set_software_monitor(!self.recording.audio.software_monitor);
    }

    pub(in crate::editor) fn audio_input_settings_row(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::control_style(active_theme);
        let recorder = &self.recording.audio;
        let interactive = !recorder.blocks_edits();
        let active_input_readout = if recorder.input.is_some() {
            format!(
                "input · {}",
                hex_session::service::text::verbatim(recorder.input_label())
            )
        } else {
            "input · system default".into()
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(div().text_xs().child(theme::text("audio input")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("audio input active readout")
                            .debug_selector(|| "audio input active readout".into())
                            .text_xs()
                            .text_color(rgb(style.muted))
                            .child(theme::text(active_input_readout)),
                    )
                    .child(
                        hex_widgets::action(
                            theme::text(if recorder.listing_inputs {
                                "scanning…"
                            } else {
                                "refresh"
                            }),
                            theme::action_style(active_theme),
                        )
                        .id("refresh audio inputs")
                        .debug_selector(|| "refresh audio inputs".into())
                        .px(px(4.0))
                        .text_xs()
                        .opacity(if recorder.listing_inputs { 0.45 } else { 1.0 })
                        .on_click(
                            cx.listener(|view, _, _, cx| view.refresh_audio_input_devices(cx)),
                        ),
                    ),
            );

        let mut name_counts = std::collections::HashMap::<&str, usize>::new();
        for device in &recorder.input_devices {
            *name_counts.entry(device.name.as_str()).or_default() += 1;
        }
        let selected_id = recorder.input.as_ref().map(|(id, _)| id);
        let mut device_buttons = Vec::new();
        device_buttons.push(
            hex_widgets::action(
                theme::text("system default"),
                theme::action_style(active_theme),
            )
            .id("audio input system default")
            .debug_selector(|| "audio input system default".into())
            .border_1()
            .border_color(rgb(if selected_id.is_none() {
                style.accent
            } else {
                style.border
            }))
            .px(px(4.0))
            .text_xs()
            .opacity(if interactive { 1.0 } else { 0.45 })
            .on_click(cx.listener(|view, _, _, cx| {
                view.select_audio_input(None, "system default".into());
                cx.notify();
            })),
        );

        for (index, device) in recorder.input_devices.iter().enumerate() {
            let duplicate = name_counts.get(device.name.as_str()).copied().unwrap_or(0) > 1;
            let display_name = input_device_display_name(device, duplicate);
            let selected = selected_id == Some(&device.id);
            let device_id = device.id.clone();
            let select_name: gpui::SharedString = display_name.clone().into();
            let id = format!("audio input device {index}");
            device_buttons.push(
                hex_widgets::action(
                    theme::text(hex_session::service::text::verbatim(&display_name)),
                    theme::action_style(active_theme),
                )
                .id(gpui::SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .border_1()
                .border_color(rgb(if selected { style.accent } else { style.border }))
                .px(px(4.0))
                .text_xs()
                .opacity(if interactive { 1.0 } else { 0.45 })
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.select_audio_input(Some(device_id.clone()), select_name.clone());
                    cx.notify();
                })),
            );
        }

        if let Some((pinned_id, pinned_name)) = &recorder.input
            && recorder.input_devices_probed
            && !recorder
                .input_devices
                .iter()
                .any(|device| &device.id == pinned_id)
        {
            device_buttons.push(
                hex_widgets::action(
                    theme::text(format!(
                        "unavailable · {}",
                        hex_session::service::text::verbatim(pinned_name)
                    )),
                    theme::action_style(active_theme),
                )
                .id("audio input unavailable selected")
                .debug_selector(|| "audio input unavailable selected".into())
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

        let monitoring_buttons = [(false, "hardware"), (true, "software")].map(|(soft, label)| {
            let selected = recorder.software_monitor == soft;
            let id = format!("audio monitoring {label}");
            hex_widgets::action(theme::text(label), theme::action_style(active_theme))
                .id(gpui::SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .border_1()
                .border_color(rgb(if selected { style.accent } else { style.border }))
                .px(px(4.0))
                .text_xs()
                .opacity(if interactive { 1.0 } else { 0.45 })
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.set_software_monitor(soft);
                    cx.notify();
                }))
        });
        let monitoring_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(style.muted))
                    .child(theme::text("monitoring")),
            )
            .children(monitoring_buttons)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(style.muted))
                    .child(theme::text(if recorder.software_monitor {
                        "routes armed input through hex"
                    } else {
                        "hardware monitoring during recording"
                    })),
            );

        div()
            .debug_selector(|| "settings audio input".into())
            .flex()
            .flex_col()
            .gap(px(4.0))
            .children([header, devices_row, monitoring_row])
            .when_some(recorder.input_scan_error.as_deref(), |row, reason| {
                row.child(
                    div()
                        .id("audio input settings error")
                        .debug_selector(|| "audio input settings error".into())
                        .text_xs()
                        .child(theme::text(reason)),
                )
            })
    }
}
