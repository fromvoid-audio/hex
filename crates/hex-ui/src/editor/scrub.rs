//! Latest-target Arrangement ruler drag seeking through the existing transport.
//! One retained destination and at most one admission attempt per UI tick.
use super::{EditorMode, EditorView, viewport::Viewport};
use gpui::{Bounds, Pixels};

#[derive(Clone, Copy, Debug)]
pub(super) enum RulerClick {
    PlaceCursor,
    Launch,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ScrubContext {
    generation: u64,
    revision: u64,
    viewport: Viewport,
    bounds: Bounds<Pixels>,
}

#[derive(Clone, Copy, Debug)]
struct ScrubGesture {
    context: ScrubContext,
    // A held click cannot issue a seek until the pointer starts a drag.
    press: Option<(f32, RulerClick)>,
    last_x: f32,
    latest: Option<u64>,
    last_issued: Option<u64>,
    released: bool,
}

impl ScrubGesture {
    fn target(&mut self, frame: u64, released: bool) {
        self.latest = (self.last_issued != Some(frame)).then_some(frame);
        self.released |= released;
    }

    fn admitted(&mut self, frame: u64) {
        self.last_issued = Some(frame);
        self.latest = None;
    }
}

#[derive(Default)]
pub(super) struct ScrubState {
    bounds: Option<Bounds<Pixels>>,
    gesture: Option<ScrubGesture>,
}

impl EditorView {
    /// Includes a released final target until its existing admission/refusal
    /// retires it: switching modes must not silently discard that target.
    pub(super) fn scrub_active(&self) -> bool {
        self.interaction.scrub.gesture.is_some()
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn scrub_target(&self) -> Option<u64> {
        self.interaction.scrub.gesture?.latest
    }

    pub(super) fn timeline_ruler_bounds(&self) -> Option<Bounds<Pixels>> {
        self.interaction.scrub.bounds
    }

    pub(super) fn update_scrub_geometry(&mut self, bounds: Bounds<Pixels>) {
        if self
            .interaction
            .scrub
            .gesture
            .is_some_and(|gesture| gesture.context.bounds != bounds)
        {
            self.cancel_scrub();
        }
        let _ = self.cancel_locked_play_start_drag_on_ruler_change(bounds);
        self.interaction.scrub.bounds = Some(bounds);
    }

    fn scrub_context(&self, viewport: Viewport, bounds: Bounds<Pixels>) -> Option<ScrubContext> {
        let state = self.state.as_ref()?;
        (self.mode == EditorMode::Arrangement
            && !self.edit_pending()
            // The raw ruler handlers also see pointer events over modal overlays.
            && !self.has_blocking_overlay()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && !self.persistence.save_dialog_open
            && !self.persistence.export_dialog_open
            && self.audio_pub.recovery.generation().is_none()
            && self
                .audio
                .as_ref()
                .is_none_or(|audio| super::arrangement_seek::audio_ready_for_seek(&audio.control))
            && !self.device_gesture_pending()
            && self.device_panel.gesture.snapshot().is_none()
            && self.interaction.active_clip_drag.is_none()
            && self.browser.active_audio_drag.is_none()
            && self.device_panel.active_native_drag.is_none()
            && self.interaction.active_trim_drag.is_none()
            && self.interaction.active_fade_drag.is_none()
            && self.midi_editor.active_trim_drag.is_none()
            && self.interaction.arrangement_pan.is_none()
            && self.interaction.loop_rail_gesture.is_none()
            && !self.locked_play_start_drag_active()
            && self.interaction.time_selection_gesture.is_none()
            && self.interaction.time_range_move_gesture.is_none()
            && self.visible_viewport(state.timeline_frames) == viewport
            && self.interaction.scrub.bounds == Some(bounds))
        .then_some(ScrubContext {
            generation: self.project_generation,
            revision: state.revision,
            viewport,
            bounds,
        })
    }

    pub(super) fn begin_scrub(
        &mut self,
        x: f32,
        viewport: Viewport,
        bounds: Bounds<Pixels>,
        free: bool,
        click: RulerClick,
    ) -> bool {
        let Some(context) = self.scrub_context(viewport, bounds) else {
            return false;
        };
        let Some(frame) = self.snapped_timeline_frame(x, bounds, viewport, free) else {
            return false;
        };
        self.clear_timeline_cursor_hover(None);
        self.interaction.scrub.gesture = Some(ScrubGesture {
            context,
            press: Some((x, click)),
            last_x: x,
            latest: Some(frame),
            last_issued: None,
            released: false,
        });
        true
    }

    /// Both beat rulers share the top ruler's timeline projection.
    pub(super) fn finish_ruler_click(&mut self, x: f32, free: bool, click: RulerClick) -> bool {
        let (Some(bounds), Some(state)) = (self.timeline_ruler_bounds(), self.state.as_ref())
        else {
            return true;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        if self.scrub_context(viewport, bounds).is_some()
            && let Some(frame) = self.snapped_timeline_frame(x, bounds, viewport, free)
        {
            self.place_locator_play_start(frame);
            if matches!(click, RulerClick::Launch) {
                self.audio_pub.latency_rebuild = None;
                self.launch_timeline_point(frame, super::arrangement_seek::LaunchPoint::Ruler);
            }
        }
        true
    }

    pub(super) fn update_scrub(&mut self, x: f32, free: bool, released: bool) -> bool {
        if self
            .interaction
            .scrub
            .gesture
            .is_some_and(|gesture| gesture.released)
        {
            return false;
        }
        let Some(mut gesture) = self.interaction.scrub.gesture.take() else {
            return false;
        };
        if self.scrub_context(gesture.context.viewport, gesture.context.bounds)
            != Some(gesture.context)
        {
            return true;
        }
        if let Some((press_x, click)) = gesture.press {
            if f64::from(x - press_x).abs() > super::edit_cursor::POINT_CLICK_SLOP_PX {
                gesture.press = None;
                self.audio_pub.latency_rebuild = None;
            } else if released {
                return self.finish_ruler_click(press_x, free, click);
            }
        }
        let Some(frame) =
            self.snapped_timeline_frame(x, gesture.context.bounds, gesture.context.viewport, free)
        else {
            return true;
        };
        gesture.last_x = x;
        gesture.target(frame, released);
        if !gesture.released || gesture.latest.is_some() {
            self.interaction.scrub.gesture = Some(gesture);
        }
        true
    }

    pub(super) fn refresh_scrub_modifiers(&mut self, free: bool) -> bool {
        let Some(gesture) = self.interaction.scrub.gesture else {
            return false;
        };
        if gesture.released {
            return false;
        }
        let previous = gesture.latest;
        let _ = self.update_scrub(gesture.last_x, free, false);
        self.interaction.scrub.gesture.map(|updated| updated.latest) != Some(previous)
    }

    pub(super) fn lose_scrub_pointer(&mut self) -> bool {
        if self
            .interaction
            .scrub
            .gesture
            .is_some_and(|gesture| !gesture.released)
        {
            self.cancel_scrub()
        } else {
            false
        }
    }

    /// Cancel only future targets. An admitted seek retains its existing
    /// acknowledgment/cancellation lifecycle, including priority Stop fencing.
    pub(super) fn cancel_scrub(&mut self) -> bool {
        self.interaction.scrub.gesture.take().is_some()
    }

    pub(super) fn tick_scrub(&mut self) -> bool {
        let Some(gesture) = self.interaction.scrub.gesture else {
            return false;
        };
        if self.scrub_context(gesture.context.viewport, gesture.context.bounds)
            != Some(gesture.context)
        {
            return self.cancel_scrub();
        }
        let Some(frame) = gesture.latest else {
            return false;
        };
        if gesture.press.is_some()
            || self.seek_pending()
            || !self.audio_pub.pending_audio_commands.is_empty()
            || self.audio_pub.pending_playback.is_some()
            || !self.audio_pub.playback_candidates.is_empty()
        {
            return false;
        }
        let previous_ticket = self.audio_pub.pending_seek_ticket;
        self.request_seek(frame);
        if self.seek_pending() || self.audio_pub.pending_seek_ticket != previous_ticket {
            if let Some(gesture) = self.interaction.scrub.gesture.as_mut() {
                gesture.admitted(frame);
            }
            if self
                .interaction
                .scrub
                .gesture
                .is_some_and(|gesture| gesture.released)
            {
                self.interaction.scrub.gesture = None;
            }
        } else {
            // An immediate refusal already explains why in the existing seek
            // error channel. End the gesture so unsupported sources do not
            // retry that refusal on every pointer move or timer tick.
            self.cancel_scrub();
        }
        true
    }
}

#[cfg(test)]
#[path = "scrub_tests.rs"]
mod tests;
