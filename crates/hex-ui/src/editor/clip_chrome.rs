//! Shared visual grouping for the audio and MIDI detail editors.
use crate::theme::{self, PaletteRole};
use gpui::{Div, Stateful, div, prelude::*, px, rgb};

pub(super) fn toolbar(id: &'static str, height: f32) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(height))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(3.))
        .overflow_x_scroll()
        .debug_selector(move || id.into())
}

pub(super) fn divider(theme: impl theme::ThemeSource) -> Div {
    div()
        .w(px(1.))
        .h(px(14.))
        .mx(px(3.))
        .flex_shrink_0()
        .bg(rgb(theme.active_theme().color(PaletteRole::Border)))
}

pub(super) fn label(theme: impl theme::ThemeSource, label: &'static str) -> Div {
    let palette = theme.active_theme();
    div()
        .flex_shrink_0()
        .text_xs()
        .text_color(rgb(theme::readable_text(
            palette.color(PaletteRole::Surface),
            palette.color(PaletteRole::Muted),
        )))
        .child(theme::text(label))
}

pub(super) fn mode_style(
    theme: impl theme::ThemeSource,
    selected: bool,
) -> hex_widgets::ActionStyle {
    let palette = theme.active_theme();
    if !selected {
        return theme::action_style(palette);
    }
    let control = theme::control_style(palette);
    hex_widgets::ActionStyle {
        background: control.accent,
        text: control.accent_text,
        hover_background: control.accent,
        hover_text: Some(control.accent_text),
    }
}
