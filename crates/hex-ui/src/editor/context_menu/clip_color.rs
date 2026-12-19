//! Clip-local color draft. The popup owns the picker until apply or dismissal.
use super::*;
use gpui::{AppContext, Entity, div, prelude::*, px, rgb};
use hex_widgets::{ColorPicker, ColorPickerConfig, ColorPickerEvent, RgbColor};

#[derive(Clone)]
pub(in crate::editor) enum ClipColorChoice {
    Open,
    Apply(Entity<ColorPicker>),
    Track,
}

impl EditorView {
    pub(super) fn open_clip_color_picker(
        &mut self,
        track: TrackId,
        clip: ClipId,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let (Some(owner), Some(flavor)) =
            (state.project.track(track), state.project.clip_flavor(clip))
        else {
            return;
        };
        let theme = crate::theme::ActiveTheme::get(cx);
        let [_, r, g, b] =
            crate::theme::clip_fill(theme, owner.color(), flavor, false).to_be_bytes();
        let config = match ColorPickerConfig::new(
            "clip-color",
            RgbColor::new(r, g, b),
            0.0,
            crate::theme::control_style(&*cx),
        ) {
            Ok(config) => config,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        let picker = cx.new(|cx| ColorPicker::from_config(cx, config));
        cx.subscribe(&picker, |_, _, _: &ColorPickerEvent, cx| cx.notify())
            .detach();
        let Some(menu) = self.interaction.context_menu.as_mut() else {
            return;
        };
        let action = |choice| EditorContextAction::ClipColor {
            generation: self.project_generation,
            track,
            clip,
            choice,
        };
        menu.selected = 0;
        menu.scroll = gpui::ScrollHandle::new();
        menu.items = vec![
            MenuItem {
                label: "apply color",
                swatch: None,
                checked: false,
                action: action(ClipColorChoice::Apply(picker)),
            },
            MenuItem {
                label: "use track color",
                swatch: Some(crate::theme::clip_fill(
                    theme,
                    owner.color(),
                    ClipFlavor::Muted,
                    false,
                )),
                checked: flavor == ClipFlavor::Muted,
                action: action(ClipColorChoice::Track),
            },
        ];
        cx.notify();
    }
}

pub(super) fn header(menu: &PopupMenu<EditorContextAction>, cx: &gpui::App) -> Option<(Div, f32)> {
    let EditorContextAction::ClipColor {
        choice: ClipColorChoice::Apply(picker),
        ..
    } = &menu.items.first()?.action
    else {
        return None;
    };
    let color = picker.read(cx).color().packed();
    let height = 172.0;
    let header = div()
        .w_full()
        .h(px(height))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .w(px(180.0))
                .h(px(32.0))
                .flex()
                .items_center()
                .justify_between()
                .child(crate::theme::text("clip color"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().size(px(14.0)).bg(rgb(color)))
                        .child(crate::theme::text(format!("#{color:06x}"))),
                ),
        )
        .child(picker.clone());
    Some((header, height))
}
