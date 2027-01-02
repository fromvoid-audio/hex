//! Held native and VST3 lanes keep their original writers. The audio client supplies delivery
//! receipts and retains a batch until Session acknowledges its admission.
//! The disk worker seals the file independently of callback and UI lifetimes.
use super::{ResidentGraphSubmission, Session};
mod failed_copy;
mod native_recovery;
pub use native_recovery::{
    MAX_NATIVE_RECOVERY_CONTINUATION_EVENTS, NativeRecoveryContinuation, NativeRecoveryTerminal,
    copy_native_recovery_on_control,
};
mod plugin_latch;
mod plugin_observation;
pub use plugin_observation::{
    FailedPluginContinuation, MAX_FAILED_PLUGIN_EDITOR_OBSERVATIONS, copy_failed_plugin_on_control,
    copy_failed_plugin_with_receipt_on_control, prepare_failed_plugin_continuation,
};
mod recovery;
mod types;
use super::automation_draft::{
    DeviceDraftInput, DraftProvenance, DraftWorker, DraftWorkerOutcome, RecoveryCopyReceipt,
    RecoveryCopyWorker, Vst3CaptureTarget,
};
#[cfg(test)]
use super::automation_draft::{GroupDraftEvent, Vst3GroupCaptureTarget};
use super::automation_take::{
    CompletedAutomationTake, TakeEdit, prepare_device_take_adoption_on_control,
    prepare_group_take_adoption_on_control,
};
use hex_engine::{AudioSourceContext, NativeParameterApplication};
#[cfg(test)]
use hex_storage::automation_draft::CaptureClock;
use hex_storage::automation_draft::{
    CompletedGroupedDraft, DraftAbortReason, DraftReadLimits, DraftTerminal,
};
pub use recovery::{
    AutomationRecoveryFileIdentity, SealedAutomationRecoveryFile,
    prepare_verified_vst3_recovery_on_control,
};
pub(super) use recovery::{inspect_sealed_file, recover_sealed};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
pub(super) use types::TakePublication;
pub use types::{
    DeviceAutomationSource, DeviceAutomationTakeAction, DeviceAutomationTakeCompletion,
    DeviceAutomationTakeProgress, DeviceAutomationTakeScope, DeviceCaptureTarget,
};

const MAX_DEFERRED_AUTOMATION_TAKES: usize = 64;

struct DeferredCommit {
    scope: DeviceAutomationTakeScope,
    edit: TakeEdit,
    path: PathBuf,
}

impl DeferredCommit {
    fn commit(self, session: &Session) -> Result<Step, String> {
        let command = self
            .edit
            .into_command(session.project())
            .map_err(|error| retained_error(&self.path, &error))?;
        Ok(Step::Commit(Box::new(command), self.path))
    }
}

struct SealedGesture {
    scope: DeviceAutomationTakeScope,
    source: DeviceAutomationSource,
    bound_context: AudioSourceContext,
    curve: LatchCurve,
    defer: bool,
}

#[derive(Default)]
pub(super) struct Lane {
    active: Option<Active>,
    held: Vec<Active>,
    deferred: std::collections::VecDeque<DeferredCommit>,
    // Failed writers own unsynced batches; explicitly interrupted native
    // writers keep their prefix while the caller retains its continuation.
    failed: Option<Failed>,
    failed_copy: RecoveryCopyWorker,
    copy_destination: Option<PendingCopy>,
    verified_plugin_copy: Option<VerifiedPluginCopy>,
    verified_native_copy: Option<(PathBuf, RecoveryCopyReceipt)>,
}

struct Failed {
    scope: DeviceAutomationTakeScope,
    source: DeviceAutomationSource,
    outcome: Arc<DraftWorkerOutcome>,
}

enum PendingCopy {
    Checkpoint(PathBuf),
    Native(PathBuf),
    Plugin {
        path: PathBuf,
        observations: Vec<super::PluginParameterObservation>,
    },
}

