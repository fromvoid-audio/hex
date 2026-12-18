//! Transient Arrangement presentation. Gain and native-device edits use their existing actors;
//! switching views never changes authored automation, clip activation or history.
use super::{EditorMode, EditorView};
use gpui::{Context, Window};

#[derive(Default)]
pub(super) struct AutomationView {
    pub(super) enabled: bool,
    pub(super) value_edit: Option<super::device_automation::status::ValueEdit>,
    pub(super) locked: bool,
    pub(super) step_mode: bool,
    pub(super) devices: super::device_automation::Lanes,
    gain_panel_was_open: bool,
    pub(super) gain_preview: Option<hex_project::TrackId>,
}
impl EditorView {
    pub(super) fn enter_automation_snap_from_window(&mut self, window: &mut Window) -> bool {
        let mouse = window.mouse_position();
        let pos = [f32::from(mouse.x), f32::from(mouse.y)];
        let entered =
            self.begin_device_automation_snap(pos) || self.begin_gain_automation_snap(pos);
        if entered {
            window.refresh();
        }
        entered
    }

    pub(super) fn automation_snap_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
    ) -> bool {
        if !event.keystroke.key.eq_ignore_ascii_case("s")
            || event.keystroke.modifiers.platform
            || event.keystroke.modifiers.control
            || event.keystroke.modifiers.alt
        {
            return false;
        }
        self.enter_automation_snap_from_window(window)
    }

    pub(super) fn automation_snap_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        window: &mut Window,
    ) -> bool {
        if !event.keystroke.key.eq_ignore_ascii_case("s") {
            return false;
        }
        let mouse = window.mouse_position();
        let pos = [f32::from(mouse.x), f32::from(mouse.y)];
        let exited = self.end_device_automation_snap(pos) || self.end_gain_automation_snap(pos);
        if exited {
            window.refresh();
        }
        exited
    }

    pub(super) fn toggle_automation_step_mode(&mut self, cx: &mut Context<Self>) -> bool {
        self.tracks.automation_view.step_mode = !self.tracks.automation_view.step_mode;
        self.status = if self.tracks.automation_view.step_mode {
            "automation step mode"
        } else {
            "automation curve mode"
        }
        .into();
        cx.notify();
        true
    }

    pub(super) fn toggle_automation_lock(&mut self, cx: &mut Context<Self>) -> bool {
        self.tracks.automation_view.locked = !self.tracks.automation_view.locked;
        self.service
            .set_automation_locked(self.tracks.automation_view.locked);
        self.status = if self.tracks.automation_view.locked {
            "automation locked"
        } else {
            "automation unlocked"
        }
        .into();
        cx.notify();
        true
    }

    // Keep the content at the middle of the scrolling track list in place.
    // The pinned rows are outside this viewport. Walk only the rows between
    // the top and the center, using the same heights as Arrangement layout.
    fn automation_center(&self) -> Option<gpui::ListOffset> {
        let list = &self.tracks.scroll.list;
        let half = list.viewport_bounds().size.height * 0.5;
        if half <= gpui::px(0.) {
            return None;
        }
        let mut center = list.logical_scroll_top();
        center.offset_in_item += half;
        while center.item_ix < list.item_count() {
            let height = gpui::px(self.arrangement_list_row_height(center.item_ix)?);
            if center.offset_in_item < height {
                return Some(center);
            }
            center.offset_in_item -= height;
            center.item_ix += 1;
        }
        None
    }

    fn remeasure_automation(&self, center: Option<gpui::ListOffset>) {
        let list = &self.tracks.scroll.list;
        let top = center.and_then(|mut anchor| {
            let height = gpui::px(self.arrangement_list_row_height(anchor.item_ix)?);
            // A hidden automation lane collapses back to its parent track.
            if anchor.offset_in_item >= height {
                anchor.offset_in_item = height * 0.5;
            }
            anchor.offset_in_item -= list.viewport_bounds().size.height * 0.5;
            while anchor.offset_in_item < gpui::px(0.) && anchor.item_ix > 0 {
                anchor.item_ix -= 1;
                anchor.offset_in_item +=
                    gpui::px(self.arrangement_list_row_height(anchor.item_ix)?);
            }
            anchor.offset_in_item = anchor.offset_in_item.max(gpui::px(0.));
            Some(anchor)
        });
        self.tracks.scroll.remeasure();
        if let Some(top) = top {
            list.scroll_to(top);
        }
    }

    pub(super) fn toggle_automation_view(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.automation_view_change_available(cx)
            || (self.selected_automation_trim().is_some()
                && !super::device_panel::finalize_controls(self, cx))
        {
            return false;
        }
        let center = self.automation_center();
        if self.tracks.automation_view.enabled {
            self.tracks.automation_view.enabled = false;
            self.clear_automation_range();
            self.tracks.automation_view.gain_preview = self.tracks.gain_lane.track;
            if !self.tracks.automation_view.gain_panel_was_open {
                self.tracks.gain_lane.track = None;
                self.tracks.gain_lane.selected = None;
            }
        } else {
            self.enable_automation_view();
        }
        self.remeasure_automation(center);
        cx.notify();
        true
    }

    pub(super) fn show_recording_automation(&mut self) {
        self.set_mode(EditorMode::Arrangement);
        if !self.tracks.automation_view.enabled {
            let center = self.automation_center();
            self.enable_automation_view();
            self.remeasure_automation(center);
        }
    }

    fn enable_automation_view(&mut self) {
        self.tracks.automation_view.gain_panel_was_open = self.tracks.gain_lane.track.is_some();
        if self.tracks.gain_lane.track.is_none() {
            self.tracks.gain_lane.track = self.tracks.automation_view.gain_preview.filter(|id| {
                self.state
                    .as_ref()
                    .is_some_and(|state| state.project.track(*id).is_some())
            });
        }
        self.tracks.automation_view.enabled = true;
    }

    pub(super) fn reveal_arrangement_automation(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(state) = &self.state else {
            return false;
        };
        let center = self.automation_center();
        self.tracks.automation_view.devices.reveal(
            &state.project,
            self.project_generation,
            None,
            false,
        );
        if !self.tracks.automation_view.enabled {
            self.enable_automation_view();
        }
        self.remeasure_automation(center);
        cx.notify();
        true
    }

    pub(super) fn delete_automation_point(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mode != EditorMode::Arrangement
            || !self.tracks.automation_view.enabled
            || !self.focus.is_focused(window)
        {
            return false;
        }
        if self.delete_device_automation_point(cx) {
            cx.notify();
            return true;
        }
        // Consume an empty automation selection too: retained clips are background.
        self.delete_selected_gain_points(cx);
        cx.notify();
        true
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
