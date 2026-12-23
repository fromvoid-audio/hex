//! One device edit or recorded switch pass may follow the exact set of native takes it finishes.
//! The normal request path still owns graph preparation and installation.
use super::{EditorView, Request, catalog_barrier, insertion_control};
use hex_session::service::automation_draft::DraftProvenance;

pub(in crate::editor) struct LatchEdit {
    request: Request,
    pub(in crate::editor) stamp: DraftProvenance,
    pub(in crate::editor) committed_revision: Option<u64>,
    expected_revision: Option<u64>,
}

impl EditorView {
    pub(in crate::editor) fn can_queue_latch_edit(&self) -> bool {
        !self.recording.audio.blocks_edits()
            && !self.midi_editor.recorder.blocks_edits()
            && !self.recording.gain.blocks_edits()
            && self.recording.native_automation.editable_latch().is_some()
    }

    pub(in crate::editor) fn queue_latch_edit(&mut self, request: Request) -> bool {
        let Some(stamp) = self.recording.native_automation.editable_latch() else {
            return false;
        };
        if !self.state.as_ref().is_some_and(|s| {
            self.project_generation == stamp.project_generation
                && s.revision == stamp.editor_revision
                && catalog_barrier::latch_edit_matches(
                    &request,
                    &s.project,
                    self.project_generation,
                    s.revision,
                )
        }) {
            return self.enqueue(request);
        }
        if !self.admit_independent_edit_with_local_draft(&request) {
            return false;
        }
        self.recording.native_automation.edit = Some(Box::new(LatchEdit {
            request,
            stamp,
            committed_revision: None,
            expected_revision: stamp
                .editor_revision
                .checked_add(self.recording.native_automation.latch_count()),
        }));
        self.recording.native_automation.flush_latch();
        true
    }

    pub(in crate::editor) fn settle_latch_edit(&mut self) -> bool {
        let Some(mut edit) = self.recording.native_automation.edit.take() else {
            return false;
        };
        let control = insertion_control(&edit.request);
        if let Some(control) = &control
            && control.is_cancelled()
        {
            self.retire_plugin_effect(control, false, None);
            return true;
        }
        let stamp = edit.stamp;
        let revision = edit.expected_revision;
        let valid = revision.is_some()
            && edit.committed_revision == revision
            && self.project_generation == stamp.project_generation
            && self.state.as_ref().is_some_and(|s| {
                Some(s.revision) == revision
                    && catalog_barrier::latch_edit_matches(
                        &edit.request,
                        &s.project,
                        self.project_generation,
                        stamp.editor_revision,
                    )
            })
            && self
                .audio
                .as_ref()
                .and_then(|a| a.control.output_identity())
                == Some(stamp.output_identity);
        if valid && self.audio_publication_pending() {
            self.recording.native_automation.edit = Some(edit);
            return false;
        }
        let source = self.audio_status().and_then(|s| s.recording_source());
        if !valid
            || source.is_none_or(|s| {
                Some(s.context.editor_revision) != revision
                    || s.context.project_generation != stamp.project_generation
                    || s.output_identity != stamp.output_identity
            })
        {
            let reason = "device edit canceled · automation take or output changed";
            self.retire_unsubmitted_request(&edit.request, Some(reason));
            self.error.get_or_insert_with(|| reason.into());
            return true;
        }
        if let Some(revision) = revision {
            if let Request::CommitAutomationPass {
                revision: original, ..
            } = &mut edit.request
            {
                *original = revision;
            } else {
                catalog_barrier::adopt_revision(&mut edit.request, revision);
            }
        }
        if !self.enqueue(edit.request)
            && let Some(control) = control
        {
            self.retire_plugin_effect(&control, false, Some("device insertion refused"));
        }
        true
    }
}
