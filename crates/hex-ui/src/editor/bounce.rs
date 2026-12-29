//! Thin Arrangement bounce routing; rendering/adoption belong to the worker.
//! Plain `b` bounces the selection to new tracks and deactivates the bounced
//! sources in the same adoption edit, matching contextual `c`/`0`; `cmd-b`
//! bounces to new tracks while retaining the originals unmuted.
//! Shift selects one mixed bounce for a time range with either shortcut;
//! holding `shift-b` before or during an Arrangement clip or time-selection
//! drag merges the dragged sources into the drop target track (baking the
//! target track in place and muting the dragged sources), while a quick tap
//! without dragging still runs the ordinary mixed bounce on release.
//! `b` held at the release of an Arrangement clip drag drops a bounce of the
//! dragged clips at the drop position instead of moving them.
use super::{EditorMode, EditorView, domains::MergeBounceHold, drag::ClipDrag, drag::DropPreview};
use gpui::{KeyUpEvent, Window};
use hex_project::{BounceAdoption, BounceDrop, BounceMergeSource, BounceTarget, TrackId};
use hex_session::service::{Event, ExportControl, Request};

const DRAG_BOUNCE_HINT: &str = "b held · drop bounces the dragged clips · release b to move";
const SHIFT_B_HOLD_HINT: &str =
    "shift+b held · drag clips or time selection into a track to merge · release to bounce";
const DRAG_MERGE_BOUNCE_HINT: &str =
    "shift+b held · drop merges into target track · release to move";

struct PlannedBounceDisplay {
    revision: u64,
    in_place: Option<super::bounce_visual::InPlaceBounceDisplay>,
    target: Option<super::bounce_visual::BounceTargetDisplay>,
    lock: super::bounce_lock::BounceLock,
}

enum BounceStart {
    Started(ExportControl),
    Rejected,
}

/// Keep drop identity through the terminal for cursor placement. A regular B
/// drop paints its frozen drag, while a merge paints its actual rendered mix.
pub(super) struct PendingBounceDrop {
    drag: ClipDrag,
    control: ExportControl,
    cursor_epoch: Option<u64>,
}

impl PendingBounceDrop {
    pub(super) fn complete(self, event: &Event) -> Option<super::edit_cursor::DropCursor> {
        let cursor =
            super::pending_clip_move::committed_drop_cursor(&self.drag, self.cursor_epoch, event);
        self.drag.retire();
        cursor
    }
}

