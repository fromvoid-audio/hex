//! Integrated Windows titlebar drag region and caption controls.
//!
//! macOS keeps its existing left-aligned compact controls in `editor::header`.
//! On Windows, transparent GPUI titlebars (`appears_transparent: true`) hide
//! the OS caption bar and rely on `WindowControlArea` hitboxes (`WM_NCHITTEST`)
//! for native dragging, Aero Snap, double-click maximize/restore, right-click
//! system menu, Windows 11 Snap Layouts, minimize, maximize/restore, and
//! `WM_CLOSE` delivery through `window.on_window_should_close`.
//!
//! Callers mount [`windows_drag_region`] as the first child of their top row,
//! call `.occlude()` on interactive controls inside that row on Windows so
//! client controls block `HTCAPTION`, and mount [`windows_caption_controls`]
//! as the last child of that row.
use gpui::{App, ClickEvent, Div, Stateful, Window};

#[cfg(target_os = "windows")]
use crate::theme;
#[cfg(target_os = "windows")]
use gpui::{WindowControlArea, div, prelude::*, px, rgb};

/// Width of each compact Windows caption button (minimize, maximize/restore, close).
pub(crate) const WINDOWS_CAPTION_BUTTON_WIDTH: f32 = 30.0;

/// Combined width of the three top-right Windows caption buttons.
pub(crate) const WINDOWS_CAPTION_WIDTH: f32 = WINDOWS_CAPTION_BUTTON_WIDTH * 3.0;

/// Top inset left clear of `WindowControlArea::Drag` while unmaximized so
/// GPUI's `WM_NCHITTEST` `HTTOP` top-edge resize border remains reachable.
#[cfg(any(target_os = "windows", test))]
pub(crate) const WINDOWS_TOP_RESIZE_INSET: f32 = 4.0;

/// Red hover background matching native Windows caption close buttons.
#[cfg(target_os = "windows")]
const WINDOWS_CLOSE_HOVER_BG: u32 = 0xc42b1c;
#[cfg(target_os = "windows")]
const WINDOWS_CLOSE_HOVER_FG: u32 = 0xffffff;

#[cfg(any(target_os = "windows", test))]
pub(crate) const fn drag_region_top_inset(is_maximized: bool) -> f32 {
    if is_maximized {
        0.0
    } else {
        WINDOWS_TOP_RESIZE_INSET
    }
}

/// Optional Windows `HTCAPTION` drag strip placed behind top-row controls.
///
/// Returns `None` on non-Windows targets so macOS and Linux layouts remain unchanged.
pub(crate) fn windows_drag_region(window: &Window, height: f32) -> Option<Div> {
    #[cfg(target_os = "windows")]
    {
        let top_inset = drag_region_top_inset(window.is_maximized());
        let drag_height = (height - top_inset).max(0.0);
        Some(
            div()
                .debug_selector(|| "window-drag-region".into())
                .absolute()
                .left_0()
                .right_0()
                .top(px(top_inset))
                .h(px(drag_height))
                .window_control_area(WindowControlArea::Drag),
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, height);
        None
    }
}

