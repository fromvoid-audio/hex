//! The saved clip becomes the owner only on the matching audio receipt.
//! A take can remain audible while a publication or action is waiting.
use super::*;
use hex_audio::prepared::{ActionOutcome, ActionOutcomeReceipt, SessionRouteOwner};
use hex_engine::{
    PlaybackAction, PlaybackActionRejection as Rejection, session_playback::RecordedCell,
};
use hex_project::ClipId;

pub(in crate::editor) type PendingJoin = CellRecording<Join>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) struct Join {
    pub(super) cell: RecordedCell,
    pub(super) clip: ClipId,
    pub(super) punch: Option<(u64, u64)>,
    pub(super) output: u64,
    pub(super) ticket: Option<u64>,
}

impl Join {
    fn retry(outcome: ActionOutcome) -> bool {
        matches!(
            outcome,
            ActionOutcome::Rejected(
                Rejection::StreamActionBusy
                    | Rejection::StreamPagesNotReady
                    | Rejection::SamplerEditBusy
                    | Rejection::ProjectChanged
                    | Rejection::AudioSourceChanged
            )
        )
    }
}

#[derive(PartialEq, Eq)]
enum Progress {
    Waiting,
    Changed,
    Joined,
    Cancel,
}

impl EditorView {
    // Keep ownership outside the recorder. Each callback can update only its
    // own ticket, and cancellation always names the original reservation.
    fn update_joins(
        &mut self,
        mut update: impl FnMut(&mut Self, &mut PendingJoin) -> Progress,
    ) -> bool {
        if self.session_grid.cell_joins.is_empty() {
            return false;
        }
        let mut joins = std::mem::take(&mut self.session_grid.cell_joins);
        let mut changed = false;
        joins.retain_mut(|take| {
            let current = self
                .audio
                .as_ref()
                .and_then(|a| a.control.output_identity());
            let progress = if take.generation != self.project_generation
                || current != Some(take.step.output)
            {
                Progress::Cancel
            } else {
                update(self, take)
            };
            changed |= progress != Progress::Waiting;
            if progress == Progress::Cancel
                && current == Some(take.step.output)
                && let Some(audio) = self.audio.as_ref()
            {
                audio.control.cancel_console_cell(take.step.cell);
            }
            matches!(progress, Progress::Waiting | Progress::Changed)
        });
        self.session_grid.cell_joins = joins;
        changed
    }

    pub(in crate::editor) fn cancel_cell_joins(&mut self) {
        self.update_joins(|_, _| Progress::Cancel);
    }

    fn reconcile_join_contents(&mut self, project: &hex_project::Project, replaced: bool) {
        self.update_joins(|_, take| {
            let current = project
                .session_cell(take.track, take.scene)
                .and_then(SessionCellContent::clip_id);
            if replaced || current != Some(take.step.clip) {
                Progress::Cancel
            } else {
                Progress::Waiting
            }
        });
    }

    // The ordered completion carries the exact new cell, before a later edit
    // can remove it or reuse the same position for a different clip.
    pub(in crate::editor) fn observe_cell_commit(
        &mut self,
        event: &hex_session::service::Event,
        recorded_audio: bool,
    ) {
        self.reconcile_join_contents(&event.state.project, event.project_replaced);
        if recorded_audio && self.observe_scene_commit(event) {
            return;
        }
        let Some(take) = self.session_grid.cell_recording else {
            return;
        };
        if event.project_replaced || take.generation != self.project_generation {
            self.cancel_cell_launch();
            return;
        }
        let Some(cell) = take.step.reservation() else {
            return;
        };
        let midi = event
            .midi_take_complete
            .filter(|c| self.midi_editor.recorder.pending_commit == Some(c.request_id));
        if !recorded_audio && midi.is_none() {
            return;
        }
        let content = event.state.project.session_cell(take.track, take.scene);
        let clip = match content {
            Some(SessionCellContent::Midi(clip)) if midi.is_some_and(|c| c.accepted) => {
                Some(clip.id())
            }
            Some(SessionCellContent::Audio(clip)) if recorded_audio => Some(clip.id()),
            _ => None,
        };
        let Some(clip) = clip.filter(|_| event.error.is_none()) else {
            // The recorder keeps recovery ownership after an unsuccessful edit.
            if event.error.is_some() {
                self.cell_result(take, None, false);
            }
            self.cancel_cell_launch();
            return;
        };
        if matches!(take.step, Step::UndoAfterCommit(_)) {
            if let Some(audio) = self.audio.as_ref() {
                audio.control.cancel_console_cell(cell);
            }
            self.session_grid.cell_recording = Some(CellRecording {
                step: Step::Undo {
                    revision: event.state.revision,
                    clip,
                },
                ..take
            });
            return;
        }
        let Some(output) = self
            .audio
            .as_ref()
            .and_then(|a| a.control.output_identity())
        else {
            self.cell_result(take, Some(clip), false);
            self.cancel_cell_launch();
            return;
        };
        let punch = self.audio.as_ref().and_then(|a| a.control.console_punch());
        self.session_grid.cell_recording = None;
        self.session_grid.cell_joins.push(PendingJoin {
            track: take.track,
            scene: take.scene,
            generation: take.generation,
            step: Join {
                cell,
                clip,
                output,
                punch,
                ticket: None,
            },
        });
    }

