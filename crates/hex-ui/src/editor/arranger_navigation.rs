//! Transient arranger navigation extent, independent of canonical content/export
//! bounds. Extents are project-rate frame endpoints. A canonical install retains
//! the prior view; only explicit navigation
//! retires obsolete offscreen tail. Captured resize viewports stay with trim's
//! receipt owner through its exact terminal; they are never adopted as canonical
//! tail. Clip editors keep their own source clocks.
use super::{EditorMode, EditorView, ViewState, viewport::Viewport};
use std::sync::atomic::Ordering::Acquire;

// The existing ViewState timeline query supplies two trailing seconds and an
// eight-second minimum. Add only the difference here; do not change that
// existing worker query. Real worker regressions pin both projections.
const EXTRA_TRAILING_SECONDS: u64 = 6;
const TRAILING_SECONDS: u64 = 8;

#[derive(Default)]
pub(super) struct Extent {
    owner: Option<(u64, u64)>,
    normal: u64,
    retained: u64,
}

impl EditorView {
    pub(super) fn normal_navigation_horizon(&self, horizon: u64) -> u64 {
        let Some(state) = self.state.as_ref() else {
            return horizon;
        };
        let base = state.timeline_frames.saturating_add(
            u64::from(state.project.sample_rate()).saturating_mul(EXTRA_TRAILING_SECONDS),
        );
        let authored = if self.timeline_nav.arranger_navigation.owner
            == Some((self.project_generation, state.revision))
        {
            self.timeline_nav.arranger_navigation.normal
        } else {
            0
        };
        horizon.max(base).max(authored)
    }

    pub(super) fn retained_navigation_horizon(&self, horizon: u64) -> u64 {
        let retained = if self
            .timeline_nav
            .arranger_navigation
            .owner
            .is_some_and(|owner| owner.0 == self.project_generation)
        {
            self.timeline_nav.arranger_navigation.retained
        } else {
            0
        };
        self.normal_navigation_horizon(horizon).max(retained)
    }

    pub(super) fn reconcile_arranger_navigation(
        &mut self,
        state: &ViewState,
        replaced: bool,
        resize_owns_viewport: bool,
    ) {
        let owner = (self.project_generation, state.revision);
        if !replaced && self.timeline_nav.arranger_navigation.owner == Some(owner) {
            return;
        }
        // Never retain the temporary zoom as the viewport of an incoming revision.
        self.interaction.momentary_zoom = None;
        let retained = self.timeline_nav.arranger_navigation.retained;
        let prior = (!replaced && !resize_owns_viewport)
            .then(|| {
                self.state.as_ref().map(|old| {
                    (
                        self.visible_viewport(old.timeline_frames),
                        self.viewport_horizon(old.timeline_frames),
                    )
                })
            })
            .flatten();
        let rate = u64::from(state.project.sample_rate());
        // Visit authored automation once per installed revision, never per paint.
        let automation_end = state
            .project
            .tracks()
            .iter()
            .flat_map(|track| {
                track
                    .gain_envelope()
                    .last()
                    .map(|p| p.beat)
                    .into_iter()
                    .chain(track.gain_lane().spans().iter().map(|span| span.end))
            })
            .filter_map(|beat| state.project.tempo_map().beat_to_frame(beat).ok())
            .max();
        let normal = state
            .timeline_frames
            .saturating_add(rate.saturating_mul(EXTRA_TRAILING_SECONDS))
            .max(automation_end.map_or(0, |end| {
                end.saturating_add(rate.saturating_mul(TRAILING_SECONDS))
            }));
        self.timeline_nav.arranger_navigation = Extent {
            owner: Some(owner),
            normal,
            retained: if resize_owns_viewport && !replaced {
                retained
            } else {
                0
            },
        };
        if let Some((visible, old_horizon)) = prior {
            if old_horizon != normal {
                self.viewport = Some(visible);
            }
            self.timeline_nav.arranger_navigation.retained =
                old_horizon.max(visible.end().unwrap_or(old_horizon));
        }
    }

    pub(super) fn install_arranger_navigation(&mut self, viewport: Viewport) {
        let normal = self.state.as_ref().map_or(0, |state| {
            self.normal_navigation_horizon(state.timeline_frames)
        });
        self.timeline_nav.arranger_navigation.retained = viewport.end().unwrap_or(normal);
        self.viewport = (viewport != Viewport::fit(normal)).then_some(viewport);
    }

    /// Follow the same latency-compensated frame as the playhead overlay.
    /// Only a changed viewport needs to invalidate the cached Arrangement.
    pub(super) fn follow_arrangement_playhead(&mut self, cx: &gpui::App) -> bool {
        if !self.timeline_nav.follow_playhead
            || self.mode != EditorMode::Arrangement
            || !self.audio_status().is_some_and(|status| {
                status.playing.load(Acquire)
                    && !status.output_closing()
                    && !status.shutdown_complete.load(Acquire)
            })
            || self.has_output_fault()
            || self.arrangement_gesture_owns_viewport(cx)
        {
            return false;
        }
        let Some(state) = &self.state else {
            return false;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        // Keep the zoom and allow playback past the last clip. Only the
        // transient navigation extent grows, including during recording.
        let start = self
            .audible_cursor_position()
            .saturating_sub(viewport.length / 2)
            .min(u64::MAX - viewport.length);
        if start == viewport.start {
            return false;
        }
        self.install_arranger_navigation(Viewport { start, ..viewport });
        true
    }

    /// Pointer edits use the time mapping they started with. A held drag
    /// can also own its own edge scrolling until release.
    fn arrangement_gesture_owns_viewport(&self, cx: &gpui::App) -> bool {
        let gesture = &self.interaction;
        cx.has_active_drag()
            || gesture.momentary_zoom.is_some()
            || gesture.arrangement_pan.is_some()
            || gesture.pointer_down.is_some()
            || self.scrub_active()
            || gesture.loop_rail_gesture.is_some()
            || self.locked_play_start_drag_active()
            || self.timeline_nav.sections.held()
            || self.timeline_nav.locators.is_dragging()
            || gesture.time_selection_gesture.is_some()
            || gesture.time_range_move_gesture.is_some()
            || gesture.active_clip_drag.is_some()
            || gesture.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || gesture.active_fade_drag.is_some()
            || gesture.clip_paint_gesture.is_some()
            || gesture.clip_gain.held()
            || gesture.gain_brush.held()
            || self.tracks.gain_lane.pointer_is_active()
            || self.tracks.automation_view.devices.pointer_active()
    }

    pub(super) fn clear_retained_navigation(&mut self) {
        self.timeline_nav.arranger_navigation.retained = 0;
    }
}
