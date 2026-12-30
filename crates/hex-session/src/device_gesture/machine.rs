//! Worker-side device gesture state machine (`GestureMachine`).
use super::*;

mod begin;
mod rebase;
mod scalar_pair;
mod snapshot;
mod validation;

use scalar_pair::{PairChange, PairCommit, ScalarCommit};
use snapshot::SnapshotUpdate;

pub(crate) struct GestureOutcome {
    pub ack: GestureAck,
    pub playback: Option<Arc<PreparedRevision>>,
    pub preview_project: Option<Arc<Project>>,
    pub canonical_changed: bool,
}

/// The existing machine validates ordering/targets; the worker prepares and publishes before
/// this operation may advance its active snapshot or canonical history.
#[derive(Clone)]
pub(crate) enum GesturePreparation {
    Plugin(PluginGesturePreparation),
    Preview(GestureSnapshot),
    /// Repeated paired preview with unchanged values against an already accepted
    /// preview. Owners skip rebuilding/republishing only when the canonical
    /// revision and audio owner still hold that exact preview.
    UnchangedPairPreview(GestureSnapshot),
    Commit(GestureSnapshot),
    CommitRecordedEq(Box<hex_project::Command>),
    Restore(Option<GestureKey>),
}
pub(crate) type PreparedGesture =
    Result<Option<(Arc<Project>, Arc<PreparedRevision>)>, SessionError>;

pub(super) struct AcceptedPairPreview {
    previous: Option<std::sync::Weak<PreparedRevision>>,
    audio_mode: crate::DocumentAudioMode,
    semantic_source_epoch: u64,
}

impl AcceptedPairPreview {
    fn capture(session: &Session, previous: Option<&Arc<PreparedRevision>>) -> Self {
        Self {
            previous: previous.map(Arc::downgrade),
            audio_mode: session.audio_mode(),
            semantic_source_epoch: session.semantic_source_epoch,
        }
    }

    fn matches(&self, session: &Session, previous: Option<&Arc<PreparedRevision>>) -> bool {
        if self.audio_mode != session.audio_mode()
            || self.semantic_source_epoch != session.semantic_source_epoch
        {
            return false;
        }
        matches!(
            (&self.previous, previous),
            (Some(saved), Some(current))
                if saved.upgrade().is_some_and(|prev| Arc::ptr_eq(&prev, current))
        )
    }
}

pub(super) struct Active {
    pub(super) snapshot: GestureSnapshot,
    pub(super) kind: ActiveKind,
    pub(super) creation_origin: Option<hex_lattice_contract::NativeDeviceState>,
    pub(super) origin_parameters: Option<DeviceParameterSnapshot>,
    pub(super) state_origin: Option<hex_lattice_contract::NativeDeviceState>,
    pub(super) plugin_initial: Option<PluginParameterValue>,
    pub(super) accepted_pair_preview: Option<AcceptedPairPreview>,
}

#[derive(Clone, Copy)]
pub(super) enum ActiveKind {
    PadFilter,
    Plugin {
        recording: bool,
    },
    TrackGain,
    TrackGains,
    TrackBalance,
    ReturnGain,
    MainGain,
    Device {
        class: NativeDeviceClass,
        type_id: DeviceTypeId,
    },
    ReturnSend,
}

#[derive(Default)]
pub(crate) struct GestureMachine {
    pub(super) active: Option<Active>,
    pub(super) last_key: Option<GestureKey>,
}