    pub(in crate::editor) fn tick_cell_joins(&mut self) -> bool {
        self.update_joins(Self::try_join_cell)
    }

    fn try_join_cell(&mut self, take: &mut PendingJoin) -> Progress {
        use hex_audio::sample_recording::ConsoleFinish;
        let join = take.step;
        if self.has_output_fault_requiring_recovery()
            || self
                .audio_status()
                .is_none_or(|s| s.shutdown_complete.load(Acquire))
        {
            self.cell_result(*take, Some(join.clip), false);
            return Progress::Cancel;
        }
        // The callback can retire a successful take before the editor sees
        // its ticket. Reconcile that ticket before reading the take again.
        if join.ticket.is_some() {
            return Progress::Waiting;
        }
        let Some(audio) = self.audio.as_ref() else {
            return Progress::Cancel;
        };
        match audio.control.console_finish(join.cell) {
            ConsoleFinish::Stopped | ConsoleFinish::Recording => return Progress::Cancel,
            ConsoleFinish::Stopping => return Progress::Waiting,
            ConsoleFinish::Queued => {}
        }
        let Some(state) = self.state.as_ref() else {
            return Progress::Waiting;
        };
        let revision = state.revision;
        if self.edit_pending() || self.audio_publication_pending() {
            return Progress::Waiting;
        }
        let playing = self.audio_status().is_some_and(|s| s.playing.load(Acquire));
        if !self.desired_playing(playing)
            || state
                .project
                .session_cell(take.track, take.scene)
                .and_then(SessionCellContent::clip_id)
                != Some(join.clip)
        {
            return Progress::Cancel;
        }
        if self.normal_start_source().is_none()
            || self.applied_project_revision() != Some(revision)
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.session_grid.pending_session_ticket.is_some()
        {
            return Progress::Waiting;
        }
        let Some(route) = self.current_route_snapshot().and_then(|snapshot| {
            self.session_grid
                .routes
                .entry_for_track(snapshot, true, take.track.value())
        }) else {
            return Progress::Waiting;
        };
        // A performer launch scheduled while saving takes priority. The running
        // take covers the interval to that launch and can survive a cancellation.
        if route.pending.is_some() {
            return Progress::Waiting;
        }
        if route.owner != SessionRouteOwner::Silence {
            return Progress::Cancel;
        }
        let Some(audio) = self.audio.as_mut() else {
            return Progress::Waiting;
        };
        if audio.control.status().and_then(|s| s.session_capability())
            != Some(hex_engine::SessionCapabilityStatus::Available)
        {
            self.cell_result(*take, Some(join.clip), false);
            self.error = Some("clip saved · restore the output and launch the clip".into());
            return Progress::Cancel;
        }
        let Some((launch_frame, beat)) = audio.control.console_boundary_for(join.cell) else {
            return Progress::Waiting;
        };
        let action = PlaybackAction::Session(SessionPlaybackCommand::JoinRecordedClip {
            cell: join.cell,
            revision,
            clip: join.clip,
            launch_frame,
            launch_beat: hex_project::BeatTime::from_raw(beat),
        });
        // Bypass the generic retry queue. There is one retained attempt for
        // this reservation, and every retry revalidates the clip and source.
        let Ok(ticket) = audio.control.action_with_ticket(action) else {
            return Progress::Waiting;
        };
        take.step.ticket = Some(ticket);
        Progress::Changed
    }

