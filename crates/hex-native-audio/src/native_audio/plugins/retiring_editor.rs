//! Desktop custody of an original editor source until Root can release it.
use super::*;
use hex_audio::plugin_worker::{ParameterEdit, ParameterEditKind};
use hex_audio::{RetiringEditLease, RetiringEditProgress, RetiringEditReceipt};
use hex_editor_backend::{EditorAudioEvent, PluginEditorRetirementIssue};
use hex_session::service::{
    RetiringEditorBatch, RetiringEditorCloseBlocker, RetiringEditorEvent, RetiringEditorEventKind,
};

const _: () = assert!(
    hex_audio::MAX_RETAINED_EDITOR_EDITS == hex_session::service::MAX_RETIRING_EDITOR_EVENTS
);

pub(super) struct PendingBatch {
    pub(super) offer: RetiringEditorBatch,
    receipt: RetiringEditReceipt,
    pub(super) replay_attempted: bool,
    pub(super) renewal_attempted: bool,
    pub(super) stopped_retry_attempted: bool,
    pub(super) successor_unconfirmed: bool,
}

#[derive(Default)]
enum Stage {
    #[default]
    Claim,
    Read,
    Retain(RetiringEditReceipt),
    Acknowledge(RetiringEditReceipt),
    NeedsDisposition,
    Failed,
}

#[derive(Default)]
pub(super) struct Retirement {
    pub(super) lease: Option<RetiringEditLease>,
    pub(super) ever_accepted: bool,
    pub(super) successor: Option<RetiringSuccessor>,
    pub(super) batch: Option<PendingBatch>,
    stage: Stage,
    issue: Option<PluginEditorRetirementIssue>,
    latency_reported: bool,
    pub(super) pending_controller: Option<hex_audio::plugin_worker::NativeWorkerControllerQuery>,
}

impl Retirement {
    /// The stopped restore owns an exact same-worker binding renewal. An
    /// unborrowed offer follows that epoch while its original receipt stays
    /// with the retiring worker.
    pub(super) fn renew_successor(
        &mut self,
        previous: Binding,
        renewed: Binding,
        context: AudioSourceContext,
    ) {
        let Some(successor) = self
            .successor
            .as_mut()
            .filter(|successor| successor.binding == previous && successor.context == context)
        else {
            return;
        };
        if let Some(pending) = self.batch.as_mut() {
            if pending.replay_attempted
                || pending.offer.successor != previous
                || pending.offer.successor_context != context
            {
                return;
            }
            pending.offer.successor = renewed;
        }
        successor.binding = renewed;
    }

    pub(super) fn parked(&self) -> bool {
        matches!(self.stage, Stage::NeedsDisposition | Stage::Failed)
    }

    pub(super) fn issue_pending(&self) -> bool {
        self.issue.is_some()
    }

    pub(super) fn report_unresolved(&mut self) {
        self.issue = Some(PluginEditorRetirementIssue::NeedsDisposition);
    }

    fn waiting(&self) -> bool {
        self.lease.is_some() && !self.parked()
    }

    fn fail(&mut self, reason: hex_audio::prepared::NativeControlError) {
        use hex_audio::prepared::NativeControlError;
        let transient = match &reason {
            NativeControlError::PreparationBusy
            | NativeControlError::EditObservationBusy
            | NativeControlError::ControllerMailboxBusy
            | NativeControlError::StoppedControlBusy => true,
            NativeControlError::Failed(message) => matches!(
                message.as_ref(),
                "native unaccepted source is not retiring"
                    | "native unaccepted source is still referenced"
                    | "native source is not retiring"
                    | "native controller query is already pending"
                    | "native editor gesture remains active"
            ),
            _ => false,
        };
        if !transient {
            self.issue = Some(PluginEditorRetirementIssue::Failure(
                "vst3 editor retirement failed",
            ));
            self.stage = Stage::Failed;
        }
    }
}

impl Plugins {
    pub(in crate::native_audio) fn retiring_editor_close_blocker(
        &self,
    ) -> Option<RetiringEditorCloseBlocker> {
        let mut blocker = None;
        for source in &self.sources {
            let retirement = &source.editor_retirement;
            if !source.retiring || !retirement.ever_accepted || retirement.lease.is_none() {
                continue;
            }
            let unresolved = match retirement.stage {
                Stage::Failed => true,
                Stage::NeedsDisposition => retirement
                    .batch
                    .as_ref()
                    .is_none_or(|pending| pending.replay_attempted),
                _ => false,
            };
            if unresolved {
                return Some(RetiringEditorCloseBlocker::Unresolved);
            }
            blocker = Some(RetiringEditorCloseBlocker::Transferring);
        }
        blocker
    }