impl EditorView {
    pub(super) fn active_bounce_busy_error(&self) -> Option<&'static str> {
        self.persistence.bounce_control.as_ref().map(|control| {
            if control.is_cancelled() {
                "wait for bounce cancellation to finish"
            } else {
                super::bounce_lock::BOUNCE_ALREADY_ACTIVE_ERROR
            }
        })
    }

    fn clear_merge_bounce_hint(&mut self) {
        if self.status == SHIFT_B_HOLD_HINT || self.status == DRAG_MERGE_BOUNCE_HINT {
            self.status.clear();
        }
    }

    /// `b` during a held Arrangement clip drag arms a bounce drop instead of
    /// bouncing the selection. Returns false outside a drag.
    pub(super) fn arm_drag_bounce(&mut self) -> bool {
        if self.interaction.active_clip_drag.is_none() {
            return false;
        }
        if let Some(error) = self.active_bounce_busy_error() {
            self.error = Some(error.into());
            return true;
        }
        if !self.persistence.drag_bounce_held {
            self.persistence.drag_bounce_held = true;
            self.status = DRAG_BOUNCE_HINT.into();
        }
        true
    }

    pub(super) fn drag_bounce_key_up(&mut self, event: &KeyUpEvent) -> bool {
        if event.keystroke.key != "b" || !self.persistence.drag_bounce_held {
            return false;
        }
        self.persistence.drag_bounce_held = false;
        if self.status == DRAG_BOUNCE_HINT {
            self.status.clear();
        }
        true
    }

    pub(super) fn merge_bounce_armed_before_drag(&self) -> bool {
        self.persistence.merge_bounce_hold == MergeBounceHold::ArmedBeforeDrag
    }

    pub(super) fn merge_bounce_drag_active(&self) -> bool {
        self.persistence.merge_bounce_hold == MergeBounceHold::ActiveInDrag
    }

    pub(super) fn any_drag_bounce_active(&self) -> bool {
        self.persistence.drag_bounce_held || self.merge_bounce_drag_active()
    }

    pub(super) fn activate_merge_bounce_for_drag(&mut self) {
        if self.persistence.merge_bounce_hold == MergeBounceHold::ArmedBeforeDrag {
            self.persistence.merge_bounce_hold = MergeBounceHold::ActiveInDrag;
            self.status = DRAG_MERGE_BOUNCE_HINT.into();
        }
    }

    pub(super) fn disarm_merge_bounce_in_drag(&mut self) {
        let _ = self.take_merge_bounce_drag();
    }

    pub(super) fn take_merge_bounce_drag(&mut self) -> bool {
        if self.persistence.merge_bounce_hold == MergeBounceHold::ActiveInDrag {
            self.persistence.merge_bounce_hold = MergeBounceHold::Consumed;
            self.clear_merge_bounce_hint();
            true
        } else {
            false
        }
    }

    pub(super) fn cancel_merge_bounce_hold(&mut self, clear_to_idle: bool) -> bool {
        let active = matches!(
            self.persistence.merge_bounce_hold,
            MergeBounceHold::ArmedBeforeDrag | MergeBounceHold::ActiveInDrag
        );
        if clear_to_idle {
            self.persistence.merge_bounce_hold = MergeBounceHold::Idle;
        } else if active {
            self.persistence.merge_bounce_hold = MergeBounceHold::Consumed;
        }
        if active {
            self.clear_merge_bounce_hint();
            self.refresh_time_range_move_preview();
            self.sync_held_clip_move_audition();
        }
        active
    }

    /// `shift-b` key-down: arms merge-into immediately during an active clip or
    /// time-range drag, or enters `ArmedBeforeDrag` outside a drag so holding
    /// `shift-b` before dragging merges on drop while a quick tap still runs
    /// normal merged bounce on release.
    pub(super) fn handle_shift_b_down(&mut self, window: &Window) {
        if self.mode == EditorMode::Arrangement && self.track_header_focused(window) {
            self.merge_selected_tracks();
            return;
        }
        if self.mode != EditorMode::Arrangement
            || !self.focus.is_focused(window)
            || self.timeline_nav.sections.naming()
            || self.tracks.name.is_editing()
            || self.interaction.clip_name_edit.is_some()
            || self.has_blocking_overlay()
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            return;
        }
        if self.persistence.merge_bounce_hold != MergeBounceHold::Idle {
            return;
        }
        if let Some(error) = self.active_bounce_busy_error() {
            self.error = Some(error.into());
            return;
        }
        if self.interaction.active_clip_drag.is_some()
            || self.interaction.time_range_move_gesture.is_some()
        {
            self.persistence.drag_bounce_held = false;
            self.persistence.merge_bounce_hold = MergeBounceHold::ActiveInDrag;
            self.status = DRAG_MERGE_BOUNCE_HINT.into();
            self.cancel_held_clip_move_audition();
            self.refresh_time_range_move_preview();
        } else {
            self.persistence.merge_bounce_hold = MergeBounceHold::ArmedBeforeDrag;
            self.status = SHIFT_B_HOLD_HINT.into();
        }
    }

    /// `shift-b` on track headers mixes the selected tracks into one. One track,
    /// or one group with some of its own tracks, bounces in place.
    fn merge_selected_tracks(&mut self) {
        // A held key repeats. The release resets this.
        if self.persistence.merge_bounce_hold != MergeBounceHold::Idle {
            return;
        }
        if self.tracks.name.is_editing()
            || self.has_blocking_overlay()
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        let target = BounceTarget::MergedTracks(self.selected_track_ids());
        let target = match state.project.bounce_originals(&target, true) {
            Ok(roots) => match roots.as_slice() {
                [] => return,
                [track] => BounceTarget::Track(*track),
                _ => target,
            },
            Err(reason) => {
                self.error = Some(reason.to_string().into());
                return;
            }
        };
        self.persistence.merge_bounce_hold = MergeBounceHold::Consumed;
        self.start_arrangement_bounce(target, true, BounceAdoption::NewTracks);
    }

    pub(super) fn merge_bounce_key_up(&mut self, event: &KeyUpEvent, window: &Window) -> bool {
        if event.keystroke.key != "b" {
            return false;
        }
        match std::mem::take(&mut self.persistence.merge_bounce_hold) {
            MergeBounceHold::Idle => false,
            MergeBounceHold::ArmedBeforeDrag => {
                self.clear_merge_bounce_hint();
                self.bounce_arrangement_selection(window, true, true);
                true
            }
            MergeBounceHold::ActiveInDrag => {
                self.clear_merge_bounce_hint();
                self.refresh_time_range_move_preview();
                self.sync_held_clip_move_audition();
                true
            }
            MergeBounceHold::Consumed => {
                self.clear_merge_bounce_hint();
                true
            }
        }
    }

    /// Validate and submit a held-`shift-b` clip drop merging dragged clips into
    /// `target_track` (baking `target_track` in place, muting dragged clips from
    /// other tracks, and copying same-track sources into the merged bounce).
    pub(super) fn drop_clip_merge_bounce(
        &mut self,
        drag: &ClipDrag,
        target_track: TrackId,
        preview: DropPreview,
    ) {
        self.clear_merge_bounce_hint();
        let Some(state) = &self.state else {
            self.retire_active_clip_drag();
            return;
        };
        let clips = {
            let group = drag.group.borrow();
            if group.ids.len() > 1 {
                group.ids.clone()
            } else {
                vec![drag.clip]
            }
        };
        let source = BounceMergeSource::Clips {
            clips,
            anchor: drag.clip,
            position: super::drag::group_position(preview.position),
        };
        if let Err(reason) = state.project.plan_merge_into_bounce(&source, target_track) {
            self.error = Some(reason.to_string().into());
            self.retire_active_clip_drag();
            return;
        }
        self.cancel_held_clip_move_audition();
        // Input capture ends here; the bounce gate refuses while a drag is held.
        let Some(active) = self.interaction.active_clip_drag.take() else {
            return;
        };
        active.copy_modifier.set(true);
        active.preview.set(Some(preview));
        let target = BounceTarget::MergeInto {
            source,
            target: target_track,
        };
        match self.start_arrangement_bounce(target, true, BounceAdoption::NewTracks) {
            BounceStart::Started(control) => {
                self.persistence.pending_bounce_drop = Some(PendingBounceDrop {
                    drag: active,
                    control,
                    cursor_epoch: self.interaction.selection_intent_epoch,
                });
            }
            BounceStart::Rejected => active.retire(),
        }
    }

    /// Validate and submit a held-`shift-b` time-selection drop merging the
    /// dragged time range into `target_track` at `start`.
    pub(super) fn drop_time_range_merge_bounce(
        &mut self,
        range: hex_project::TimeRange,
        target_track: TrackId,
        start: u64,
    ) {
        self.clear_merge_bounce_hint();
        self.reconcile_arrangement_focus();
        let Some(state) = &self.state else {
            return;
        };
        let (range, expand_groups) = match self
            .timeline_nav
            .arrangement_focus
            .projection
            .filter_bounce_time_range(&state.project, range, true)
        {
            Ok(BounceTarget::MergedRange {
                range,
                expand_groups,
            }) => (range, expand_groups),
            Ok(_) => {
                self.error = Some("select an arrangement time range to merge into a track".into());
                return;
            }
            Err(reason) => {
                self.error = Some(reason.into());
                return;
            }
        };
        let source = BounceMergeSource::Range {
            range,
            expand_groups,
            start,
        };
        let target = BounceTarget::MergeInto {
            source,
            target: target_track,
        };
        self.start_arrangement_bounce(target, true, BounceAdoption::NewTracks);
    }

    pub(super) fn pending_bounce_drag(&self) -> Option<&ClipDrag> {
        // The source ghost would cover the live destination waveform and
        // suggest separate clips where the merge produces just one.
        if self.persistence.in_place_bounce.is_some() {
            return None;
        }
        self.persistence
            .pending_bounce_drop
            .as_ref()
            .filter(|p| {
                p.drag.project_generation == self.project_generation
                    && self
                        .persistence
                        .bounce_control
                        .as_ref()
                        .is_some_and(|active| active.same_job(&p.control))
            })
            .map(|p| &p.drag)
    }

    /// Validate and submit a held-`b` drop; the sources never move.
    pub(super) fn drop_clip_bounce(
        &mut self,
        drag: &ClipDrag,
        target_track: TrackId,
        preview: DropPreview,
    ) {
        if self.status == DRAG_BOUNCE_HINT {
            self.status.clear();
        }
        let Some(state) = &self.state else {
            self.retire_active_clip_drag();
            return;
        };
        let clips = {
            let group = drag.group.borrow();
            if group.ids.len() > 1 {
                group.ids.clone()
            } else {
                vec![drag.clip]
            }
        };
        let target = BounceTarget::Clips(clips);
        let drop = BounceDrop {
            anchor: drag.clip,
            track: target_track,
            position: super::drag::group_position(preview.position),
        };
        if let Err(reason) = state.project.validate_bounce_drop(&target, drop) {
            self.error = Some(reason.to_string().into());
            self.retire_active_clip_drag();
            return;
        }
        self.cancel_held_clip_move_audition();
        // Input capture ends here; the bounce gate refuses while a drag is held.
        let Some(active) = self.interaction.active_clip_drag.take() else {
            return;
        };
        active.copy_modifier.set(true);
        active.preview.set(Some(preview));
        match self.start_arrangement_bounce(target, false, BounceAdoption::Drop(drop)) {
            BounceStart::Started(control) => {
                self.persistence.pending_bounce_drop = Some(PendingBounceDrop {
                    drag: active,
                    control,
                    cursor_epoch: self.interaction.selection_intent_epoch,
                });
            }
            BounceStart::Rejected => active.retire(),
        }
    }

    pub(super) fn bounce_arrangement_selection(
        &mut self,
        window: &Window,
        mute_sources: bool,
        merged: bool,
    ) {
        if self.mode != EditorMode::Arrangement
            || !self.focus.is_focused(window)
            || self.timeline_nav.sections.naming()
            || self.tracks.name.is_editing()
            || self.interaction.clip_name_edit.is_some()
            || self.has_blocking_overlay()
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            return;
        }
        let target = if self
            .interaction
            .time_selection
            .is_some_and(|s| s.anchor_frame != s.end_frame)
        {
            match self.bounce_time_selection_target(merged) {
                Ok(target) => target,
                Err(reason) => {
                    self.error = Some(reason.into());
                    return;
                }
            }
        } else if merged {
            self.error = Some("select a time range or track headers to bounce to one track".into());
            return;
        } else {
            BounceTarget::Clips(self.selected_clip_ids())
        };
        self.start_arrangement_bounce(
            target,
            false,
            if mute_sources {
                BounceAdoption::NewTracksMutingSources
            } else {
                BounceAdoption::NewTracks
            },
        );
    }

    fn bounce_time_selection_target(&mut self, merged: bool) -> Result<BounceTarget, &'static str> {
        self.reconcile_arrangement_focus();
        let Some(range) = self.normalized_time_selection() else {
            return Err(self.range_without_tracks_reason());
        };
        let Some(state) = &self.state else {
            return Err("bounce time selection no longer belongs to current tracks");
        };
        self.timeline_nav
            .arrangement_focus
            .projection
            .filter_bounce_time_range(&state.project, range, merged)
    }

    pub(super) fn start_consolidate_bounce(&mut self, target: BounceTarget) -> bool {
        matches!(
            self.start_arrangement_bounce(target, true, BounceAdoption::NewTracks),
            BounceStart::Started(_)
        )
    }

    pub(super) fn bounce_tracks_in_place(
        &mut self,
        tracks: &[hex_project::TrackId],
        generation: u64,
        revision: u64,
    ) {
        if generation != self.project_generation
            || self.state.as_ref().is_none_or(|s| s.revision != revision)
        {
            return;
        }
        let target = match tracks {
            [] => return,
            [track] => BounceTarget::Track(*track),
            many => BounceTarget::Tracks(many.to_vec()),
        };
        self.start_arrangement_bounce(target, true, BounceAdoption::NewTracks);
    }

    fn bounce_blocked_by_gesture(&self) -> bool {
        self.edit_blocked_outside_request_queue()
            || self.interaction.arrangement_pan.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.track_resize_active()
            || self.interaction.loop_rail_gesture.is_some()
            || self.device_panel.gesture.snapshot().is_some()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.active_clip_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.timeline_nav.sections.held()
            || self.section_install_pending()
            || self.scrub_active()
            || self.midi_editor.note_gesture.is_some()
            || self.midi_editor.group_gesture.is_some()
            || self.midi_editor.stroke.is_some()
            || self.midi_editor.ruler.held()
            || self.midi_editor.time_selection.gesture.is_some()
            || self.audio_detail.event.gesture.is_some()
            || self.clip_loop_held()
    }

    pub(in crate::editor) fn active_bounce_status(&self) -> String {
        if self
            .persistence
            .bounce_control
            .as_ref()
            .is_some_and(ExportControl::is_cancelled)
        {
            "cancelling bounce".into()
        } else {
            "bouncing audio · escape cancels".into()
        }
    }

    pub(in crate::editor) fn clear_active_bounce_display(&mut self) {
        self.persistence.bounce_fraction = 0.0;
        self.persistence.bounce_progress_revision = 0;
        self.persistence.in_place_bounce = None;
        self.persistence.bounce_target = None;
        self.persistence.bounce_lock = None;
    }

    fn plan_bounce_display(
        &self,
        target: &BounceTarget,
        in_place: bool,
        adoption: BounceAdoption,
    ) -> Result<Option<PlannedBounceDisplay>, String> {
        let Some(state) = &self.state else {
            return Ok(None);
        };
        let plan = state
            .project
            .validate_bounce_adoption(target, in_place, adoption)
            .and_then(|()| state.project.plan_arrangement_bounce(target, in_place))
            .map_err(|reason| reason.to_string())?;
        let in_place_display = (in_place && (target.is_whole_track() || target.is_merge_into()))
            .then(|| {
                super::bounce_visual::InPlaceBounceDisplay::from_plan(
                    self.project_generation,
                    &state.project,
                    target,
                    &plan,
                )
            })
            .flatten();
        let target_display = (!in_place || !target.is_whole_track())
            .then(|| {
                super::bounce_visual::BounceTargetDisplay::from_plan(
                    self.project_generation,
                    &state.project,
                    target,
                    &plan,
                )
            })
            .flatten();
        let lock = super::bounce_lock::BounceLock::from_plan(
            self.project_generation,
            &state.project,
            target,
            in_place,
            &plan,
        );
        Ok(Some(PlannedBounceDisplay {
            revision: state.revision,
            in_place: in_place_display,
            target: target_display,
            lock,
        }))
    }

    fn submit_bounce_job(
        &mut self,
        planned: PlannedBounceDisplay,
        target: BounceTarget,
        in_place: bool,
        adoption: BounceAdoption,
        control: ExportControl,
    ) -> bool {
        if self.enqueue(Request::BounceArrangement {
            project_generation: self.project_generation,
            revision: planned.revision,
            target,
            in_place,
            adoption,
            control: control.clone(),
        }) {
            self.persistence.bounce_fraction = 0.0;
            self.persistence.bounce_progress_revision = 0;
            self.persistence.in_place_bounce = planned.in_place;
            self.persistence.bounce_target = planned.target;
            self.persistence.bounce_lock = Some(planned.lock);
            self.persistence.bounce_control = Some(control);
            self.status = self.active_bounce_status();
            self.error = None;
            true
        } else {
            false
        }
    }

    fn start_arrangement_bounce(
        &mut self,
        target: BounceTarget,
        in_place: bool,
        adoption: BounceAdoption,
    ) -> BounceStart {
        if let Some(control) = self.persistence.bounce_control.as_ref() {
            self.error = Some(
                if control.is_cancelled() {
                    "wait for bounce cancellation to finish"
                } else {
                    super::bounce_lock::BOUNCE_ALREADY_ACTIVE_ERROR
                }
                .into(),
            );
            return BounceStart::Rejected;
        }
        if self.edit_pending() || self.bounce_blocked_by_gesture() {
            self.error = Some("finish or cancel the current edit before bouncing".into());
            return BounceStart::Rejected;
        }
        if matches!(&target, BounceTarget::Clips(clips) if clips.is_empty()) {
            self.status = "select clips or a time range to bounce".into();
            return BounceStart::Rejected;
        }
        let planned = match self.plan_bounce_display(&target, in_place, adoption) {
            Ok(Some(planned)) => planned,
            Ok(None) => return BounceStart::Rejected,
            Err(reason) => {
                self.error = Some(reason.into());
                return BounceStart::Rejected;
            }
        };
        let control = ExportControl::default();
        if self.submit_bounce_job(planned, target, in_place, adoption, control.clone()) {
            BounceStart::Started(control)
        } else {
            BounceStart::Rejected
        }
    }

    pub(super) fn poll_bounce_progress(&mut self) -> bool {
        let (fraction, revision) =
            self.persistence
                .bounce_control
                .as_ref()
                .map_or((0.0, 0), |control| {
                    (
                        control.bounce_fraction(),
                        control.bounce_progress_revision(),
                    )
                });
        let changed = self.persistence.bounce_fraction != fraction
            || self.persistence.bounce_progress_revision != revision;
        self.persistence.bounce_fraction = fraction;
        self.persistence.bounce_progress_revision = revision;
        changed
    }

    pub(super) fn cancel_bounce(&mut self) -> bool {
        if let Some(control) = &self.persistence.bounce_control
            && control.cancel()
        {
            self.status = "cancelling bounce".into();
            return true;
        }
        false
    }

    /// A refused or disconnected job has no terminal to release its UI.
    pub(super) fn abandon_bounce(&mut self) -> bool {
        let Some(control) = self.persistence.bounce_control.take() else {
            return false;
        };
        control.cancel();
        self.clear_active_bounce_display();
        self.browser.collecting_samples = false;
        if let Some(drop) = self.persistence.pending_bounce_drop.take() {
            drop.drag.retire();
        }
        true
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use crate::editor::loop_selection_ui_test::{click, fixture_with_bounce_media, pump};
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};

    #[gpui::test]
    fn bounce_status_bar_fills_from_the_active_job(cx: &mut TestAppContext) {
        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, false);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let job = hex_session::service::ExportControl::default();
        editor.update(cx, |view, cx| {
            view.persistence.bounce_control = Some(job.clone());
            cx.notify();
        });
        visual.run_until_parked();
        let track = visual.debug_bounds("bounce-status-progress").unwrap();
        assert!(visual.debug_bounds("bounce-progress-fill").is_none());

        for (index, fraction) in [(0, 0.5), (1, 1.0)] {
            job.for_bounce_item(index, 2).unwrap().finish_bounce_item();
            editor.update(cx, |view, cx| {
                assert!(view.poll_bounce_progress());
                cx.notify();
            });
            visual.run_until_parked();
            let fill = visual.debug_bounds("bounce-progress-fill").unwrap();
            assert_eq!(fill.left(), track.left());
            assert!(
                (f32::from(fill.size.width) - f32::from(track.size.width) * fraction).abs() < 1.0
            );
        }
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(job.is_cancelled());
    }

    #[gpui::test]
    fn in_place_bounce_shows_per_track_progress_and_retires_cleanly(cx: &mut TestAppContext) {
        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let (tracks, plan) = editor.update(&mut visual, |view, cx| {
            view.viewport = Some(crate::editor::viewport::Viewport {
                start: 0,
                length: 96_000,
            });
            let state = view.state.as_ref().unwrap();
            let tracks: Vec<_> = state
                .project
                .tracks()
                .iter()
                .map(hex_project::Track::id)
                .collect();
            assert_eq!(tracks.len(), 2);
            let target = hex_project::BounceTarget::Tracks(tracks.clone());
            let plan = state
                .project
                .plan_arrangement_bounce(&target, true)
                .unwrap();
            assert_eq!(plan.len(), 2);
            let job = hex_session::service::ExportControl::default();
            job.prepare_bounce_items(plan.len()).unwrap();
            view.persistence.in_place_bounce =
                crate::editor::bounce_visual::InPlaceBounceDisplay::from_plan(
                    view.project_generation,
                    &state.project,
                    &target,
                    &plan,
                );
            view.persistence.bounce_control = Some(job);
            cx.notify();
            (tracks, plan)
        });
        let _ = plan;
        visual.run_until_parked();
        let (t0, t1) = (tracks[0].value(), tracks[1].value());
        let sel = |name: String| -> &'static str { Box::leak(name.into_boxed_str()) };

        // Initially both tracks are dimmed/queued: pending footprint + header rail + badge visible, no filled clip yet.
        for id in [t0, t1] {
            assert!(
                visual
                    .debug_bounds(sel(format!("bounce-track-overlay-{id}")))
                    .is_some()
            );
            assert!(
                visual
                    .debug_bounds(sel(format!("bounce-track-pending-{id}")))
                    .is_some()
            );
            assert!(
                visual
                    .debug_bounds(sel(format!("bounce-track-badge-{id}")))
                    .is_some()
            );
            assert!(
                visual
                    .debug_bounds(sel(format!("bounce-header-progress-{id}")))
                    .is_some()
            );
            assert!(
                visual
                    .debug_bounds(sel(format!("bounce-track-filled-{id}")))
                    .is_none()
            );
            assert!(
                visual
                    .debug_bounds(sel(format!("bounce-header-fill-{id}")))
                    .is_none()
            );
        }

        // Start item 1 out of order (parallel LPTF): poll_bounce_progress detects the Active transition.
        let item1 = editor.read_with(&visual, |view, _| {
            view.persistence
                .bounce_control
                .as_ref()
                .unwrap()
                .for_bounce_item(1, 2)
                .unwrap()
        });
        editor.update(&mut visual, |view, cx| {
            assert!(view.poll_bounce_progress());
            cx.notify();
        });
        visual.run_until_parked();

        item1.record_bounce_preview(0, 4, &[[0.25, -0.5], [-0.75, 0.125]]);
        editor.update(&mut visual, |view, cx| {
            assert!(view.poll_bounce_progress());
            cx.notify();
        });
        visual.run_until_parked();
        let wave = visual
            .debug_bounds(sel(format!("bounce-waveform-{t1}")))
            .expect("live rendered prefix");
        let filled = visual
            .debug_bounds(sel(format!("bounce-track-filled-{t1}")))
            .unwrap();
        assert!(wave.left() >= filled.left() && wave.right() <= filled.right());
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-waveform-{t0}")))
                .is_none()
        );
        item1.record_bounce_preview(2, 4, &[[0.0; 2]; 2]);

        // Finish item 1 while item 0 is still Queued: track 1 fills completely while track 0 stays pending.
        item1.finish_bounce_item();
        editor.update(&mut visual, |view, cx| {
            assert!(view.poll_bounce_progress());
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-track-filled-{t1}")))
                .is_some()
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-track-pending-{t1}")))
                .is_none()
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-header-fill-{t1}")))
                .is_some()
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-track-pending-{t0}")))
                .is_some()
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-track-filled-{t0}")))
                .is_none()
        );

        // Abandoning/completing retires every per-track overlay cleanly.
        editor.update(&mut visual, |view, cx| {
            assert!(view.abandon_bounce());
            cx.notify();
        });
        visual.run_until_parked();
        for id in [t0, t1] {
            assert!(
                visual
                    .debug_bounds(sel(format!("bounce-track-overlay-{id}")))
                    .is_none()
            );
            assert!(
                visual
                    .debug_bounds(sel(format!("bounce-header-progress-{id}")))
                    .is_none()
            );
        }
    }

    #[gpui::test]
    fn b_prints_a_time_selection_with_its_track_input_and_undo_restores_both(
        cx: &mut TestAppContext,
    ) {
        use hex_project::{Command, RoutingCommand, RoutingOwner, TrackCommand};
        use hex_session::service::Request;

        let (handle, editor, _, _, files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Import(files.root().join("samples/loop.wav"))));
        });
        pump(&editor, &mut visual);
        let (source, destination) = editor.update(&mut visual, |view, _| {
            let tracks = view.state.as_ref().unwrap().project.tracks();
            let source = tracks[0].id();
            let destination = tracks[2].id();
            assert!(
                view.enqueue(Request::Edit(Command::from(TrackCommand::Gain {
                    track: source,
                    gain: 0.5
                })))
            );
            assert!(view.enqueue(Request::Edit(Command::from(
                RoutingCommand::AssignTrackAudioInput {
                    source: Some(RoutingOwner::Track(source)),
                    destination
                }
            ))));
            (source, destination)
        });
        pump(&editor, &mut visual);
        let before = editor.update(&mut visual, |view, _| {
            view.interaction.time_selection = Some(crate::editor::time_selection::TimeSelection {
                anchor_track: Some(destination),
                end_track: Some(destination),
                anchor_frame: 12013,
                end_frame: 36007,
            });
            view.state.as_ref().unwrap().project.clone()
        });
        visual.simulate_keystrokes("b");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(project.tracks().len(), 4);
            assert_eq!(project.track(source), before.track(source));
            assert_eq!(project.audio_feeds(), before.audio_feeds());
            let [left, middle, right] = project.track(destination).unwrap().clips() else {
                panic!("selected part and two neighbors")
            };
            assert!(left.active() && !middle.active() && right.active());
            let clip = &project.tracks()[3].clips()[0];
            assert_eq!((clip.start(), clip.duration()), (12013, 36007 - 12013));
            let printed = hex_media::decode_wav_file(
                project.asset(clip.asset()).unwrap().path(),
                hex_media::Limits::new(2_000_000, 96_000),
            )
            .unwrap();
            for frame in printed.audio().frames() {
                assert!(
                    frame.iter().all(|sample| (sample - 0.375).abs() < 1e-6),
                    "expected one clip and one post-fader input, got {frame:?}"
                );
            }
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(project.tracks(), before.tracks());
            assert_eq!(project.audio_feeds(), before.audio_feeds());
        });
    }

    #[gpui::test]
    fn rendered_shift_b_bounces_a_multitrack_range_to_one_track(cx: &mut TestAppContext) {
        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let (tracks, before) = editor.update(&mut visual, |view, cx| {
            view.viewport = Some(crate::editor::viewport::Viewport {
                start: 0,
                length: 96_000,
            });
            view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
            cx.notify();
            let project = &view.state.as_ref().unwrap().project;
            let tracks = project
                .tracks()
                .iter()
                .map(hex_project::Track::id)
                .collect::<Vec<_>>();
            (tracks, project.snapshot().tracks)
        });
        visual.run_until_parked();
        let lane_id = |index: usize| -> &'static str {
            Box::leak(format!("arrangement-lane-{}", tracks[index].value()).into_boxed_str())
        };
        let audio_id = lane_id(0);
        let midi_id = lane_id(1);
        for mute in [false, true] {
            let midi = visual.debug_bounds(midi_id).unwrap();
            let audio = visual.debug_bounds(audio_id).unwrap();
            let from = gpui::point(midi.origin.x + midi.size.width * 0.3, midi.center().y);
            let to = gpui::point(audio.origin.x + audio.size.width * 0.85, audio.center().y);
            visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            let range =
                editor.read_with(&visual, |view, _| view.normalized_time_selection().unwrap());
            assert_eq!(range.tracks(), tracks);
            visual.simulate_keystrokes(if mute { "shift-b" } else { "cmd-shift-b" });
            if mute {
                b_up(&mut visual);
            }
            pump(&editor, &mut visual);
            let after = editor.read_with(&visual, |view, _| {
                assert!(view.error.is_none(), "{:?}", view.error);
                let project = &view.state.as_ref().unwrap().project;
                assert_eq!(project.tracks().len(), 3);
                let [clip] = project.tracks()[2].clips() else {
                    panic!("one bounced clip")
                };
                assert_eq!(
                    (clip.start(), clip.duration()),
                    (range.start(), range.duration())
                );
                assert_eq!(
                    project.time_range_has_active_clips(&range).unwrap(),
                    Some(!mute)
                );
                let snapshot = project.snapshot().tracks;
                if !mute {
                    assert_eq!(snapshot[..2], before);
                }
                snapshot
            });
            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                assert_eq!(
                    view.state.as_ref().unwrap().project.snapshot().tracks,
                    before
                );
            });
            if mute {
                visual.simulate_keystrokes("cmd-shift-z");
                pump(&editor, &mut visual);
                editor.read_with(&visual, |view, _| {
                    assert_eq!(
                        view.state.as_ref().unwrap().project.snapshot().tracks,
                        after
                    );
                });
            }
        }
    }

    #[gpui::test]
    fn shift_b_on_selected_headers_merges_the_tracks_with_one_undo(cx: &mut TestAppContext) {
        check_header_merge(cx, false);
    }

    #[gpui::test]
    fn shift_b_on_selected_headers_also_works_in_keyboard_mode(cx: &mut TestAppContext) {
        check_header_merge(cx, true);
    }

    fn check_header_merge(cx: &mut TestAppContext, keyboard: bool) {
        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let (tracks, original) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            let tracks: Vec<_> = p.tracks().iter().map(hex_project::Track::id).collect();
            (tracks, p.snapshot())
        });
        assert_eq!(tracks.len(), 2);
        let click = |visual: &mut VisualTestContext, track: hex_project::TrackId, modifiers| {
            let name = format!("track-name-{}", track.value());
            let header = visual
                .debug_bounds(Box::leak(name.into_boxed_str()))
                .unwrap();
            visual.simulate_click(header.center(), modifiers);
            visual.run_until_parked();
        };
        click(&mut visual, tracks[0], Modifiers::default());
        click(&mut visual, tracks[1], Modifiers::command());
        editor.update(&mut visual, |view, _| {
            view.recording.computer_keyboard.enabled = keyboard;
        });
        visual.simulate_keystrokes("shift-b");
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let display = v.persistence.in_place_bounce.as_ref().unwrap();
            assert!(display.tracks.contains_key(&tracks[1]), "progress shows");
            assert!(display.dimmed_descendants.contains(&tracks[0]));
            let lock = v.persistence.bounce_lock.as_ref().unwrap();
            assert!(tracks.iter().all(|id| lock.locks_track_structurally(*id)));
        });
        // The held key repeats until its release.
        visual.simulate_keystrokes("shift-b");
        pump(&editor, &mut visual);
        visual.simulate_keystrokes("shift-b");
        b_up(&mut visual);
        let merged = editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            assert!(v.persistence.bounce_control.is_none(), "one bounce");
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), 1);
            assert_eq!(p.tracks()[0].clips().len(), 1);
            p.tracks()[0].id()
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                original.tracks
            );
        });

        // One header bounces that track and leaves the other alone.
        click(&mut visual, tracks[1], Modifiers::default());
        visual.simulate_keystrokes("shift-b");
        b_up(&mut visual);
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            assert!(p.track(merged).is_none());
            assert_eq!(p.snapshot().tracks[0], original.tracks[0]);
            assert!(p.track(tracks[1]).unwrap().instrument().is_none());
            assert_eq!(p.track(tracks[1]).unwrap().clips().len(), 1);
        });
    }

    #[gpui::test]
    fn rendered_cmd_b_bounces_a_group_range_without_touching_the_source_rows(
        cx: &mut TestAppContext,
    ) {
        check_rendered_group_range(cx, false);
    }

    #[gpui::test]
    fn rendered_b_commits_the_group_gate_and_bounce_in_one_undo(cx: &mut TestAppContext) {
        check_rendered_group_range(cx, true);
    }

    fn check_rendered_group_range(cx: &mut TestAppContext, mute: bool) {
        use hex_project::{Command, TrackSelectionIds};
        use hex_session::service::Request;

        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        editor.update(&mut visual, |v, _| {
            let tracks: Vec<_> = v
                .state
                .as_ref()
                .unwrap()
                .project
                .tracks()
                .iter()
                .map(hex_project::Track::id)
                .collect();
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::GroupTracks {
                    tracks: TrackSelectionIds::new(&tracks).unwrap(),
                    name: "sources".into(),
                }
            ))));
        });
        pump(&editor, &mut visual);
        let (group, before) = editor.update(&mut visual, |v, cx| {
            let project = &v.state.as_ref().unwrap().project;
            let group = &project.tracks()[0];
            assert!(group.is_group());
            v.viewport = Some(crate::editor::viewport::Viewport {
                start: 0,
                length: 96_000,
            });
            v.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
            cx.notify();
            (group.id(), project.snapshot())
        });
        visual.run_until_parked();
        let lane = visual
            .debug_bounds(Box::leak(
                format!("arrangement-lane-{}", group.value()).into_boxed_str(),
            ))
            .unwrap();
        let from = gpui::point(lane.origin.x + lane.size.width * 0.4, lane.center().y);
        let to = gpui::point(lane.origin.x + lane.size.width * 0.6, lane.center().y);
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let range = editor.read_with(&visual, |v, _| v.normalized_time_selection().unwrap());
        assert_eq!(range.tracks(), &[group]);
        assert!(range.start() < 48_000 && range.end() > 48_000);
        visual.simulate_keystrokes(if mute { "b" } else { "cmd-b" });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            let mut tracks = p.snapshot().tracks;
            let bounce = p.tracks().last().unwrap();
            assert_eq!(bounce.parent_group(), None);
            let clip = &bounce.clips()[0];
            assert_eq!(
                (clip.start(), clip.duration()),
                (range.start(), range.duration())
            );
            tracks.pop();
            if mute {
                assert_eq!(
                    tracks[0].group_output_mutes,
                    vec![
                        hex_project::GroupOutputMuteRange::new(range.start(), range.end()).unwrap()
                    ]
                );
                tracks[0].group_output_mutes.clear();
            }
            assert_eq!(tracks, before.tracks);
        });
        let group_mute_selector =
            Box::leak(format!("group-output-mute-{}-0", group.value()).into_boxed_str());
        let group_badge_selector =
            Box::leak(format!("group-output-mute-badge-{}-0", group.value()).into_boxed_str());
        let first_child = before.tracks[1].id;
        let child_mute_selector =
            Box::leak(format!("inherited-group-output-mute-{first_child}-0").into_boxed_str());
        if mute {
            let group_mute = visual
                .debug_bounds(group_mute_selector)
                .expect("group lane must show a visual output mute overlay after `b`");
            let child_mute = visual
                .debug_bounds(child_mute_selector)
                .expect("expanded child lane must show inherited group mute overlay after `b`");
            assert!(
                visual.debug_bounds(group_badge_selector).is_some(),
                "wide group mute overlay should show the lowercase `muted` badge"
            );
            let expected_left = f32::from(lane.origin.x)
                + f32::from(lane.size.width) * (range.start() as f32 / 96_000.0);
            let expected_width = f32::from(lane.size.width) * (range.duration() as f32 / 96_000.0);
            assert!((f32::from(group_mute.origin.x) - expected_left).abs() < 1.5);
            assert!((f32::from(group_mute.size.width) - expected_width).abs() < 1.5);
            assert!((f32::from(child_mute.origin.x) - expected_left).abs() < 1.5);
            assert!((f32::from(child_mute.size.width) - expected_width).abs() < 1.5);

            // Pressing `/` on the same group time selection unmutes the group
            // range and clears both group and descendant mute overlays.
            visual.simulate_keystrokes("/");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert!(v.error.is_none(), "{:?}", v.error);
                let p = &v.state.as_ref().unwrap().project;
                assert!(p.track(group).unwrap().group_output_mutes().is_empty());
            });
            assert!(visual.debug_bounds(group_mute_selector).is_none());
            assert!(visual.debug_bounds(child_mute_selector).is_none());

            // Pressing `/` again on the same group time selection toggles the
            // group output mute back on and restores both overlays.
            visual.simulate_keystrokes("/");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert!(v.error.is_none(), "{:?}", v.error);
                let p = &v.state.as_ref().unwrap().project;
                assert_eq!(
                    p.track(group).unwrap().group_output_mutes(),
                    &[hex_project::GroupOutputMuteRange::new(range.start(), range.end()).unwrap()]
                );
            });
            assert!(visual.debug_bounds(group_mute_selector).is_some());
            assert!(visual.debug_bounds(child_mute_selector).is_some());

            // Undo re-mute, undo unmute, then undo the bounce itself.
            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
            assert!(visual.debug_bounds(group_mute_selector).is_none());
            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
            assert!(visual.debug_bounds(group_mute_selector).is_some());
            assert!(visual.debug_bounds(child_mute_selector).is_some());

            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert_eq!(
                    v.state.as_ref().unwrap().project.snapshot().tracks,
                    before.tracks
                );
            });
            assert!(visual.debug_bounds(group_mute_selector).is_none());
            assert!(visual.debug_bounds(child_mute_selector).is_none());
        } else {
            assert!(visual.debug_bounds(group_mute_selector).is_none());
            assert!(visual.debug_bounds(child_mute_selector).is_none());
        }
    }

    #[gpui::test]
    fn empty_bounce_shortcuts_prompt_for_a_selection_without_starting_a_job(
        cx: &mut TestAppContext,
    ) {
        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let before = editor.read_with(&visual, |view, _| {
            assert!(view.selected_clip_ids().is_empty());
            assert!(view.normalized_time_selection().is_none());
            view.state.as_ref().unwrap().revision
        });
        for key in ["b", "b", "cmd-b"] {
            visual.simulate_keystrokes(key);
            visual.run_until_parked();
            editor.read_with(&visual, |view, _| {
                assert!(view.error.is_none(), "{:?}", view.error);
                assert_eq!(view.status, "select clips or a time range to bounce");
                assert!(view.persistence.bounce_control.is_none());
                assert_eq!(view.worker_requests_pending, 0);
                assert_eq!(view.state.as_ref().unwrap().revision, before);
            });
        }
    }

    #[gpui::test]
    fn explicit_bounce_shortcuts_keep_working_with_the_midi_keyboard_on(cx: &mut TestAppContext) {
        let (handle, editor, audio, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        click(&mut visual, audio, false);
        visual.simulate_keystrokes("m");
        let before = editor.read_with(&visual, |view, _| {
            assert!(view.recording.computer_keyboard.enabled);
            view.state.as_ref().unwrap().project.snapshot().tracks
        });
        for (key, mixed, source_active) in [
            ("cmd-b", false, true),
            ("b", false, false),
            ("cmd-shift-b", true, true),
            ("shift-b", true, false),
        ] {
            if mixed {
                editor.update(&mut visual, |view, _| {
                    let tracks = view.state.as_ref().unwrap().project.tracks();
                    view.interaction.time_selection =
                        Some(crate::editor::time_selection::TimeSelection {
                            anchor_track: Some(tracks[0].id()),
                            end_track: Some(tracks[1].id()),
                            anchor_frame: 0,
                            end_frame: 24_000,
                        });
                });
            } else {
                click(&mut visual, audio, false);
            }
            visual.simulate_keystrokes(key);
            if key == "shift-b" {
                b_up(&mut visual);
            }
            pump(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                let project = &view.state.as_ref().unwrap().project;
                assert_eq!(
                    project.tracks().len(),
                    before.len() + 1,
                    "{key} did not bounce: {:?} · {}",
                    view.error,
                    view.status
                );
                assert_eq!(project.tracks()[0].clips()[0].active(), source_active);
                assert!(view.recording.computer_keyboard.enabled);
                assert!(view.persistence.bounce_control.is_none());
            });
            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                assert_eq!(
                    view.state.as_ref().unwrap().project.snapshot().tracks,
                    before
                );
            });
        }

        editor.update(&mut visual, |view, _| {
            view.midi_editor.recorder.set_test_preparing()
        });
        visual.simulate_keystrokes("cmd-b");
        editor.read_with(&visual, |view, _| {
            assert!(view.midi_editor.recorder.preparing());
            assert!(view.persistence.bounce_control.is_none());
            assert_eq!(view.worker_requests_pending, 0);
            assert_eq!(
                view.error.as_deref(),
                Some("finish or cancel the current edit before bouncing")
            );
        });
    }

    #[gpui::test]
    fn rendered_b_mutes_sources_and_cmd_b_keeps_originals_with_one_undo(cx: &mut TestAppContext) {
        let (handle, editor, audio, _, files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        click(&mut visual, audio, false);
        let original =
            editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
        visual.simulate_keystrokes("cmd-b");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), original.tracks.len() + 1);
            assert!(p.clip(audio).unwrap().active());
            let clip = &p.tracks()[1].clips()[0];
            assert_eq!((clip.start(), clip.duration()), (0, 48_000));
            assert!(
                p.asset(clip.asset())
                    .unwrap()
                    .path()
                    .starts_with(std::fs::canonicalize(files.root()).unwrap())
            );
            assert!(v.persistence.bounce_control.is_none());
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        click(&mut visual, audio, false);
        visual.simulate_keystrokes("b");
        pump(&editor, &mut visual);
        let muted = editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), original.tracks.len() + 1);
            assert!(!p.clip(audio).unwrap().active());
            assert!(p.tracks()[1].clips()[0].active());
            assert!(v.persistence.bounce_control.is_none());
            p.snapshot()
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let p = v.state.as_ref().unwrap().project.snapshot();
            assert_eq!(p.tracks, original.tracks);
        });
        visual.simulate_keystrokes("cmd-shift-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                muted.tracks
            );
        });
    }
    /// Start a rendered drag of `clip` and hover the middle of `track`'s lane.
    fn hover_drag(
        visual: &mut VisualTestContext,
        clip: hex_project::ClipId,
        track: hex_project::TrackId,
    ) -> gpui::Point<gpui::Pixels> {
        let surface = visual
            .debug_bounds(Box::leak(
                format!("clip-drag-surface-{}", clip.value()).into_boxed_str(),
            ))
            .expect("audio drag surface");
        let lane = visual
            .debug_bounds(Box::leak(
                format!("arrangement-lane-{}", track.value()).into_boxed_str(),
            ))
            .expect("destination lane");
        let down = surface.center();
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            gpui::point(down.x + gpui::px(12.0), down.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        let target = gpui::point(down.x + gpui::px(40.0), lane.center().y);
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        target
    }
    fn b_up(visual: &mut VisualTestContext) {
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("b").unwrap(),
        });
        visual.run_until_parked();
    }
    #[gpui::test]
    fn held_b_drop_bounces_at_the_drop_and_leaves_the_source(cx: &mut TestAppContext) {
        let (handle, editor, audio, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let (original, source_track, target_track) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            (p.snapshot(), p.tracks()[0].id(), p.tracks()[1].id())
        });
        let release = hover_drag(&mut visual, audio, target_track);
        visual.simulate_keystrokes("b");
        visual.run_until_parked();
        let start = editor.read_with(&visual, |v, _| {
            assert!(v.persistence.drag_bounce_held);
            assert_eq!(v.status, super::DRAG_BOUNCE_HINT);
            assert!(
                v.persistence.bounce_control.is_none(),
                "b never bounces the selection mid-drag"
            );
            let preview = v
                .interaction
                .active_clip_drag
                .as_ref()
                .unwrap()
                .preview
                .get();
            preview.expect("lane preview").start_frame
        });
        let x = visual.debug_bounds("clip-drop-preview").unwrap().left();
        crate::editor::clip_drag_ui_test::assert_clip_move_guides(&mut visual, x);
        visual.simulate_mouse_up(release, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        // Before the worker's terminal is received the frozen ghost still paints
        // at the destination and the source remains where it was.
        editor.read_with(&visual, |v, _| {
            assert!(v.pending_bounce_drag().is_some());
            assert!(v.interaction.active_clip_drag.is_none() && !v.persistence.drag_bounce_held);
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.snapshot().tracks, original.tracks);
        });
        assert!(visual.debug_bounds("clip-drop-preview").is_some());
        let progress = visual
            .debug_bounds("bounce-status-progress")
            .expect("bounce shows progress before the terminal is received");
        let status = visual.debug_bounds("editor-status-bar").unwrap();
        assert!(progress.top() >= status.top() && progress.bottom() <= status.bottom());
        crate::editor::clip_drag_ui_test::assert_clip_move_guides(&mut visual, x);
        assert!(
            visual
                .debug_bounds(Box::leak(
                    format!("clip-name-{}", audio.value()).into_boxed_str()
                ))
                .is_some(),
            "the source clip keeps painting at its original place"
        );
        pump(&editor, &mut visual);
        let dropped = editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            assert!(
                v.persistence.pending_bounce_drop.is_none()
                    && v.persistence.bounce_control.is_none()
            );
            let cursor = v
                .interaction
                .edit_cursor
                .expect("cursor at the adopted bounce");
            assert_eq!((cursor.track, cursor.frame), (Some(target_track), start));
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), original.tracks.len());
            let source = p.clip(audio).unwrap();
            assert_eq!(
                (source.start(), source.duration(), source.active()),
                (0, 48_000, true)
            );
            assert_eq!(p.track(source_track).unwrap().clips().len(), 1);
            let bounced = &p.track(target_track).unwrap().clips()[0];
            assert_eq!((bounced.start(), bounced.duration()), (start, 48_000));
            p.snapshot()
        });
        assert!(visual.debug_bounds("clip-drop-preview").is_none());
        assert!(visual.debug_bounds("bounce-status-progress").is_none());
        assert!(visual.debug_bounds("clip-move-guide-line").is_none());
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let p = v.state.as_ref().unwrap().project.snapshot();
            assert_eq!(p.tracks, original.tracks);
        });
        visual.simulate_keystrokes("cmd-shift-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let p = v.state.as_ref().unwrap().project.snapshot();
            assert_eq!(p.tracks, dropped.tracks);
        });
    }
    #[gpui::test]
    fn b_released_before_the_drop_moves_normally(cx: &mut TestAppContext) {
        let (handle, editor, audio, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let (tracks, target_track) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            (p.tracks().len(), p.tracks()[1].id())
        });
        let release = hover_drag(&mut visual, audio, target_track);
        visual.simulate_keystrokes("b");
        b_up(&mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(!v.persistence.drag_bounce_held);
            assert!(v.status.is_empty());
        });
        visual.simulate_mouse_up(release, MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            assert!(
                v.persistence.pending_bounce_drop.is_none()
                    && v.persistence.bounce_control.is_none()
            );
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), tracks);
            assert!(p.tracks()[0].clips().is_empty(), "the source moved");
            assert!(
                p.track(target_track)
                    .unwrap()
                    .clips()
                    .iter()
                    .any(|c| c.id() == audio)
            );
        });
    }
    #[gpui::test]
    fn range_precedence_is_exact_and_shortcuts_preserve_input_contexts(cx: &mut TestAppContext) {
        let (handle, editor, audio, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        click(&mut visual, audio, false);
        let (before, tracks) = editor.read_with(&visual, |v, _| {
            let state = v.state.as_ref().unwrap();
            (state.revision, state.project.tracks().len())
        });
        visual.update(|window, cx| {
            editor.read_with(cx, |v, _| v.browser.search.read(cx).focus(window))
        });
        visual.run_until_parked();
        for key in ["b", "cmd-b"] {
            visual.simulate_keystrokes(key);
            pump(&editor, &mut visual);
        }
        visual.update(|window, cx| editor.read_with(cx, |v, _| v.midi_editor.focus.focus(window)));
        visual.run_until_parked();
        for key in ["b", "cmd-b"] {
            visual.simulate_keystrokes(key);
            pump(&editor, &mut visual);
        }
        let value = visual.debug_bounds("project-tempo-value").unwrap();
        visual.simulate_mouse_down(value.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(value.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        for key in ["b", "cmd-b"] {
            visual.simulate_keystrokes(key);
            pump(&editor, &mut visual);
        }
        visual.simulate_keystrokes("escape");
        visual.update(|window, cx| editor.read_with(cx, |v, _| v.focus.focus(window)));
        visual.run_until_parked();
        editor.update(&mut visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().revision, before);
            assert!(v.persistence.bounce_control.is_none());
            v.recording.computer_keyboard.enabled = true;
        });
        visual.simulate_keystrokes("a");
        pump(&editor, &mut visual);
        editor.update(&mut visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().revision, before);
            assert!(v.persistence.bounce_control.is_none());
            v.recording.computer_keyboard.enabled = false;
            let track = v.state.as_ref().unwrap().project.tracks()[0].id();
            v.interaction.time_selection = Some(crate::editor::time_selection::TimeSelection {
                anchor_track: Some(track),
                end_track: Some(track),
                anchor_frame: 36_007,
                end_frame: 12_013,
            });
        });
        visual.simulate_keystrokes("b");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            let clip = &p.tracks()[1].clips()[0];
            assert_eq!((clip.start(), clip.duration()), (12_013, 23_994));
            // Same fragments as contextual `c`/`0` on that time selection.
            let sources = p.tracks()[0]
                .clips()
                .iter()
                .map(|c| (c.start(), c.duration(), c.active()))
                .collect::<Vec<_>>();
            assert_eq!(
                sources,
                [
                    (0, 12_013, true),
                    (12_013, 23_994, false),
                    (36_007, 11_993, true)
                ]
            );
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.update(&mut visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), tracks);
            assert_eq!(p.tracks()[0].clips().len(), 1);
            assert!(p.tracks()[0].clips()[0].active());
            let track = p.tracks()[0].id();
            v.interaction.time_selection = Some(crate::editor::time_selection::TimeSelection {
                anchor_track: Some(track),
                end_track: Some(track),
                anchor_frame: 12_013,
                end_frame: 36_007,
            });
        });
        visual.simulate_keystrokes("cmd-b");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            let clip = &p.tracks()[1].clips()[0];
            assert_eq!((clip.start(), clip.duration()), (12_013, 23_994));
            assert_eq!(p.tracks()[0].clips().len(), 1);
            let source = &p.tracks()[0].clips()[0];
            assert_eq!((source.start(), source.duration()), (0, 48_000));
            assert!(source.active());
            assert!(v.persistence.bounce_control.is_none());
        });
    }
    #[gpui::test]
    fn track_header_bounce_in_place_ignores_smaller_clip_and_time_selections(
        cx: &mut TestAppContext,
    ) {
        for console in [false, true] {
            check_track_header_console_bounce(cx, console);
        }
    }
    fn check_track_header_console_bounce(cx: &mut TestAppContext, console: bool) {
        use hex_project::{Command, TimeRange};
        use hex_session::service::Request;
        let (handle, editor, audio, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui::size(gpui::px(1280.0), gpui::px(900.0)));
        visual.run_until_parked();
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::DuplicateClip(audio)
            ))));
        });
        pump(&editor, &mut visual);
        click(&mut visual, audio, false);
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::AddScene {
                    name: "console".into()
                }
            ))));
        });
        pump(&editor, &mut visual);
        let scene = editor.read_with(&visual, |v, _| {
            v.state.as_ref().unwrap().project.scenes()[0].id()
        });
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::CopyArrangementAudioClipToSession {
                    source: audio,
                    scene
                }
            ))));
        });
        pump(&editor, &mut visual);
        let cell = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            let hex_project::SessionCellContent::Audio(c) =
                p.session_cell(p.tracks()[0].id(), scene).unwrap()
            else {
                panic!("cell")
            };
            c.id()
        });
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::SetSessionAudioClipLoop {
                    clip: cell,
                    loop_range: Some(hex_project::SessionAudioLoop::new(0, 24000).unwrap())
                }
            ))));
        });
        pump(&editor, &mut visual);

        let (track, original) = editor.update(&mut visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            let track = p.tracks()[0].id();
            assert_eq!(p.track(track).unwrap().clips().len(), 2);
            let original = p.snapshot();
            v.interaction.time_selection = Some(crate::editor::time_selection::TimeSelection {
                anchor_track: Some(track),
                end_track: Some(track),
                anchor_frame: 12000,
                end_frame: 24000,
            });
            (track, original)
        });
        editor.update(&mut visual, |v, cx| {
            v.mode = if console {
                crate::editor::EditorMode::Session
            } else {
                crate::editor::EditorMode::Arrangement
            };
            cx.notify();
        });
        visual.run_until_parked();
        let header = visual
            .debug_bounds(Box::leak(
                format!(
                    "{}-{}",
                    if console {
                        "session-track"
                    } else {
                        "track-name"
                    },
                    track.value()
                )
                .into_boxed_str(),
            ))
            .unwrap();
        visual.simulate_mouse_down(header.center(), MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(header.center(), MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        let index = editor.read_with(&visual, |v, _| {
            v.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .position(|item| item.label == "bounce in place")
                .expect("actual header menu offers whole-track bounce")
        });
        editor.update(&mut visual, |v, _| {
            // Header selection may clear a range. Keep a smaller range active
            // at dispatch to verify that the typed track intent never reads it.
            v.interaction.time_selection = Some(crate::editor::time_selection::TimeSelection {
                anchor_track: Some(track),
                end_track: Some(track),
                anchor_frame: 12000,
                end_frame: 24000,
            });
            assert_eq!(
                v.normalized_time_selection(),
                Some(TimeRange::new(vec![track], 12000, 24000).unwrap())
            );
        });
        for _ in 0..index {
            visual.simulate_keystrokes("down");
        }
        visual.simulate_keystrokes("enter");
        pump(&editor, &mut visual);
        let bounced = editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            let t = p.track(track).unwrap();
            assert_eq!(t.clips().len(), 1);
            assert_eq!((t.clips()[0].start(), t.clips()[0].duration()), (0, 96000));
            assert!(p.clip(audio).is_none());
            assert!(t.devices().is_empty() && t.instrument().is_none());
            let c = p.session_audio_clip(cell).unwrap();
            assert_eq!(
                c.loop_range(),
                Some(hex_project::SessionAudioLoop::new(24000, 48000).unwrap())
            );
            assert_eq!(c.id(), cell);

            p.snapshot()
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                original.tracks
            );
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().session,
                original.session
            )
        });
        visual.simulate_keystrokes("cmd-shift-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                bounced.tracks
            );
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().session,
                bounced.session
            )
        });
    }

    #[gpui::test]
    fn header_context_menu_bounces_all_selected_tracks_in_place_atomically(
        cx: &mut TestAppContext,
    ) {
        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let (tracks, original) = editor.update(&mut visual, |view, cx| {
            let project = &view.state.as_ref().unwrap().project;
            let tracks: Vec<_> = project
                .tracks()
                .iter()
                .map(hex_project::Track::id)
                .collect();
            assert!(tracks.len() >= 2);
            let original = project.snapshot();
            // Select every track header, matching Cmd+A (`SelectAllHeaderTracks`).
            view.tracks.selection.replace(&tracks);
            view.selected_track = Some(tracks[0]);
            cx.notify();
            (tracks, original)
        });
        visual.run_until_parked();
        let header = visual
            .debug_bounds(Box::leak(
                format!("track-name-{}", tracks[0].value()).into_boxed_str(),
            ))
            .unwrap();
        visual.simulate_mouse_down(header.center(), MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(header.center(), MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        let index = editor.read_with(&visual, |view, _| {
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .position(|item| item.label == "bounce in place")
                .expect("multi-track header menu offers bounce in place")
        });
        for _ in 0..index {
            visual.simulate_keystrokes("down");
        }
        visual.simulate_keystrokes("enter");
        pump(&editor, &mut visual);
        let bounced = editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let project = &view.state.as_ref().unwrap().project;
            for &track in &tracks {
                let row = project.track(track).unwrap();
                assert_eq!(row.clips().len(), 1);
                assert!(row.midi_clips().is_empty());
                assert!(row.devices().is_empty() && row.instrument().is_none());
            }
            project.snapshot()
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.snapshot().tracks,
                original.tracks
            );
        });
        visual.simulate_keystrokes("cmd-shift-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.snapshot().tracks,
                bounced.tracks
            );
        });
    }

    fn set_test_intro_section(
        editor: &gpui::Entity<super::EditorView>,
        visual: &mut VisualTestContext,
    ) {
        use hex_project::{BeatTime, Command};
        use hex_session::service::Request;

        editor.update(visual, |v, _| {
            let state = v.state.as_ref().unwrap();
            let revision = state.revision;
            let command = if let Some(existing) = state.project.arrangement_sections().first() {
                Command::from(hex_project::SectionCommand::SetArrangementSectionRange {
                    section: existing.id(),
                    start: BeatTime::ZERO,
                    end: BeatTime::from_raw(2 << 32),
                })
            } else {
                Command::from(hex_project::SectionCommand::AddArrangementSection {
                    name: "intro".into(),
                    color: hex_project::ElementColor::default(),
                    start: BeatTime::ZERO,
                    end: BeatTime::from_raw(2 << 32),
                })
            };
            assert!(v.enqueue(Request::EditArrangementSection {
                project_generation: v.project_generation,
                revision,
                command,
            }));
        });
        pump(editor, visual);
    }

    #[gpui::test]
    fn rendered_shift_b_under_section_filter_bounces_only_visible_tracks(cx: &mut TestAppContext) {
        use hex_project::{Command, TimeRange};
        use hex_session::service::Request;

        let (handle, editor, audio, _, files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let wav = files.root().join("samples/loop.wav");
        visual.run_until_parked();

        // Build 3 audio tracks: t0 (visible, gain 0.4), t1 (hidden, gain 1.0,
        // clip only in [48_000, 96_000)), t2 (visible, gain 0.8).
        let (t0, midi_track) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            (p.tracks()[0].id(), p.tracks()[1].id())
        });
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::RemoveTrack(midi_track)
            ))));
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::DuplicateClip(audio)
            ))));
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::Gain {
                    track: t0,
                    gain: 0.4,
                }
            ))));
            assert!(v.enqueue(Request::Import(wav.clone())));
            assert!(v.enqueue(Request::Import(wav.clone())));
        });
        pump(&editor, &mut visual);
        let (t1, t1_clip, t2, t2_clip) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), 3);
            (
                p.tracks()[1].id(),
                p.tracks()[1].clips()[0].id(),
                p.tracks()[2].id(),
                p.tracks()[2].clips()[0].id(),
            )
        });
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::MoveClip {
                    clip: t1_clip,
                    track: t1,
                    start: 48_000,
                }
            ))));
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::DuplicateClip(t2_clip)
            ))));
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::Gain {
                    track: t2,
                    gain: 0.8,
                }
            ))));
        });
        pump(&editor, &mut visual);
        set_test_intro_section(&editor, &mut visual);

        let before = editor.update(&mut visual, |v, cx| {
            let section = v
                .state
                .as_ref()
                .unwrap()
                .project
                .arrangement_sections()
                .last()
                .unwrap()
                .id();
            v.timeline_nav.sections.selected = Some(section);
            v.toggle_arrangement_focus();
            v.viewport = Some(crate::editor::viewport::Viewport {
                start: 0,
                length: 96_000,
            });
            v.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
            cx.notify();
            assert!(v.arrangement_track_visible(t0));
            assert!(!v.arrangement_track_visible(t1));
            assert!(v.arrangement_track_visible(t2));
            v.state.as_ref().unwrap().project.snapshot().tracks
        });
        visual.run_until_parked();

        let lane = |id: hex_project::TrackId| -> &'static str {
            Box::leak(format!("arrangement-lane-{}", id.value()).into_boxed_str())
        };
        assert!(visual.debug_bounds(lane(t1)).is_none());
        let top = visual.debug_bounds(lane(t0)).unwrap();
        let bottom = visual.debug_bounds(lane(t2)).unwrap();
        let drag_range = |visual: &mut VisualTestContext| {
            let from = gpui::point(top.origin.x + top.size.width * 0.25, top.center().y);
            let to = gpui::point(
                bottom.origin.x + bottom.size.width * 0.75,
                bottom.center().y,
            );
            visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
        };

        for mute in [false, true] {
            drag_range(&mut visual);
            let range = editor.read_with(&visual, |v, _| v.normalized_time_selection().unwrap());
            assert!(range.start() < 48_000 && range.end() > 48_000);
            visual.simulate_keystrokes(if mute { "shift-b" } else { "cmd-shift-b" });
            if mute {
                b_up(&mut visual);
            }
            pump(&editor, &mut visual);

            let visible_range = TimeRange::new(vec![t0, t2], range.start(), range.end()).unwrap();
            let after = editor.read_with(&visual, |v, _| {
                assert!(v.error.is_none(), "{:?}", v.error);
                let p = &v.state.as_ref().unwrap().project;
                assert_eq!(p.tracks().len(), 4);
                let bounce_track = &p.tracks()[3];
                assert!(v.arrangement_track_visible(bounce_track.id()));
                let [clip] = bounce_track.clips() else {
                    panic!("one bounced clip")
                };
                assert_eq!(
                    (clip.start(), clip.duration()),
                    (range.start(), range.duration())
                );
                let asset = p.asset(clip.asset()).unwrap();
                let decoded = hex_media::decode_wav_file(
                    asset.path(),
                    hex_media::Limits::new(2_000_000, 96_000),
                )
                .unwrap();
                let overlap_offset = (48_000 - range.start()) as usize + 64;
                let frame = decoded.audio().frames()[overlap_offset];
                let expected = 0.25_f32 * (0.4 + 0.8);
                assert!(
                    (frame[0] - expected).abs() < 0.002 && (frame[1] - expected).abs() < 0.002,
                    "hidden track leaked into merged bounce: got {frame:?}, expected {expected}"
                );
                assert_eq!(
                    p.time_range_has_active_clips(&visible_range).unwrap(),
                    Some(!mute)
                );
                let hidden_clips = p.track(t1).unwrap().clips();
                assert_eq!(hidden_clips.len(), 1);
                assert_eq!(
                    (
                        hidden_clips[0].start(),
                        hidden_clips[0].duration(),
                        hidden_clips[0].active()
                    ),
                    (48_000, 48_000, true)
                );
                if !mute {
                    assert_eq!(p.snapshot().tracks[..3], before);
                }
                p.snapshot().tracks
            });
            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert_eq!(v.state.as_ref().unwrap().project.snapshot().tracks, before);
            });
            if mute {
                visual.simulate_keystrokes("cmd-shift-z");
                pump(&editor, &mut visual);
                editor.read_with(&visual, |v, _| {
                    assert_eq!(v.state.as_ref().unwrap().project.snapshot().tracks, after);
                });
                visual.simulate_keystrokes("cmd-z");
                pump(&editor, &mut visual);
            }
        }

        // Plain `b` (per-track range bounce) also bounces only visible tracks.
        drag_range(&mut visual);
        visual.simulate_keystrokes("b");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), 5, "only two visible tracks bounce");
            let hidden_clips = p.track(t1).unwrap().clips();
            assert_eq!(hidden_clips.len(), 1);
            assert!(hidden_clips[0].active());
        });
    }

    #[gpui::test]
    fn rendered_shift_b_under_section_filter_with_group_excludes_hidden_sibling(
        cx: &mut TestAppContext,
    ) {
        use hex_project::{Command, TimeRange, TrackSelectionIds};
        use hex_session::service::Request;

        let (handle, editor, audio, _, files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let wav = files.root().join("samples/loop.wav");
        visual.run_until_parked();

        let (child_vis, midi_track) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            (p.tracks()[0].id(), p.tracks()[1].id())
        });
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::RemoveTrack(midi_track)
            ))));
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::DuplicateClip(audio)
            ))));
            assert!(v.enqueue(Request::Import(wav.clone())));
            assert!(v.enqueue(Request::Import(wav.clone())));
        });
        pump(&editor, &mut visual);
        let (child_hid, child_hid_clip, root_vis, root_vis_clip) =
            editor.read_with(&visual, |v, _| {
                let p = &v.state.as_ref().unwrap().project;
                (
                    p.tracks()[1].id(),
                    p.tracks()[1].clips()[0].id(),
                    p.tracks()[2].id(),
                    p.tracks()[2].clips()[0].id(),
                )
            });
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::MoveClip {
                    clip: child_hid_clip,
                    track: child_hid,
                    start: 48_000,
                }
            ))));
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::DuplicateClip(root_vis_clip)
            ))));
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::Gain {
                    track: root_vis,
                    gain: 0.4,
                }
            ))));
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::GroupTracks {
                    tracks: TrackSelectionIds::new(&[child_vis, child_hid]).unwrap(),
                    name: "bus".into(),
                }
            ))));
        });
        pump(&editor, &mut visual);
        let bus = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            assert!(p.tracks()[0].is_group());
            p.tracks()[0].id()
        });
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::Gain {
                    track: bus,
                    gain: 0.5,
                }
            ))));
        });
        pump(&editor, &mut visual);
        set_test_intro_section(&editor, &mut visual);

        editor.update(&mut visual, |v, cx| {
            let section = v
                .state
                .as_ref()
                .unwrap()
                .project
                .arrangement_sections()
                .last()
                .unwrap()
                .id();
            v.timeline_nav.sections.selected = Some(section);
            v.toggle_arrangement_focus();
            v.viewport = Some(crate::editor::viewport::Viewport {
                start: 0,
                length: 96_000,
            });
            v.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
            cx.notify();
            assert!(v.arrangement_track_visible(bus));
            assert!(v.arrangement_track_visible(child_vis));
            assert!(!v.arrangement_track_visible(child_hid));
            assert!(v.arrangement_track_visible(root_vis));
        });
        visual.run_until_parked();

        let lane = |id: hex_project::TrackId| -> &'static str {
            Box::leak(format!("arrangement-lane-{}", id.value()).into_boxed_str())
        };
        let top = visual.debug_bounds(lane(bus)).unwrap();
        let bottom = visual.debug_bounds(lane(root_vis)).unwrap();
        let from = gpui::point(top.origin.x + top.size.width * 0.25, top.center().y);
        let to = gpui::point(
            bottom.origin.x + bottom.size.width * 0.75,
            bottom.center().y,
        );
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();

        let range = editor.read_with(&visual, |v, _| v.normalized_time_selection().unwrap());
        assert!(range.start() < 48_000 && range.end() > 48_000);
        visual.simulate_keystrokes("shift-b");
        b_up(&mut visual);
        pump(&editor, &mut visual);

        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            let bounce_track = p.tracks().last().unwrap();
            let [clip] = bounce_track.clips() else {
                panic!("one bounced clip")
            };
            let asset = p.asset(clip.asset()).unwrap();
            let decoded =
                hex_media::decode_wav_file(asset.path(), hex_media::Limits::new(2_000_000, 96_000))
                    .unwrap();
            let overlap_offset = (48_000 - range.start()) as usize + 64;
            let frame = decoded.audio().frames()[overlap_offset];
            // bus(0.5) * child_vis(0.25) + root_vis(0.4 * 0.25) = 0.225
            let expected = 0.5_f32 * 0.25 + 0.4 * 0.25;
            assert!(
                (frame[0] - expected).abs() < 0.002 && (frame[1] - expected).abs() < 0.002,
                "hidden group sibling leaked or bus gain lost: got {frame:?}, expected {expected}"
            );
            let visible_sources =
                TimeRange::new(vec![child_vis, root_vis], range.start(), range.end()).unwrap();
            assert_eq!(
                p.time_range_has_active_clips(&visible_sources).unwrap(),
                Some(false)
            );
            let hidden_clips = p.track(child_hid).unwrap().clips();
            assert_eq!(hidden_clips.len(), 1);
            assert!(hidden_clips[0].active());
        });
    }

    fn trigger_header_bounce_in_place(
        editor: &gpui::Entity<super::EditorView>,
        visual: &mut VisualTestContext,
        track: hex_project::TrackId,
    ) {
        let header = visual
            .debug_bounds(Box::leak(
                format!("track-name-{}", track.value()).into_boxed_str(),
            ))
            .unwrap();
        visual.simulate_mouse_down(header.center(), MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(header.center(), MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        let index = editor.read_with(visual, |v, _| {
            v.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .position(|item| item.label == "bounce in place")
                .expect("header menu offers bounce in place")
        });
        for _ in 0..index {
            visual.simulate_keystrokes("down");
        }
        visual.simulate_keystrokes("enter");
        pump(editor, visual);
    }

    #[gpui::test]
    fn group_header_bounce_in_place_collapses_group_to_single_track_and_dims_descendants(
        cx: &mut TestAppContext,
    ) {
        use hex_project::{Command, TrackSelectionIds};
        use hex_session::service::Request;

        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let children = editor.read_with(&visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .tracks()
                .iter()
                .map(hex_project::Track::id)
                .collect::<Vec<_>>()
        });
        assert_eq!(children.len(), 2);
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::GroupTracks {
                    tracks: TrackSelectionIds::new(&children).unwrap(),
                    name: "drums".into(),
                }
            ))));
        });
        pump(&editor, &mut visual);

        let (group, original) = editor.update(&mut visual, |v, cx| {
            let p = &v.state.as_ref().unwrap().project;
            let group = p.tracks()[0].id();
            assert!(p.tracks()[0].is_group());
            assert_eq!(p.tracks().len(), 3);
            // Verify in-place bounce visual dims both the group and its collapsing children.
            let target = hex_project::BounceTarget::Track(group);
            let plan = p.plan_arrangement_bounce(&target, true).unwrap();
            let display = crate::editor::bounce_visual::InPlaceBounceDisplay::from_plan(
                v.project_generation,
                p,
                &target,
                &plan,
            )
            .unwrap();
            assert!(display.tracks.contains_key(&group));
            assert!(display.dimmed_descendants.contains(&children[0]));
            assert!(display.dimmed_descendants.contains(&children[1]));
            cx.notify();
            (group, p.snapshot())
        });
        visual.run_until_parked();

        trigger_header_bounce_in_place(&editor, &mut visual, group);

        let collapsed = editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            assert!(v.persistence.bounce_control.is_none());
            assert!(v.persistence.in_place_bounce.is_none());
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), 1);
            let track = p.track(group).unwrap();
            assert!(!track.is_group());
            assert_eq!(track.name(), "drums");
            assert_eq!(track.clips().len(), 1);
            assert!(track.devices().is_empty());
            assert!(p.track(children[0]).is_none() && p.track(children[1]).is_none());
            p.snapshot()
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                original.tracks
            );
        });
        visual.simulate_keystrokes("cmd-shift-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                collapsed.tracks
            );
        });
    }

    #[gpui::test]
    fn group_child_header_bounce_in_place_keeps_group_and_dims_only_child(cx: &mut TestAppContext) {
        use hex_project::{Command, TrackSelectionIds};
        use hex_session::service::Request;

        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let children = editor.read_with(&visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .tracks()
                .iter()
                .map(hex_project::Track::id)
                .collect::<Vec<_>>()
        });
        assert_eq!(children.len(), 2);
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::GroupTracks {
                    tracks: TrackSelectionIds::new(&children).unwrap(),
                    name: "drums".into(),
                }
            ))));
        });
        pump(&editor, &mut visual);

        let (group, original) = editor.update(&mut visual, |v, cx| {
            let p = &v.state.as_ref().unwrap().project;
            let group = p.tracks()[0].id();
            assert!(p.tracks()[0].is_group());
            assert_eq!(p.tracks().len(), 3);
            let target = hex_project::BounceTarget::Track(children[0]);
            let plan = p.plan_arrangement_bounce(&target, true).unwrap();
            let display = crate::editor::bounce_visual::InPlaceBounceDisplay::from_plan(
                v.project_generation,
                p,
                &target,
                &plan,
            )
            .unwrap();
            assert!(display.tracks.contains_key(&children[0]));
            assert!(!display.tracks.contains_key(&group));
            assert!(!display.tracks.contains_key(&children[1]));
            assert!(display.dimmed_descendants.is_empty());
            cx.notify();
            (group, p.snapshot())
        });
        visual.run_until_parked();

        trigger_header_bounce_in_place(&editor, &mut visual, children[0]);

        let bounced = editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            assert!(v.persistence.bounce_control.is_none());
            assert!(v.persistence.in_place_bounce.is_none());
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), 3);
            assert!(p.track(group).unwrap().is_group());
            let child = p.track(children[0]).unwrap();
            assert_eq!(child.parent_group(), Some(group));
            assert_eq!(child.clips().len(), 1);
            assert!(child.devices().is_empty());
            assert_eq!(p.track(children[1]).unwrap().parent_group(), Some(group));
            p.snapshot()
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                original.tracks
            );
        });
        visual.simulate_keystrokes("cmd-shift-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                bounced.tracks
            );
        });
    }

    #[gpui::test]
    fn only_one_bounce_trigger_is_allowed_at_a_time_across_tracks_and_clips(
        cx: &mut TestAppContext,
    ) {
        let (handle, editor, _, midi, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let (t0, t1, rev, generation) = editor.read_with(&visual, |v, _| {
            let state = v.state.as_ref().unwrap();
            (
                state.project.tracks()[0].id(),
                state.project.tracks()[1].id(),
                state.revision,
                v.project_generation,
            )
        });

        // A non-bounce pending edit still refuses bounce admission.
        editor.update(&mut visual, |v, _| {
            v.worker_requests_pending = 1;
            v.bounce_tracks_in_place(&[t0], generation, rev);
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some("finish or cancel the current edit before bouncing")
            );
            assert!(v.persistence.bounce_control.is_none());
            v.worker_requests_pending = 0;
            v.error = None;
        });

        // Start in-place bounce on t0; any second bounce trigger (track or clip) is rejected.
        click(&mut visual, midi, false);
        editor.update(&mut visual, |v, cx| {
            v.viewport = Some(crate::editor::viewport::Viewport {
                start: 0,
                length: 96_000,
            });
            v.bounce_tracks_in_place(&[t0], generation, rev);
            assert!(v.error.is_none(), "{:?}", v.error);
            assert!(v.persistence.bounce_control.is_some());
            assert!(v.is_track_in_active_bounce(t0));
            assert_eq!(v.worker_requests_pending, 1);

            v.bounce_tracks_in_place(&[t1], generation, rev);
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some(crate::editor::bounce_lock::BOUNCE_ALREADY_ACTIVE_ERROR)
            );
            assert!(!v.is_track_bouncing_in_place(t1));
            v.error = None;
            cx.notify();
        });

        // Selecting another clip and pressing `b` or `cmd-b` is also rejected while active.
        visual.simulate_keystrokes("b");
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some(crate::editor::bounce_lock::BOUNCE_ALREADY_ACTIVE_ERROR)
            );
            assert_eq!(v.worker_requests_pending, 1);
        });
        editor.update(&mut visual, |v, _| v.error = None);
        visual.simulate_keystrokes("cmd-b");
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some(crate::editor::bounce_lock::BOUNCE_ALREADY_ACTIVE_ERROR)
            );
            assert_eq!(v.worker_requests_pending, 1);
        });

        // Drain the single active bounce; only t0 is bounced, and afterwards a new bounce works.
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.persistence.bounce_control.is_none());
            assert!(v.persistence.in_place_bounce.is_none());
            assert!(v.persistence.bounce_target.is_none());
            assert!(v.persistence.bounce_lock.is_none());
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.tracks().len(), 2);
            assert_eq!(p.track(t0).unwrap().clips().len(), 1);
            assert!(p.track(t0).unwrap().devices().is_empty());
            assert_eq!(p.track(t1).unwrap().midi_clips().len(), 1);
        });
    }

    #[gpui::test]
    fn escape_cancels_active_bounce_and_blocks_retrigger_until_cancelled(cx: &mut TestAppContext) {
        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let (t1, job) = editor.update(&mut visual, |v, cx| {
            v.viewport = Some(crate::editor::viewport::Viewport {
                start: 0,
                length: 96_000,
            });
            let state = v.state.as_ref().unwrap();
            let t0 = state.project.tracks()[0].id();
            let t1 = state.project.tracks()[1].id();
            let generation = v.project_generation;
            let target = hex_project::BounceTarget::Track(t0);
            let plan = state
                .project
                .plan_arrangement_bounce(&target, true)
                .unwrap();
            let job = hex_session::service::ExportControl::default();
            job.prepare_bounce_items(plan.len()).unwrap();
            v.persistence.in_place_bounce =
                crate::editor::bounce_visual::InPlaceBounceDisplay::from_plan(
                    generation,
                    &state.project,
                    &target,
                    &plan,
                );
            v.persistence.bounce_lock = Some(crate::editor::bounce_lock::BounceLock::from_plan(
                generation,
                &state.project,
                &target,
                true,
                &plan,
            ));
            v.persistence.bounce_control = Some(job.clone());
            cx.notify();
            (t1, job)
        });
        visual.run_until_parked();

        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        editor.update(&mut visual, |v, _| {
            assert!(job.is_cancelled());
            assert_eq!(v.status, "cancelling bounce");
            let rev = v.state.as_ref().unwrap().revision;
            let generation = v.project_generation;
            v.bounce_tracks_in_place(&[t1], generation, rev);
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some("wait for bounce cancellation to finish")
            );
        });
    }

    #[gpui::test]
    fn active_bounce_failure_retires_display_and_lock_without_hiding_error(
        cx: &mut TestAppContext,
    ) {
        let (handle, editor, audio, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        editor.update(&mut visual, |v, _| {
            let state = std::sync::Arc::clone(v.state.as_ref().unwrap());
            let target = hex_project::BounceTarget::Clips(vec![audio]);
            let plan = state
                .project
                .plan_arrangement_bounce(&target, false)
                .unwrap();
            let active = hex_session::service::ExportControl::default();
            v.persistence.bounce_target =
                crate::editor::bounce_visual::BounceTargetDisplay::from_plan(
                    v.project_generation,
                    &state.project,
                    &target,
                    &plan,
                );
            v.persistence.bounce_lock = Some(crate::editor::bounce_lock::BounceLock::from_plan(
                v.project_generation,
                &state.project,
                &target,
                false,
                &plan,
            ));
            v.persistence.bounce_control = Some(active.clone());
            v.worker_requests_pending = 1;

            let failed = hex_session::service::Event {
                state,
                playback: None,
                status: None,
                error: Some("simulated bounce failure".into()),
                history_feedback: None,
                history_summary: None,
                resident_edit_source_unavailable: None,
                recovery_failure: None,
                request_complete: true,
                sampler_load_complete: None,
                sampler_edit_complete: None,
                plugin_effect_complete: Vec::new(),
                device_insert_proposal_complete: None,
                device_insert_confirmation: None,
                device_insert_complete: None,
                plugin_parameter_observation: false,
                plugin_parameters: None,
                plugin_parameter_conversion: None,
                computer_keyboard_complete: None,
                midi_take_complete: None,
                device_automation_take_complete: None,
                tuning_audition_complete: None,
                live_expression_complete: None,
                live_expression_note_only: None,
                bounce_complete: Some(active),
                audio_batch_complete: None,
                audio_batch_failure: None,
                import_truncation: None,
                save_complete: false,
                save_correlation: None,
                document_format_upgrade_required: false,
                save_confirmation_required: false,
                open_complete: false,
                project_replaced: false,
                stopped_playback_restore_complete: false,
                stopped_playback_restore_cancelled: false,
                created: None,
                duplicate_complete: false,
                restore_complete: None,
                device_preview: None,
                tuning_preview: None,
                tuning_gesture_ack: None,
                tuning_gesture_request: false,
                active_tuning_gesture: None,
                tuning_library: None,
                default_template_exists: None,
                gesture_ack: None,
                gesture_protocol_ack: false,
                gesture_request: false,
                active_device_gesture: None,
            };
            v.receive(failed);
            assert!(v.persistence.bounce_control.is_none());
            assert!(v.persistence.bounce_target.is_none());
            assert!(v.persistence.bounce_lock.is_none());
            assert!(!v.is_clip_locked_by_bounce(audio));
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some("simulated bounce failure")
            );
            assert_eq!(v.status, "arrangement was not bounced");
        });
    }

    #[gpui::test]
    fn clip_bounce_marks_clip_locks_edits_and_retires_on_completion(cx: &mut TestAppContext) {
        let (handle, editor, audio, midi, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let sel = |name: String| -> &'static str { Box::leak(name.into_boxed_str()) };

        let (track0, job) = editor.update(&mut visual, |v, cx| {
            v.viewport = Some(crate::editor::viewport::Viewport {
                start: 0,
                length: 96_000,
            });
            let state = v.state.as_ref().unwrap();
            let track0 = state.project.tracks()[0].id();
            let target = hex_project::BounceTarget::Clips(vec![audio]);
            let plan = state
                .project
                .plan_arrangement_bounce(&target, false)
                .unwrap();
            let job = hex_session::service::ExportControl::default();
            job.prepare_bounce_items(plan.len()).unwrap();
            v.persistence.bounce_target =
                crate::editor::bounce_visual::BounceTargetDisplay::from_plan(
                    v.project_generation,
                    &state.project,
                    &target,
                    &plan,
                );
            v.persistence.bounce_lock = Some(crate::editor::bounce_lock::BounceLock::from_plan(
                v.project_generation,
                &state.project,
                &target,
                false,
                &plan,
            ));
            v.persistence.bounce_control = Some(job.clone());
            cx.notify();
            (track0, job)
        });
        visual.run_until_parked();

        // Clip highlight and badge render over the bouncing clip.
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-clip-overlay-{}", audio.value())))
                .is_some(),
            "bouncing clip must show a visual highlight overlay"
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-clip-badge-{}", audio.value())))
                .is_some(),
            "bouncing clip must show a bouncing badge"
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-clip-overlay-{}", midi.value())))
                .is_none(),
            "unrelated clip must not show a bounce overlay"
        );

        // Advancing progress renders live fill + sweep inside the bouncing clip.
        let _ = job;
        editor.update(&mut visual, |v, cx| {
            v.persistence.bounce_fraction = 0.5;
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-clip-progress-{}", audio.value())))
                .is_some(),
            "bouncing clip must show live progress fill"
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-clip-sweep-{}", audio.value())))
                .is_some(),
            "bouncing clip must show leading-edge sweep line"
        );

        // Selecting another clip keeps the bouncing clip visibly marked and rejects a second bounce.
        click(&mut visual, midi, false);
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-clip-overlay-{}", audio.value())))
                .is_some(),
            "changing selection must keep the bouncing clip marked"
        );
        visual.simulate_keystrokes("b");
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some(crate::editor::bounce_lock::BOUNCE_ALREADY_ACTIVE_ERROR)
            );
        });

        // Clicking back to the bouncing clip still lets you select it, but removing or editing it is blocked.
        click(&mut visual, audio, false);
        visual.run_until_parked();
        editor.update(&mut visual, |v, _| v.error = None);
        visual.simulate_keystrokes("backspace");
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some(crate::editor::bounce_lock::BOUNCE_LOCKED_CLIP_ERROR)
            );
            assert!(v.state.as_ref().unwrap().project.clip(audio).is_some());
            assert_eq!(v.selected_clip, Some(audio));
        });

        // Trimming, nudging, renaming, and deleting the owning track are all blocked while bouncing.
        editor.update(&mut visual, |v, _| {
            v.error = None;
            assert!(!v.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::ClipCommand::NudgeClip {
                    clip: audio,
                    frames: 1_000,
                })
            )));
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some(crate::editor::bounce_lock::BOUNCE_LOCKED_CLIP_ERROR)
            );
            v.error = None;
            assert!(!v.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::TrackCommand::RemoveTrack(track0))
            )));
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some(crate::editor::bounce_lock::BOUNCE_LOCKED_TRACK_ERROR)
            );
        });

        // Abandoning/completing retires overlay and unlocks the clip immediately.
        editor.update(&mut visual, |v, cx| {
            v.abandon_bounce();
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-clip-overlay-{}", audio.value())))
                .is_none(),
            "bounce overlay must retire when the bounce finishes"
        );
        editor.read_with(&visual, |v, _| {
            assert!(!v.is_clip_locked_by_bounce(audio));
        });
    }

    #[gpui::test]
    fn time_selection_bounce_marks_range_locks_region_and_retires_on_completion(
        cx: &mut TestAppContext,
    ) {
        let (handle, editor, audio, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let sel = |name: String| -> &'static str { Box::leak(name.into_boxed_str()) };

        let (track0, track1, range) = editor.update(&mut visual, |v, cx| {
            v.viewport = Some(crate::editor::viewport::Viewport {
                start: 0,
                length: 96_000,
            });
            let state = v.state.as_ref().unwrap();
            let track0 = state.project.tracks()[0].id();
            let track1 = state.project.tracks()[1].id();
            let range = hex_project::TimeRange::new(vec![track0, track1], 0, 48_000).unwrap();
            let target = hex_project::BounceTarget::Range(range.clone());
            let plan = state
                .project
                .plan_arrangement_bounce(&target, false)
                .unwrap();
            let job = hex_session::service::ExportControl::default();
            v.persistence.bounce_fraction = 0.4;
            v.persistence.bounce_target =
                crate::editor::bounce_visual::BounceTargetDisplay::from_plan(
                    v.project_generation,
                    &state.project,
                    &target,
                    &plan,
                );
            v.persistence.bounce_lock = Some(crate::editor::bounce_lock::BounceLock::from_plan(
                v.project_generation,
                &state.project,
                &target,
                false,
                &plan,
            ));
            v.persistence.bounce_control = Some(job);
            // Clear interactive time selection to verify the bouncing range stays pinned visually.
            v.interaction.time_selection = None;
            cx.notify();
            (track0, track1, range)
        });
        visual.run_until_parked();

        assert!(
            visual
                .debug_bounds(sel(format!("bounce-range-overlay-{}", track0.value())))
                .is_some(),
            "first track in bouncing time selection must show highlight overlay"
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-range-badge-{}", track0.value())))
                .is_some(),
            "first track in bouncing time selection must show bouncing badge"
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-range-overlay-{}", track1.value())))
                .is_some(),
            "second track in bouncing time selection must show highlight overlay"
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-range-badge-{}", track1.value())))
                .is_none(),
            "badge should only appear on the top track of a multi-track range"
        );

        // Deleting/cutting the bouncing range or deleting an intersecting clip is blocked.
        editor.update(&mut visual, |v, _| {
            assert!(v.is_time_range_locked_by_bounce(&range));
            assert!(v.is_clip_locked_by_bounce(audio));
            assert!(!v.enqueue(hex_session::service::Request::CutTimeRange(range.clone())));
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some(crate::editor::bounce_lock::BOUNCE_LOCKED_RANGE_ERROR)
            );
            v.error = None;
            assert!(!v.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::ClipCommand::RemoveClip(audio))
            )));
            assert_eq!(
                v.error.as_ref().map(|e| e.to_string()).as_deref(),
                Some(crate::editor::bounce_lock::BOUNCE_LOCKED_CLIP_ERROR)
            );
        });

        editor.update(&mut visual, |v, cx| {
            v.abandon_bounce();
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-range-overlay-{}", track0.value())))
                .is_none()
        );
        assert!(
            visual
                .debug_bounds(sel(format!("bounce-range-overlay-{}", track1.value())))
                .is_none()
        );
    }

    #[gpui::test]
    fn held_shift_b_clip_drag_merges_into_target_track_bakes_devices_and_mutes_source(
        cx: &mut TestAppContext,
    ) {
        let (handle, editor, audio, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let (source_track, target_track) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            (p.tracks()[0].id(), p.tracks()[1].id())
        });

        // Give target_track an effect device and non-unity gain so we verify
        // cross-track baking prints the devices and mixer exactly once.
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::TrackCommand::Gain {
                    track: target_track,
                    gain: 0.5,
                }),
            )));
            assert!(
                v.enqueue(hex_session::service::Request::Edit(
                    hex_project::Command::from(hex_project::DeviceCommand::InsertDevice {
                        track: target_track,
                        before: None,
                        state: hex_engine::default_native_device_state_for_class(
                            hex_engine::NativeDeviceClass::Effect,
                            hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                        )
                        .unwrap(),
                    }),
                ))
            );
        });
        pump(&editor, &mut visual);
        let before = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.track(target_track).unwrap().devices().len(), 1);
            assert_eq!(p.track(target_track).unwrap().gain(), 0.5);
            p.snapshot()
        });

        // Test BOTH hold-before-drag (`hold_first = true`) and mid-drag (`hold_first = false`).
        for hold_first in [true, false] {
            if hold_first {
                visual.simulate_keystrokes("shift-b");
                visual.run_until_parked();
                editor.read_with(&visual, |v, _| {
                    assert!(v.merge_bounce_armed_before_drag());
                    assert!(
                        v.persistence.bounce_control.is_none(),
                        "holding shift-b must wait for release or drag"
                    );
                });
            }
            let release = hover_drag(&mut visual, audio, target_track);
            if !hold_first {
                visual.simulate_keystrokes("shift-b");
                visual.run_until_parked();
            }
            editor.read_with(&visual, |v, _| {
                assert!(v.merge_bounce_drag_active());
                assert_eq!(v.status, super::DRAG_MERGE_BOUNCE_HINT);
            });

            visual.simulate_mouse_up(release, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            assert!(
                visual.debug_bounds("clip-drop-preview").is_none(),
                "the original waveform must not obscure the merge"
            );
            // Simulate key-repeat and key-up after drop: must not error or double-bounce.
            visual.simulate_keystrokes("shift-b");
            b_up(&mut visual);
            pump(&editor, &mut visual);

            editor.read_with(&visual, |v, _| {
                assert!(v.error.is_none(), "hold_first={hold_first}: {:?}", v.error);
                assert_eq!(
                    v.persistence.merge_bounce_hold,
                    crate::editor::domains::MergeBounceHold::Idle
                );
                let p = &v.state.as_ref().unwrap().project;
                assert_eq!(p.tracks().len(), 2, "must merge into existing target track");
                let baked = p.track(target_track).unwrap();
                assert!(baked.devices().is_empty(), "target devices must be baked");
                assert_eq!(baked.gain(), 1.0, "printed gain must not apply twice");
                assert_eq!(baked.clips().len(), 1);
                assert!(
                    !p.clip(audio).unwrap().active(),
                    "dragged source clip must be muted"
                );
                assert_eq!(p.track(source_track).unwrap().clips().len(), 1);
            });

            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert_eq!(
                    v.state.as_ref().unwrap().project.snapshot().tracks,
                    before.tracks
                );
            });
        }
    }

    #[gpui::test]
    fn held_shift_b_time_selection_drag_merges_into_target_track_and_mutes_source_range(
        cx: &mut TestAppContext,
    ) {
        for hold_first in [true, false] {
            let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, true);
            let mut visual = VisualTestContext::from_window(handle, cx);
            visual.run_until_parked();
            let (source_track, target_track) = editor.update(&mut visual, |v, cx| {
                v.viewport = Some(crate::editor::viewport::Viewport {
                    start: 0,
                    length: 96_000,
                });
                cx.notify();
                let p = &v.state.as_ref().unwrap().project;
                (p.tracks()[0].id(), p.tracks()[1].id())
            });
            visual.run_until_parked();

            editor.update(&mut visual, |v, _| {
                assert!(
                    v.enqueue(hex_session::service::Request::Edit(
                        hex_project::Command::from(hex_project::DeviceCommand::InsertDevice {
                            track: target_track,
                            before: None,
                            state: hex_engine::default_native_device_state_for_class(
                                hex_engine::NativeDeviceClass::Effect,
                                hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                            )
                            .unwrap(),
                        }),
                    ))
                );
            });
            pump(&editor, &mut visual);
            let before =
                editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());

            // Select a time range covering the active audio clip on source_track.
            let src_lane = visual
                .debug_bounds(Box::leak(
                    format!("arrangement-lane-{}", source_track.value()).into_boxed_str(),
                ))
                .expect("source lane");
            let dst_lane = visual
                .debug_bounds(Box::leak(
                    format!("arrangement-lane-{}", target_track.value()).into_boxed_str(),
                ))
                .expect("target lane");
            let sel_from = gpui::point(src_lane.origin.x + gpui::px(2.0), src_lane.center().y);
            let sel_to = gpui::point(
                src_lane.origin.x + src_lane.size.width * 0.5,
                src_lane.center().y,
            );
            visual.simulate_mouse_down(sel_from, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(sel_to, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(sel_to, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            let range = editor.read_with(&visual, |v, _| {
                let range = v.normalized_time_selection().unwrap();
                assert_eq!(range.tracks(), &[source_track]);
                assert_eq!(
                    v.state
                        .as_ref()
                        .unwrap()
                        .project
                        .time_range_has_active_clips(&range)
                        .unwrap(),
                    Some(true),
                    "source time selection must overlap active audio before merge"
                );
                range
            });

            let grab = gpui::point(
                src_lane.origin.x + src_lane.size.width * 0.25,
                src_lane.origin.y + gpui::px(6.0),
            );
            let drop_pt = gpui::point(
                dst_lane.origin.x + dst_lane.size.width * 0.4,
                dst_lane.center().y,
            );
            let mods = if hold_first {
                visual.simulate_keystrokes("shift-b");
                visual.run_until_parked();
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                }
            } else {
                Modifiers::default()
            };
            visual.simulate_mouse_down(grab, MouseButton::Left, mods);
            visual.simulate_mouse_move(drop_pt, MouseButton::Left, mods);
            visual.run_until_parked();
            if !hold_first {
                visual.simulate_keystrokes("shift-b");
                visual.run_until_parked();
            }
            editor.read_with(&visual, |v, _| {
                assert!(
                    v.merge_bounce_drag_active(),
                    "shift-b time-range drag must activate merge-into drag (hold_first={hold_first})"
                );
                let gesture = v.interaction.time_range_move_gesture.as_ref().unwrap();
                assert_eq!(
                    gesture.preview_existing_tracks(),
                    Some((target_track, target_track)),
                    "merge-into time-range drag must preview a single target track (hold_first={hold_first})"
                );
            });

            visual.simulate_mouse_up(drop_pt, MouseButton::Left, mods);
            b_up(&mut visual);
            pump(&editor, &mut visual);

            editor.read_with(&visual, |v, _| {
                assert!(v.error.is_none(), "{:?}", v.error);
                let p = &v.state.as_ref().unwrap().project;
                assert_eq!(p.tracks().len(), 2);
                let baked = p.track(target_track).unwrap();
                assert!(baked.devices().is_empty(), "target devices must be baked");
                assert_eq!(baked.clips().len(), 1);
                assert_eq!(
                    p.time_range_has_active_clips(&range).unwrap(),
                    Some(false),
                    "dragged source time range must be muted (hold_first={hold_first})"
                );
            });

            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert_eq!(
                    v.state.as_ref().unwrap().project.snapshot().tracks,
                    before.tracks
                );
            });
        }
    }

    #[gpui::test]
    fn shift_b_merge_drag_escape_cancels_hold_and_same_track_drop_merges_and_copies(
        cx: &mut TestAppContext,
    ) {
        let (handle, editor, audio, _, _files) = fixture_with_bounce_media(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let source_track = editor.read_with(&visual, |v, _| {
            v.state.as_ref().unwrap().project.tracks()[0].id()
        });
        editor.update(&mut visual, |v, _| {
            assert!(
                v.enqueue(hex_session::service::Request::Edit(
                    hex_project::Command::from(hex_project::DeviceCommand::InsertDevice {
                        track: source_track,
                        before: None,
                        state: hex_engine::default_native_device_state_for_class(
                            hex_engine::NativeDeviceClass::Effect,
                            hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                        )
                        .unwrap(),
                    }),
                ))
            );
        });
        pump(&editor, &mut visual);
        let (before, orig_len) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            (p.snapshot(), p.clip(audio).unwrap().duration())
        });

        // Escape cancels an armed shift-b hold so releasing `b` does not fire a bounce.
        visual.simulate_keystrokes("shift-b");
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| assert!(v.merge_bounce_armed_before_drag()));
        visual.simulate_keystrokes("escape");
        b_up(&mut visual);
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(!v.merge_bounce_armed_before_drag());
            assert!(v.persistence.bounce_control.is_none());
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                before.tracks
            );
        });

        // Dropping a shift-b clip drag onto its own source track copies and merges it in place.
        let src_lane = visual
            .debug_bounds(Box::leak(
                format!("arrangement-lane-{}", source_track.value()).into_boxed_str(),
            ))
            .expect("source lane");
        let clip_rect = visual
            .debug_bounds(Box::leak(
                format!("clip-drag-surface-{}", audio.value()).into_boxed_str(),
            ))
            .expect("audio clip surface");
        let grab = clip_rect.center();
        let same_track_pt = gpui::point(src_lane.origin.x + src_lane.size.width * 0.5, grab.y);
        visual.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(same_track_pt, MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("shift-b");
        visual.run_until_parked();
        visual.simulate_mouse_up(same_track_pt, MouseButton::Left, Modifiers::default());
        b_up(&mut visual);
        pump(&editor, &mut visual);

        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "same-track merge error: {:?}", v.error);
            assert!(v.interaction.active_clip_drag.is_none());
            assert!(!v.merge_bounce_drag_active());
            let p = &v.state.as_ref().unwrap().project;
            let baked = p.track(source_track).unwrap();
            assert!(
                baked.devices().is_empty(),
                "same-track devices must be baked"
            );
            assert_eq!(baked.clips().len(), 1);
            assert!(baked.clips()[0].active());
            assert_eq!(baked.clips()[0].start(), 0);
            assert!(
                baked.clips()[0].duration() > orig_len,
                "merged clip must span both original and copied drop position"
            );
        });

        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                before.tracks
            );
        });
    }

    #[gpui::test]
    fn starting_bounce_clears_stale_prior_error(cx: &mut TestAppContext) {
        let (handle, editor, _, _, _files) = fixture_with_bounce_media(cx, false);
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update_in(&mut visual, |view, window, cx| {
            let clip = view.state.as_ref().unwrap().project.tracks()[0].clips()[0].id();
            view.selected_clip = Some(clip);
            view.error = Some("finish or cancel the current edit before bouncing".into());
            view.bounce_arrangement_selection(window, true, false);
            assert!(
                view.persistence.bounce_control.is_some(),
                "bounce job should start"
            );
            assert!(
                view.error.is_none(),
                "starting a bounce must clear stale error banner: {:?}",
                view.error
            );
            cx.notify();
        });
    }
}
