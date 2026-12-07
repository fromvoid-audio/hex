//! Audio input device discovery, selection menu, and software monitoring toggle.
use super::EditorView;
use hex_audio::input_devices::{InputDevice, InputDeviceId, input_devices_on_control};

impl EditorView {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn toggle_audio_arm(
        &mut self,
        track: hex_project::TrackId,
        generation: u64,
    ) {
        self.toggle_track_arm(track, generation, false);
    }

    pub(super) fn can_show_audio_input_menu(&self) -> bool {
        !self.recording.audio.blocks_edits()
            && !self.has_blocking_overlay()
            && !self.persistence.close_prompt_open
    }

    pub(in crate::editor) fn open_audio_input_menu(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if !self.can_show_audio_input_menu() || self.recording.audio.listing_inputs {
            return;
        }
        self.recording.audio.listing_inputs = true;
        self.status = "scanning audio inputs".into();
        let position = window.mouse_position();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { input_devices_on_control() })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.recording.audio.listing_inputs = false;
                match result {
                    Ok(inputs) if view.can_show_audio_input_menu() => {
                        view.show_audio_input_menu(inputs.devices().to_vec(), position, window, cx);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        view.error = Some(format!("audio input scan failed · {error}").into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::editor) fn show_audio_input_menu(
        &mut self,
        inputs: Vec<InputDevice>,
        position: gpui::Point<gpui::Pixels>,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if !self.can_show_audio_input_menu() {
            return;
        }
        use crate::context_menu::{MenuItem, PopupMenu};
        use crate::editor::context_menu::EditorContextAction;
        let focus = cx.focus_handle();
        let previous_focus = window.focused(cx);
        focus.focus(window);
        let selected = self.recording.audio.input.as_ref().map(|(id, _)| id);
        if let Some((id, name)) = &self.recording.audio.input
            && !inputs.iter().any(|device| &device.id == id)
        {
            self.error = Some(
                format!(
                    "selected audio input is unavailable · {}",
                    hex_session::service::text::verbatim(name)
                )
                .into(),
            );
        }
        let mut items = vec![MenuItem {
            label: "system default",
            swatch: None,
            checked: selected.is_none(),
            action: EditorContextAction::AudioInput {
                id: None,
                name: "system default".into(),
            },
        }];
        let mut counts = std::collections::HashMap::<&str, usize>::new();
        for device in &inputs {
            *counts.entry(&device.name).or_default() += 1;
        }
        items.extend(inputs.iter().map(|device| {
            let name = if counts.get(device.name.as_str()).copied().unwrap_or(0) > 1 {
                format!("{} · {}", device.name, device.id)
            } else {
                device.name.clone()
            };
            MenuItem {
                label: "audio input",
                swatch: None,
                checked: selected == Some(&device.id),
                action: EditorContextAction::AudioInput {
                    id: Some(device.id.clone()),
                    name: name.into(),
                },
            }
        }));
        let selected = items.iter().position(|item| item.checked).unwrap_or(0);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            position,
            icon_grid: None,
            selected,
            focus,
            previous_focus,
            items,
        });
        self.status = "choose audio input".into();
    }

    pub(in crate::editor) fn select_audio_input(
        &mut self,
        id: Option<InputDeviceId>,
        name: gpui::SharedString,
    ) {
        if self.recording.audio.blocks_edits() {
            return;
        }
        self.recording.audio.input = id.map(|id| (id, name.clone()));
        self.recording.audio.paused_input.user_changed_target();
        self.error = None;
        self.status = format!(
            "audio input · {}",
            hex_session::service::text::verbatim(&name)
        );
        self.wake_poll();
    }

    pub(in crate::editor) fn toggle_software_monitor(&mut self) {
        if self.recording.audio.blocks_edits() {
            self.error = Some("finish audio recording before changing monitoring".into());
            return;
        }
        self.recording.audio.software_monitor = !self.recording.audio.software_monitor;
        self.recording.audio.paused_input.user_changed_target();
        self.status = if self.recording.audio.software_monitor {
            "software monitoring enabled"
        } else {
            "hardware monitoring during recording"
        }
        .into();
        self.wake_poll();
    }
}
