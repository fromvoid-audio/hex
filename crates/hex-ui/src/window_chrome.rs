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
//!
//! [`windows_drag_region`] itself also calls `.occlude()` so clicking empty
//! titlebar space never bubbles into a root `.track_focus(...)` handler (which
//! calls `window.prevent_default()` and would otherwise cause GPUI's
//! `WM_NCLBUTTONDOWN` handler to swallow `HTCAPTION` before `DefWindowProcW`).
//!
//! Cached views (such as `EditorView` hosted under `EditorWindowRoot`) pass a
//! shared [`WindowsControlHitboxCache`] so `EditorWindowRoot` replays the
//! retained `(WindowControlArea, Hitbox)` entries on cached frames, matching
//! the hitboxes GPUI's `reuse_prepaint` already restores.
use crate::theme;
use gpui::{AnyElement, App, ClickEvent, Div, Stateful, Window};

#[cfg(target_os = "windows")]
use gpui::{Hitbox, HitboxBehavior, WindowControlArea, canvas, div, prelude::*, px, rgb};
#[cfg(all(test, feature = "ui-test-support", target_os = "windows"))]
use std::cell::Cell;
#[cfg(target_os = "windows")]
use std::{cell::RefCell, rc::Rc};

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

pub(crate) type FullscreenCloseHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Per-window cache of `(WindowControlArea, Hitbox)` entries for views hosted
/// inside `AnyView::cached(...)`.
///
/// GPUI's `reuse_prepaint` restores cached `Hitbox`es (preserving their exact
/// `HitboxId`s), while `reuse_paint` does not replay `window_control_hitboxes`.
/// An uncached root (such as `EditorWindowRoot`) calls [`Self::begin_frame`]
/// before rendering the cached child and mounts [`Self::replay_if_cached`]
/// after it so `WM_NCHITTEST` retains every window control area across 60 Hz
/// cached frames.
#[derive(Clone, Default)]
pub(crate) struct WindowsControlHitboxCache {
    #[cfg(target_os = "windows")]
    state: Rc<RefCell<WindowsControlHitboxState>>,
}

#[cfg(target_os = "windows")]
#[derive(Default)]
struct WindowsControlHitboxState {
    painted_this_frame: bool,
    hitboxes: Vec<(WindowControlArea, Hitbox)>,
    #[cfg(all(test, feature = "ui-test-support"))]
    replayed_last_frame: Cell<bool>,
}

impl WindowsControlHitboxCache {
    /// Mark the start of an uncached root render pass. Does not clear retained
    /// hitboxes so a subsequent cache hit can replay them intact.
    pub(crate) fn begin_frame(&self) {
        #[cfg(target_os = "windows")]
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.painted_this_frame = false;
        }
    }

    #[cfg(target_os = "windows")]
    fn record_painted(&self, area: WindowControlArea, hitbox: Hitbox) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            if !state.painted_this_frame {
                state.hitboxes.clear();
                state.painted_this_frame = true;
            }
            state.hitboxes.push((area, hitbox));
        }
    }

    /// Uncached sibling element mounted after a cached child view to re-insert
    /// retained `WindowControlArea` hitboxes whenever the child replayed from cache.
    pub(crate) fn replay_if_cached(&self) -> Option<AnyElement> {
        #[cfg(target_os = "windows")]
        {
            let state = Rc::clone(&self.state);
            Some(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        if let Ok(state) = state.try_borrow() {
                            if !state.painted_this_frame {
                                for (area, hitbox) in &state.hitboxes {
                                    window.insert_window_control_hitbox(*area, hitbox.clone());
                                }
                                #[cfg(all(test, feature = "ui-test-support"))]
                                state.replayed_last_frame.set(true);
                            } else {
                                #[cfg(all(test, feature = "ui-test-support"))]
                                state.replayed_last_frame.set(false);
                            }
                        }
                    },
                )
                .absolute()
                .size_0()
                .into_any_element(),
            )
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    }

    #[cfg(all(test, feature = "ui-test-support", target_os = "windows"))]
    pub(crate) fn cached_areas(&self) -> Vec<WindowControlArea> {
        self.state
            .borrow()
            .hitboxes
            .iter()
            .map(|(area, _)| *area)
            .collect()
    }

    #[cfg(all(test, feature = "ui-test-support", target_os = "windows"))]
    pub(crate) fn hit_test(&self, window: &Window) -> Option<WindowControlArea> {
        self.state
            .borrow()
            .hitboxes
            .iter()
            .find_map(|(area, hitbox)| hitbox.is_hovered(window).then_some(*area))
    }

    #[cfg(all(test, feature = "ui-test-support", target_os = "windows"))]
    pub(crate) fn replayed_last_frame(&self) -> bool {
        self.state.borrow().replayed_last_frame.get()
    }
}