impl GestureRequest {
    fn manual_edit(&self) -> bool {
        match *self {
            Self::Change { .. } | Self::ChangePair { .. } | Self::ChangeSnapshot { .. } => true,
            Self::Commit { manual_edit, .. } | Self::CommitPair { manual_edit, .. } => manual_edit,
            Self::CommitSnapshot {
                touched_parameters, ..
            } => !touched_parameters.is_empty(),
            _ => false,
        }
    }
    pub fn key(&self) -> GestureKey {
        match *self {
            Self::Begin { key, .. }
            | Self::BeginTrackGains { key, .. }
            | Self::BeginPlugin { key, .. }
            | Self::ChangePlugin { key, .. }
            | Self::CommitPlugin { key, .. }
            | Self::Change { key, .. }
            | Self::ChangePair { key, .. }
            | Self::Commit { key, .. }
            | Self::CommitPair { key, .. }
            | Self::BeginSnapshot { key, .. }
            | Self::ChangeSnapshot { key, .. }
            | Self::CommitSnapshot { key, .. }
            | Self::BeginEqCreation { key, .. }
            | Self::ChangeEqCreation { key, .. }
            | Self::CommitRecordedEqCreation { key, .. }
            | Self::CommitEqCreation { key, .. }
            | Self::Cancel { key } => key,
        }
    }
    pub fn phase(&self) -> GesturePhase {
        match self {
            Self::Begin { .. }
            | Self::BeginTrackGains { .. }
            | Self::BeginSnapshot { .. }
            | Self::BeginEqCreation { .. }
            | Self::BeginPlugin { .. } => GesturePhase::Begin,
            Self::Change { .. } => GesturePhase::Change,
            Self::ChangePlugin { .. } => GesturePhase::Change,
            Self::CommitPlugin { .. } => GesturePhase::Commit,
            Self::ChangePair { .. }
            | Self::ChangeSnapshot { .. }
            | Self::ChangeEqCreation { .. } => GesturePhase::Change,
            Self::Commit { .. } => GesturePhase::Commit,
            Self::CommitPair { .. }
            | Self::CommitSnapshot { .. }
            | Self::CommitRecordedEqCreation { .. }
            | Self::CommitEqCreation { .. } => GesturePhase::Commit,
            Self::Cancel { .. } => GesturePhase::Cancel,
        }
    }
    pub fn sequence(&self) -> u64 {
        match *self {
            Self::Change { sequence, .. }
            | Self::ChangePlugin { sequence, .. }
            | Self::CommitPlugin { sequence, .. }
            | Self::ChangePair { sequence, .. }
            | Self::Commit { sequence, .. }
            | Self::CommitPair { sequence, .. }
            | Self::ChangeSnapshot { sequence, .. }
            | Self::CommitSnapshot { sequence, .. }
            | Self::ChangeEqCreation { sequence, .. }
            | Self::CommitRecordedEqCreation { sequence, .. }
            | Self::CommitEqCreation { sequence, .. } => sequence,
            _ => 0,
        }
    }
}

impl GestureMachine {
    pub fn snapshot(&self) -> Option<GestureSnapshot> {
        self.active.as_ref().map(|active| active.snapshot)
    }

    pub fn reset(&mut self) {
        self.active = None;
        self.last_key = None;
    }

    /// Retire a refused native terminal when the resident worker has no
    /// matching published overlay. Plugin previews use their own custody.
    pub(crate) fn retire_unpublished_native_terminal(&mut self, ack: &mut GestureAck) {
        if ack.preview_retained
            && self.active.as_ref().is_some_and(|active| {
                active.snapshot.key == ack.key && !matches!(active.kind, ActiveKind::Plugin { .. })
            })
        {
            self.active = None;
            ack.preview_retained = false;
        }
    }

    /// An accepted restart relinquishes output-bound previews. An unrecorded
    /// plugin preview has lost its original source, so report that its edit was
    /// not saved. Recorded gestures retain their separate recovery custody.
    pub(crate) fn retire_native_on_restart(&mut self) -> Option<GestureAck> {
        let active = self.active.as_ref()?;
        if matches!(active.kind, ActiveKind::Plugin { recording: true }) {
            return None;
        }
        let plugin = matches!(active.kind, ActiveKind::Plugin { .. });
        let snapshot = active.snapshot;
        self.active = None;
        Some(GestureAck {
            key: snapshot.key,
            phase: GesturePhase::Cancel,
            sequence: 0,
            accepted: false,
            preview_retained: false,
            source_lost: plugin,
            reason: Some(if plugin {
                "vst3 parameter edit was not saved · audio restarted".into()
            } else {
                "device edit canceled · audio is restarting".into()
            }),
        })
    }

