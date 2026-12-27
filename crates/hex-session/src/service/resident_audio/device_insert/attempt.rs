//! Staged graph-edit confirmation, attempt tracking, and receipt types.

use super::*;

pub(super) fn device_edit_preparation_deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

/// The user operation associated with an audio-confirmed graph edit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphEditOperation {
    InsertDevice,
    ReplaceDevice,
    RemoveDevice,
    MoveDevice,
    /// A single track reparent confirmed by its exact graph receipt.
    MoveTrack,
    /// One hosted power edit behind its exact graph receipt.
    PowerDevice,
    /// A sidechain routing edit confirmed by its exact graph receipt.
    RouteSidechain,
    RemoveTrack,
    RestoreTrack,
}

/// A one-shot decision for a staged graph edit. It grants no direct audio access.
#[derive(Clone, Debug)]
pub struct DeviceInsertConfirmation {
    pub(super) submission: ResidentGraphSubmission,
    pub(super) deadline: Instant,
    decision: Arc<std::sync::atomic::AtomicU8>,
    pub(super) operation: GraphEditOperation,
}

impl DeviceInsertConfirmation {
    pub(super) fn new(
        submission: ResidentGraphSubmission,
        deadline: Instant,
        operation: GraphEditOperation,
    ) -> Self {
        Self {
            submission,
            deadline,
            decision: Arc::default(),
            operation,
        }
    }

    pub fn submission(&self) -> ResidentGraphSubmission {
        self.submission
    }

    pub fn operation(&self) -> GraphEditOperation {
        self.operation
    }

    pub fn is_pending(&self) -> bool {
        self.progress().is_none()
    }

    pub fn proceed(&self) -> bool {
        Instant::now() < self.deadline && self.decide(1)
    }

    pub fn cancel(&self) -> bool {
        self.decide(2)
    }