struct VerifiedPluginCopy {
    path: PathBuf,
    receipt: RecoveryCopyReceipt,
    observations: Vec<super::PluginParameterObservation>,
}

#[derive(Default)]
pub(in crate::service) struct LatchCurve {
    pub resumes: std::collections::BTreeSet<u64>,
    pub plugin_base: Option<crate::device_gesture::PluginParameterValue>,
}

struct Active {
    latch: bool,
    resume_pending: bool,
    plugin: Option<Box<plugin_latch::Hold>>,
    curve: LatchCurve,
    scope: DeviceAutomationTakeScope,
    source: DeviceAutomationSource,
    // The writer and its original stamp never change. The latest submission
    // permits continuing this take while the callback validates each value.
    binding: ResidentGraphSubmission,
    input: DeviceDraftInput,
    worker: DraftWorker,
    preparing_native_recovery: bool,
}

impl Active {
    fn live_source(&self) -> DeviceAutomationSource {
        DeviceAutomationSource {
            audio_revision: self.binding.audio_revision,
            ..self.source
        }
    }
}

pub(super) enum Step {
    Progress(DeviceAutomationTakeProgress),
    Commit(Box<hex_project::Command>, PathBuf),
}

impl Lane {
    pub(super) fn close_safe(&self) -> bool {
        self.active.is_none()
            && self.deferred.is_empty()
            && self.failed.is_none()
            && self.copy_destination.is_none()
    }

    pub(super) fn path(&self) -> Option<&Path> {
        self.active.as_ref().map(|active| active.input.path())
    }

