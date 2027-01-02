//! Keep the confirmed performance until its own edit completes.
use super::{Command, EditorView, Jam, JamRecorder, Moves, Phase, Request, TrackId};
use hex_session::service::Event;
use hex_ui_model::pending_edit::{Disposition, Receipt};
use std::collections::BTreeSet;

pub(super) struct Placement {
    jam: Box<Jam>,
    receipt: Receipt,
    message: String,
    through: Option<u64>,
    selected: Option<BTreeSet<TrackId>>,
}

impl JamRecorder {
    // All placement paths require an empty edit queue. The first matching
    // request owns this receipt, including when submission must be retried.
    pub(in crate::editor) fn matches_placement(&self, request: &Request) -> bool {
        let Phase::Writing(write) = &self.phase else {
            return false;
        };
        let Request::Edit(command) = request else {
            return false;
        };
        write.receipt.is_queued()
            && (matches!(
                command.as_clip(),
                Some(hex_project::ClipCommand::PlaceConsolePerformance(_))
            ) || matches!(
                command.as_track(),
                Some(hex_project::TrackCommand::RetrospectiveCapture {
                    session_notes: None,
                    ..
                })
            ))
    }

    pub(in crate::editor) fn placement_submitted(&mut self, pending: usize) {
        if let Phase::Writing(write) = &mut self.phase {
            write.receipt.submitted(pending);
        }
    }

    pub(in crate::editor) fn keep_placement(&mut self) -> bool {
        if !matches!(self.phase, Phase::Writing(_)) {
            return false;
        }
        if let Phase::Writing(mut write) = std::mem::take(&mut self.phase) {
            write.jam.preview_revision = None;
            self.phase = Phase::Confirming(write.jam);
        }
        true
    }
}

impl EditorView {
    pub(super) fn submit_jam(
        &mut self,
        jam: Box<Jam>,
        command: Command,
        message: String,
        through: Option<u64>,
        selected: Option<BTreeSet<TrackId>>,
    ) {
        self.session_grid.jam.phase = Phase::Writing(Box::new(Placement {
            jam,
            receipt: Receipt::new(self.project_generation),
            message,
            through,
            selected,
        }));
        if self.enqueue(Request::Edit(command)) {
            self.status = "writing the jam".into();
        } else {
            self.session_grid.jam.keep_placement();
            self.status = "jam kept · click ✓ to retry or × to discard".into();
        }
    }

    pub(in crate::editor) fn observe_jam_placement(&mut self, event: &mut Event) -> Option<String> {
        let recorder = &mut self.session_grid.jam;
        let Phase::Writing(write) = &mut recorder.phase else {
            return None;
        };
        match write.receipt.observe(
            self.project_generation,
            event.project_replaced,
            event.request_complete,
        ) {
            Disposition::Waiting => return None,
            Disposition::Invalidated => {
                recorder.phase = Phase::Idle;
                return None;
            }
            Disposition::Terminal => {}
        }
        let Phase::Writing(mut write) = std::mem::take(&mut recorder.phase) else {
            return None;
        };
        if let Some(reason) = event.error.as_mut() {
            write.jam.preview_revision = None;
            if reason.contains("clip limit") {
                write.jam.can_split = true;
                let free = event.state.project.remaining_clip_slots();
                *reason = format!(
                    "{reason} · {free} free slots · jam kept · free space and retry ✓ or write selected tracks ↳"
                );
            } else {
                reason.push_str(" · jam kept · click ✓ to retry or × to discard");
            }
            recorder.phase = Phase::Confirming(write.jam);
            return Some("jam kept".into());
        }
        if let Some(selected) = write.selected {
            write
                .jam
                .capture
                .retain_tracks(|id| !selected.contains(&id));
            let complete = write
                .jam
                .capture
                .resolve_confirmed(&event.state.project)
                .is_ok_and(|take| take.is_empty())
                && matches!(write.jam.moves, Moves::Heard(None) | Moves::Refused);
            if !complete {
                write.jam.preview_revision = None;
                recorder.phase = Phase::Confirming(write.jam);
                return Some("selected launches recorded · remaining jam kept".into());
            }
        }
        if let Some(time) = write.through {
            self.recording.capture_automation.consume_jam_moves(time);
        }
        Some(write.message)
    }

    /// A partial recovery never erases Arrangement material or discards the
    /// control pass. Only a successful receipt removes the written tracks.
    pub(super) fn write_selected_jam_tracks(&mut self) {
        if self.edit_pending() {
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        let selected: BTreeSet<_> = self.selected_track_ids().into_iter().collect();
        let Phase::Confirming(jam) = &self.session_grid.jam.phase else {
            return;
        };
        if !jam.can_split {
            return;
        }
        let mut capture = jam.capture.clone();
        capture.retain_tracks(|id| selected.contains(&id));
        let take = match capture.resolve_confirmed(&state.project) {
            Ok(take) if take.is_empty() => {
                self.error = Some("select tracks with recorded launches".into());
                return;
            }
            Ok(take) if take.replaced_clips > 0 => {
                self.error = Some(
                    "selected launches overlap arrangement clips · move those clips first".into(),
                );
                return;
            }
            Ok(take) => take,
            Err(error) => {
                self.error = Some(format!("jam kept · {error}").into());
                return;
            }
        };
        if let Phase::Confirming(jam) = std::mem::take(&mut self.session_grid.jam.phase) {
            self.submit_jam(
                jam,
                take.command(),
                "selected launches recorded".into(),
                None,
                Some(selected),
            );
        }
    }
}