    pub fn handle(
        &mut self,
        session: &mut Session,
        request: GestureRequest,
        previous: Option<&Arc<PreparedRevision>>,
        generation: u64,
    ) -> GestureOutcome {
        let same_non_resident_owner = self
            .active
            .as_ref()
            .and_then(|active| active.accepted_pair_preview.as_ref())
            .is_some_and(|witness| witness.matches(session, previous));
        self.handle_using(
            session,
            request,
            previous,
            generation,
            false,
            |session, operation| {
                default_preparation(session, operation, previous, same_non_resident_owner)
            },
        )
    }
    pub(crate) fn handle_prepared(
        &mut self,
        session: &mut Session,
        request: GestureRequest,
        previous: Option<&Arc<PreparedRevision>>,
        generation: u64,
        prepare: impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> GestureOutcome {
        self.handle_using(session, request, previous, generation, true, prepare)
    }
    pub(crate) fn handle_verified(
        &mut self,
        session: &mut Session,
        request: GestureRequest,
        previous: Option<&Arc<PreparedRevision>>,
        generation: u64,
        prepare: impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> GestureOutcome {
        self.handle_using(session, request, previous, generation, false, prepare)
    }
    fn handle_using(
        &mut self,
        session: &mut Session,
        request: GestureRequest,
        previous: Option<&Arc<PreparedRevision>>,
        generation: u64,
        retain_terminal: bool,
        mut prepare: impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> GestureOutcome {
        let mut outcome = GestureOutcome {
            ack: GestureAck {
                preview_retained: false,
                source_lost: false,
                key: request.key(),
                phase: request.phase(),
                sequence: request.sequence(),
                accepted: false,
                reason: None,
            },
            playback: None,
            preview_project: None,
            canonical_changed: false,
        };
        let request_key = request.key();
        let request_phase = request.phase();
        let request_sequence = request.sequence();
        let result = self.apply(
            session,
            request,
            previous,
            generation,
            &mut outcome,
            &mut prepare,
        );
        match result {
            Ok(()) => outcome.ack.accepted = true,
            Err(error) => {
                let source_lost = matches!(error, SessionError::PluginSourceLost(_));
                // A recorded terminal may already have restored authored input
                // before durable take publication refuses. Its completed SDK
                // preview cannot be retained, and the source is still alive.
                let recording_released = matches!(error, SessionError::PluginRecordingReleased(_))
                    && matches!(request_phase, GesturePhase::Commit | GesturePhase::Cancel)
                    && self.active.as_ref().is_some_and(|active| {
                        matches!(active.kind, ActiveKind::Plugin { recording: true })
                    });
                if (source_lost || recording_released)
                    && self.snapshot().is_some_and(|active| {
                        active.key == request_key
                            && matches!(active.target, GestureTarget::PluginParameter { .. })
                    })
                {
                    self.active = None;
                    outcome.playback = None;
                    outcome.preview_project = None;
                    outcome.ack.source_lost = source_lost;
                }
                outcome.ack.reason = Some(hex_storage::text::lowercase_outside_verbatim(
                    &error.to_string(),
                ));
                // Native terminal refusal keeps the actual accepted overlay. The legacy
                // adapter retains its existing retirement behavior; stale keys own neither.
                if retain_terminal
                    && matches!(request_phase, GesturePhase::Commit | GesturePhase::Cancel)
                    && self
                        .snapshot()
                        .is_some_and(|active| active.key == request_key)
                {
                    outcome.ack.preview_retained = true;
                } else if request_phase == GesturePhase::Commit
                    && request_sequence != 0
                    && self.snapshot().is_some_and(|active| {
                        active.key == request_key && request_sequence >= active.sequence
                    })
                {
                    self.active = None;
                    outcome.playback = previous.cloned();
                }
            }
        }
        outcome
    }

    fn apply(
        &mut self,
        session: &mut Session,
        request: GestureRequest,
        previous: Option<&Arc<PreparedRevision>>,
        generation: u64,
        outcome: &mut GestureOutcome,
        prepare: &mut impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> Result<(), SessionError> {
        let key = request.key();
        if key.generation != generation || key.token == 0 {
            return Err(SessionError::Invalid(
                "device gesture belongs to an old project",
            ));
        }
        match request {
            GestureRequest::BeginPlugin { .. }
            | GestureRequest::ChangePlugin { .. }
            | GestureRequest::CommitPlugin { .. } => {
                self.apply_plugin(session, request, generation, outcome, prepare)
            }
            GestureRequest::BeginEqCreation { .. }
            | GestureRequest::ChangeEqCreation { .. }
            | GestureRequest::CommitRecordedEqCreation { .. }
            | GestureRequest::CommitEqCreation { .. } => {
                self.apply_eq_creation(session, request, outcome, prepare)
            }
            GestureRequest::BeginTrackGains { group, .. } => {
                self.apply_begin_track_gains(session, key, generation, *group)
            }
            GestureRequest::BeginSnapshot {
                device, snapshot, ..
            } => self.apply_begin_snapshot(session, key, generation, device, snapshot),
            GestureRequest::ChangeSnapshot {
                sequence,
                snapshot,
                touched_parameters,
                ..
            } => self.apply_snapshot_update(
                session,
                SnapshotUpdate {
                    key,
                    sequence,
                    snapshot,
                    requested_touched: touched_parameters,
                    terminal: false,
                },
                outcome,
                prepare,
            ),
            GestureRequest::CommitSnapshot {
                sequence,
                snapshot,
                touched_parameters,
                ..
            } => self.apply_snapshot_update(
                session,
                SnapshotUpdate {
                    key,
                    sequence,
                    snapshot,
                    requested_touched: touched_parameters,
                    terminal: true,
                },
                outcome,
                prepare,
            ),
            GestureRequest::Begin { target, .. } => {
                self.apply_begin_target(session, key, generation, target)
            }
            GestureRequest::Change {
                sequence, value, ..
            } => self.apply_scalar_change(session, key, sequence, value, outcome, prepare),
            GestureRequest::ChangePair {
                sequence, value, ..
            } => self.apply_pair_change(
                session,
                PairChange {
                    key,
                    sequence,
                    value,
                },
                previous,
                outcome,
                prepare,
            ),
            GestureRequest::Commit {
                sequence, value, ..
            } => self.apply_scalar_commit(
                session,
                ScalarCommit {
                    key,
                    sequence,
                    value,
                    manual_edit: request.manual_edit(),
                },
                outcome,
                prepare,
            ),
            GestureRequest::CommitPair {
                sequence, value, ..
            } => self.apply_pair_commit(
                session,
                PairCommit {
                    key,
                    sequence,
                    value,
                    manual_edit: request.manual_edit(),
                },
                outcome,
                prepare,
            ),
            GestureRequest::Cancel { .. } => self.apply_cancel(session, key, outcome, prepare),
        }
    }

    pub(crate) fn finish_prepared(
        &mut self,
        session: &mut Session,
        previous: Option<&Arc<PreparedRevision>>,
        generation: u64,
        prepare: impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> Option<GestureOutcome> {
        let active = self.snapshot()?;
        let request = terminal_request(active);
        Some(self.handle_prepared(session, request, previous, generation, prepare))
    }

    pub(crate) fn finish_verified(
        &mut self,
        session: &mut Session,
        previous: Option<&Arc<PreparedRevision>>,
        generation: u64,
        prepare: impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> Option<GestureOutcome> {
        let active = self.snapshot()?;
        let request = terminal_request(active);
        Some(self.handle_verified(session, request, previous, generation, prepare))
    }

    pub fn finish(
        &mut self,
        session: &mut Session,
        previous: Option<&Arc<PreparedRevision>>,
        generation: u64,
    ) -> Option<GestureOutcome> {
        let active = self.snapshot()?;
        let request = terminal_request(active);
        Some(self.handle(session, request, previous, generation))
    }
}
