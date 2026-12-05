//! View-owned vertical fader-section resizing for the Console mixer.
//!
//! Uses `hex_widgets::SplitterInput` for captured vertical drag resizing;
//! cancellation (Escape, blur, mode/window/project change) restores the prior
//! height. Double-clicking the divider resets faders to the default height.
//! No canonical project edits are emitted.
use super::{EditorMode, EditorView};
use crate::theme;
use gpui::{Context, IntoElement, MouseButton, MouseDownEvent, Window, div, prelude::*, px, rgb};
use hex_ui_model::console_mixer_layout::{
    DEFAULT_FADER_HEIGHT, MAX_FADER_HEIGHT, RESIZE_HANDLE_HEIGHT, clamp_fader_height,
    max_fader_height_for_body,
};
use hex_widgets::{
    SplitterAxis, SplitterEvent, SplitterGesture, SplitterHandleConfig, SplitterInput,
};

pub(in crate::editor) struct State {
    fader_height: f32,
    max_fader_height: f32,
    resize: Option<Resize>,
}

struct Resize {
    gesture: SplitterGesture,
    start_height: f32,
    generation: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            fader_height: DEFAULT_FADER_HEIGHT,
            max_fader_height: MAX_FADER_HEIGHT,
            resize: None,
        }
    }
}

impl State {
    pub(super) fn is_active(&self) -> bool {
        self.resize.is_some()
    }

    pub(super) fn update_max_height(
        &mut self,
        body_height: f32,
        header_height: f32,
        sections_above_fader: f32,
    ) {
        if body_height.is_finite() && body_height > 0.0 {
            self.max_fader_height =
                max_fader_height_for_body(body_height, header_height, sections_above_fader);
        }
    }

    pub(super) fn fader_height(&self) -> f32 {
        clamp_fader_height(self.fader_height, Some(self.max_fader_height))
    }

    pub(super) fn reset_default(&mut self) {
        self.fader_height = DEFAULT_FADER_HEIGHT;
    }
}

impl EditorView {
    pub(super) fn console_mixer_fader_height(&self) -> f32 {
        self.session_grid.mixer_resize.fader_height()
    }

    pub(super) fn cancel_console_mixer_resize(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(resize) = self.session_grid.mixer_resize.resize.take() else {
            return false;
        };
        self.session_grid.mixer_resize.fader_height = resize.start_height;
        cx.notify();
        true
    }

    pub(super) fn reconcile_console_mixer_resize(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .session_grid
            .mixer_resize
            .resize
            .as_ref()
            .is_some_and(|resize| {
                resize.generation != self.project_generation
                    || !resize.gesture.matches_window(window)
                    || self.mode != EditorMode::Session
                    || !self.focus.is_focused(window)
            })
        {
            self.cancel_console_mixer_resize(cx);
        }
    }

    fn resize_console_mixer(
        &mut self,
        delta: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.reconcile_console_mixer_resize(window, cx);
        let Some(resize) = self.session_grid.mixer_resize.resize.as_ref() else {
            return false;
        };
        if !delta.is_finite() {
            return self.cancel_console_mixer_resize(cx);
        }
        // Dragging upward produces a negative vertical delta and grows the faders.
        let requested = resize.start_height - delta;
        if !requested.is_finite() {
            return self.cancel_console_mixer_resize(cx);
        }
        self.session_grid.mixer_resize.fader_height = clamp_fader_height(
            requested,
            Some(self.session_grid.mixer_resize.max_fader_height),
        );
        cx.notify();
        true
    }

    pub(super) fn console_mixer_splitter_input(&self, cx: &Context<Self>) -> SplitterInput<Self> {
        SplitterInput::new(
            cx.entity(),
            |view| {
                view.session_grid
                    .mixer_resize
                    .resize
                    .as_ref()
                    .map(|resize| resize.gesture)
            },
            Self::console_mixer_splitter_event,
        )
    }

    pub(super) fn console_mixer_splitter_event(
        &mut self,
        event: SplitterEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event {
            SplitterEvent::Begin(gesture) => {
                if self.mode != EditorMode::Session {
                    return false;
                }
                self.cancel_clip_detail_resize(cx);
                self.cancel_project_spectrum_resize(cx);
                window.focus(&self.focus);
                let start_height = self.console_mixer_fader_height();
                self.session_grid.mixer_resize.resize = Some(Resize {
                    gesture,
                    start_height,
                    generation: self.project_generation,
                });
                cx.notify();
                true
            }
            SplitterEvent::Change(delta) | SplitterEvent::Commit(delta) => {
                if self.session_grid.mixer_resize.resize.is_none() {
                    return false;
                }
                self.resize_console_mixer(delta, window, cx);
                if matches!(event, SplitterEvent::Commit(_)) {
                    self.session_grid.mixer_resize.resize = None;
                    cx.notify();
                }
                true
            }
            SplitterEvent::Cancel(_) => self.cancel_console_mixer_resize(cx),
        }
    }

    pub(super) fn console_mixer_resize_handle(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let active = self.session_grid.mixer_resize.is_active();
        let border = theme::color_in(active_theme, theme::PaletteRole::Border);
        let grip = if active {
            theme::color_in(active_theme, theme::PaletteRole::Primary)
        } else {
            theme::color_in(active_theme, theme::PaletteRole::Muted)
        };
        let config = SplitterHandleConfig::new(
            SplitterAxis::Vertical,
            RESIZE_HANDLE_HEIGHT,
            theme::color_in(active_theme, theme::PaletteRole::Background),
        )
        .unwrap_or_else(|| SplitterHandleConfig::thin(SplitterAxis::Vertical, border));
        self.console_mixer_splitter_input(cx)
            .handle(id.into(), config)
            .border_t_1()
            .border_b_1()
            .border_color(rgb(border))
            .flex()
            .items_center()
            .justify_center()
            .hover(move |style| {
                style.bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Raised,
                )))
            })
            .tooltip(|_, cx| {
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text("drag to resize faders · double-click to reset"),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    if event.click_count >= 2 {
                        cx.stop_propagation();
                        view.session_grid.mixer_resize.resize = None;
                        view.session_grid.mixer_resize.reset_default();
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .w(px(36.0))
                    .h(px(1.5))
                    .rounded(px(1.0))
                    .bg(rgb(grip))
                    .opacity(if active { 1.0 } else { 0.55 }),
            )
    }

    pub(super) fn console_mixer_pointer_events(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.console_mixer_splitter_input(cx).pointer_layer()
    }
}
