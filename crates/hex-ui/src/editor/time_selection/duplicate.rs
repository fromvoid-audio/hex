//! Keyboard time-range duplication and ahead-duplicate state machine.

use super::*;
use crate::editor::{
    EditorMode,
    duplicate::MAX_QUEUED_REPEATS,
    pending_edit::{Disposition, Receipt},
};
use gpui::Window;
use hex_project::Command;
use hex_session::service::{Event, Request};

impl EditorView {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in super::super) fn fixture_submitted_time_duplicate(
        &mut self,
        source: hex_project::TimeRange,
    ) {
        let end = source.end() + source.duration();
        let range =
            hex_project::TimeRange::new(source.tracks().to_vec(), source.end(), end).unwrap();
        let (first, last) = self.time_selection_track_indices().unwrap();
        let mut receipt = Receipt::new(self.project_generation);
        assert!(receipt.submitted(1));
        self.interaction.pending_time_range_move = Some(PendingTimeRangeMove {
            receipt,
            source,
            destination: PendingTimeRangeDestination::Existing {
                range,
                first_index: first,
                last_index: last,
            },
            project_scope: self.interaction.time_selection_project_scope,
            source_revision: self.state.as_ref().unwrap().revision,
            selection_intent_epoch: self.interaction.selection_intent_epoch.unwrap(),
            copy_modifier: true,
            keyboard: Some(KeyboardTimeCopy {
                recovery_attempted: false,
                repeats: Some(0),
            }),
        });
        self.worker_requests_pending = 1;
    }
    /// Duplicate the bounded Arrangement rectangle through the existing atomic
    /// copy edit. Each repeat starts from a committed destination and receives
    /// its own undo step.
    pub(in super::super) fn duplicate_time_selection(&mut self, window: &Window) -> bool {
        if self.mode != EditorMode::Arrangement
            || self.midi_editor.focus.is_focused(window)
            || !self.focus.is_focused(window)
        {
            return false;
        }
        if self
            .interaction
            .time_selection
            .is_none_or(|selection| selection.anchor_frame == selection.end_frame)
        {
            return false;
        }
        let Some(range) = self.normalized_time_selection() else {
            self.error = Some("time selection no longer belongs to current tracks".into());
            return true;
        };
        if self.time_duplicate_input_blocked() {
            self.error = Some("finish the current edit before duplicating time".into());
            return true;
        }
        let revision = self.state.as_ref().map_or(0, |state| state.revision);
        if let Some(pending) = &mut self.interaction.pending_time_range_move
            && let Some(keyboard) = &mut pending.keyboard
        {
            if pending.source != range
                || pending.source_revision != revision
                || self.interaction.selection_intent_epoch != Some(pending.selection_intent_epoch)
                || self.interaction.time_selection_project_scope != pending.project_scope
            {
                self.error = Some("time duplicate is still completing".into());
                return true;
            }
            let keyboard = self
                .interaction
                .ahead_time_range_move
                .as_mut()
                .and_then(|ahead| ahead.keyboard.as_mut())
                .unwrap_or(keyboard);
            match &mut keyboard.repeats {
                Some(repeats) if *repeats < MAX_QUEUED_REPEATS => *repeats += 1,
                Some(_) => {
                    self.error = Some("duplicate queue full · maximum 32 queued repeats".into());
                }
                None => self.error = Some("time duplicate is still completing".into()),
            }
            self.start_ahead_time_duplicate();
            return true;
        }
        if self.edit_pending() {
            self.error = Some("finish the current edit before duplicating time".into());
            return true;
        }
        self.start_time_duplicate(range, 0);
        true
    }

    pub(super) fn time_duplicate_input_blocked(&self) -> bool {
        self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.automation_close_preflight.frozen()
            || self.has_blocking_overlay()
            || self.any_recording_blocks_edits()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.timeline_nav.locators.naming()
            || self.tracks.name.is_editing()
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
    }

    pub(in super::super) fn start_time_duplicate(
        &mut self,
        range: hex_project::TimeRange,
        repeats: u8,
    ) {
        let Some(end) = range.end().checked_add(range.duration()) else {
            self.error = Some("duplicated time range would overflow".into());
            return;
        };
        let Some((first, last)) = self.time_selection_track_indices() else {
            return;
        };
        let Ok(destination) =
            hex_project::TimeRange::new(range.tracks().to_vec(), range.end(), end)
        else {
            return;
        };
        let revision = self.state.as_ref().map_or(0, |state| state.revision);
        let command = Command::from(hex_project::ClipCommand::CopyTimeRangeTo {
            range: range.clone(),
            track: range.tracks()[0],
            frame: range.end(),
        })
        .with_locked_automation(self.tracks.automation_view.locked);
        let Some(selection_intent_epoch) = self.interaction.selection_intent_epoch else {
            self.error = Some(
                "selection intent exhausted · reopen the editor before moving or copying time"
                    .into(),
            );
            return;
        };
        self.interaction.pending_time_range_move = Some(PendingTimeRangeMove {
            receipt: Receipt::new(self.project_generation),
            selection_intent_epoch,
            source: range,
            destination: PendingTimeRangeDestination::Existing {
                range: destination,
                first_index: first,
                last_index: last,
            },
            project_scope: self.interaction.time_selection_project_scope,
            source_revision: revision,
            copy_modifier: true,
            keyboard: Some(KeyboardTimeCopy {
                recovery_attempted: false,
                repeats: Some(repeats),
            }),
        });
        if !self.enqueue(Request::Edit(command)) {
            self.interaction.pending_time_range_move = None;
        }
    }

    pub(in super::super) fn continue_time_duplicate(&mut self, repeats: u8) {
        if let Some(remaining) = repeats.checked_sub(1)
            && self.mode == EditorMode::Arrangement
            && !self.edit_pending()
            && !self.time_duplicate_input_blocked()
            && let Some(range) = self.normalized_time_selection()
        {
            self.start_time_duplicate(range, remaining);
        }
    }

    pub(in super::super) fn cancel_time_duplicate_repeats(&mut self) {
        if let Some(keyboard) = self
            .interaction
            .ahead_time_range_move
            .as_mut()
            .and_then(|pending| pending.keyboard.as_mut())
        {
            keyboard.repeats = None;
        }
        if let Some(keyboard) = self
            .interaction
            .pending_time_range_move
            .as_mut()
            .and_then(|pending| pending.keyboard.as_mut())
        {
            keyboard.repeats = None;
        }
    }

    fn pending_time_range_matches_request(
        pending: &PendingTimeRangeMove,
        request: &Request,
    ) -> bool {
        let Request::Edit(command) = request else {
            return false;
        };
        match (
            &pending.destination,
            pending.copy_modifier,
            command.unwrap_locked().unwrap_auto_group_color().as_clip(),
        ) {
            (
                PendingTimeRangeDestination::Existing {
                    range: dest_range, ..
                },
                true,
                Some(hex_project::ClipCommand::CopyTimeRangeTo {
                    range,
                    track,
                    frame,
                }),
            )
            | (
                PendingTimeRangeDestination::Existing {
                    range: dest_range, ..
                },
                false,
                Some(hex_project::ClipCommand::MoveTimeRange {
                    range,
                    track,
                    frame,
                }),
            ) => {
                *range == pending.source
                    && dest_range.tracks().first() == Some(track)
                    && dest_range.start() == *frame
            }
            (
                PendingTimeRangeDestination::NewTracks {
                    before_track: dest_before,
                    start_frame,
                    ..
                },
                true,
                Some(hex_project::ClipCommand::CopyTimeRangeToNewTracks {
                    range,
                    before_track,
                    frame,
                    ..
                }),
            )
            | (
                PendingTimeRangeDestination::NewTracks {
                    before_track: dest_before,
                    start_frame,
                    ..
                },
                false,
                Some(hex_project::ClipCommand::MoveTimeRangeToNewTracks {
                    range,
                    before_track,
                    frame,
                    ..
                }),
            ) => {
                *range == pending.source && *before_track == *dest_before && *frame == *start_frame
            }
            _ => false,
        }
    }

    pub(in super::super) fn pending_time_range_move_matches(&self, request: &Request) -> bool {
        self.interaction
            .pending_time_range_move
            .iter()
            .chain(self.interaction.ahead_time_range_move.iter())
            .any(|pending| {
                pending.receipt.is_queued()
                    && Self::pending_time_range_matches_request(pending, request)
            })
    }

    pub(in super::super) fn pending_time_duplicate_matches(&self, request: &Request) -> bool {
        self.interaction
            .pending_time_range_move
            .iter()
            .chain(self.interaction.ahead_time_range_move.iter())
            .any(|pending| {
                pending.keyboard.is_some()
                    && pending.receipt.is_queued()
                    && Self::pending_time_range_matches_request(pending, request)
            })
    }

    pub(in super::super) fn pending_time_duplicate_intent_current(&self) -> bool {
        self.interaction
            .pending_time_range_move
            .as_ref()
            .is_some_and(|pending| {
                self.mode == EditorMode::Arrangement
                    && self.interaction.selection_intent_epoch
                        == Some(pending.selection_intent_epoch)
                    && self.interaction.time_selection_project_scope == pending.project_scope
                    && self.normalized_time_selection().as_ref() == Some(&pending.source)
            })
    }

    pub(in super::super) fn mark_time_duplicate_recovery_started(&mut self) {
        if let Some(keyboard) = self
            .interaction
            .pending_time_range_move
            .as_mut()
            .and_then(|pending| pending.keyboard.as_mut())
        {
            keyboard.recovery_attempted = true;
        }
    }

    pub(in super::super) fn time_range_move_submitted(&mut self) {
        for pending in self
            .interaction
            .pending_time_range_move
            .iter_mut()
            .chain(self.interaction.ahead_time_range_move.iter_mut())
        {
            if pending.receipt.is_queued() {
                pending.receipt.submitted(self.worker_requests_pending);
                break;
            }
        }
    }

    /// A committed view paints exact copied content; the pending receipt still
    /// owns selection, history and the terminal outcome.
    pub(in super::super) fn observe_time_range_copy_view(
        &mut self,
        observation: hex_session::service::ArrangementEditViewObservation,
    ) -> bool {
        use hex_session::service::ArrangementEditViewKind;
        let Some(pending) = self.interaction.pending_time_range_move.as_ref() else {
            return false;
        };
        if self.mode != EditorMode::Arrangement
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || !matches!(observation.kind, ArrangementEditViewKind::TimeRangeCopy)
            || observation.project_generation != self.project_generation
            || observation.first_previous_revision != observation.previous_revision
        {
            return false;
        }
        let matching = std::iter::once(pending)
            .chain(self.interaction.ahead_time_range_move.iter())
            .find(|candidate| {
                candidate.copy_modifier
                    && !candidate.receipt.is_queued()
                    && candidate.source_revision == observation.previous_revision
            });
        let Some(matching) = matching else {
            return false;
        };
        let predecessor_valid = self
            .state
            .as_ref()
            .is_some_and(|state| state.revision == matching.source_revision)
            || (self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == pending.source_revision)
                && self
                    .pending_edits
                    .committed_time_range_copy_view
                    .as_ref()
                    .is_some_and(|view| view.revision == matching.source_revision));
        if !predecessor_valid {
            return false;
        }
        let Some(state) = observation.state.upgrade() else {
            return false;
        };
        if matching.source_revision.checked_add(1) != Some(state.revision)
            || self
                .pending_edits
                .committed_time_range_copy_view
                .as_ref()
                .is_some_and(|view| view.revision > state.revision)
        {
            return false;
        }
        self.pending_edits.committed_time_range_copy_view = Some(state);
        self.start_ahead_time_duplicate();
        self.time_range_copy_view().is_some()
    }

    /// Admit at most one successor after the source copy has committed.
    pub(in super::super) fn start_ahead_time_duplicate(&mut self) {
        if self.interaction.ahead_time_range_move.is_some()
            || self.time_duplicate_input_blocked()
            || self.worker_requests_pending != 1
            || !self.pending_requests.is_empty()
            || !self.device_panel.gesture_barriers.is_empty()
        {
            return;
        }
        let Some(pending) = self.interaction.pending_time_range_move.as_ref() else {
            return;
        };
        let Some(keyboard) = pending.keyboard.as_ref() else {
            return;
        };
        let Some(remaining) = keyboard.repeats.and_then(|repeats| repeats.checked_sub(1)) else {
            return;
        };
        let Some(view) = self.pending_edits.committed_time_range_copy_view.as_ref() else {
            return;
        };
        if pending.source_revision.checked_add(1) != Some(view.revision)
            || self.interaction.selection_intent_epoch != Some(pending.selection_intent_epoch)
            || self.interaction.time_selection_project_scope != pending.project_scope
            || self.normalized_time_selection().as_ref() != Some(&pending.source)
            || self.mode != EditorMode::Arrangement
        {
            return;
        }
        let PendingTimeRangeDestination::Existing {
            range: pending_range,
            first_index,
            last_index,
        } = &pending.destination
        else {
            return;
        };
        let source = pending_range.clone();
        let Some(end) = source.end().checked_add(source.duration()) else {
            self.error = Some("duplicated time range would overflow".into());
            return;
        };
        let Ok(range) = hex_project::TimeRange::new(source.tracks().to_vec(), source.end(), end)
        else {
            return;
        };
        let command = Command::from(hex_project::ClipCommand::CopyTimeRangeTo {
            range: source.clone(),
            track: source.tracks()[0],
            frame: source.end(),
        })
        .with_locked_automation(self.tracks.automation_view.locked);
        self.interaction.ahead_time_range_move = Some(PendingTimeRangeMove {
            receipt: Receipt::new(self.project_generation),
            source,
            destination: PendingTimeRangeDestination::Existing {
                range,
                first_index: *first_index,
                last_index: *last_index,
            },
            project_scope: pending.project_scope,
            source_revision: view.revision,
            selection_intent_epoch: pending.selection_intent_epoch,
            copy_modifier: true,
            keyboard: Some(KeyboardTimeCopy {
                recovery_attempted: false,
                repeats: Some(remaining),
            }),
        });
        if let Some(keyboard) = self
            .interaction
            .pending_time_range_move
            .as_mut()
            .and_then(|pending| pending.keyboard.as_mut())
        {
            keyboard.repeats = None;
        }
        if !self.enqueue(Request::Edit(command)) {
            self.interaction.ahead_time_range_move = None;
        }
    }

    /// The latest requested destination can be painted immediately. The worker
    /// still owns each copy, its IDs and its separate Undo step.
    pub(in super::super) fn keyboard_time_copy_preview(
        &self,
    ) -> Option<(&PendingTimeRangeMove, u64)> {
        let pending = self.interaction.pending_time_range_move.as_ref()?;
        if pending.keyboard.is_none()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.state.as_ref()?.revision != pending.source_revision
            || self.interaction.selection_intent_epoch != Some(pending.selection_intent_epoch)
            || self.interaction.time_selection_project_scope != pending.project_scope
            || self.mode != EditorMode::Arrangement
        {
            return None;
        }
        let latest = self
            .interaction
            .ahead_time_range_move
            .as_ref()
            .unwrap_or(pending);
        let count = u64::from(latest.keyboard.as_ref()?.repeats?) + 1;
        let end = latest
            .source
            .end()
            .checked_add(latest.source.duration().checked_mul(count)?)?;
        Some((latest, end))
    }

    pub(in super::super) fn time_range_copy_view(
        &self,
    ) -> Option<&std::sync::Arc<hex_session::service::ViewState>> {
        let pending = self.interaction.pending_time_range_move.as_ref()?;
        let state = self.state.as_ref()?;
        if self.mode != EditorMode::Arrangement
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || state.revision != pending.source_revision
        {
            return None;
        }
        self.pending_edits
            .committed_time_range_copy_view
            .as_ref()
            .filter(|view| {
                pending.source_revision.checked_add(1) == Some(view.revision)
                    || self
                        .interaction
                        .ahead_time_range_move
                        .as_ref()
                        .is_some_and(|ahead| {
                            pending.source_revision.checked_add(1) == Some(ahead.source_revision)
                                && ahead.source_revision.checked_add(1) == Some(view.revision)
                        })
            })
    }

    pub(in super::super) fn complete_time_duplicate_pair(&mut self, event: &Event) -> u8 {
        if let Some(ahead) = self.interaction.ahead_time_range_move.as_mut() {
            let disposition = ahead.receipt.observe(
                self.project_generation,
                event.project_replaced,
                event.request_complete && !event.plugin_parameter_observation,
            );
            if disposition == Disposition::Invalidated {
                self.interaction.ahead_time_range_move = None;
            }
        }
        let repeats = self.move_time_selection_complete(event);
        if self.interaction.pending_time_range_move.is_none()
            && let Some(mut ahead) = self.interaction.ahead_time_range_move.take()
        {
            if (event.error.is_some()
                || self.interaction.selection_intent_epoch != Some(ahead.selection_intent_epoch))
                && let Some(keyboard) = &mut ahead.keyboard
            {
                keyboard.repeats = None;
            }
            self.interaction.pending_time_range_move = Some(ahead);
        }
        repeats
    }

    pub(in super::super) fn refuse_time_range_move(&mut self, request: &Request) -> bool {
        let matches_ahead = self
            .interaction
            .ahead_time_range_move
            .as_ref()
            .is_some_and(|pending| Self::pending_time_range_matches_request(pending, request));
        if matches_ahead {
            self.interaction.ahead_time_range_move.take().is_some()
        } else {
            self.interaction.pending_time_range_move.take().is_some()
        }
    }
}