/// Optional Windows top-right caption buttons (minimize, maximize/restore, close).
///
/// In windowed/maximized modes, clicks flow through GPUI's native Win32
/// non-client handlers (`HTMINBUTTON`, `HTMAXBUTTON`, `HTCLOSE`), giving native
/// minimize, maximize/restore toggle, Windows 11 Snap Layouts on hover, and
/// `WM_CLOSE` routing through `window.on_window_should_close`.
///
/// While fullscreen, GPUI bypasses `WM_NCHITTEST` window-control areas, so each
/// button attaches a client-area click fallback (calling `on_fullscreen_close`
/// if provided, or `window.remove_window()` otherwise).
///
/// Returns `None` on non-Windows targets.
pub(crate) type FullscreenCloseHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub(crate) fn windows_caption_controls(
    window: &Window,
    height: f32,
    on_fullscreen_close: Option<FullscreenCloseHandler>,
) -> Option<Stateful<Div>> {
    #[cfg(target_os = "windows")]
    {
        let style = theme::action_style();
        let hover_bg = style.hover_background;
        let icon_color = theme::color(theme::PaletteRole::Muted);
        let hover_icon = style.hover_text.unwrap_or(style.text);
        let is_maximized = window.is_maximized();
        let is_fullscreen = window.is_fullscreen();

        let minimize = div()
            .id("window-control-minimize")
            .debug_selector(|| "window-control-minimize".into())
            .group("window-control-minimize")
            .occlude()
            .window_control_area(WindowControlArea::Min)
            .w(px(WINDOWS_CAPTION_BUTTON_WIDTH))
            .h(px(height))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(hover_bg)))
            .tooltip(|_, cx| {
                cx.new(|_| CaptionTooltip {
                    description: theme::text("minimize window"),
                })
                .into()
            })
            .child(
                div()
                    .w(px(9.0))
                    .h(px(1.0))
                    .bg(rgb(icon_color))
                    .group_hover("window-control-minimize", move |s| s.bg(rgb(hover_icon))),
            )
            .when(is_fullscreen, |btn| {
                btn.on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.minimize_window();
                })
            });

        let maximize_icon = if is_maximized || is_fullscreen {
            // Overlapping double-square restore glyph.
            let surface = theme::color(theme::PaletteRole::Surface);
            div()
                .relative()
                .size(px(9.0))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .size(px(7.0))
                        .border_t_1()
                        .border_r_1()
                        .border_color(rgb(icon_color))
                        .group_hover("window-control-maximize", move |s| {
                            s.border_color(rgb(hover_icon))
                        }),
                )
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .size(px(7.0))
                        .bg(rgb(surface))
                        .border_1()
                        .border_color(rgb(icon_color))
                        .group_hover("window-control-maximize", move |s| {
                            s.bg(rgb(hover_bg)).border_color(rgb(hover_icon))
                        }),
                )
        } else {
            div()
                .size(px(8.0))
                .border_1()
                .border_color(rgb(icon_color))
                .group_hover("window-control-maximize", move |s| {
                    s.border_color(rgb(hover_icon))
                })
        };

        let maximize = div()
            .id("window-control-maximize")
            .debug_selector(|| "window-control-maximize".into())
            .group("window-control-maximize")
            .occlude()
            .window_control_area(WindowControlArea::Max)
            .w(px(WINDOWS_CAPTION_BUTTON_WIDTH))
            .h(px(height))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(hover_bg)))
            .child(maximize_icon)
            .when(is_fullscreen, |btn| {
                btn.on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.toggle_fullscreen();
                })
            });

        let close = div()
            .id("window-control-close")
            .debug_selector(|| "window-control-close".into())
            .group("window-control-close")
            .occlude()
            .window_control_area(WindowControlArea::Close)
            .w(px(WINDOWS_CAPTION_BUTTON_WIDTH))
            .h(px(height))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(WINDOWS_CLOSE_HOVER_BG)))
            .tooltip(|_, cx| {
                cx.new(|_| CaptionTooltip {
                    description: theme::text("close window"),
                })
                .into()
            })
            .child(
                div()
                    .text_size(px(13.0))
                    .line_height(px(13.0))
                    .text_color(rgb(icon_color))
                    .group_hover("window-control-close", |s| {
                        s.text_color(rgb(WINDOWS_CLOSE_HOVER_FG))
                    })
                    .child(theme::text("×")),
            )
            .when(is_fullscreen, |btn| {
                btn.on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    if let Some(close_handler) = &on_fullscreen_close {
                        close_handler(event, window, cx);
                    } else {
                        window.remove_window();
                    }
                })
            });

        Some(
            div()
                .id("window-controls")
                .absolute()
                .right_0()
                .top_0()
                .h(px(height))
                .flex()
                .items_center()
                .children([minimize, maximize, close]),
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, height, on_fullscreen_close);
        None
    }
}

#[cfg(target_os = "windows")]
struct CaptionTooltip {
    description: gpui::SharedString,
}

#[cfg(target_os = "windows")]
impl gpui::Render for CaptionTooltip {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .border_1()
            .border_color(rgb(theme::color(theme::PaletteRole::Border)))
            .bg(rgb(theme::color(theme::PaletteRole::Raised)))
            .font_family(theme::FONT_FAMILY)
            .text_xs()
            .text_color(rgb(theme::color(theme::PaletteRole::Text)))
            .child(self.description.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme;

    #[test]
    fn drag_region_inset_preserves_top_resize_edge_only_while_unmaximized() {
        assert_eq!(drag_region_top_inset(false), WINDOWS_TOP_RESIZE_INSET);
        assert_eq!(drag_region_top_inset(true), 0.0);
        assert_eq!(WINDOWS_CAPTION_WIDTH, WINDOWS_CAPTION_BUTTON_WIDTH * 3.0);
        #[cfg(target_os = "windows")]
        const {
            assert!(theme::TITLEBAR_TRAILING_INSET > WINDOWS_CAPTION_WIDTH);
        }
        #[cfg(not(target_os = "windows"))]
        assert_eq!(theme::TITLEBAR_TRAILING_INSET, 8.0);
    }
}
