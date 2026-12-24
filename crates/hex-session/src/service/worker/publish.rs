//! Post-dispatch state publication, gesture rebase, recovery checkpointing, and outcome delivery.
use super::*;

mod canonical;
mod delivery;

struct CanonicalPublication {
    canonical_changed: bool,
    canonical_prepared: Option<Arc<PreparedRevision>>,
    committed_arrangement_duplicate: Option<Created>,
    committed_arrangement_paste: bool,
    committed_track_switch: bool,
}

struct PendingDelivery {
    outcome: audio_sink::PendingOutcome,
    extra_outcomes: Vec<audio_sink::PendingOutcome>,
    export_job: Option<ExportJob>,
    export_completion: Option<ExportEvent>,
}

impl WorkerLoop {
    pub(super) fn publish_and_deliver(&mut self, mut exec: RequestExecution) -> bool {
        let published = self.apply_canonical_publication(&mut exec);
        let pending = self.finalize_delivery(exec, published);
        self.deliver_outcome_and_exports(pending)
    }

    fn deliver_outcome_and_exports(&mut self, pending: PendingDelivery) -> bool {
        let PendingDelivery {
            outcome,
            extra_outcomes,
            export_job,
            export_completion,
        } = pending;
        if !self.deliver_outcome(outcome) {
            return false;
        }
        for extra in extra_outcomes {
            if !self.deliver_outcome(extra) {
                return false;
            }
        }
        let mut sent_export = false;
        if let Some(job) = export_job
            && let Err(event) = self.core.lanes.export_lane.submit(job)
        {
            sent_export |= self
                .core
                .lanes
                .pending_export_events
                .push_and_flush(*event, &self.export_events);
        }
        if let Some(event) = export_completion {
            sent_export |= self
                .core
                .lanes
                .pending_export_events
                .push_and_flush(event, &self.export_events);
        }
        sent_export |= self
            .core
            .lanes
            .pending_export_events
            .flush(&self.export_events);
        if sent_export {
            self.events.wake_ui();
        }
        true
    }
}

fn apply_outcome_payload(
    event: &mut Event,
    payload: OutcomePayload,
    save_correlation: Option<SaveCorrelation>,
) {
    match payload {
        OutcomePayload::None => {}
        OutcomePayload::DeviceInsert(insert) => {
            event.device_insert_proposal_complete = insert
                .proposal
                .map(|control| PluginEffectCompletion::finish(control, insert.proposal_accepted));
            event.device_insert_confirmation = insert.confirmation;
            event.device_insert_complete = insert.complete;
        }
        OutcomePayload::PluginQuery(PluginQueryOutcome::Parameters(result)) => {
            event.plugin_parameters = Some(result);
        }
        OutcomePayload::PluginQuery(PluginQueryOutcome::ParameterConversion(result)) => {
            event.plugin_parameter_conversion = Some(result);
        }
        OutcomePayload::Clip(ClipOutcome::MidiTake(completion)) => {
            event.midi_take_complete = Some(completion);
        }
        OutcomePayload::Clip(ClipOutcome::AudioBatch { complete, failure }) => {
            event.audio_batch_complete = complete;
            event.audio_batch_failure = failure;
        }
        OutcomePayload::Clip(ClipOutcome::DuplicateComplete) => {
            event.duplicate_complete = true;
        }
        OutcomePayload::LiveInput(LiveInputOutcome::SeekSubmitted) => {}
        OutcomePayload::LiveInput(LiveInputOutcome::ComputerKeyboard {
            request_id,
            expression,
        }) => {
            event.computer_keyboard_complete = Some(request_id);
            event.live_expression_complete = expression;
        }
        OutcomePayload::LiveInput(LiveInputOutcome::TuningAudition(input)) => {
            event.tuning_audition_complete = Some(input);
        }
        OutcomePayload::LiveInput(LiveInputOutcome::LiveExpression { input, note_only }) => {
            if note_only {
                event.live_expression_note_only = Some(input);
            } else {
                event.live_expression_complete = Some(input);
            }
        }
        OutcomePayload::LiveInput(LiveInputOutcome::RestorePlayback { generation }) => {
            event.restore_complete = Some(generation);
        }
        OutcomePayload::Document(DocumentOutcome::OpenComplete) => {
            event.open_complete = true;
        }
        OutcomePayload::Document(DocumentOutcome::Save {
            confirmation_required,
        }) => {
            event.save_complete = true;
            event.save_correlation = save_correlation;
            event.save_confirmation_required = confirmation_required;
        }
        OutcomePayload::Document(DocumentOutcome::DefaultTemplate { exists }) => {
            event.default_template_exists = Some(exists);
        }
        OutcomePayload::Document(
            DocumentOutcome::ExportJob(_) | DocumentOutcome::ExportCompletion(_),
        ) => {}
        OutcomePayload::Document(DocumentOutcome::TuningLibrary(result)) => {
            event.tuning_library = Some(result);
        }
    }
}