    pub(super) fn busy(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn has_failed_custody(&self) -> bool {
        self.failed.is_some()
    }

    pub(super) fn begin_latch(
        &mut self,
        session: &Session,
        document_base: Option<&Path>,
        scope: DeviceAutomationTakeScope,
        source: DeviceAutomationSource,
        directory: &Path,
    ) -> Result<Step, String> {
        let mut lanes = self.active.iter().chain(&self.held);
        if matches!(scope.target, DeviceCaptureTarget::Vst3Group(_))
            || scope.target.native().is_some_and(|target| {
                lanes
                    .clone()
                    .filter_map(|lane| lane.scope.target.native())
                    .filter(|input| input.device() == target.device())
                    .count()
                    >= hex_engine::MAX_TRANSIENT_BATCH
            })
            || self.held.len() + usize::from(self.active.is_some())
                >= hex_engine::MAX_CONCURRENT_NATIVE_OVERRIDES
            || lanes.any(|lane| {
                !lane.latch
                    || lane.preparing_native_recovery
                    || lane.scope.target == scope.target
                    || lane.binding.context != scope.context()
                    || lane.live_source()
                        != DeviceAutomationSource {
                            target: lane.source.target,
                            ..source
                        }
            })
        {
            return Err("cannot join this automation latch pass".into());
        }
        let previous = self.active.take();
        match self.begin(session, document_base, scope, source, directory) {
            Ok(step) => {
                self.held.extend(previous);
                if let Some(active) = &mut self.active {
                    active.latch = true;
                }
                Ok(step)
            }
            Err(error) => {
                self.active = previous;
                Err(error)
            }
        }
    }

    pub(super) fn begin(
        &mut self,
        session: &Session,
        document_base: Option<&Path>,
        scope: DeviceAutomationTakeScope,
        source: DeviceAutomationSource,
        directory: &Path,
    ) -> Result<Step, String> {
        if let Some(failed) = self.failed.as_ref() {
            return Err(retained_error(
                &failed.outcome.path,
                "recover the previous device automation take first",
            ));
        }
        if self.active.is_some() {
            return Err("a device automation take already owns the input".into());
        }
        if !source.matches(scope) || source.sample_rate != session.project().sample_rate() {
            return Err("device automation source or transport changed".into());
        }
        let clock = source.draft_clock(session.project())?;
        let path = draft_path(directory)?;
        let (input, worker) = match scope.target {
            DeviceCaptureTarget::Native(target) => DeviceDraftInput::start_on_control(
                session,
                document_base,
                path,
                target,
                scope.stamp,
                clock,
            ),
            DeviceCaptureTarget::Vst3(target) => DeviceDraftInput::start_vst3_on_control(
                session,
                document_base,
                path,
                target,
                scope.stamp,
                clock,
            ),
            DeviceCaptureTarget::Vst3Group(target) => {
                DeviceDraftInput::start_vst3_group_on_control(
                    session,
                    document_base,
                    path,
                    target,
                    scope.stamp,
                    clock,
                )
            }
        }?;
        self.active = Some(Active {
            latch: false,
            resume_pending: false,
            plugin: None,
            curve: Default::default(),
            scope,
            source,
            binding: ResidentGraphSubmission {
                context: scope.context(),
                audio_revision: source.audio_revision,
                output_identity: source.output_identity,
            },
            input,
            worker,
            preparing_native_recovery: false,
        });
        Ok(Step::Progress(DeviceAutomationTakeProgress::Started))
    }

    pub(super) fn receive(
        &mut self,
        session: &Session,
        document_base: Option<&Path>,
        current: AudioSourceContext,
        scope: DeviceAutomationTakeScope,
        action: &DeviceAutomationTakeAction,
    ) -> Result<Step, String> {
        use DeviceAutomationTakeProgress as Progress;
        match action {
            DeviceAutomationTakeAction::CommitDeferred => {
                return self.commit_deferred(session, current, scope);
            }
            DeviceAutomationTakeAction::PrepareNativeRecovery => {
                return self.prepare_native_recovery(scope);
            }
            DeviceAutomationTakeAction::CopyNativeRecovery {
                destination,
                max_events,
                continuation,
            } => {
                return self.start_native_recovery_copy(
                    scope,
                    destination,
                    *max_events,
                    continuation,
                );
            }
            DeviceAutomationTakeAction::KeepNativeRecoveryCopy {
                path,
                receipt,
                max_events,
            } => {
                return self.keep_native_recovery_copy(scope, path, *receipt, *max_events);
            }
            _ => {}
        }
        if matches!(
            action,
            DeviceAutomationTakeAction::CopyFailed { .. }
                | DeviceAutomationTakeAction::PollFailedCopy
        ) {
            let failed = self
                .failed
                .as_ref()
                .ok_or("no failed device automation custody is available")?;
            if failed.scope != scope || !failed.source.matches(scope) {
                return Err("device automation recovery belongs to another take".into());
            }
            return match action {
                DeviceAutomationTakeAction::CopyFailed {
                    destination,
                    max_events,
                } => {
                    if *max_events > hex_project::MAX_DEVICE_AUTOMATION_POINTS as u64 {
                        return Err("device automation recovery exceeds the event budget".into());
                    }
                    let destination = super::recovery::absolute_document_path(destination)?;
                    self.failed_copy.start(
                        &failed.outcome,
                        destination.clone(),
                        DraftReadLimits {
                            max_source_bytes: hex_storage::MAX_PROJECT_DOCUMENT_BYTES as u64,
                        },
                        *max_events,
                    )?;
                    self.copy_destination = Some(PendingCopy::Checkpoint(destination));
                    Ok(Step::Progress(Progress::Pending))
                }
                DeviceAutomationTakeAction::PollFailedCopy => {
                    if self.copy_destination.is_none() {
                        return Err("no device automation recovery copy is pending".into());
                    }
                    let Some(completion) = self.failed_copy.poll() else {
                        return Ok(Step::Progress(Progress::Pending));
                    };
                    let pending = self
                        .copy_destination
                        .take()
                        .ok_or("automation recovery destination is unavailable")?;
                    if !Arc::ptr_eq(&completion.outcome, &failed.outcome) {
                        return Err("automation recovery custody changed during copy".into());
                    }
                    completion.result?;
                    match (pending, completion.receipt) {
                        (PendingCopy::Checkpoint(destination), None) => {
                            Ok(Step::Progress(Progress::Retained(destination)))
                        }
                        (PendingCopy::Native(path), Some(receipt)) => {
                            self.verified_native_copy = Some((path.clone(), receipt));
                            Ok(Step::Progress(Progress::VerifiedCopy { path, receipt }))
                        }
                        (
                            PendingCopy::Plugin {
                                path: destination,
                                observations,
                            },
                            Some(receipt),
                        ) => {
                            self.verified_plugin_copy = Some(VerifiedPluginCopy {
                                path: destination.clone(),
                                receipt,
                                observations,
                            });
                            Ok(Step::Progress(Progress::VerifiedCopy {
                                path: destination,
                                receipt,
                            }))
                        }
                        _ => Err("automation recovery copy receipt is inconsistent".into()),
                    }
                }
                _ => Err("invalid automation recovery action".into()),
            };
        }
        let active = self
            .active
            .as_mut()
            .ok_or("device automation take is no longer active")?;
        // Each delivery names its own lane, independently of editor focus.
        // Mark only the first accepted batch after returning to a held lane.
        if let Some(index) = self.held.iter().position(|lane| lane.scope == scope) {
            std::mem::swap(active, &mut self.held[index]);
            active.resume_pending = true;
        }
        if active.scope != scope {
            return Err("device automation receipt belongs to another take".into());
        }
        if active.preparing_native_recovery {
            return Err("native recovery owns the original writer".into());
        }
        let translated;
        let action = if let DeviceAutomationTakeAction::PluginObservation(observation) = action {
            translated = active.plugin_action(observation)?;
            &translated
        } else {
            action
        };
        while active.input.poll().is_some() {}
        if matches!(
            action,
            DeviceAutomationTakeAction::Append(_) | DeviceAutomationTakeAction::AppendVst3(_)
        ) && active.resume_pending
            && active.curve.resumes.len() >= hex_project::MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE
        {
            return Err("automation latch resume limit reached".into());
        }
        let progress = match action {
            #[cfg(feature = "recording-fault-test-support")]
            DeviceAutomationTakeAction::InjectWriterFailure => {
                active.input.inject_next_append_failure()?;
                Progress::Appended
            }
            DeviceAutomationTakeAction::CommitDeferred
            | DeviceAutomationTakeAction::CopyFailed { .. }
            | DeviceAutomationTakeAction::CopyFailedPlugin { .. }
            | DeviceAutomationTakeAction::PollFailedCopy
            | DeviceAutomationTakeAction::InspectFailedPluginCopy
            | DeviceAutomationTakeAction::AdoptFailedPluginCopy { .. }
            | DeviceAutomationTakeAction::KeepFailedPluginCopy { .. }
            | DeviceAutomationTakeAction::PrepareNativeRecovery
            | DeviceAutomationTakeAction::CopyNativeRecovery { .. }
            | DeviceAutomationTakeAction::KeepNativeRecoveryCopy { .. } => {
                return Err("invalid active automation recovery action".into());
            }
            DeviceAutomationTakeAction::Begin
            | DeviceAutomationTakeAction::BeginLatch
            | DeviceAutomationTakeAction::BeginPluginLatch(_)
            | DeviceAutomationTakeAction::ChangePluginLatch(_)
            | DeviceAutomationTakeAction::ReleasePluginLatch => {
                return Err("device automation take is already active".into());
            }
            DeviceAutomationTakeAction::PluginObservation(_) => {
                return Err("nested plugin observation is unavailable".into());
            }
            DeviceAutomationTakeAction::Append(batch) => {
                if active
                    .input
                    .append_delivered(
                        scope
                            .target
                            .native()
                            .ok_or("native applications require a native take")?,
                        scope.stamp,
                        batch,
                    )?
                    .is_some()
                {
                    if active.resume_pending
                        && let Some((_, application)) = batch.first()
                    {
                        active.curve.resumes.insert(application.arrangement_frame);
                        active.resume_pending = false;
                    }
                    Progress::Appended
                } else {
                    Progress::Backpressured
                }
            }
            DeviceAutomationTakeAction::Finish(application) => {
                active.input.finish_delivered(
                    scope
                        .target
                        .native()
                        .ok_or("native restoration requires a native take")?,
                    scope.stamp,
                    *application,
                )?;
                Progress::Sealing
            }
            DeviceAutomationTakeAction::AppendVst3(batch) => {
                let DeviceCaptureTarget::Vst3(target) = scope.target else {
                    return Err("vst3 applications require a vst3 take".into());
                };
                if active
                    .input
                    .append_vst3_delivered(target, scope.stamp, batch)?
                    .is_some()
                {
                    if active.resume_pending
                        && let Some((_, application)) = batch.first()
                    {
                        active
                            .curve
                            .resumes
                            .insert(application.origin.content_frame);
                        active.resume_pending = false;
                    }
                    Progress::Appended
                } else {
                    Progress::Backpressured
                }
            }
            DeviceAutomationTakeAction::FinishVst3(application) => {
                let DeviceCaptureTarget::Vst3(target) = scope.target else {
                    return Err("vst3 restoration requires a vst3 take".into());
                };
                active
                    .input
                    .finish_vst3_delivered(target, scope.stamp, *application)?;
                Progress::Sealing
            }
            DeviceAutomationTakeAction::AppendVst3Group(batch) => {
                let DeviceCaptureTarget::Vst3Group(target) = scope.target else {
                    return Err("grouped vst3 applications require a grouped take".into());
                };
                if active
                    .input
                    .append_vst3_group_delivered(target, scope.stamp, batch)?
                    .is_some()
                {
                    Progress::Appended
                } else {
                    Progress::Backpressured
                }
            }
            DeviceAutomationTakeAction::FinishVst3Group(clock) => {
                let DeviceCaptureTarget::Vst3Group(target) = scope.target else {
                    return Err("grouped vst3 restoration requires a grouped take".into());
                };
                active.input.finish_vst3_group_delivered(
                    target,
                    scope.stamp,
                    DraftTerminal::Finished(*clock),
                )?;
                Progress::Sealing
            }
            DeviceAutomationTakeAction::Abort(reason) => {
                match scope.target {
                    DeviceCaptureTarget::Native(target) => {
                        active.input.abort_delivered(target, scope.stamp, *reason)?
                    }
                    DeviceCaptureTarget::Vst3(target) => {
                        active
                            .input
                            .abort_vst3_delivered(target, scope.stamp, *reason)?
                    }
                    DeviceCaptureTarget::Vst3Group(target) => {
                        active.input.finish_vst3_group_delivered(
                            target,
                            scope.stamp,
                            DraftTerminal::Aborted(*reason),
                        )?
                    }
                }
                Progress::Sealing
            }
            DeviceAutomationTakeAction::Interrupt => {
                active.worker.request_interruption_on_control()?;
                Progress::Sealing
            }
            DeviceAutomationTakeAction::Poll | DeviceAutomationTakeAction::PollDeferred => {
                if active.input.progress().failed {
                    // A failed append has no natural terminal until its
                    // owner closes the input. Preserve its original batches.
                    let _ = active.worker.request_interruption_on_control();
                }
                let Some(outcome) = active.input.try_take_outcome() else {
                    return Ok(Step::Progress(Progress::Pending));
                };
                let source = active.source;
                let bound_context = active.binding.context;
                let curve = std::mem::take(&mut active.curve);
                self.active = self.held.pop();
                return self.resolve(
                    session,
                    document_base,
                    current,
                    SealedGesture {
                        scope,
                        source,
                        bound_context,
                        curve,
                        defer: matches!(action, DeviceAutomationTakeAction::PollDeferred)
                            || self.active.is_some(),
                    },
                    outcome,
                );
            }
        };
        Ok(Step::Progress(progress))
    }

    fn commit_deferred(
        &mut self,
        session: &Session,
        current: AudioSourceContext,
        scope: DeviceAutomationTakeScope,
    ) -> Result<Step, String> {
        if self.active.is_some() {
            return Err("finish the active device automation take first".into());
        }
        let Some(front) = self.deferred.front() else {
            return Ok(Step::Progress(DeviceAutomationTakeProgress::Unchanged));
        };
        if front.scope != scope {
            return Err("deferred device automation take belongs to another gesture".into());
        }
        let Some(deferred) = self.deferred.pop_front() else {
            return Ok(Step::Progress(DeviceAutomationTakeProgress::Unchanged));
        };
        let target_valid = current.project_generation == deferred.scope.stamp.project_generation
            && current.editor_revision >= deferred.scope.stamp.editor_revision
            && match deferred.scope.target {
                DeviceCaptureTarget::Native(target) => hex_engine::native_parameter_input_target(
                    session.project(),
                    target.device(),
                    target.target(),
                )
                .is_ok_and(|current| current.device_type() == target.device_type()),
                DeviceCaptureTarget::Vst3(target) => {
                    hex_storage::automation_draft::DraftTarget::Device {
                        device: target.device,
                        target: hex_project::DeviceAutomationTarget::Vst3 {
                            parameter: target.parameter,
                        },
                    }
                    .vst3_class_in_source(session.project())
                    .is_ok_and(|class| class == Some(target.class))
                }
                DeviceCaptureTarget::Vst3Group(target) => {
                    hex_storage::automation_draft::DraftTarget::Vst3Group(target.draft)
                        .vst3_class_in_source(session.project())
                        .is_ok()
                }
            };
        if !target_valid {
            return Ok(Step::Progress(DeviceAutomationTakeProgress::Retained(
                deferred.path,
            )));
        }
        deferred.commit(session)
    }

    /// Called only for a submitted saved Loop switch with the same bounds.
    /// The callback owns actual application. A stale begin, interruption or
    /// failed handoff must still reach the original writer under its old key.
    pub(super) fn follow_loop_switch(
        &mut self,
        before: ResidentGraphSubmission,
        after: ResidentGraphSubmission,
    ) {
        if before.output_identity != after.output_identity
            || before.audio_revision >= after.audio_revision
            || before.context.project_generation != after.context.project_generation
            || before.context.editor_revision.checked_add(1) != Some(after.context.editor_revision)
        {
            return;
        }
        for active in self.active.iter_mut().chain(&mut self.held) {
            if active.binding == before
                && (active.scope.target.native().is_some() || active.plugin.is_some())
                && active.source.section_loop.is_none()
                && !active.preparing_native_recovery
            {
                active.binding = after;
            }
        }
    }

    pub(super) fn interrupt_if_source_changed(
        &mut self,
        current: AudioSourceContext,
    ) -> Vec<DeviceAutomationTakeCompletion> {
        for active in self
            .active
            .iter()
            .chain(&self.held)
            .filter(|active| active.binding.context != current)
        {
            let _ = active.worker.request_interruption_on_control();
        }
        if self.failed.as_ref().is_some_and(|failed| {
            failed.scope.stamp.project_generation != current.project_generation
        }) {
            self.failed = None;
            self.verified_plugin_copy = None;
            self.verified_native_copy = None;
        }
        let mut retained = Vec::new();
        let mut kept = std::collections::VecDeque::with_capacity(self.deferred.len());
        while let Some(entry) = self.deferred.pop_front() {
            if entry.scope.stamp.project_generation == current.project_generation {
                kept.push_back(entry);
            } else {
                retained.push(DeviceAutomationTakeCompletion {
                    request_id: 0,
                    progress: DeviceAutomationTakeProgress::Retained(entry.path),
                });
            }
        }
        self.deferred = kept;
        retained
    }

    fn resolve(
        &mut self,
        session: &Session,
        document_base: Option<&Path>,
        current: AudioSourceContext,
        SealedGesture {
            scope,
            source,
            bound_context,
            curve,
            defer,
        }: SealedGesture,
        outcome: DraftWorkerOutcome,
    ) -> Result<Step, String> {
        if let Some(reason) = outcome.failure.as_deref() {
            let path = outcome.path.clone();
            let reason = reason.to_owned();
            self.failed = Some(Failed {
                scope,
                source,
                outcome: Arc::new(outcome),
            });
            if scope.target.native().is_some() {
                return Ok(Step::Progress(
                    DeviceAutomationTakeProgress::NativeWriterRetained { path, reason },
                ));
            }
            return Err(retained_error(&path, &reason));
        }
        if !matches!(outcome.requested_terminal, DraftTerminal::Finished(_))
            || outcome.admitted_events == 0
            || current != bound_context
        {
            return Ok(Step::Progress(DeviceAutomationTakeProgress::Retained(
                outcome.path,
            )));
        }
        let edit = if let DeviceCaptureTarget::Vst3Group(target) = scope.target {
            let command = (|| {
                let mut take = CompletedGroupedDraft::open(
                    &outcome.path,
                    DraftReadLimits {
                        max_source_bytes: hex_storage::MAX_PROJECT_DOCUMENT_BYTES as u64,
                    },
                    hex_project::MAX_DEVICE_AUTOMATION_POINTS as u64,
                )
                .map_err(|error| error.to_string())?;
                if take.target() != target.draft {
                    return Err("sealed group does not match the original capture target".into());
                }
                prepare_group_take_adoption_on_control(
                    session,
                    document_base,
                    &mut take,
                    scope.stamp,
                )
            })()
            .map_err(|error| retained_error(&outcome.path, &error))?;
            TakeEdit::Splice(Box::new(command))
        } else {
            let mut take = CompletedAutomationTake::open_on_control(
                &outcome.path,
                DraftReadLimits {
                    max_source_bytes: hex_storage::MAX_PROJECT_DOCUMENT_BYTES as u64,
                },
            )
            .map_err(|error| retained_error(&outcome.path, &error.to_string()))?;
            super::automation_take::prepare_latched_take(
                session,
                document_base,
                &mut take,
                scope.stamp,
                &curve,
                bound_context != scope.context(),
            )
            .map_err(|error| retained_error(&outcome.path, &error))?
        };
        let pending = DeferredCommit {
            scope,
            edit,
            path: outcome.path,
        };
        if !defer {
            return pending.commit(session);
        }
        if self.deferred.len() >= MAX_DEFERRED_AUTOMATION_TAKES {
            return Ok(Step::Progress(DeviceAutomationTakeProgress::Retained(
                pending.path,
            )));
        }
        self.deferred.push_back(pending);
        Ok(Step::Progress(DeviceAutomationTakeProgress::Deferred))
    }
}

pub(super) fn retained_error(path: &Path, reason: &str) -> String {
    format!(
        "{reason} · automation draft retained at {}",
        hex_storage::text::verbatim(path.display())
    )
}

fn draft_path(directory: &Path) -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    match std::fs::symlink_metadata(directory) {
        Ok(metadata) if !metadata.is_dir() => {
            return Err("automation recovery directory must be a real directory".into());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        }
        Err(error) => return Err(error.to_string()),
    }
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    Ok(directory.join(format!(
        "device-{}-{time}-{serial}.hex-automation-draft",
        std::process::id()
    )))
}

#[cfg(test)]
pub(super) mod tests;

#[cfg(test)]
mod loop_switch_tests;
