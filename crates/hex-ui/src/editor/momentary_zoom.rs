//! A held display viewport leaves fit history and the navigation extent intact.
use super::{EditorMode, EditorView, seek, viewport::Viewport};
use gpui::{Context, KeyDownEvent, Modifiers, Window};

impl EditorView {
    fn zoom_focus(&self, window: &Window) -> bool {
        self.mode == EditorMode::Arrangement
            && (self.focus.is_focused(window) || self.focused_header_target(window).is_some())
            && !self.has_blocking_overlay()
            && !self.tracks.name.is_editing()
            && self.interaction.clip_name_edit.is_none()
            && !self.timeline_nav.sections.naming()
    }

    pub(super) fn reconcile_momentary_zoom(&mut self, window: &Window) {
        if self.interaction.momentary_zoom.is_some() && !self.zoom_focus(window) {
            self.interaction.momentary_zoom = None;
        }
    }

    pub(super) fn momentary_zoom_down(
        &mut self,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key != "z" || event.keystroke.modifiers != Modifiers::shift() {
            return false;
        }
        if event.is_held || self.interaction.momentary_zoom.is_some() {
            return self.interaction.momentary_zoom.is_some();
        }
        if !self.zoom_focus(window)
            || self.gain_numeric_editing(cx)
            || self.clip_numeric_editing(cx)
            || self.project_tempo_editing(cx)
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.interaction.pointer_down.is_some()
            || cx.has_active_drag()
            || self.scrub_active()
        {
            return false;
        }
        let Some(zoomed) = self.zoom_under_pointer(window) else {
            return false;
        };
        self.interaction.momentary_zoom = Some(zoomed);
        cx.notify();
        true
    }

    fn zoom_under_pointer(&self, window: &Window) -> Option<Viewport> {
        let ruler = self.timeline_ruler_bounds()?;
        let pointer = window.mouse_position();
        let x = f32::from(pointer.x);
        let y = f32::from(pointer.y);
        let left = f32::from(ruler.origin.x);
        let width = f32::from(ruler.size.width);
        let caches = &self.timeline_caches;
        let over_body = caches.arrangement_bounds_epoch == caches.drag_layout_generation
            && caches
                .arrangement_bounds
                .is_some_and(|body| y >= body.top && y < body.top + body.height);
        if x < left || x >= left + width || !(over_body || ruler.contains(&pointer)) {
            return None;
        }
        let horizon = self.viewport_horizon(self.state.as_ref()?.timeline_frames);
        let current = self.visible_viewport(horizon);
        let anchor = seek::pointer_to_frame(x, left, width, current)?;
        // Six wheel steps give roughly four times the detail.
        let zoomed = (0..6).fold(current, |v, _| v.zoom_at(horizon, anchor, true));
        (zoomed != current).then_some(zoomed)
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
    use gpui::{KeyUpEvent, Keystroke, TestAppContext, VisualTestContext, point};

    #[gpui::test]
    fn held_zoom_anchors_once_and_restores_on_release_or_blur(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, source, _, clip) = audio_project();
        let (handle, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            editor.update(cx, |view, _| {
                view.focus.focus(window);
                view.selected_track = Some(source);
                view.selected_clip = Some(clip);
            })
        });
        visual.run_until_parked();
        let ruler = visual.debug_bounds("timeline-ruler").unwrap();
        let body = visual.debug_bounds("arrangement-content").unwrap();
        let pointer = point(ruler.origin.x + ruler.size.width * 0.37, body.center().y);
        visual.simulate_mouse_move(pointer, None, Modifiers::default());
        let read = |visual: &mut VisualTestContext| {
            editor.read_with(visual, |v, _| {
                assert_eq!(v.selected_clip, Some(clip));
                v.visible_viewport(v.state.as_ref().unwrap().timeline_frames)
            })
        };
        let before = read(&mut visual);
        let down = |visual: &mut VisualTestContext, is_held| {
            visual.simulate_event(KeyDownEvent {
                keystroke: Keystroke::parse("shift-z").unwrap(),
                is_held,
            });
            visual.run_until_parked();
        };
        down(&mut visual, false);
        let held = read(&mut visual);
        assert!(held.length < before.length / 3);
        let frame = |v| {
            seek::pointer_to_frame(
                f32::from(pointer.x),
                f32::from(ruler.origin.x),
                f32::from(ruler.size.width),
                v,
            )
            .unwrap()
        };
        assert!(frame(before).abs_diff(frame(held)) <= 6);
        down(&mut visual, true);
        assert_eq!(read(&mut visual), held);
        visual.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("z").unwrap(),
        });
        visual.run_until_parked();
        assert_eq!(read(&mut visual), before);
        down(&mut visual, false);
        assert_eq!(read(&mut visual), held);
        visual.update(|window, cx| editor.read(cx).midi_editor.focus.focus(window));
        visual.run_until_parked();
        assert_eq!(read(&mut visual), before);
    }
}
