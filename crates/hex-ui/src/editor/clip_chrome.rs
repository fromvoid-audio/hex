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

pub(super) const SWITCH_WIDTH: f32 = 44.;

pub(super) fn switch_config(
    id: &'static str,
    label: &'static str,
    checked: bool,
    palette: theme::ActiveTheme,
) -> Result<hex_widgets::ToggleConfig, &'static str> {
    hex_widgets::ToggleConfig::new(
        id,
        theme::text(label),
        checked,
        theme::control_style(palette),
    )
    .map(|config| config.with_appearance(hex_widgets::ToggleAppearance::CompactButton))
}

/// Audio controls with pending numeric edits retain their own focus and
/// receipt owner. The other clip switches keep the same widget in the window.
pub(super) fn loop_toggle(
    selector: &'static str,
    checked: bool,
    busy: bool,
    change: impl Fn(&hex_widgets::ToggleChanged, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id((selector, 0_u64))
        .flex_shrink_0()
        .w(px(SWITCH_WIDTH))
        .max_w_full()
        .child(LoopToggle {
            selector,
            checked,
            busy,
            change: Box::new(change),
        })
}

type LoopChange = dyn Fn(&hex_widgets::ToggleChanged, &mut gpui::Window, &mut gpui::App);

#[derive(IntoElement)]
struct LoopToggle {
    selector: &'static str,
    checked: bool,
    busy: bool,
    change: Box<LoopChange>,
}

impl gpui::RenderOnce for LoopToggle {
    fn render(self, window: &mut gpui::Window, cx: &mut gpui::App) -> impl IntoElement {
        let palette = theme::ActiveTheme::get(cx);
        let Ok(config) = switch_config(self.selector, "loop", self.checked, palette) else {
            return div();
        };
        let binding = window.use_keyed_state(self.selector, cx, |_, cx| {
            let toggle = cx.new(|cx| hex_widgets::Toggle::from_config(cx, config));
            (toggle, None)
        });
        let toggle = binding.read(cx).0.clone();
        toggle.update(cx, |toggle, cx| {
            toggle.set_checked(self.checked, cx);
            toggle.set_availability(
                hex_widgets::ControlAvailability::for_edit(true, self.busy),
                cx,
            );
            toggle.set_tab_navigation(true, cx);
            let _ = toggle.set_external_style(theme::control_style(palette), cx);
        });
        // The widget survives a redraw. Its edit must always use the current
        // clip, generation and revision supplied by the owning editor.
        let sub = window.subscribe(&toggle, cx, move |_, event, window, cx| {
            (self.change)(event, window, cx);
        });
        binding.update(cx, |binding, _| binding.1 = Some(sub));
        div().child(toggle)
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn clip_loop_switches_share_compact_geometry_and_state_colors(cx: &mut gpui::TestAppContext) {
    use crate::editor::{clip_view_ui_test, midi_canvas::creation_tests};
    use gpui::{VisualTestContext, size};

    let check = |visual: &mut VisualTestContext, selector: &'static str, enabled: bool| {
        let control = theme::control_style(&*visual);
        let expected = if enabled {
            control.accent
        } else {
            control.surface
        };
        let toggle = visual.debug_bounds(selector).expect("loop button");
        assert_eq!(toggle.size, size(px(44.), px(14.)));
        assert_eq!(
            visual.rendered_background(selector),
            Some(rgb(expected).into())
        );
    };
    {
        let cx = &mut cx.new_app();
        let (handle, editor, _, clip) = clip_view_ui_test::audio_detail_fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let enabled = editor.read_with(&visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .looping()
        });
        check(&mut visual, "audio-clip-loop-toggle", enabled);
    }
    {
        let cx = &mut cx.new_app();
        let (mut visual, editor, _environment, clip) = creation_tests::fixture(cx);
        let enabled = editor.read_with(&visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .looping()
        });
        for width in [960., 1280.] {
            visual.simulate_resize(size(px(width), px(800.)));
            visual.run_until_parked();
            check(&mut visual, "midi-source-loop-toggle", enabled);
        }
    }
}
