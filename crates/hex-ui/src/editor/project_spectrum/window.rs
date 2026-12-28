//! Native window ownership, focus and keyboard routing for both Insight history displays.
use super::*;
use gpui::{TitlebarOptions, WindowBounds, WindowOptions, size};

#[derive(Clone, Copy)]
pub(super) struct Floating {
    pub editor: gpui::AnyWindowHandle,
    pub window: gpui::AnyWindowHandle,
}

impl Floating {
    pub fn activate(self, cx: &mut gpui::App) -> bool {
        self.window
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    }
}

struct AnalyzerWindow<V: Render> {
    editor: WeakEntity<EditorView>,
    content: Entity<V>,
    focus: gpui::FocusHandle,
    _owner_closed: gpui::Subscription,
}

impl<V: Render> Render for AnalyzerWindow<V> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|root, event: &gpui::KeyDownEvent, window, cx| {
                if root
                    .editor
                    .update(cx, |view, cx| view.handle_solo_key_down(event, window, cx))
                    .unwrap_or(false)
                {
                    cx.stop_propagation();
                }
            }))
            .font_family(theme::FONT_FAMILY)
            .child(self.content.clone())
    }
}

pub(super) fn open<V: Render>(
    owner: &Window,
    title: &'static str,
    content: Entity<V>,
    attach: fn(&mut V, Floating),
    close: fn(&mut V, gpui::AnyWindowHandle, &mut Context<V>),
    cx: &mut Context<EditorView>,
) -> Result<(), String> {
    let editor = cx.weak_entity();
    let owner_handle = owner.window_handle();
    let display = owner.display(cx);
    let display_id = display.as_ref().map(|d| d.id());
    let mut size_hint = size(px(1180.), px(480.));
    if let Some(display) = display {
        let available = display.bounds().size;
        size_hint.width = size_hint.width.min(available.width * 0.9);
        size_hint.height = size_hint.height.min(available.height * 0.9);
    }
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        display_id,
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            display_id, size_hint, cx,
        ))),
        window_min_size: Some(size(px(520.), px(180.))),
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        let handle = window.window_handle();
        // The editor entity can outlive its native window during shutdown.
        // Close after delivery of this event to avoid recursive observers.
        let owner_closed = cx.on_window_closed(move |cx| {
            if !cx.windows().contains(&owner_handle) {
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
        });

        content.update(cx, |view, _| {
            attach(
                view,
                Floating {
                    window: handle,
                    editor: owner_handle,
                },
            )
        });
        cx.new(|cx: &mut Context<AnalyzerWindow<V>>| {
            cx.on_release(move |root, cx| {
                root.content.update(cx, |view, cx| close(view, handle, cx));
            })
            .detach();
            let focus = cx.focus_handle();
            focus.focus(window);
            AnalyzerWindow {
                editor,
                content,
                focus,
                _owner_closed: owner_closed,
            }
        })
    })
    .map(|_| ())
    .map_err(|error| error.to_string())
}
