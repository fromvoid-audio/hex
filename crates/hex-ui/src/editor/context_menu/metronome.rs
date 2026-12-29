//! Preview level changes immediately and save only the committed gesture.
use super::*;
use gpui::{AppContext, div, prelude::*, px};
use hex_engine::playback::{MetronomeSettings, MetronomeSound};
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlPresentation,
    NumericEventPhase, NumericScale, NumericSpec,
};

impl EditorView {
    pub(in crate::editor) fn open_metronome_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.audio_pub.metronome_settings;
        let config = NumericSpec::new(
            0.0,
            f64::from(MetronomeSettings::MAX_VOLUME),
            100.0,
            NumericScale::Linear,
            0,
            Some("%"),
        )
        .and_then(NumericSpec::with_integer_values)
        .and_then(|spec| {
            NumericControlConfig::new(
                "metronome-volume",
                "volume",
                NumericControlPresentation::HorizontalSlider,
                spec,
                f64::from(settings.volume_percent()),
                crate::theme::control_style(&*cx),
            )
        });
        let config = match config {
            Ok(config) => config,
            Err(error) => {
                self.error = Some(error.to_string().into());
                cx.notify();
                return;
            }
        };
        let volume = cx.new(|cx| {
            NumericControl::from_config(
                cx,
                config.with_device_gestures().with_revert_invalid_on_blur(),
            )
        });
        let generation = self.project_generation;
        let mut committed = settings.volume_percent();
        cx.subscribe(&volume, move |view, _, event: &NumericControlEvent, _| {
            if generation != view.project_generation || event.phase == NumericEventPhase::Begin {
                return;
            }
            let sound = view.audio_pub.metronome_settings.sound;
            let mut next = MetronomeSettings::new(sound, event.value as u16);
            if event.phase == NumericEventPhase::Commit {
                if view.save_metronome_settings(next) {
                    committed = next.volume_percent();
                } else {
                    next = MetronomeSettings::new(sound, committed);
                }
            }
            view.audio_pub.metronome_settings = next;
            view.sync_metronome_settings();
        })
        .detach();

        let choices = [
            (MetronomeSound::Wood, "wood"),
            (MetronomeSound::Click, "click"),
            (MetronomeSound::KickHat, "kick + hat"),
            (MetronomeSound::Custom, "custom · set from a scene"),
            (MetronomeSound::LowHigh, "low + high"),
            (
                MetronomeSound::Pattern(self.interaction.metronome_pattern.last_applied),
                "pattern…",
            ),
        ];
        let focus = cx.focus_handle();
        let previous_focus = window.focused(cx);
        focus.focus(window);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            position,
            icon_grid: None,
            selected: choices
                .iter()
                .position(|(sound, _)| *sound == settings.sound)
                .unwrap_or(0),
            focus,
            previous_focus,
            items: choices
                .into_iter()
                .map(|(sound, label)| MenuItem {
                    label,
                    swatch: None,
                    checked: sound == settings.sound,
                    action: EditorContextAction::Metronome {
                        sound,
                        custom_label: if sound == MetronomeSound::Custom {
                            self.audio_pub.scene_metronome.custom_label()
                        } else {
                            None
                        },
                        volume: volume.clone(),
                    },
                })
                .collect(),
        });
        cx.notify();
    }
}

pub(super) fn header(menu: &PopupMenu<EditorContextAction>) -> Option<(Div, f32)> {
    let EditorContextAction::Metronome { volume, .. } = &menu.items.first()?.action else {
        return None;
    };
    let height = 30.0;
    let header = div()
        .w_full()
        .h(px(height))
        .flex_shrink_0()
        .px(px(10.0))
        .flex()
        .flex_col()
        .justify_center()
        .child(volume.clone());
    Some((header, height))
}