    #[cfg(all(test, feature = "allocation-probe"))]
    pub(in crate::native_audio) fn retained_editor_batch(
        &self,
        binding: Binding,
    ) -> Option<RetiringEditorBatch> {
        self.sources
            .iter()
            .find(|source| source.binding == binding)?
            .editor_retirement
            .batch
            .as_ref()
            .map(|pending| pending.offer.clone())
    }

    pub(in crate::native_audio) fn handoff_editor_receipts_on_shutdown(&mut self) {
        for source in &mut self.sources {
            let retirement = &mut source.editor_retirement;
            if let Some(lease) = retirement.lease.take() {
                lease.handoff_on_shutdown(
                    retirement.ever_accepted,
                    source.edit_recovery.map(|read| read.recovery),
                    match retirement.stage {
                        Stage::Acknowledge(receipt) => Some(receipt),
                        _ => None,
                    },
                    retirement.pending_controller.take(),
                );
            }
        }
    }

    /// Share the existing control poll with retirement even during sustained
    /// edits. Bound the number of SDK polls and yield after the current step
    /// if it consumed the time available. Root keeps custody between turns.
    pub(in crate::native_audio) fn poll_retiring_edits(&mut self) {
        const MAX_SOURCES_PER_TURN: usize = 4;
        const POLL_SLICE: std::time::Duration = std::time::Duration::from_millis(2);

        let start = std::time::Instant::now();
        let len = self.sources.len();
        let mut advanced = 0;
        for _ in 0..len {
            let index = self.retiring_poll % len;
            self.retiring_poll = (index + 1) % len;
            if self.sources[index].retiring && self.sources[index].editor_retirement.waiting() {
                self.poll_retiring_editor(index);
                advanced += 1;
                if advanced == MAX_SOURCES_PER_TURN || start.elapsed() >= POLL_SLICE {
                    break;
                }
            }
        }
    }

    fn poll_retiring_editor(&mut self, index: usize) {
        let source = &mut self.sources[index];
        let retirement = &mut source.editor_retirement;
        let Some(lease) = retirement.lease.as_mut() else {
            return;
        };
        if !retirement.ever_accepted {
            match lease.cancel_unaccepted() {
                Ok(()) => {
                    retirement.lease = None;
                    source.edit_recovery = None;
                }
                Err(reason) => retirement.fail(reason),
            }
            return;
        }
        match retirement.stage {
            Stage::Claim => {
                if let Err(reason) = lease.claim(source.edit_recovery.map(|read| read.recovery)) {
                    retirement.fail(reason);
                    return;
                }
                retirement.stage = Stage::Read;
            }
            Stage::Retain(receipt) => {
                if let Err(reason) = lease.retain_page(receipt) {
                    retirement.fail(reason);
                    return;
                }
                retirement.stage = Stage::Read;
            }
            Stage::Acknowledge(receipt) => {
                if let Err(reason) = lease.acknowledge(receipt) {
                    retirement.fail(reason);
                    return;
                }
                retirement.stage = Stage::Read;
            }
            Stage::Read => {}
            Stage::NeedsDisposition | Stage::Failed => return,
        }

        match lease.poll() {
            Ok(RetiringEditProgress::Pending) => {}
            Ok(RetiringEditProgress::Batch(receipt, batch)) => {
                let binding = source.binding;
                source.edit_recovery = None;
                retirement.stage = Stage::Retain(receipt);
                if batch.pending_latency_restart.is_some() && !retirement.latency_reported {
                    retirement.issue = Some(PluginEditorRetirementIssue::TailLatencyPending);
                    retirement.latency_reported = true;
                }
                self.observe_recording_order(binding, batch.edits.as_slice());
                #[cfg(all(test, feature = "allocation-probe"))]
                if let Some(progress) = &self.progress
                    && let Ok(mut progress) = progress.lock()
                {
                    for edit in batch.edits.as_slice() {
                        let count = progress.editor_receipt_count;
                        if let Some(slot) = progress.editor_receipts.get_mut(count) {
                            *slot = Some(*edit);
                            progress.editor_receipt_count += 1;
                        }
                    }
                }
            }
            Ok(RetiringEditProgress::Disposition(receipt)) => {
                retirement.stage = Stage::NeedsDisposition;
                let device = source.device;
                let binding = source.binding;
                let edits = lease.retained_sequence(receipt);
                let offer = edits.and_then(|edits| {
                    let successor = self
                        .retiring_successor(index)
                        .map_err(hex_audio::prepared::NativeControlError::failed)?;
                    retiring_editor_offer(binding, successor, device, &edits)
                        .map_err(hex_audio::prepared::NativeControlError::failed)
                });
                let retirement = &mut self.sources[index].editor_retirement;
                match offer {
                    Ok(offer) => {
                        retirement.batch = Some(PendingBatch {
                            offer,
                            receipt,
                            replay_attempted: false,
                            renewal_attempted: false,
                            stopped_retry_attempted: false,
                            successor_unconfirmed: false,
                        })
                    }
                    Err(hex_audio::prepared::NativeControlError::PreparationBusy) => {
                        retirement.stage = Stage::Read
                    }
                    Err(_) => retirement.report_unresolved(),
                }
            }
            Ok(RetiringEditProgress::Complete) => {
                source.edit_recovery = None;
                retirement.lease = None;
            }
            Err(reason) => retirement.fail(reason),
        }
    }

