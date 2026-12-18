//! Control-side connection from one keyed SDK gesture to the existing device
//! take Lane. The Lane retains disk custody; this owner retains one pending
//! original observation and one terminal request while disk completion is
//! pending. Failed input retains at most two later host knob observations,
//! or the separately bounded original editor prefix. No callback, UI clock
//! or second writer lives here.
use super::*;
use crate::device_gesture::{PluginGesturePreparation, PreparedGesture};
use native_automation_recording::{Lane, Step};
use std::time::{Duration, Instant};
mod editor;
mod preparation;

pub(super) use preparation::RecordingAfterTarget;

#[derive(Default)]
pub(super) struct State {
    active: Option<Active>,
    terminal: Option<(GestureRequest, bool)>,
    // A sealed interrupted source may retire before the actor's terminal is
    // dispatched. Retain its resource-free identity until that actor retires.
    retired: Option<crate::device_gesture::GestureKey>,
    // Keep any unadmitted original receipt after failure. New recording must
    // not reuse this custody; the Lane independently retains its writer input.
    failed: Option<Active>,
}
struct Active {
    continuous_base: Option<crate::device_gesture::PluginParameterValue>,
    key: crate::device_gesture::GestureKey,
    scope: DeviceAutomationTakeScope,
    source: DeviceAutomationSource,
    has_points: bool,
    path: PathBuf,
    source_lost: bool,
    pending: Option<DeviceAutomationTakeAction>,
    released: bool,
    ended: bool,
    failed_observations: [Option<PluginParameterObservation>; 2],
    // The original plug-in editor owns a deeper Main receipt queue than a
    // Hex knob. Allocate this tail only after its exact cancellation is owed.
    failed_editor: Option<Vec<PluginParameterObservation>>,
    editor_request: Option<u64>,
    editor_start_error: Option<String>,
    interrupted: bool,
    sealing: bool,
    restore_requested: bool,
    outcome: Option<Result<Step, String>>,
    deadline: Option<Instant>,
}

impl Active {
    fn has_failed_tail(&self) -> bool {
        self.failed_observations.iter().any(Option::is_some)
            || self
                .failed_editor
                .as_ref()
                .is_some_and(|tail| !tail.is_empty())
    }

    fn terminal_error(&self, error: SessionError) -> SessionError {
        if self.source_lost {
            SessionError::PluginSourceLost(error.to_string())
        } else if self.ended
            && !self.interrupted
            && !matches!(error, SessionError::PluginSourceLost(_))
        {
            SessionError::PluginRecordingReleased(error.to_string())
        } else {
            error
        }
    }
}

pub(super) struct Preparation<'a> {
    pub state: &'a mut State,
    pub lane: &'a mut Lane,
    pub document_base: Option<&'a Path>,
    pub recovery: Option<&'a Path>,
    pub may_defer: bool,
    pub deferred: bool,
}

pub(super) fn start_failed_copy(
    state: &State,
    lane: &mut Lane,
    scope: DeviceAutomationTakeScope,
    destination: &Path,
    max_events: u64,
    gesture_active: bool,
) -> Result<Step, String> {
    if gesture_active {
        return Err("vst3 recovery requires a quiescent gesture".into());
    }
    let source = lane.failed_source(scope)?;
    let observations = state.failed_observations(scope, source)?;
    lane.copy_failed_plugin(scope, destination, max_events, observations)
}

pub(super) fn generic_sealed_recovery_idle(state: &State, lane: &Lane) -> bool {
    !state.pending() && state.failed.is_none() && !lane.busy() && !lane.has_failed_custody()
}

