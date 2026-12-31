//! The saved clip becomes the owner only on the matching audio receipt.
//! A take can remain audible while a publication or action is waiting.
use super::*;
use hex_audio::prepared::{ActionOutcome, ActionOutcomeReceipt, SessionRouteOwner};
use hex_engine::{
    PlaybackAction, PlaybackActionRejection as Rejection, session_playback::RecordedCell,
};
use hex_project::ClipId;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Join {
    pub(super) cell: RecordedCell,
    pub(super) clip: ClipId,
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

impl EditorView {
    // The ordered completion carries the exact new cell, before a later edit
    // can remove it or reuse the same position for a different clip.
    pub(in crate::editor) fn observe_cell_commit(
        &mut self,
        event: &hex_session::service::Event,
        recorded_audio: bool,
    ) {
        let Some(take) = self.session_grid.cell_recording else {
            return;
        };
        if event.project_replaced || take.generation != self.project_generation {
            self.cancel_cell_launch();
            return;
        }
        if let Step::Join(join) = take.step {
            // Undo or cell replacement also invalidates a ticket in flight.
            let current = match event.state.project.session_cell(take.track, take.scene) {
                Some(SessionCellContent::Midi(clip)) => Some(clip.id()),
                Some(SessionCellContent::Audio(clip)) => Some(clip.id()),
                _ => None,
            };
            if current != Some(join.clip) {
                self.cancel_cell_launch();
            }
            return;
        }
        let Step::Launch(cell) = take.step else {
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
        self.session_grid.cell_recording = Some(CellRecording {
            step: Step::Join(Join {
                cell,
                clip,
                ticket: None,
            }),
            ..take
        });
    }

    pub(super) fn try_join_cell(
        &mut self,
        take: CellRecording,
        mut join: Join,
        revision: u64,
    ) -> bool {
        if join.ticket.is_some()
            || self.normal_start_source().is_none()
            || self.applied_project_revision() != Some(revision)
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.session_grid.pending_session_ticket.is_some()
        {
            return false;
        }
        let Some(route) = self.current_route_snapshot().and_then(|snapshot| {
            self.session_grid
                .routes
                .entry_for_track(snapshot, true, take.track.value())
        }) else {
            return false;
        };
        // A performer launch scheduled while saving takes priority. The running
        // take covers the interval to that launch and can survive a cancellation.
        if route.pending.is_some() {
            return false;
        }
        if route.owner != SessionRouteOwner::Silence {
            self.cancel_cell_launch();
            return true;
        }
        let Some(audio) = self.audio.as_mut() else {
            return false;
        };
        if audio.control.status().and_then(|s| s.session_capability())
            != Some(hex_engine::SessionCapabilityStatus::Available)
        {
            self.cancel_cell_launch();
            self.cell_result(take, Some(join.clip), false);
            self.error = Some("clip saved · restore the output and launch the clip".into());
            return true;
        }
        let Some((launch_frame, beat)) = audio.control.console_boundary() else {
            return false;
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
            return false;
        };
        join.ticket = Some(ticket);
        self.session_grid.cell_recording = Some(CellRecording {
            step: Step::Join(join),
            ..take
        });
        true
    }

    pub(in crate::editor) fn observe_cell_join(
        &mut self,
        receipts: &mut [Option<ActionOutcomeReceipt>],
        failed: bool,
        prefix: Option<u64>,
    ) -> bool {
        let Some(take) = self.session_grid.cell_recording else {
            return false;
        };
        let Step::Join(mut join) = take.step else {
            return false;
        };
        if failed || take.generation != self.project_generation {
            self.cancel_cell_launch();
            return true;
        }
        let Some(ticket) = join.ticket else {
            return false;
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
                    return false;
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
                        .is_some_and(|a| a.control.console_boundary().is_some())
                {
                    // The endpoint has consumed the request but has yet to switch.
                    return false;
                } else {
                    ActionOutcome::Superseded
                }
            }
        } else {
            return false;
        };
        if Join::retry(outcome) {
            join.ticket = None;
            self.session_grid.cell_recording = Some(CellRecording {
                step: Step::Join(join),
                ..take
            });
            return true;
        }
        match outcome {
            ActionOutcome::Applied => {
                self.session_grid.cell_recording = None;
                self.cell_result(take, Some(join.clip), true);
                self.status = "recorded clip playing".into();
            }
            ActionOutcome::Superseded
            | ActionOutcome::Rejected(Rejection::StreamActionCancelled) => {
                self.cancel_cell_launch();
                self.status = "recorded clip launch cancelled".into();
            }
            ActionOutcome::Rejected(reason) => {
                self.cancel_cell_launch();
                self.cell_result(take, Some(join.clip), false);
                self.error = Some(
                    format!("clip saved · {} · launch the clip again", reason.message()).into(),
                );
            }
            ActionOutcome::Interrupted => {
                self.cancel_cell_launch();
                self.cell_result(take, Some(join.clip), false);
                self.error =
                    Some("clip saved · playback interrupted · launch the clip again".into());
            }
        }
        true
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