    pub(in crate::editor) fn observe_cell_join(
        &mut self,
        receipts: &mut [Option<ActionOutcomeReceipt>],
        failed: bool,
        prefix: Option<u64>,
    ) -> bool {
        self.update_joins(|view, take| {
            if failed {
                view.cell_result(*take, Some(take.step.clip), false);
                return Progress::Cancel;
            }
            view.reconcile_cell_join(take, receipts, prefix)
        })
    }

    fn reconcile_cell_join(
        &mut self,
        take: &mut PendingJoin,
        receipts: &mut [Option<ActionOutcomeReceipt>],
        prefix: Option<u64>,
    ) -> Progress {
        let join = take.step;
        let Some(ticket) = join.ticket else {
            return Progress::Waiting;
        };
        let outcome = if let Some(receipt) = receipts
            .iter_mut()
            .find(|r| r.is_some_and(|r| r.ticket == ticket))
            .and_then(Option::take)
        {
            receipt.outcome
        } else if prefix.is_some_and(|n| n >= ticket) {
            // Older endpoints have no receipt ledger. Never use consumption
            // alone as evidence that the route actually changed.
            if let Some((_, reason)) = self
                .audio_status()
                .and_then(|s| s.rejected_action())
                .filter(|(t, _)| *t == ticket)
            {
                ActionOutcome::Rejected(reason)
            } else {
                let Some(route) = self.current_route_snapshot().and_then(|snapshot| {
                    self.session_grid
                        .routes
                        .entry_for_track(snapshot, true, take.track.value())
                }) else {
                    return Progress::Waiting;
                };
                if route.owner
                    == (SessionRouteOwner::Session {
                        clip_id: join.clip.value(),
                    })
                {
                    ActionOutcome::Applied
                } else if route.owner == SessionRouteOwner::Silence
                    && self
                        .audio
                        .as_ref()
                        .is_some_and(|a| a.control.console_boundary_for(join.cell).is_some())
                {
                    // The endpoint has consumed the request but has yet to switch.
                    return Progress::Waiting;
                } else {
                    ActionOutcome::Superseded
                }
            }
        } else {
            return Progress::Waiting;
        };
        if Join::retry(outcome) {
            take.step.ticket = None;
            return Progress::Changed;
        }
        match outcome {
            ActionOutcome::Applied => {
                self.cell_result(*take, Some(join.clip), true);
                self.status = "recorded clip playing".into();
                return Progress::Joined;
            }
            ActionOutcome::Superseded
            | ActionOutcome::Rejected(Rejection::StreamActionCancelled) => {
                self.status = "recorded clip launch cancelled".into();
            }
            ActionOutcome::Rejected(reason) => {
                self.cell_result(*take, Some(join.clip), false);
                self.error = Some(
                    format!("clip saved · {} · launch the clip again", reason.message()).into(),
                );
            }
            ActionOutcome::Interrupted => {
                self.cell_result(*take, Some(join.clip), false);
                self.error =
                    Some("clip saved · playback interrupted · launch the clip again".into());
            }
        }
        Progress::Cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_transient_refusal_can_retry_a_confirmed_clip() {
        for reason in [
            Rejection::StreamActionBusy,
            Rejection::StreamPagesNotReady,
            Rejection::SamplerEditBusy,
            Rejection::ProjectChanged,
            Rejection::AudioSourceChanged,
        ] {
            assert!(Join::retry(ActionOutcome::Rejected(reason)));
        }
        for outcome in [
            ActionOutcome::Applied,
            ActionOutcome::Interrupted,
            ActionOutcome::Superseded,
            ActionOutcome::Rejected(Rejection::UnknownClip),
            ActionOutcome::Rejected(Rejection::Timing),
            ActionOutcome::Rejected(Rejection::StreamActionCancelled),
        ] {
            assert!(!Join::retry(outcome));
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod receipt_tests;