#[cfg(target_os = "windows")]
fn window_control_area_layer(
    area: WindowControlArea,
    cache: Option<&WindowsControlHitboxCache>,
) -> AnyElement {
    let cache = cache.cloned();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.insert_window_control_hitbox(area, hitbox.clone());
            if let Some(cache) = &cache {
                cache.record_painted(area, hitbox);
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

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
/// Calls `.occlude()` so empty top-bar clicks do not bubble into a root
/// `.track_focus(...)` handler and call `window.prevent_default()`, which would
/// prevent GPUI's `WM_NCLBUTTONDOWN` handler from delegating `HTCAPTION` to
/// `DefWindowProcW`. Interactive controls painted after this strip call
/// `.occlude()` so they still take priority over dragging.
///
/// Returns `None` on non-Windows targets so macOS and Linux layouts remain unchanged.
pub(crate) fn windows_drag_region(
    window: &Window,
    height: f32,
    cache: Option<&WindowsControlHitboxCache>,
) -> Option<Div> {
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
                .occlude()
                .child(window_control_area_layer(WindowControlArea::Drag, cache)),
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, height, cache);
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
pub(crate) fn windows_caption_controls(
    theme: impl theme::ThemeSource,
    window: &Window,
    height: f32,
    cache: Option<&WindowsControlHitboxCache>,
    on_fullscreen_close: Option<FullscreenCloseHandler>,
) -> Option<Stateful<Div>> {
    #[cfg(target_os = "windows")]
    {
        let active_theme = theme.active_theme();
        let style = theme::action_style(active_theme);
        let hover_bg = style.hover_background;
        let icon_color = active_theme.color(theme::PaletteRole::Muted);
        let hover_icon = style.hover_text.unwrap_or(style.text);
        let is_maximized = window.is_maximized();
        let is_fullscreen = window.is_fullscreen();

        let minimize = div()
            .id("window-control-minimize")
            .debug_selector(|| "window-control-minimize".into())
            .group("window-control-minimize")
            .relative()
            .occlude()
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
            .child(window_control_area_layer(WindowControlArea::Min, cache))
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
            let surface = active_theme.color(theme::PaletteRole::Surface);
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
            .relative()
            .occlude()
            .w(px(WINDOWS_CAPTION_BUTTON_WIDTH))
            .h(px(height))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(hover_bg)))
            .child(window_control_area_layer(WindowControlArea::Max, cache))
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
            .relative()
            .occlude()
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
            .child(window_control_area_layer(WindowControlArea::Close, cache))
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
        let _ = (theme, window, height, cache, on_fullscreen_close);
        None
    }
}

#[cfg(target_os = "windows")]
struct CaptionTooltip {
    description: gpui::SharedString,
}

#[cfg(target_os = "windows")]
impl gpui::Render for CaptionTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let active_theme = theme::ActiveTheme::get(cx);
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .border_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
            .font_family(theme::FONT_FAMILY)
            .text_xs()
            .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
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
