//! Move the existing Terrain entity between the editor and one native window.
use super::*;
use gpui::{TitlebarOptions, WindowBounds, WindowOptions, size};

struct TerrainWindow {
    terrain: Entity<Terrain>,
    focus: gpui::FocusHandle,
    _owner_closed: gpui::Subscription,
}

impl Render for TerrainWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|root, event: &gpui::KeyDownEvent, window, cx| {
                let editor = root.terrain.read(cx).editor.clone();
                if editor
                    .update(cx, |view, cx| view.handle_solo_key_down(event, window, cx))
                    .unwrap_or(false)
                {
                    cx.stop_propagation();
                }
            }))
            .font_family(theme::FONT_FAMILY)
            .child(self.terrain.clone())
    }
}

impl EditorView {
    pub(super) fn activate_terrain_window(&self, cx: &mut Context<Self>) -> bool {
        self.device_panel
            .project_spectrum
            .terrain
            .as_ref()
            .and_then(|view| view.read(cx).floating)
            .is_some_and(|place| {
                place
                    .window
                    .update(cx, |_, window, _| window.activate_window())
                    .is_ok()
            })
    }

    pub(super) fn pop_out_terrain(&mut self, owner: &Window, cx: &mut Context<Self>) {
        if self.activate_terrain_window(cx) {
            return;
        }
        let Some(view) = self.device_panel.project_spectrum.terrain.clone() else {
            return;
        };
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
                title: Some("hex · terrain".into()),
                ..Default::default()
            }),
            display_id,
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                display_id, size_hint, cx,
            ))),
            window_min_size: Some(size(px(520.), px(180.))),
            ..Default::default()
        };
        let terrain = view.clone();
        let opened = cx.open_window(options, move |window, cx| {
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
            terrain.update(cx, |v, _| {
                v.floating = Some(Floating {
                    window: handle,
                    editor: owner_handle,
                });
                v.drag = None;
                v.hover = None;
            });
            cx.new(|cx: &mut Context<TerrainWindow>| {
                // Closing via native window controls leaves Spectrum in the editor.
                // Docking clears the handle first and keeps the live stream.
                cx.on_release(move |root, cx| {
                    root.terrain.update(cx, |v, cx| {
                        if v.floating.is_some_and(|place| place.window == handle) {
                            v.cancel_gain(cx);
                            v.floating = None;
                            v.drag = None;
                            v.hover = None;
                            v.suspend();
                            cx.notify();
                        }
                    });
                })
                .detach();
                let focus = cx.focus_handle();
                focus.focus(window);
                TerrainWindow {
                    terrain,
                    focus,
                    _owner_closed: owner_closed,
                }
            })
        });
        match opened {
            Ok(_) => self.show_terrain(false, cx),
            Err(error) => view.update(cx, |v, cx| {
                v.message = Some(format!("cannot open terrain window · {error}"));
                cx.notify();
            }),
        }
    }

    pub(super) fn dock_terrain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &self.device_panel.project_spectrum.terrain else {
            return;
        };
        if view
            .read(cx)
            .floating
            .is_none_or(|place| place.window != window.window_handle())
        {
            return;
        }
        view.update(cx, |v, _| v.floating = None);
        self.device_panel.project_spectrum.visible = true;
        self.device_panel.sample_recorder.visible = false;
        self.show_terrain(true, cx);
        window.remove_window();
    }
}