/// Discover original custody without changing the writer, SDK receipts or files.
pub(super) fn failed_custody(
    state: &State,
    lane: &Lane,
    gesture_active: bool,
) -> Result<DeviceAutomationTakeProgress, String> {
    use DeviceAutomationTakeProgress as Progress;
    let Some((scope, path)) = lane.failed_plugin_identity() else {
        return Ok(
            if state.failed.is_some()
                || state
                    .active
                    .as_ref()
                    .is_some_and(|active| active.outcome.as_ref().is_some_and(Result::is_err))
            {
                Progress::FailedPluginPending
            } else {
                Progress::FailedPluginUnavailable
            },
        );
    };
    if gesture_active
        || state.active.is_some()
        || state.terminal.is_some()
        || state.failed.as_ref().is_some_and(|failed| !failed.ended)
    {
        return Ok(Progress::FailedPluginPending);
    }
    let source = lane.failed_source(scope)?;
    if state
        .failed
        .as_ref()
        .is_some_and(|failed| failed.path != path)
    {
        return Err("vst3 recovery draft identities disagree".into());
    }
    state.failed_observations(scope, source)?;
    Ok(Progress::FailedPluginCustody {
        scope: Box::new(scope),
        path: path.to_owned(),
    })
}

pub(super) fn inspect_failed_copy(
    state: &State,
    lane: &Lane,
    scope: DeviceAutomationTakeScope,
    gesture_active: bool,
) -> Result<Step, String> {
    if gesture_active {
        return Err("vst3 recovery requires a quiescent gesture".into());
    }
    let source = lane.failed_source(scope)?;
    let observations = state.failed_observations(scope, source)?;
    lane.inspect_failed_plugin_copy(scope, &observations)
}

/// Explicit keep-copy resolution changes no canonical project or history. The
/// completed, aborted or interrupted outcome remains exactly as captured; no
/// restoration clock is synthesized. Both durable files remain on disk.
pub(super) fn keep_failed_copy(
    state: &mut State,
    lane: &mut Lane,
    scope: DeviceAutomationTakeScope,
    selected: &Path,
    selected_receipt: automation_draft::RecoveryCopyReceipt,
    max_events: u64,
    gesture_active: bool,
) -> Result<Step, String> {
    if max_events > hex_project::MAX_DEVICE_AUTOMATION_POINTS as u64 {
        return Err("device automation recovery exceeds the event budget".into());
    }
    let DeviceAutomationTakeProgress::FailedPluginCustody { scope: found, .. } =
        failed_custody(state, lane, gesture_active)?
    else {
        return Err("no failed device automation custody is available for resolution".into());
    };
    if *found != scope {
        return Err("device automation recovery belongs to another take".into());
    }
    let Step::Progress(DeviceAutomationTakeProgress::VerifiedCopy { path, receipt }) =
        inspect_failed_copy(state, lane, scope, gesture_active)?
    else {
        return Err("verified VST3 recovery copy is unavailable".into());
    };
    if selected != path.as_path() || selected_receipt != receipt {
        return Err("verified vst3 recovery copy changed".into());
    }
    let outcome = Arc::clone(lane.failed_outcome(scope)?);
    receipt.with_verified_on_control(
        &path,
        hex_storage::automation_draft::DraftReadLimits {
            max_source_bytes: hex_storage::MAX_PROJECT_DOCUMENT_BYTES as u64,
        },
        max_events,
        || release_failed_copy(state, lane, scope, &path, receipt, &outcome),
    )?;
    Ok(Step::Progress(DeviceAutomationTakeProgress::CopyKept(path)))
}

pub(super) struct RecoveryAdoption {
    scope: DeviceAutomationTakeScope,
    pub(super) path: PathBuf,
    receipt: automation_draft::RecoveryCopyReceipt,
    outcome: Arc<automation_draft::DraftWorkerOutcome>,
}