    fn decide(&self, decision: u8) -> bool {
        self.decision
            .compare_exchange(0, decision, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub(super) fn progress(&self) -> Option<Progress> {
        match self.decision.load(Ordering::Acquire) {
            2 => Some(Progress::Terminal(DeviceInsertAudioState::Cancelled)),
            _ if Instant::now() >= self.deadline => {
                Some(Progress::Terminal(DeviceInsertAudioState::Expired))
            }
            1 => Some(Progress::Proceed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::service) enum Operation {
    Device(GraphEditOperation),
    HostedHistory(GraphEditOperation),
    ResidentMoveHistory,
    VerifiedGroupHistory,
    HostedClipboard,
    HostedClipRange,
    Tempo,
}

impl Operation {
    pub(in crate::service) fn edit_name(self) -> &'static str {
        match self {
            Self::HostedClipRange => "clip activation",
            Self::Tempo => "tempo edit",
            _ if self.device() == Some(GraphEditOperation::MoveTrack) => "track move",
            _ if self.device() == Some(GraphEditOperation::RouteSidechain) => "sidechain edit",
            _ => "device edit",
        }
    }

    pub(in crate::service) fn installed_status(self) -> &'static str {
        match self {
            Self::Device(GraphEditOperation::InsertDevice) | Self::HostedClipboard => {
                "device inserted"
            }
            Self::Device(GraphEditOperation::ReplaceDevice) => "device replaced",
            Self::Device(GraphEditOperation::RemoveDevice) => "device removed",
            Self::Device(GraphEditOperation::MoveDevice) => "device moved",
            Self::Device(GraphEditOperation::MoveTrack) => "track moved",
            Self::Device(GraphEditOperation::PowerDevice) => "device power changed",
            Self::Device(GraphEditOperation::RouteSidechain) => "sidechain updated",
            Self::Device(GraphEditOperation::RemoveTrack) => "track removed",
            Self::Device(GraphEditOperation::RestoreTrack) => "track restored",
            Self::HostedHistory(_) | Self::ResidentMoveHistory | Self::VerifiedGroupHistory => {
                "history committed"
            }
            Self::HostedClipRange => "clip activation applied",
            Self::Tempo => "tempo applied",
        }
    }

    pub(in crate::service) fn device(self) -> Option<GraphEditOperation> {
        match self {
            Self::Device(operation) | Self::HostedHistory(operation) => Some(operation),
            Self::ResidentMoveHistory => Some(GraphEditOperation::MoveDevice),
            Self::VerifiedGroupHistory => Some(GraphEditOperation::MoveTrack),
            Self::HostedClipboard => Some(GraphEditOperation::InsertDevice),
            Self::HostedClipRange | Self::Tempo => None,
        }
    }
}

pub(in crate::service) struct Pending {
    pub(super) edit: StagedChange,
    pub(super) prepared: Prepared,
    pub(super) confirmation: Option<DeviceInsertConfirmation>,
    pub(in crate::service) operation: Operation,
    // A cut publishes its captured selection only with the canonical removal.
    pub(in crate::service) cut_devices: Option<Arc<hex_project::DeviceClipboard>>,
    pub(in crate::service) cut_tracks: Option<Arc<hex_project::TrackClipboard>>,
    pub(in crate::service) document_intent: u64,
    pub(in crate::service) plugin: Option<plugin_effect::Pending>,
    pub(in crate::service) proposal_control: Option<Arc<PluginEffectControl>>,
    pub(in crate::service) publish_created: bool,
}

impl Pending {
    pub(in crate::service) fn initial_timings(
        &self,
    ) -> Option<(ResidentGraphSubmission, Duration, Duration)> {
        let Prepared::Resident(resident) = &self.prepared else {
            return None;
        };
        Some((
            self.submission()?,
            resident.prepare_time,
            resident.publish_time,
        ))
    }

    pub(in crate::service) fn history_direction(&self) -> Option<bool> {
        match &self.edit {
            StagedChange::History(edge) => Some(edge.is_redo()),
            StagedChange::Command(_) => None,
        }
    }
}

pub(super) enum StagedChange {
    Command(hex_project::StagedProjectEdit),
    History(hex_project::StagedProjectHistory),
}

pub(super) struct StagedResidentChange {
    pub(super) edit: StagedChange,
    pub(super) operation: Operation,
    pub(super) hosted_instrument_move: Option<hosted_instrument_move::Intent>,
    pub(super) reorder_track: Option<hex_project::TrackId>,
}

pub(super) enum ResidentEditFence {
    Stopped(ResidentFreshRuntimeFence),
    RunningHistory(ResidentGraphSubmission),
}

impl StagedChange {
    pub(super) fn project(&self) -> &Project {
        match self {
            Self::Command(edit) => edit.project(),
            Self::History(edge) => edge.project(),
        }
    }

    pub(super) fn project_arc(&self) -> Arc<Project> {
        match self {
            Self::Command(edit) => edit.project_arc(),
            Self::History(edge) => edge.project_arc(),
        }
    }
}

pub(super) struct Resident {
    pub(super) prepare_time: Duration,
    pub(super) publish_time: Duration,
    pub(super) snapshot: Snapshot,
    pub(super) receipt: Receipt,
    pub(super) predecessor: ResidentRuntimeLoop,
    pub(super) stopped_fence: Option<ResidentFreshRuntimeFence>,
    pub(super) live_return_power_off: bool,
}

pub(super) enum Prepared {
    Resident(Box<Resident>),
    Verified {
        attempt: VerifiedGraphEditAttempt,
        editor_revision: Arc<hex_engine::PreparedRevision>,
    },
}

/// An editor-owned immutable source shared with the native preparation worker
/// until it can bind the exact callback receipt. Never used in the callback.
#[derive(Clone)]
pub struct VerifiedGraphEditAttempt(pub(super) Arc<VerifiedAttempt>);

pub(super) struct VerifiedAttempt {
    source: Arc<CanonicalAudioSourceSnapshot>,
    predecessor: hex_engine::AudioSourceContext,
    retiring_gain: Option<DevicePreviewIdentity>,
    confirmation: Option<ResidentGraphSubmission>,
    tempo_cut: bool,
    pub(super) hosted_sources: HostedSources,
    proposal_control: Option<Arc<PluginEffectControl>>,
    prepare_until: Instant,
    state: std::sync::Mutex<VerifiedState>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum HostedSources {
    InstalledOnly,
    Clipboard,
    RunningHistory,
    PausedHistory,
}

pub(super) enum VerifiedState {
    Preparing,
    Submitted(Receipt),
    Failed(String),
    Cancelled,
}

impl VerifiedGraphEditAttempt {
    pub(super) fn new(
        source: Arc<CanonicalAudioSourceSnapshot>,
        predecessor: hex_engine::AudioSourceContext,
        retiring_gain: Option<DevicePreviewIdentity>,
        confirmation: Option<ResidentGraphSubmission>,
        tempo_cut: bool,
        hosted_sources: HostedSources,
        proposal_control: Option<Arc<PluginEffectControl>>,
    ) -> Self {
        Self(Arc::new(VerifiedAttempt {
            source,
            predecessor,
            retiring_gain,
            confirmation,
            tempo_cut,
            hosted_sources,
            proposal_control,
            prepare_until: device_edit_preparation_deadline(),
            state: std::sync::Mutex::new(VerifiedState::Preparing),
        }))
    }

    pub fn source(&self) -> &Arc<CanonicalAudioSourceSnapshot> {
        &self.0.source
    }
    pub fn predecessor(&self) -> hex_engine::AudioSourceContext {
        self.0.predecessor
    }
    /// The exact track gain preview invalidated by this staged removal.
    pub fn retiring_gain(&self) -> Option<DevicePreviewIdentity> {
        self.0.retiring_gain
    }
    pub fn confirmation(&self) -> Option<ResidentGraphSubmission> {
        self.0.confirmation
    }
    pub fn needs_tempo_cut(&self) -> bool {
        self.0.tempo_cut
    }

    /// Unsupported hosted history still requires its exact settled interval.
    /// A single Main restore, removal or same-slot replacement uses an
    /// ordinary fenced install.
    pub fn stages_hosted_history(&self) -> bool {
        self.0.hosted_sources == HostedSources::PausedHistory
    }

    /// This staged candidate may own fresh private bindings until its exact
    /// verified graph terminal. Other edits use installed or explicit proposal sources.
    pub fn prepares_hosted_sources(&self) -> bool {
        self.0.hosted_sources != HostedSources::InstalledOnly
    }

    /// Borrow the caller's exact proposal identity without granting native custody.
    pub fn proposal_control(&self) -> Option<&Arc<PluginEffectControl>> {
        self.0.proposal_control.as_ref()
    }

    /// Latest apply decision for a verified device edit. Audio retains this
    /// deadline with the receipt once control hands the candidate to it.
    pub fn preparation_deadline(&self) -> Instant {
        self.0.prepare_until
    }

    /// Bind the caller's cancellation to the very receipt being queued.
    pub fn bind_proposal_receipt(
        &self,
        receipt: impl FnOnce() -> Box<dyn DeviceInsertAudioReceipt>,
    ) {
        if let Some(control) = &self.0.proposal_control {
            control.bind_device_insert_receipt(receipt());
        }
    }

    pub fn same_attempt(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(super) fn state(&self) -> std::sync::MutexGuard<'_, VerifiedState> {
        self.0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn preparing(&self) -> bool {
        matches!(*self.state(), VerifiedState::Preparing)
    }

    pub fn submitted(&self, receipt: Box<dyn DeviceInsertAudioReceipt>) {
        let receipt = Receipt(receipt);
        let mut state = self.state();
        if matches!(*state, VerifiedState::Preparing) {
            let submission = receipt.0.submission();
            *state = if submission.context == self.0.source.context()
                && submission.output_identity != 0
                && submission.audio_revision != 0
                && self.0.confirmation.is_none_or(|prior| {
                    submission.output_identity == prior.output_identity
                        && submission.audio_revision > prior.audio_revision
                }) {
                VerifiedState::Submitted(receipt)
            } else {
                VerifiedState::Failed("verified graph edit receipt differs".into())
            };
        }
    }

    pub fn refused(&self, error: String) {
        let mut state = self.state();
        if matches!(*state, VerifiedState::Preparing) {
            *state = VerifiedState::Failed(error);
        }
    }

    pub fn submission(&self) -> Option<ResidentGraphSubmission> {
        match &*self.state() {
            VerifiedState::Submitted(receipt) => Some(receipt.0.submission()),
            _ => None,
        }
    }

    pub(super) fn poll(&self, cancel: bool) -> Option<Progress> {
        let mut state = self.state();
        match &*state {
            VerifiedState::Preparing if cancel => {
                *state = VerifiedState::Cancelled;
                Some(Progress::Terminal(DeviceInsertAudioState::Cancelled))
            }
            VerifiedState::Preparing if Instant::now() >= self.0.prepare_until => {
                *state = VerifiedState::Failed("verified graph edit preparation timed out".into());
                Some(Progress::PreparationFailed)
            }
            VerifiedState::Preparing => None,
            VerifiedState::Submitted(receipt) => receipt
                .poll(cancel || self.needs_tempo_cut() && Instant::now() >= self.0.prepare_until),
            VerifiedState::Failed(_) => Some(Progress::PreparationFailed),
            VerifiedState::Cancelled => Some(Progress::Terminal(DeviceInsertAudioState::Cancelled)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::service) enum Progress {
    Proceed,
    PreparationFailed,
    Terminal(DeviceInsertAudioState),
}

pub(super) struct Receipt(pub(super) Box<dyn DeviceInsertAudioReceipt>);

impl Receipt {
    pub(super) fn poll(&self, cancel: bool) -> Option<Progress> {
        if cancel {
            self.0.cancel();
        }
        match self.0.state() {
            DeviceInsertAudioState::Pending | DeviceInsertAudioState::Applying => None,
            terminal => Some(Progress::Terminal(terminal)),
        }
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[cfg(test)]
impl Pending {
    pub(in crate::service) fn test_pending_with_receipt(
        document_intent: u64,
        receipt: Box<dyn DeviceInsertAudioReceipt>,
    ) -> Self {
        let mut session = Session::new(48_000, 8, 1024).unwrap();
        let staged = session
            .editor
            .stage_edit(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "pending".into(),
                },
            ))
            .unwrap();
        let source = Arc::new(CanonicalAudioSourceSnapshot::capture(
            &Arc::new(staged.project().clone()),
            1,
            1,
            &session,
        ));
        let attempt = VerifiedGraphEditAttempt::new(
            source,
            hex_engine::AudioSourceContext {
                project_generation: 1,
                editor_revision: 0,
            },
            None,
            None,
            false,
            HostedSources::InstalledOnly,
            None,
        );
        attempt.submitted(receipt);
        let editor_revision = Arc::new(
            hex_engine::PreparedRevision::prepare(
                staged.project(),
                &std::collections::BTreeMap::new(),
                session.sine_table(),
                None,
            )
            .unwrap(),
        );
        Self {
            edit: StagedChange::Command(staged),
            prepared: Prepared::Verified {
                attempt,
                editor_revision,
            },
            confirmation: None,
            operation: Operation::Device(GraphEditOperation::InsertDevice),
            cut_devices: None,
            cut_tracks: None,
            document_intent,
            plugin: None,
            proposal_control: None,
            publish_created: false,
        }
    }
}
