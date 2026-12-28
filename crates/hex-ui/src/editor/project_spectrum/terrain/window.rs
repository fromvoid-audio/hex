//! Move the existing Terrain entity between the editor and one native window.
use super::*;

impl EditorView {
    pub(super) fn activate_terrain_window(&self, cx: &mut Context<Self>) -> bool {
        self.device_panel
            .project_spectrum
            .terrain
            .as_ref()
            .and_then(|view| view.read(cx).floating)
            .is_some_and(|place| place.activate(cx))
    }

    pub(super) fn pop_out_terrain(&mut self, owner: &Window, cx: &mut Context<Self>) {
        if self.activate_terrain_window(cx) {
            return;
        }
        let Some(view) = self.device_panel.project_spectrum.terrain.clone() else {
            return;
        };
        let opened = super::super::window::open(
            owner,
            "hex · terrain",
            view.clone(),
            |v, place| {
                v.floating = Some(place);
                v.drag = None;
                v.hover = None;
            },
            |v, handle, cx| {
                // Docking clears the handle first and keeps the live stream.
                if v.floating.is_some_and(|place| place.window == handle) {
                    v.cancel_gain(cx);
                    v.floating = None;
                    v.drag = None;
                    v.hover = None;
                    v.suspend();
                    cx.notify();
                }
            },
            cx,
        );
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
