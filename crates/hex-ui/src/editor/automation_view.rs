//! Transient Arrangement presentation. Gain and native-device edits use their existing actors;
//! switching views never changes authored automation, clip activation or history.
use super::{EditorMode, EditorView};
use gpui::{Context, Window};

/// The point in the scrolling list to keep at the same viewport-relative Y.
struct AutomationAnchor {
    position: gpui::ListOffset,
    y: gpui::Pixels,
}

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

    fn automation_anchor(&self) -> Option<AutomationAnchor> {
        let list = &self.tracks.scroll.list;
        let viewport = list.viewport_bounds();
        // Keep the selected track body stable, including a partially scrolled
        // header. A selection outside the viewport should not pull us away.
        if let (Some(track), Some(state)) = (self.selected_track, &self.state)
            && let Some(index) = state.project.tracks().iter().position(|t| t.id() == track)
            && let Some(ordinal) = self.arrangement_row_index(index)
        {
            let item_ix = self.arrangement_list_row(ordinal);
            if let Some(bounds) = list.bounds_for_item(item_ix)
                && bounds.top() < viewport.bottom()
                && bounds.top() + gpui::px(self.track_body_height(track)) > viewport.top()
            {
                return Some(AutomationAnchor {
                    position: gpui::ListOffset {
                        item_ix,
                        offset_in_item: gpui::px(0.),
                    },
                    y: bounds.top() - viewport.top(),
                });
            }
        }
        // Without a visible selection, preserve the content at the center.
        let half = viewport.size.height * 0.5;
        if half <= gpui::px(0.) {
            return None;
        }
        let mut center = list.logical_scroll_top();
        center.offset_in_item += half;
        while center.item_ix < list.item_count() {
            let height = gpui::px(self.arrangement_list_row_height(center.item_ix)?);
            if center.offset_in_item < height {
                return Some(AutomationAnchor {
                    position: center,
                    y: half,
                });
            }
            center.offset_in_item -= height;
            center.item_ix += 1;
        }
        None
    }

    fn remeasure_automation(&self, anchor: Option<AutomationAnchor>) {
        let list = &self.tracks.scroll.list;
        let top = anchor.and_then(|anchor| {
            let mut position = anchor.position;
            let height = gpui::px(self.arrangement_list_row_height(position.item_ix)?);
            // A hidden automation lane collapses back to its parent track.
            if position.offset_in_item >= height {
                position.offset_in_item = height * 0.5;
            }
            position.offset_in_item -= anchor.y;
            while position.offset_in_item < gpui::px(0.) && position.item_ix > 0 {
                position.item_ix -= 1;
                position.offset_in_item +=
                    gpui::px(self.arrangement_list_row_height(position.item_ix)?);
            }
            position.offset_in_item = position.offset_in_item.max(gpui::px(0.));
            Some(position)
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
        let anchor = self.automation_anchor();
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
        self.remeasure_automation(anchor);
        cx.notify();
        true
    }

    pub(super) fn show_recording_automation(&mut self) {
        self.set_mode(EditorMode::Arrangement);
        if !self.tracks.automation_view.enabled {
            let anchor = self.automation_anchor();
            self.enable_automation_view();
            self.remeasure_automation(anchor);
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
        let anchor = self.automation_anchor();
        self.tracks.automation_view.devices.reveal(
            &state.project,
            self.project_generation,
            None,
            false,
        );
        if !self.tracks.automation_view.enabled {
            self.enable_automation_view();
        }
        self.remeasure_automation(anchor);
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