pub(super) fn prepare_failed_adoption(
    state: &State,
    lane: &Lane,
    session: &Session,
    document_base: Option<&Path>,
    scope: DeviceAutomationTakeScope,
    live_source: Option<DeviceAutomationSource>,
    max_events: u64,
) -> Result<(Box<hex_project::Command>, RecoveryAdoption), String> {
    if Some(lane.failed_source(scope)?) != live_source {
        return Err("vst3 recovery live source changed".into());
    }
    let Step::Progress(DeviceAutomationTakeProgress::VerifiedCopy { path, receipt }) =
        inspect_failed_copy(state, lane, scope, false)?
    else {
        return Err("verified VST3 recovery copy is unavailable".into());
    };
    let command = native_automation_recording::prepare_verified_vst3_recovery_on_control(
        session,
        document_base,
        scope,
        &path,
        receipt,
        max_events,
    )?;
    let outcome = Arc::clone(lane.failed_outcome(scope)?);
    Ok((
        Box::new(command),
        RecoveryAdoption {
            scope,
            path,
            receipt,
            outcome,
        },
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecoveryPublication {
    Refused,
    Unchanged,
    Committed,
}

pub(super) fn classify_recovery_publication(
    error: bool,
    previous_revision: u64,
    current_revision: u64,
    callback_confirmed: bool,
) -> RecoveryPublication {
    if error {
        RecoveryPublication::Refused
    } else if previous_revision == current_revision {
        RecoveryPublication::Unchanged
    } else if callback_confirmed && previous_revision.checked_add(1) == Some(current_revision) {
        RecoveryPublication::Committed
    } else {
        RecoveryPublication::Refused
    }
}

/// Retain both owners unless the confirmed resident transaction changed history.
pub(super) fn finish_failed_adoption(
    state: &mut State,
    lane: &mut Lane,
    adoption: &RecoveryAdoption,
    publication: RecoveryPublication,
) -> Result<(), String> {
    match publication {
        RecoveryPublication::Refused | RecoveryPublication::Unchanged => Ok(()),
        RecoveryPublication::Committed => release_failed_adoption(state, lane, adoption),
    }
}

/// Called only after the resident transaction confirmed application and committed.
pub(super) fn release_failed_adoption(
    state: &mut State,
    lane: &mut Lane,
    adoption: &RecoveryAdoption,
) -> Result<(), String> {
    release_failed_copy(
        state,
        lane,
        adoption.scope,
        &adoption.path,
        adoption.receipt,
        &adoption.outcome,
    )
}

fn release_failed_copy(
    state: &mut State,
    lane: &mut Lane,
    scope: DeviceAutomationTakeScope,
    path: &Path,
    receipt: automation_draft::RecoveryCopyReceipt,
    outcome: &Arc<automation_draft::DraftWorkerOutcome>,
) -> Result<(), String> {
    let source = lane.failed_source(scope)?;
    if !Arc::ptr_eq(lane.failed_outcome(scope)?, outcome) {
        return Err("original VST3 recovery custody changed".into());
    }
    let observations = state.failed_observations(scope, source)?;
    lane.release_failed_plugin_copy(scope, path, receipt, &observations)?;
    state.failed = None;
    Ok(())
}

fn snapshot(operation: PluginGesturePreparation) -> GestureSnapshot {
    match operation {
        PluginGesturePreparation::Begin { snapshot, .. }
        | PluginGesturePreparation::Preview(snapshot)
        | PluginGesturePreparation::Commit(snapshot)
        | PluginGesturePreparation::Restore { snapshot, .. } => snapshot,
    }
}
impl State {
    pub(super) fn close_safe(&self) -> bool {
        self.active.is_none() && self.failed.is_none() && self.terminal.is_none()
    }
    /// Copy the bounded receipts only after the original gesture is quiescent.
    /// The owner retains every original; an empty result never clears custody.
    pub(super) fn failed_observations(
        &self,
        scope: DeviceAutomationTakeScope,
        source: DeviceAutomationSource,
    ) -> Result<Vec<PluginParameterObservation>, String> {
        if self.active.is_some() || self.terminal.is_some() {
            return Err("vst3 recovery requires a quiescent gesture".into());
        }
        let Some(failed) = self.failed.as_ref() else {
            return Ok(Vec::new());
        };
        if !failed.ended || failed.scope != scope || failed.source != source {
            return Err("vst3 recovery custody is incomplete or belongs to another source".into());
        }
        let mut observations = Vec::with_capacity(
            failed
                .failed_editor
                .as_ref()
                .map_or(3, |tail| tail.len() + 1),
        );
        if let Some(pending) = failed.pending.as_ref() {
            let DeviceAutomationTakeAction::PluginObservation(observation) = pending else {
                return Err("vst3 recovery has an unsupported pending action".into());
            };
            observations.push((**observation).clone());
        }
        if let Some(tail) = &failed.failed_editor {
            if failed.failed_observations.iter().any(Option::is_some) {
                return Err("vst3 recovery has two observation owners".into());
            }
            observations.extend(tail.iter().cloned());
            return Ok(observations);
        }
        let mut gap = false;
        for observation in &failed.failed_observations {
            match observation {
                Some(_) if gap => return Err("vst3 recovery observation custody has a gap".into()),
                Some(observation) => observations.push(observation.clone()),
                None => gap = true,
            }
        }
        Ok(observations)
    }

    /// Returns `(terminal, synthesized)` where `synthesized == true` when no user-submitted
    /// terminal gesture was already queued/deferred and the barrier synthesized `CommitPlugin`.
    pub(super) fn barrier_terminal(
        &self,
        snapshot: Option<GestureSnapshot>,
    ) -> Option<(GestureRequest, bool)> {
        let snapshot = snapshot
            .filter(|snapshot| self.owns(Some(*snapshot)) || self.retired == Some(snapshot.key))?;
        if let Some((deferred, synthesized)) = self.terminal.clone() {
            Some((deferred, synthesized))
        } else {
            Some((
                GestureRequest::CommitPlugin {
                    key: snapshot.key,
                    sequence: snapshot.sequence.max(1),
                    value: snapshot.plugin_value?,
                },
                true,
            ))
        }
    }
    pub(super) fn owns(&self, snapshot: Option<GestureSnapshot>) -> bool {
        self.active
            .as_ref()
            .zip(snapshot)
            .is_some_and(|(active, snapshot)| {
                active.editor_request.is_none() && active.key == snapshot.key
            })
    }
    pub(super) fn actor_began(&mut self) {
        self.retired = None;
    }
    pub(super) fn attempt(&mut self, request: &GestureRequest) {
        if self.retired == Some(request.key())
            && matches!(
                request.phase(),
                crate::device_gesture::GesturePhase::Commit
                    | crate::device_gesture::GesturePhase::Cancel
            )
        {
            self.retired = None;
        }
        if self.terminal.as_ref().is_some_and(|(pending, _)| {
            pending.key() == request.key()
                && pending.phase() == request.phase()
                && pending.sequence() == request.sequence()
        }) {
            self.terminal = None;
        }
    }
    pub(super) fn defer(&mut self, request: GestureRequest, synthesized: bool) {
        self.terminal = Some((request, synthesized));
        if let Some(active) = self.active.as_mut() {
            active
                .deadline
                .get_or_insert_with(|| Instant::now() + Duration::from_secs(3));
        }
    }
    pub(super) fn ready(&self) -> Option<(GestureRequest, bool)> {
        self.terminal
            .as_ref()
            .filter(|(request, _)| {
                self.active.as_ref().is_none_or(|active| {
                    active.key != request.key()
                        || match &active.outcome {
                            Some(Ok(_)) => true,
                            Some(Err(_)) => {
                                !active.restore_requested
                                    || active.ended
                                    || active
                                        .deadline
                                        .is_some_and(|deadline| Instant::now() >= deadline)
                            }
                            None => !active.sealing && active.pending.is_none(),
                        }
                })
            })
            .cloned()
    }
    pub(super) fn pending(&self) -> bool {
        self.active.is_some()
    }
}

#[cfg(test)]
mod tests;