    /// Route the exact project acknowledgment back to Root, independently
    /// of whether its Work lane can accept the acknowledgment on this turn.
    pub(in crate::native_audio) fn accept_retiring_editor_batch(
        &mut self,
        batch: &RetiringEditorBatch,
    ) -> Result<(), &'static str> {
        let index = self
            .sources
            .iter()
            .position(|source| source.binding == batch.source)
            .ok_or("vst3 retiring source changed")?;
        let successor = self.retiring_successor(index)?;
        let retirement = &mut self.sources[index].editor_retirement;
        let pending = retirement
            .batch
            .as_ref()
            .filter(|pending| pending.replay_attempted && pending.offer == *batch)
            .ok_or("vst3 editor batch changed")?;
        if successor.binding != batch.successor || successor.context != batch.successor_context {
            return Err("vst3 editor successor changed");
        }
        retirement.stage = Stage::Acknowledge(pending.receipt);
        retirement.batch = None;
        retirement.issue = None;
        Ok(())
    }

    pub(in crate::native_audio) fn take_retiring_editor_issue(
        &mut self,
    ) -> Option<EditorAudioEvent> {
        self.sources.iter_mut().find_map(|source| {
            let issue = source.editor_retirement.issue.take()?;
            Some(EditorAudioEvent::PluginEditorRetirementIssue {
                project_generation: source.project_generation,
                device: source.device,
                issue,
            })
        })
    }
}

fn retiring_editor_offer(
    source: Binding,
    successor: RetiringSuccessor,
    device: u64,
    edits: &[ParameterEdit],
) -> Result<RetiringEditorBatch, &'static str> {
    let mut events = Vec::new();
    events
        .try_reserve_exact(edits.len())
        .map_err(|_| "vst3 editor batch allocation failed")?;
    for edit in edits {
        let kind = match edit.kind {
            ParameterEditKind::Begin => RetiringEditorEventKind::Begin,
            ParameterEditKind::Perform => RetiringEditorEventKind::Perform,
            ParameterEditKind::End => RetiringEditorEventKind::End,
            ParameterEditKind::GroupBegin => RetiringEditorEventKind::GroupBegin,
            ParameterEditKind::GroupEnd => RetiringEditorEventKind::GroupEnd,
            ParameterEditKind::GroupAborted => RetiringEditorEventKind::GroupAborted,
        };
        events.push(RetiringEditorEvent {
            sequence: edit.sequence,
            gesture: edit.gesture,
            parameter: edit.id,
            normalized: edit.normalized,
            first_frame: edit.first_frame,
            kind,
        });
    }
    RetiringEditorBatch::new(
        source,
        successor.binding,
        successor.context,
        device,
        successor.predecessor_admitted_through,
        events,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_audio::prepared::NativeControlError;

    #[test]
    fn retiring_editor_retries_typed_busy_variants_and_fails_immediately_on_terminal_errors() {
        for retryable in [
            NativeControlError::PreparationBusy,
            NativeControlError::EditObservationBusy,
            NativeControlError::ControllerMailboxBusy,
            NativeControlError::StoppedControlBusy,
        ] {
            let mut retirement = Retirement::default();
            retirement.fail(retryable);
            assert!(!retirement.parked());
            assert!(!retirement.issue_pending());
        }

        for terminal in [
            NativeControlError::SourceBusy,
            NativeControlError::failed("native source differs"),
            NativeControlError::failed("terminal failure mentioning busy"),
        ] {
            let mut retirement = Retirement::default();
            retirement.fail(terminal);
            assert!(retirement.parked());
            assert!(retirement.issue_pending());
        }
    }
}
