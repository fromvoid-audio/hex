//! Transient Arrangement presentation. Gain and native-device edits use their existing actors;
//! switching views never changes authored automation, clip activation or history.
use super::{EditorMode, EditorView};
use gpui::{Context, Window};

#[derive(Default)]
pub(super) struct AutomationView {
    pub(super) enabled: bool,
    pub(super) locked: bool,
    pub(super) step_mode: bool,
    pub(super) devices: super::device_automation::Lanes,
    gain_panel_was_open: bool,
    pub(super) gain_preview: Option<hex_project::TrackId>,
}
impl EditorView {
    pub(super) fn toggle_automation_step_mode(&mut self, cx: &mut Context<Self>) -> bool {
        self.automation_view.step_mode = !self.automation_view.step_mode;
        self.status = if self.automation_view.step_mode {
            "automation step mode"
        } else {
            "automation curve mode"
        }
        .into();
        cx.notify();
        true
    }

    pub(super) fn toggle_automation_lock(&mut self, cx: &mut Context<Self>) -> bool {
        self.automation_view.locked = !self.automation_view.locked;
        self.service
            .set_automation_locked(self.automation_view.locked);
        self.status = if self.automation_view.locked {
            "automation locked"
        } else {
            "automation unlocked"
        }
        .into();
        cx.notify();
        true
    }

    pub(super) fn toggle_automation_view(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.arrangement_view_change_available(cx)
            || (self.selected_automation_trim().is_some()
                && !super::device_panel::finalize_controls(self, cx))
        {
            return false;
        }
        if self.automation_view.enabled {
            self.automation_view.enabled = false;
            self.clear_automation_range();
            self.automation_view.gain_preview = self.gain_lane.track;
            if !self.automation_view.gain_panel_was_open {
                self.gain_lane.track = None;
                self.gain_lane.selected = None;
            }
        } else {
            self.enable_automation_view();
        }
        self.track_scroll.remeasure();
        cx.notify();
        true
    }

    fn enable_automation_view(&mut self) {
        self.automation_view.gain_panel_was_open = self.gain_lane.track.is_some();
        if self.gain_lane.track.is_none() {
            self.gain_lane.track = self.automation_view.gain_preview.filter(|id| {
                self.state
                    .as_ref()
                    .is_some_and(|state| state.project.track(*id).is_some())
            });
        }
        self.automation_view.enabled = true;
    }

    pub(super) fn reveal_arrangement_automation(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(state) = &self.state else {
            return false;
        };
        self.automation_view
            .devices
            .reveal(&state.project, self.project_generation, None, false);
        if !self.automation_view.enabled {
            self.enable_automation_view();
        }
        self.track_scroll.remeasure();
        cx.notify();
        true
    }

    pub(super) fn delete_automation_point(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mode != EditorMode::Arrangement
            || !self.automation_view.enabled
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
