//! Shared visual grouping for the audio and MIDI detail editors.
use super::{EditorView, clip_detail_resize};
use crate::theme::{self, PaletteRole};
use gpui::{Context, Div, Stateful, div, prelude::*, px, rgb};

pub(super) const TOOLBAR_HEIGHT: f32 = 28.;

#[derive(Clone, Copy)]
pub(super) enum Content {
    Audio,
    ConsoleAudio,
    Midi,
}

impl EditorView {
    /// The inspector, divider and timeline have one layout and one resize
    /// gesture. Each content type supplies its own controls and canvas.
    pub(super) fn clip_editor_frame(
        &self,
        kind: Content,
        height: f32,
        inspector: Stateful<Div>,
        timeline: impl IntoElement,
        cx: &Context<Self>,
    ) -> Div {
        let palette = theme::ActiveTheme::get(cx);
        let border = rgb(palette.color(PaletteRole::Border));
        let (id, frame) = match kind {
            Content::Audio => ("audio-inspector-resize", "arrangement-audio-clip-view"),
            Content::ConsoleAudio => ("audio-inspector-resize", "session-audio-clip-view"),
            Content::Midi => ("midi-inspector-resize", "midi-clip-view"),
        };
        let divider = self
            .inspector_splitter_input(cx)
            .handle(
                id.into(),
                hex_widgets::SplitterHandleConfig::thin(
                    hex_widgets::SplitterAxis::Horizontal,
                    theme::workspace_gutter_fill(palette),
                ),
            )
            .w(px(clip_detail_resize::DIVIDER))
            .hover(|style| style.bg(border));
        div()
            .flex()
            .flex_shrink_0()
            .w_full()
            .h(px(height))
            .bg(rgb(palette.color(PaletteRole::Surface)))
            .border_t_1()
            .border_color(border)
            .debug_selector(move || frame.into())
            .child(inspector)
            .child(divider)
            .child(timeline)
    }

    pub(super) fn clip_editor_inspector(
        &self,
        kind: Content,
        width: f32,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let id = match kind {
            Content::Audio => "arrangement-audio-controls",
            Content::ConsoleAudio => "session-audio-controls",
            Content::Midi => "midi-source-controls",
        };
        div()
            .id(id)
            .w(px(width))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .h_full()
            .bg(rgb(theme::ActiveTheme::get(cx).color(PaletteRole::Raised)))
            .debug_selector(move || id.into())
    }

    pub(super) fn clip_editor_title(
        &self,
        kind: Content,
        fill: u32,
        active: bool,
        cx: &Context<Self>,
    ) -> Div {
        let id = match kind {
            Content::Audio => "audio-clip-title",
            Content::ConsoleAudio => "session-audio-clip-title",
            Content::Midi => "midi-clip-title",
        };
        div()
            .h(px(TOOLBAR_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .bg(rgb(fill))
            .text_color(rgb(theme::clip_activity_text(
                theme::ActiveTheme::get(cx),
                fill,
                active,
            )))
            .text_xs()
            .debug_selector(move || id.into())
            .children(self.clip_automation_button(cx))
    }
}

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
