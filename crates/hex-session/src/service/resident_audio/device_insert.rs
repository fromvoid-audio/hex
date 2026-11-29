//! Keep a validated graph edit private until the callback installs its exact graph.
use super::*;
mod detached_history;
mod group_history;
mod hosted_batch_history;
mod hosted_effect_history;
mod hosted_effect_reorder;
mod hosted_instrument_move;
mod hosted_replacement_history;
mod main_history;
mod stopped_power;

mod move_history;

fn device_edit_preparation_deadline() -> Instant {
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
    RemoveTrack,
}

/// A one-shot decision for a staged graph edit. It grants no direct audio access.
#[derive(Clone, Debug)]
pub struct DeviceInsertConfirmation {
    submission: ResidentGraphSubmission,
    deadline: Instant,
    decision: Arc<std::sync::atomic::AtomicU8>,
    operation: GraphEditOperation,
}

impl DeviceInsertConfirmation {
    fn new(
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

    fn progress(&self) -> Option<Progress> {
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
            Self::Device(GraphEditOperation::RemoveTrack) => "track removed",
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
    edit: StagedChange,
    prepared: Prepared,
    confirmation: Option<DeviceInsertConfirmation>,
    pub(in crate::service) operation: Operation,
    // A cut publishes its captured selection only with the canonical removal.
    pub(in crate::service) cut_devices: Option<Arc<hex_project::DeviceClipboard>>,
    pub(in crate::service) cut_tracks: Option<Arc<hex_project::TrackClipboard>>,
    pub(in crate::service) document_intent: u64,
    pub(in crate::service) plugin: Option<plugin_effect::Pending>,
    pub(in crate::service) proposal_control: Option<Arc<PluginEffectControl>>,
    pub(in crate::service) publish_created: bool,
}

enum StagedChange {
    Command(hex_project::StagedProjectEdit),
    History(hex_project::StagedProjectHistory),
}

struct StagedResidentChange {
    edit: StagedChange,
    operation: Operation,
    hosted_instrument_move: Option<hosted_instrument_move::Intent>,
    reorder_track: Option<hex_project::TrackId>,
}

enum ResidentEditFence {
    Stopped(ResidentFreshRuntimeFence),
    RunningHistory(ResidentGraphSubmission),
}

impl StagedChange {
    fn project(&self) -> &Project {
        match self {
            Self::Command(edit) => edit.project(),
            Self::History(edge) => edge.project(),
        }
    }
}

struct Resident {
    snapshot: Snapshot,
    receipt: Receipt,
    predecessor: ResidentRuntimeLoop,
    stopped_fence: Option<ResidentFreshRuntimeFence>,
    live_return_power_off: bool,
}

enum Prepared {
    Resident(Box<Resident>),
    Verified {
        attempt: VerifiedGraphEditAttempt,
        editor_revision: Arc<hex_engine::PreparedRevision>,
    },
}

/// An editor-owned immutable source shared with the native preparation worker
/// until it can bind the exact callback receipt. Never used in the callback.
#[derive(Clone)]
pub struct VerifiedGraphEditAttempt(Arc<VerifiedAttempt>);

struct VerifiedAttempt {
    source: Arc<CanonicalAudioSourceSnapshot>,
    predecessor: hex_engine::AudioSourceContext,
    retiring_gain: Option<DevicePreviewIdentity>,
    confirmation: Option<ResidentGraphSubmission>,
    tempo_cut: bool,
    hosted_sources: HostedSources,
    proposal_control: Option<Arc<PluginEffectControl>>,
    prepare_until: Instant,
    state: std::sync::Mutex<VerifiedState>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum HostedSources {
    InstalledOnly,
    Clipboard,
    RunningHistory,
    PausedHistory,
}

enum VerifiedState {
    Preparing,
    Submitted(Receipt),
    Failed(String),
    Cancelled,
}

impl VerifiedGraphEditAttempt {
    fn new(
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

    fn state(&self) -> std::sync::MutexGuard<'_, VerifiedState> {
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

    fn poll(&self, cancel: bool) -> Option<Progress> {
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

struct Receipt(Box<dyn DeviceInsertAudioReceipt>);

impl Receipt {
    fn poll(&self, cancel: bool) -> Option<Progress> {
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

impl Pending {
    fn insertion_control(&self) -> Option<&PluginEffectControl> {
        self.proposal_control.as_deref().or_else(|| {
            self.plugin
                .as_ref()
                .map(|plugin| plugin.insertion.control.as_ref())
        })
    }

    pub(in crate::service) fn submission(&self) -> Option<ResidentGraphSubmission> {
        match &self.prepared {
            Prepared::Resident(resident) => Some(resident.receipt.0.submission()),
            Prepared::Verified { attempt, .. } => attempt.submission(),
        }
    }

    pub(in crate::service) fn verified_attempt(&self) -> Option<&VerifiedGraphEditAttempt> {
        match &self.prepared {
            Prepared::Verified { attempt, .. } => Some(attempt),
            Prepared::Resident(_) => None,
        }
    }

    pub(in crate::service) fn preparation_error(&self) -> Option<String> {
        let attempt = self.verified_attempt()?;
        match &*attempt.state() {
            VerifiedState::Failed(error) => Some(error.clone()),
            _ => None,
        }
    }

    pub(in crate::service) fn awaiting_confirmation(&self) -> bool {
        self.confirmation.is_some()
    }

    pub(in crate::service) fn is_live_return_power_off(&self) -> bool {
        matches!(&self.prepared, Prepared::Resident(resident) if resident.live_return_power_off)
    }

    pub(in crate::service) fn cancel_confirmation(&self) {
        if let Some(offer) = self.confirmation.as_ref() {
            offer.cancel();
        }
    }

    pub(in crate::service) fn poll(&self, cancel: bool) -> Option<Progress> {
        let cancel = cancel
            || self
                .insertion_control()
                .is_some_and(PluginEffectControl::is_cancelled);
        if let Some(offer) = self.confirmation.as_ref() {
            if cancel {
                offer.cancel();
                return Some(Progress::Terminal(DeviceInsertAudioState::Cancelled));
            }
            return offer.progress();
        }
        // If the callback already claimed admission, its terminal owns the edit.
        match &self.prepared {
            Prepared::Resident(resident) => resident.receipt.poll(cancel),
            Prepared::Verified { attempt, .. } => attempt.poll(cancel),
        }
    }

    pub(in crate::service) fn offer(
        &mut self,
        sink: &mut dyn WorkerAudioSink,
    ) -> Option<DeviceInsertConfirmation> {
        let operation = self.operation.device()?;
        if self.confirmation.is_some() || self.is_live_return_power_off() {
            return None;
        }
        let submission = self.submission()?;
        let deadline = sink.offer_device_insert_consent(submission)?;
        if self
            .insertion_control()
            .is_some_and(|control| !control.release_refused_insert_receipt(submission))
        {
            return None;
        }
        let offer = DeviceInsertConfirmation::new(submission, deadline, operation);
        self.confirmation = Some(offer.clone());
        Some(offer)
    }

    pub(in crate::service) fn proceed(
        &mut self,
        session: &mut Session,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
    ) -> Result<(), SessionError> {
        let preparation_deadline = device_edit_preparation_deadline();
        let refused = self
            .submission()
            .ok_or(SessionError::Invalid("device insert was not submitted"))?;
        let resident = match &mut self.prepared {
            Prepared::Resident(resident) => resident,
            Prepared::Verified { attempt, .. } => {
                let retry = VerifiedGraphEditAttempt::new(
                    Arc::clone(attempt.source()),
                    attempt.predecessor(),
                    attempt.retiring_gain(),
                    Some(refused),
                    false,
                    attempt.0.hosted_sources,
                    attempt
                        .proposal_control()
                        .cloned()
                        .or_else(|| self.proposal_control.clone()),
                );
                sink.begin_verified_graph_edit(retry.clone())
                    .map_err(SessionError::NativeAudio)?;
                *attempt = retry;
                self.confirmation = None;
                return Ok(());
            }
        };
        let inputs = Inputs {
            device_insert_control: self.proposal_control.as_deref(),
            ..session.resident_seek_inputs(admission, current, None)?
        };
        let metadata = canonical_metadata(&resident.snapshot, refused.context);
        inputs.publish_tagged_with_policy(
            &mut resident.snapshot,
            self.edit.project(),
            sink,
            metadata,
            ResidentPublicationPolicy::DeviceInsert {
                predecessor: resident.predecessor,
                hosted: self.plugin.is_some(),
                stopped_fence: resident.stopped_fence,
                confirmation: Some(refused),
                preparation_deadline,
            },
        )?;
        resident.receipt = Receipt(insert_receipt(&resident.snapshot, sink)?);
        self.confirmation = None;
        Ok(())
    }

    pub(in crate::service) fn commit(
        self,
        session: &mut Session,
        previous: Option<&Snapshot>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>, Option<Snapshot>), SessionError> {
        let created = match self.edit {
            StagedChange::Command(edit) => session.editor.commit_staged_edit(edit)?,
            StagedChange::History(edge) => {
                session.editor.commit_staged_history(edge)?;
                Created::None
            }
        };
        match self.prepared {
            Prepared::Resident(resident) => {
                if let Some(previous) = previous {
                    resident
                        .snapshot
                        .inputs
                        .cancel_retired_from(&previous.inputs);
                }
                Ok((
                    created,
                    Arc::clone(&resident.snapshot.prepared),
                    Some(resident.snapshot),
                ))
            }
            Prepared::Verified {
                editor_revision, ..
            } => Ok((created, editor_revision, None)),
        }
    }
}

fn insert_receipt(
    snapshot: &Snapshot,
    sink: &mut dyn WorkerAudioSink,
) -> Result<Box<dyn DeviceInsertAudioReceipt>, SessionError> {
    snapshot
        .submission
        .and_then(|submission| sink.device_insert_receipt(submission))
        .filter(|receipt| Some(receipt.submission()) == snapshot.submission)
        .ok_or(SessionError::Invalid("audio edit receipt unavailable"))
}

fn hosted_membership_operation(before: &Project, after: &Project) -> Option<GraphEditOperation> {
    fn adds_hosted_effect(before: &Project, after: &Project) -> bool {
        let vst3 = hex_lattice_contract::DeviceTypeId::from_static("hex.vst3");
        after
            .tracks()
            .iter()
            .flat_map(|track| track.devices().iter().chain(track.instrument()))
            .chain(
                after
                    .return_tracks()
                    .iter()
                    .flat_map(|track| track.devices()),
            )
            .chain(after.main_devices())
            .any(|effect| {
                effect.state().type_id() == vst3
                    && before
                        .device(effect.id())
                        .is_none_or(|old| old.state().type_id() != vst3)
            })
    }
    if adds_hosted_effect(before, after) {
        Some(GraphEditOperation::InsertDevice)
    } else if adds_hosted_effect(after, before) {
        Some(GraphEditOperation::RemoveDevice)
    } else {
        None
    }
}

pub(in crate::service) fn is_tempo_edit(command: &Command) -> bool {
    matches!(
        command,
        Command::SetProjectTempo { .. } | Command::SetTempoPoint { .. }
    )
}

pub(in crate::service) fn graph_edit_operation(command: &Command) -> Option<GraphEditOperation> {
    catalog_graph_edit_operation(command, false)
}

/// An installed Resident graph can prepare fresh clipboard processors through
/// its native effect binding path. With no output, retain ordinary clipboard
/// preparation and publish the canonical source when an output opens.
pub(in crate::service) fn should_stage_resident_graph_edit(
    project: &Project,
    command: &Command,
    sink: &mut dyn WorkerAudioSink,
) -> bool {
    sink.confirms_device_inserts()
        && sink.resident_publication_readiness() != ResidentPublicationReadiness::NoOutput
        && (graph_edit_operation(command) == Some(GraphEditOperation::InsertDevice)
            || staged_resident_operation(project, command, false).is_some())
}

/// A range edit on a hosted instrument can remove or split a gate that is
/// still sounding. Commit the edit only after the callback installs its graph
/// so a refusal preserves the project and the original note owner.
fn staged_resident_operation(
    project: &Project,
    command: &Command,
    proposal: bool,
) -> Option<Operation> {
    if let Command::SetTimeRangeActive { range, .. } = command
        && range.tracks().iter().any(|id| {
            project
                .track(*id)
                .and_then(|track| track.instrument())
                .is_some_and(|device| {
                    device.state().type_id()
                        == hex_lattice_contract::DeviceTypeId::from_static("hex.vst3")
                })
        })
    {
        return Some(Operation::HostedClipRange);
    }
    resident_graph_edit_operation(command, proposal).map(Operation::Device)
}

pub(in crate::service) fn stages_main_power_off(
    project: &Project,
    command: &Command,
    sink: &mut dyn WorkerAudioSink,
) -> bool {
    sink.confirms_device_inserts()
        && sink.resident_publication_readiness() != ResidentPublicationReadiness::NoOutput
        && stopped_power::eligible(project, command)
        && project
            .main_devices()
            .first()
            .is_some_and(|device| !device.bypassed())
}

pub(in crate::service) fn running_main_power_on(
    project: &Project,
    command: &Command,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
) -> Option<ResidentPowerOn> {
    if !sink.confirms_device_inserts() || !stopped_power::eligible(project, command) {
        return None;
    }
    let [device] = project.main_devices() else {
        return None;
    };
    let [track] = project.tracks() else {
        return None;
    };
    if !device.bypassed()
        || track.is_group()
        || track.parent_group().is_some()
        || track.clips().len() != 1
        || !track.midi_clips().is_empty()
        || !track.devices().is_empty()
        || track.instrument().is_some()
        || !track.sends().is_empty()
        || !project.return_tracks().is_empty()
        || project.has_gain_automation()
    {
        return None;
    }
    let device = device.id().value();
    let source = sink.running_resident_main_power_on(context, device)?;
    (source.context == context).then_some(ResidentPowerOn {
        device,
        interval: ResidentPowerOnInterval::Running {
            owner: hex_engine::ProcessorChainOwner::Main,
            source,
        },
    })
}

pub(in crate::service) fn running_return_power_on(
    project: &Project,
    command: &Command,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
) -> Option<ResidentPowerOn> {
    if !sink.confirms_device_inserts() {
        return None;
    }
    let (owner, device) = stopped_power::running_return_power_on_target(project, command)?;
    let device = device.id().value();
    let source = sink.running_resident_return_power_on(context, owner, device)?;
    (source.context == context).then_some(ResidentPowerOn {
        device,
        interval: ResidentPowerOnInterval::Running { owner, source },
    })
}

pub(in crate::service) fn running_return_power_target(
    project: &Project,
    command: &Command,
    sink: &mut dyn WorkerAudioSink,
) -> Option<(hex_engine::ProcessorChainOwner, u64)> {
    if !sink.confirms_device_inserts() {
        return None;
    }
    let target = match command {
        Command::ToggleDeviceBypass { device }
        | Command::SetDeviceBypass {
            device,
            bypassed: true,
        } => *device,
        _ => return None,
    };
    let (owner, device) = super::super::audio_sink::sole_hosted_return(project)?;
    (device.id() == target && !device.bypassed() && sink.resident_playing())
        .then_some((owner, target.value()))
}

pub(in crate::service) struct StoppedHostedPower {
    fence: ResidentFreshRuntimeFence,
    power_on: Option<ResidentPowerOn>,
}

pub(in crate::service) fn stopped_hosted_power(
    project: &Project,
    command: &Command,
    context: hex_engine::AudioSourceContext,
    sink: &mut dyn WorkerAudioSink,
) -> Result<Option<StoppedHostedPower>, SessionError> {
    if !sink.confirms_device_inserts() {
        return Ok(None);
    }
    let (owner, device, fence) = if stopped_power::eligible(project, command) {
        let [device] = project.main_devices() else {
            return Ok(None);
        };
        (
            hex_engine::ProcessorChainOwner::Main,
            device,
            sink.stopped_resident_power_fence(context, device.id().value()),
        )
    } else {
        let Some((owner, device)) = stopped_power::return_power_on_target(project, command) else {
            return Ok(None);
        };
        (
            owner,
            device,
            sink.stopped_resident_return_power_on_fence(context, owner, device.id().value()),
        )
    };
    Ok(fence
        .map_err(SessionError::NativeAudio)?
        .map(|fence| StoppedHostedPower {
            fence,
            power_on: device.bypassed().then_some(ResidentPowerOn {
                device: device.id().value(),
                interval: ResidentPowerOnInterval::Stopped {
                    owner,
                    context,
                    fence,
                },
            }),
        }))
}

pub(in crate::service) fn resident_graph_edit_operation(
    command: &Command,
    controlled: bool,
) -> Option<GraphEditOperation> {
    match command {
        Command::RemoveReturnTrack(_) => Some(GraphEditOperation::RemoveTrack),
        Command::PasteDevices { .. } => Some(GraphEditOperation::InsertDevice),
        // Resident route edits share exact receipt custody; the catalog/Verified
        // dispatcher keeps its existing route publication path.
        Command::ReparentTracks { tracks, .. } if tracks.ids().len() == 1 => {
            Some(GraphEditOperation::MoveTrack)
        }
        _ => catalog_graph_edit_operation(command, controlled),
    }
}

fn catalog_graph_edit_operation(command: &Command, controlled: bool) -> Option<GraphEditOperation> {
    match command {
        Command::InitializeDevice(initialization) => {
            catalog_graph_edit_operation(initialization.command(), controlled)
        }
        // The picker keeps the instrument's identity but uses the same exact
        // install fence as an insertion. Ordinary state edits retain their
        // existing publication and parameter semantics.
        Command::ReplaceDeviceState { .. } if controlled => Some(GraphEditOperation::InsertDevice),
        Command::InsertDevice { .. }
        | Command::InsertInstrument { .. }
        | Command::LoadInstrument { .. }
        | Command::InsertMainDevice { .. }
        | Command::InsertReturnDevice { .. }
        | Command::InsertTrackWithDevice { .. }
        | Command::InsertDefaultTrackWithDevice { .. }
        | Command::InsertDefaultTrackWithDeviceAndGain { .. }
        | Command::InsertNestedDevice { .. } => Some(GraphEditOperation::InsertDevice),
        Command::RemoveDevice(_)
        | Command::RemoveDevices { .. }
        | Command::RemoveInstrument { .. } => Some(GraphEditOperation::RemoveDevice),
        Command::MoveDevice { .. }
        | Command::MoveMainDevice { .. }
        | Command::MoveReturnDevice { .. }
        | Command::MoveTrackDevice { .. }
        | Command::MoveTrackDevices { .. }
        | Command::ReorderDevices { .. } => Some(GraphEditOperation::MoveDevice),
        Command::RemoveTrack(_) | Command::RemoveTracks(_) => Some(GraphEditOperation::RemoveTrack),
        _ => None,
    }
}

pub(in crate::service) enum BrowserEdit {
    Pending(Box<Pending>),
    Applied(Created, Arc<PreparedRevision>),
    Unchanged,
}

/// Device drops that insert or move a device use the same install receipt as
/// explicit graph commands. Other browser actions and offline callers use
/// ordinary command preparation.
#[allow(clippy::too_many_arguments)] // Exact request, editor and audio owners.
pub(in crate::service) fn submit_browser_edit(
    session: &mut Session,
    command: Command,
    state: &ViewState,
    project_generation: u64,
    previous: Option<&PreparedRevision>,
    events: &mut WorkerEvents,
    resident: &mut Option<Snapshot>,
    admission: sampler_export::Admission<'_>,
    document_intent: u64,
    proposal_control: Option<&Arc<PluginEffectControl>>,
) -> Result<BrowserEdit, SessionError> {
    let context = hex_engine::AudioSourceContext {
        project_generation,
        editor_revision: state.revision,
    };
    if matches!(
        catalog_graph_edit_operation(&command, proposal_control.is_some()),
        Some(GraphEditOperation::InsertDevice | GraphEditOperation::MoveDevice)
    ) && let Some(sink) = events.resident_audio()
    {
        if session.uses_ordinary_worker_publication_for_command(&command) || resident.is_some() {
            if sink.resident_publication_enabled()
                && sink.confirms_device_inserts()
                && sink.resident_publication_readiness() != ResidentPublicationReadiness::NoOutput
            {
                return session
                    .stage_resident_device_insert(
                        command,
                        context,
                        sink,
                        admission,
                        resident.as_ref(),
                        None,
                        proposal_control.map(Arc::as_ref),
                        document_intent,
                    )
                    .map(BrowserEdit::from_pending);
            }
        } else if session.audio_mode() == DocumentAudioMode::VerifiedStreaming
            && sink.confirms_verified_device_inserts()
        {
            return session
                .stage_verified_graph_edit(
                    command,
                    state,
                    previous,
                    sink,
                    document_intent,
                    None,
                    proposal_control.cloned(),
                )
                .map(BrowserEdit::from_pending);
        }
    }
    // The synchronous fallback has no cancellable audio receipt. Its commit
    // and cancellation race at admission, before it changes the project.
    if proposal_control.is_some_and(|control| !control.begin_commit()) {
        return Err(SessionError::Invalid("device insertion was cancelled"));
    }
    let (created, prepared) = super::execute_command(
        session,
        command,
        previous,
        hex_engine::AudioSourceContext {
            editor_revision: context.editor_revision.saturating_add(1),
            ..context
        },
        events,
        resident,
        admission,
    )?;
    Ok(BrowserEdit::Applied(created, prepared))
}

/// Same as [`submit_browser_edit`], staging any verified default-unit original
/// audio files atomically with the canonical edit and audio publication.
#[allow(clippy::too_many_arguments)] // Mirrors submit_browser_edit plus the staged original batch.
pub(in crate::service) fn submit_browser_edit_with_originals(
    session: &mut Session,
    command: Command,
    originals: Vec<(hex_project::AssetId, hex_media::DecodedAudio)>,
    state: &ViewState,
    project_generation: u64,
    previous: Option<&PreparedRevision>,
    events: &mut WorkerEvents,
    resident: &mut Option<Snapshot>,
    admission: sampler_export::Admission<'_>,
    document_intent: u64,
    proposal_control: Option<&Arc<PluginEffectControl>>,
) -> Result<BrowserEdit, SessionError> {
    if originals.is_empty() {
        return submit_browser_edit(
            session,
            command,
            state,
            project_generation,
            previous,
            events,
            resident,
            admission,
            document_intent,
            proposal_control,
        );
    }
    if proposal_control.is_some_and(|control| !control.begin_commit()) {
        return Err(SessionError::Invalid("device insertion was cancelled"));
    }
    let (created, prepared) = super::execute_command_with_originals(
        session,
        command,
        originals,
        previous,
        hex_engine::AudioSourceContext {
            project_generation,
            editor_revision: state.revision.saturating_add(1),
        },
        events,
        resident,
        admission,
    )?;
    Ok(BrowserEdit::Applied(created, prepared))
}

impl BrowserEdit {
    fn from_pending(pending: Option<Pending>) -> Self {
        pending.map_or(Self::Unchanged, |pending| Self::Pending(Box::new(pending)))
    }
}

impl Session {
    /// Select a fixed-row Verified Group reparent that Audio can de-click.
    /// The active source, page windows, and final candidate stay audio-owned.
    pub(in crate::service) fn should_stage_verified_group_route(
        &self,
        command: &Command,
        previous: Option<&PreparedRevision>,
    ) -> bool {
        let Command::ReparentTracks {
            tracks,
            destination,
        } = command
        else {
            return false;
        };
        let [leaf] = tracks.ids() else {
            return false;
        };
        let project = self.project();
        let fixed_row = match destination.parent_group {
            Some(group) => {
                destination.before.is_none() && group_history::fixed_entry(project, *leaf, group)
            }
            None => group_history::fixed_exit(project, *leaf, destination.before),
        };
        fixed_row && self.verified_group_route_inputs(previous)
    }

    fn verified_group_route_inputs(&self, previous: Option<&PreparedRevision>) -> bool {
        let Some(previous) = previous else {
            return false;
        };
        let project = self.project();
        if previous.arrangement().main_latency_frames() != 0
            || !previous.contains_streamed_sources()
            || previous.native_parameter_input_target().is_some()
            || previous.gain_recording_track().is_some()
            || previous.scalar_automation_binding().is_some()
            || project.has_gain_automation()
            || !project.session_cells().is_empty()
            || !project.return_tracks().is_empty()
            || !project.audio_feeds().is_empty()
            || !project.midi_routes().is_empty()
            || !project.sidechains().is_empty()
        {
            return false;
        }
        let vst3 = hex_lattice_contract::DeviceTypeId::from_static("hex.vst3");
        let plain_native_chain = |devices: &[hex_project::Device]| {
            devices.iter().all(|device| {
                device.state().type_id() != vst3
                    && device.modulation().is_empty()
                    && device.automation().is_empty()
            })
        };
        plain_native_chain(project.main_devices())
            && project.tracks().iter().all(|track| {
                track.instrument().is_none()
                    && track.midi_clips().is_empty()
                    && track.sends().is_empty()
                    && track.group_output_mutes().is_empty()
                    && plain_native_chain(track.devices())
                    && track.clips().iter().all(|clip| {
                        clip.audio_edit().is_none()
                            && self.verified_sources.contains_key(&clip.asset())
                    })
            })
    }

    fn verified_graph_predecessor(
        &self,
        state: &ViewState,
    ) -> Result<hex_engine::AudioSourceContext, SessionError> {
        let predecessor = state
            .canonical_audio_source
            .as_ref()
            .filter(|source| {
                source.audio_mode() == DocumentAudioMode::VerifiedStreaming
                    && source.matches_session_sources(self)
            })
            .ok_or(SessionError::Invalid("verified graph edit source changed"))?
            .context();
        if state.project.as_ref() != self.project()
            || state.audio_authoring_revision(predecessor) != Some(state.revision)
        {
            return Err(SessionError::Invalid(
                "verified graph edit authoring revision changed",
            ));
        }
        Ok(predecessor)
    }

    pub(in crate::service) fn has_verified_hosted_history(&self, redo: bool) -> bool {
        self.editor
            .inspect_history(redo, hosted_membership_operation)
            .flatten()
            .is_some()
    }

    pub(in crate::service) fn stage_verified_group_history(
        &mut self,
        redo: bool,
        state: &ViewState,
        previous: Option<&PreparedRevision>,
        sink: &mut dyn WorkerAudioSink,
        document_intent: u64,
    ) -> Result<Option<Pending>, SessionError> {
        let Some(command) = self
            .editor
            .inspect_history(redo, group_history::command)
            .flatten()
        else {
            return Ok(None);
        };
        if !self.verified_group_route_inputs(previous) {
            return Ok(None);
        }
        let Some(edge) = group_history::stage(&mut self.editor, redo, command)? else {
            return Ok(None);
        };
        let predecessor = self.verified_graph_predecessor(state)?;
        self.start_verified_graph_edit(
            StagedChange::History(edge),
            Operation::VerifiedGroupHistory,
            predecessor,
            state.revision,
            previous,
            sink,
            document_intent,
            None,
            None,
        )
        .map(Some)
    }

    pub(in crate::service) fn stage_verified_hosted_history(
        &mut self,
        redo: bool,
        state: &ViewState,
        previous: Option<&PreparedRevision>,
        sink: &mut dyn WorkerAudioSink,
        document_intent: u64,
    ) -> Result<Pending, SessionError> {
        let predecessor = self.verified_graph_predecessor(state)?;
        let edge = self
            .editor
            .stage_history(redo)?
            .ok_or(SessionError::Invalid(
                "verified device history target changed",
            ))?;
        let operation = if main_history::replaces_one_main(self.project(), edge.project())
            || hosted_replacement_history::replaces_one_return(self.project(), edge.project())
            || hosted_replacement_history::replaces_one_track(self.project(), edge.project())
        {
            GraphEditOperation::ReplaceDevice
        } else {
            hosted_membership_operation(self.project(), edge.project()).ok_or(
                SessionError::Invalid("verified device history target changed"),
            )?
        };
        self.start_verified_graph_edit(
            StagedChange::History(edge),
            Operation::HostedHistory(operation),
            predecessor,
            state.revision,
            previous,
            sink,
            document_intent,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)] // Exact source, worker, gesture and insertion intent.
    pub(in crate::service) fn stage_verified_graph_edit(
        &mut self,
        command: Command,
        state: &ViewState,
        previous: Option<&hex_engine::PreparedRevision>,
        sink: &mut dyn WorkerAudioSink,
        document_intent: u64,
        gesture: Option<&crate::device_gesture::GestureSnapshot>,
        proposal_control: Option<Arc<PluginEffectControl>>,
    ) -> Result<Option<Pending>, SessionError> {
        crate::validate_command_media(&command)?;
        let predecessor = self.verified_graph_predecessor(state)?;
        let clipboard = matches!(&command, Command::PasteDevices { .. });
        let operation = if is_tempo_edit(&command) {
            Operation::Tempo
        } else if clipboard {
            Operation::Device(GraphEditOperation::InsertDevice)
        } else if proposal_control.is_some()
            && matches!(
                &command,
                Command::ReplaceMainDevice { .. }
                    | Command::ReplaceReturnDevice { .. }
                    | Command::ReplaceTrackDevice { .. }
            )
        {
            Operation::Device(GraphEditOperation::ReplaceDevice)
        } else if self.should_stage_verified_group_route(&command, previous) {
            Operation::Device(GraphEditOperation::MoveTrack)
        } else {
            Operation::Device(
                catalog_graph_edit_operation(&command, proposal_control.is_some())
                    .ok_or(SessionError::Invalid("unsupported staged graph edit"))?,
            )
        };
        let edit = self.editor.stage_edit(command)?;
        let operation = if clipboard
            && hosted_membership_operation(self.project(), edit.project())
                == Some(GraphEditOperation::InsertDevice)
        {
            Operation::HostedClipboard
        } else {
            operation
        };
        let tempo_cut = matches!(operation, Operation::Tempo);
        if (tempo_cut
            || operation.device() == Some(GraphEditOperation::MoveDevice)
            || proposal_control.is_some())
            && edit.project() == self.project()
        {
            return Ok(None);
        }
        let retiring_gain = gesture
            .filter(|active| {
                operation.device() == Some(GraphEditOperation::RemoveTrack)
                    && active.target.track_gain_anchor().is_some_and(|track| {
                        edit.project().track(track).is_none()
                            || active.track_gains.as_ref().is_some_and(|group| {
                                group
                                    .entries()
                                    .any(|(member, _)| edit.project().track(member).is_none())
                            })
                    })
            })
            .map(|active| DevicePreviewIdentity {
                project_generation: predecessor.project_generation,
                key: active.key,
                sequence: active.sequence,
                canonical_revision: state.revision,
            });
        self.start_verified_graph_edit(
            StagedChange::Command(edit),
            operation,
            predecessor,
            state.revision,
            previous,
            sink,
            document_intent,
            retiring_gain,
            proposal_control,
        )
        .map(Some)
    }

    #[allow(clippy::too_many_arguments)] // Exact authored target and its existing publication owners.
    fn start_verified_graph_edit(
        &self,
        edit: StagedChange,
        operation: Operation,
        predecessor: hex_engine::AudioSourceContext,
        editor_revision: u64,
        previous: Option<&PreparedRevision>,
        sink: &mut dyn WorkerAudioSink,
        document_intent: u64,
        retiring_gain: Option<DevicePreviewIdentity>,
        proposal_control: Option<Arc<PluginEffectControl>>,
    ) -> Result<Pending, SessionError> {
        let next = editor_revision
            .checked_add(1)
            .ok_or(SessionError::Invalid("editor revision exhausted"))?;
        let source = Arc::new(CanonicalAudioSourceSnapshot::capture(
            &Arc::new(edit.project().clone()),
            predecessor.project_generation,
            next,
            self,
        ));
        let tempo_cut = matches!(operation, Operation::Tempo);
        let hosted_sources = match operation {
            Operation::HostedHistory(GraphEditOperation::InsertDevice)
                if main_history::restores_one_main(self.project(), edit.project())
                    || hosted_effect_history::restores_one_track_or_return(
                        self.project(),
                        edit.project(),
                    ) =>
            {
                HostedSources::RunningHistory
            }
            Operation::HostedHistory(GraphEditOperation::RemoveDevice)
                if main_history::restores_one_main(edit.project(), self.project())
                    || hosted_effect_history::restores_one_track_or_return(
                        edit.project(),
                        self.project(),
                    ) =>
            {
                HostedSources::RunningHistory
            }
            Operation::HostedHistory(GraphEditOperation::ReplaceDevice) => {
                HostedSources::RunningHistory
            }
            Operation::HostedHistory(_) => HostedSources::PausedHistory,
            Operation::HostedClipboard => HostedSources::Clipboard,
            _ => HostedSources::InstalledOnly,
        };
        let begin_before_projection = tempo_cut || hosted_sources != HostedSources::InstalledOnly;
        let attempt = VerifiedGraphEditAttempt::new(
            source,
            predecessor,
            retiring_gain,
            None,
            tempo_cut,
            hosted_sources,
            proposal_control,
        );
        if begin_before_projection {
            // Keep the exact predecessor before timing projection or private hosted preparation.
            sink.begin_verified_graph_edit(attempt.clone())
                .map_err(SessionError::NativeAudio)?;
        }
        let prepared = self.prepare_verified_edit_revision(
            edit.project(),
            previous,
            attempt.source().context(),
            Some(&attempt),
            sink,
        );
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if begin_before_projection {
                    sink.finish_verified_graph_edit(&attempt, false);
                }
                return Err(error);
            }
        };
        if !begin_before_projection {
            sink.begin_verified_graph_edit(attempt.clone())
                .map_err(SessionError::NativeAudio)?;
        }
        Ok(Pending {
            edit,
            prepared: Prepared::Verified {
                attempt,
                editor_revision: Arc::new(prepared),
            },
            confirmation: None,
            operation,
            cut_devices: None,
            cut_tracks: None,
            document_intent,
            plugin: None,
            proposal_control: None,
            publish_created: !matches!(
                operation,
                Operation::HostedHistory(_) | Operation::VerifiedGroupHistory
            ),
        })
    }

    pub(in crate::service) fn prepare_verified_edit_revision(
        &self,
        project: &Project,
        previous: Option<&PreparedRevision>,
        context: hex_engine::AudioSourceContext,
        attempt: Option<&VerifiedGraphEditAttempt>,
        sink: &mut dyn WorkerAudioSink,
    ) -> Result<PreparedRevision, SessionError> {
        let media = self.media_bank();
        let previous_session = previous.map(|artifact| artifact.session().as_ref());
        let input = ResidentEffectPreparation {
            project,
            context,
            restoring_plugin_state: false,
            preparing_edit: true,
            power_on: None,
            running_power_off: None,
            hosted_move: None,
            reload_plugin_device: None,
        };
        let prepared = if input.requires_plugin_profile() {
            sink.prepare_verified_effects(input, attempt, &mut |effects| {
                crate::prepare_with_waveforms_using(
                    project,
                    &media,
                    &self.audio_transforms,
                    &self.audio_clip_waveforms,
                    || {
                        if media.verified.is_empty() {
                            effects.prepare_semantic_revision(
                                project,
                                &media.resident,
                                self.sine_table(),
                                previous_session,
                                &self.audio_transforms,
                            )
                        } else {
                            media.prepare_with_effects(
                                project,
                                self.sine_table(),
                                previous_session,
                                Some(effects),
                            )
                        }
                    },
                )
            })
            .map_err(SessionError::NativeAudio)?
        } else {
            crate::prepare_with_waveforms(
                project,
                &media,
                self.sine_table(),
                previous_session,
                &self.audio_transforms,
                &self.audio_clip_waveforms,
            )?
        };
        Ok(crate::tuning_prepared_transition(
            prepared,
            self.project(),
            project,
            previous,
        )?)
    }

    pub(in crate::service) fn command_verified_prepared_revision_with<T>(
        &mut self,
        command: Command,
        previous: Option<&PreparedRevision>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        finish: impl FnOnce(&Project, &Project, &Arc<PreparedRevision>) -> Result<T, SessionError>,
    ) -> Result<(Created, (Arc<PreparedRevision>, T)), SessionError> {
        self.validate_prepared_command(&command)?;
        let edit = self.editor.stage_edit(command)?;
        let prepared = Arc::new(self.prepare_verified_edit_revision(
            edit.project(),
            previous,
            context,
            None,
            sink,
        )?);
        let completed = finish(self.project(), edit.project(), &prepared)?;
        let created = self.editor.commit_staged_edit(edit)?;
        Ok((created, (prepared, completed)))
    }

    pub(in crate::service) fn comparison_command_verified(
        &mut self,
        command: Command,
        previous: Option<&Arc<PreparedRevision>>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
    ) -> Result<
        (
            Created,
            crate::comparison_transition::ComparisonTransition<()>,
        ),
        SessionError,
    > {
        if !matches!(command, Command::CompareDevice { .. }) {
            return Err(SessionError::Invalid("comparison command required"));
        }
        let edit = self.editor.stage_edit(command)?;
        let transition = crate::comparison_transition::prepare_comparison(
            self.project(),
            edit.project(),
            previous,
            || {
                let prepared = self.prepare_verified_edit_revision(
                    edit.project(),
                    previous.map(Arc::as_ref),
                    context,
                    None,
                    sink,
                )?;
                Ok((Arc::new(prepared), ()))
            },
        )?;
        let created = self.editor.commit_staged_edit(edit)?;
        Ok((created, transition))
    }

    pub(in crate::service) fn comparison_history_verified<T>(
        &mut self,
        redo: bool,
        previous: Option<&Arc<PreparedRevision>>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        finish: impl FnOnce(&Project, &Project, &Arc<PreparedRevision>) -> Result<T, SessionError>,
    ) -> Result<Option<crate::comparison_transition::ComparisonTransition<T>>, SessionError> {
        let Some(edge) = self.editor.stage_history(redo)? else {
            return Ok(None);
        };
        if let Some(previous) = previous
            && crate::device_comparison::metadata_pair(self.project(), edge.project())?
        {
            self.editor.commit_staged_history(edge)?;
            return Ok(Some(crate::comparison_transition::ComparisonTransition {
                prepared: Arc::clone(previous),
                completed: None,
                metadata_only: true,
            }));
        }
        let prepared = Arc::new(self.prepare_verified_edit_revision(
            edge.project(),
            previous.map(Arc::as_ref),
            context,
            None,
            sink,
        )?);
        let completed = finish(self.project(), edge.project(), &prepared)?;
        self.editor.commit_staged_history(edge)?;
        Ok(Some(crate::comparison_transition::ComparisonTransition {
            prepared,
            completed: Some(completed),
            metadata_only: false,
        }))
    }

    pub(in crate::service) fn verified_device_gesture_operation(
        &mut self,
        operation: crate::device_gesture::GesturePreparation,
        previous: Option<&Arc<PreparedRevision>>,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
    ) -> crate::device_gesture::PreparedGesture {
        match operation {
            crate::device_gesture::GesturePreparation::Plugin(_) => Err(SessionError::Invalid(
                "plugin gestures require native host preparation",
            )),
            crate::device_gesture::GesturePreparation::Preview(draft)
            | crate::device_gesture::GesturePreparation::UnchangedPairPreview(draft) => {
                let command = crate::device_gesture::command_for_snapshot(self, draft)?;
                self.validate_prepared_command(&command)?;
                let mut preview = hex_project::Editor::new(self.project().clone(), 1)?;
                preview.execute(command)?;
                let prepared = self.prepare_verified_edit_revision(
                    preview.project(),
                    previous.map(Arc::as_ref),
                    context,
                    None,
                    sink,
                )?;
                Ok(Some((
                    Arc::new(preview.project().clone()),
                    Arc::new(prepared),
                )))
            }
            crate::device_gesture::GesturePreparation::Commit(draft) => {
                let command = crate::device_gesture::command_for_snapshot(self, draft)?;
                self.validate_prepared_command(&command)?;
                let edit = self.editor.stage_edit(command)?;
                let prepared = self.prepare_verified_edit_revision(
                    edit.project(),
                    previous.map(Arc::as_ref),
                    hex_engine::AudioSourceContext {
                        editor_revision: context.editor_revision.saturating_add(1),
                        ..context
                    },
                    None,
                    sink,
                )?;
                self.editor.commit_staged_edit(edit)?;
                Ok(Some((Arc::new(self.project().clone()), Arc::new(prepared))))
            }
            crate::device_gesture::GesturePreparation::Restore => {
                Ok(previous
                    .map(|prepared| (Arc::new(self.project().clone()), Arc::clone(prepared))))
            }
        }
    }

    /// Stage the exact replacement graph. An unchanged move leaves the
    /// existing audio submission and project history alone.
    #[allow(clippy::too_many_arguments)] // Exact editor, audio and worker request inputs.
    pub(in crate::service) fn stage_resident_device_insert(
        &mut self,
        command: Command,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
        plugin: Option<&PluginEffectControl>,
        proposal_control: Option<&PluginEffectControl>,
        document_intent: u64,
    ) -> Result<Option<Pending>, SessionError> {
        let running_power_on = running_main_power_on(self.project(), &command, context, sink)
            .or_else(|| running_return_power_on(self.project(), &command, context, sink));
        let stopped_power = if running_power_on.is_none() {
            stopped_hosted_power(self.project(), &command, context, sink)?
        } else {
            None
        };
        let stopped_fence = stopped_power.as_ref().map(|power| power.fence);
        let power_on = running_power_on.or_else(|| stopped_power.and_then(|power| power.power_on));
        let running_power_target =
            if stopped_fence.is_none() && stages_main_power_off(self.project(), &command, sink) {
                let device = self
                    .project()
                    .main_devices()
                    .first()
                    .ok_or(SessionError::Invalid("main power target changed"))?
                    .id()
                    .value();
                Some((hex_engine::ProcessorChainOwner::Main, device))
            } else {
                running_return_power_target(self.project(), &command, sink)
            };
        let running_power_off = running_power_target
            .map(|(owner, device)| {
                sink.running_resident_power_off(context, owner, device)
                    .map_err(SessionError::NativeAudio)?
                    .ok_or(SessionError::Invalid(
                        "running power off is unavailable for this source",
                    ))
            })
            .transpose()?;
        let hosted_instrument_move = if self.audio_mode() == DocumentAudioMode::Resident {
            hosted_instrument_move::Intent::from_command(&command)
        } else {
            None
        };
        let reorder_track = match &command {
            Command::ReorderDevices {
                owner: hex_project::DeviceChainOwner::Track(track),
                ..
            } if self.audio_mode() == DocumentAudioMode::Resident => Some(*track),
            _ => None,
        };
        self.stage_resident_graph_change(
            context,
            sink,
            admission,
            current,
            stopped_fence.map(ResidentEditFence::Stopped),
            power_on,
            running_power_off,
            plugin,
            proposal_control,
            document_intent,
            |session| {
                crate::validate_command_media(&command)?;
                let operation = if stopped_fence.is_some()
                    || power_on.is_some()
                    || running_power_off.is_some()
                {
                    Operation::Device(GraphEditOperation::PowerDevice)
                } else if plugin.is_some() {
                    Operation::Device(match &command {
                        Command::ReplaceTrackInstrument { .. }
                        | Command::ReplaceTrackDevice { .. }
                        | Command::ReplaceMainDevice { .. }
                        | Command::ReplaceReturnDevice { .. } => GraphEditOperation::ReplaceDevice,
                        _ => GraphEditOperation::InsertDevice,
                    })
                } else {
                    staged_resident_operation(
                        session.project(),
                        &command,
                        proposal_control.is_some(),
                    )
                    .ok_or(SessionError::Invalid("unsupported staged graph edit"))?
                };
                let edit = session.editor.stage_edit(command)?;
                if (matches!(
                    operation,
                    Operation::HostedClipRange
                        | Operation::Device(
                            GraphEditOperation::MoveDevice
                                | GraphEditOperation::MoveTrack
                                | GraphEditOperation::PowerDevice
                        )
                ) || proposal_control.is_some())
                    && edit.project() == session.project()
                {
                    return Ok(None);
                }
                Ok(Some(StagedResidentChange {
                    edit: StagedChange::Command(edit),
                    operation,
                    hosted_instrument_move,
                    reorder_track,
                }))
            },
        )
    }

    pub(in crate::service) fn stage_resident_graph_history(
        &mut self,
        redo: bool,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
        document_intent: u64,
    ) -> Result<Option<Pending>, SessionError> {
        use hex_engine::ProcessorChainOwner;

        if !sink.confirms_device_inserts()
            || matches!(
                sink.resident_publication_readiness(),
                ResidentPublicationReadiness::NoOutput
            )
        {
            return Ok(None);
        }
        let replacement = if let Some((edge, device)) =
            main_history::stage_enabled_main_replacement(&mut self.editor, redo)?
        {
            Some((
                edge,
                ProcessorChainOwner::Main,
                device.value(),
                self.project().main_devices().len() == 1,
            ))
        } else if let Some((edge, return_track, device)) =
            hosted_replacement_history::stage_enabled_return_replacement(&mut self.editor, redo)?
        {
            let sole_effect = self
                .project()
                .return_tracks()
                .iter()
                .find(|bus| bus.id() == return_track)
                .is_some_and(|bus| bus.devices().len() == 1);
            Some((
                edge,
                ProcessorChainOwner::Return(return_track.value()),
                device.value(),
                sole_effect,
            ))
        } else if let Some((edge, track, device)) =
            hosted_replacement_history::stage_enabled_track_replacement(&mut self.editor, redo)?
        {
            let sole_effect = self
                .project()
                .track(track)
                .is_some_and(|track| track.devices().len() == 1 && track.instrument().is_none());
            Some((
                edge,
                ProcessorChainOwner::Track(track.value()),
                device.value(),
                sole_effect,
            ))
        } else {
            None
        };
        let (replacement, fence) = if let Some((edge, owner, device, sole_effect)) = replacement {
            let stopped = if owner == ProcessorChainOwner::Main {
                sink.stopped_resident_power_fence(context, device)
                    .map_err(SessionError::NativeAudio)?
            } else {
                sink.stopped_resident_effect_history_fence(context, owner, device)
            };
            let fence = if let Some(stopped) = stopped {
                Some(ResidentEditFence::Stopped(stopped))
            } else if sole_effect {
                sink.running_resident_effect_history_source(context, owner, device)
                    .map(ResidentEditFence::RunningHistory)
            } else {
                None
            }
            .ok_or(SessionError::Invalid(
                "stop playback to undo or redo this vst3 replacement",
            ))?;
            (Some(edge), Some(fence))
        } else {
            (None, None)
        };
        if replacement.is_none()
            && let Some(command) = self
                .editor
                .inspect_history(redo, stopped_power::power_history_command)
                .flatten()
        {
            let running_power_on = running_main_power_on(self.project(), &command, context, sink)
                .or_else(|| running_return_power_on(self.project(), &command, context, sink));
            let stopped_power = if running_power_on.is_none() {
                stopped_hosted_power(self.project(), &command, context, sink)?
            } else {
                None
            };
            let stopped_fence = stopped_power.as_ref().map(|power| power.fence);
            let power_on =
                running_power_on.or_else(|| stopped_power.and_then(|power| power.power_on));
            let running_power_target = if stopped_fence.is_none()
                && stages_main_power_off(self.project(), &command, sink)
            {
                let device = self
                    .project()
                    .main_devices()
                    .first()
                    .ok_or(SessionError::Invalid("main power target changed"))?
                    .id()
                    .value();
                Some((ProcessorChainOwner::Main, device))
            } else {
                running_return_power_target(self.project(), &command, sink)
            };
            let running_power_off = running_power_target
                .map(|(owner, device)| {
                    sink.running_resident_power_off(context, owner, device)
                        .map_err(SessionError::NativeAudio)?
                        .ok_or(SessionError::Invalid(
                            "running power off is unavailable for this source",
                        ))
                })
                .transpose()?;
            if stopped_fence.is_some() || power_on.is_some() || running_power_off.is_some() {
                return self.stage_resident_graph_change(
                    context,
                    sink,
                    admission,
                    current,
                    stopped_fence.map(ResidentEditFence::Stopped),
                    power_on,
                    running_power_off,
                    None,
                    None,
                    document_intent,
                    |session| {
                        Ok(session
                            .editor
                            .stage_history(redo)?
                            .map(|edge| StagedResidentChange {
                                edit: StagedChange::History(edge),
                                operation: Operation::HostedHistory(
                                    GraphEditOperation::PowerDevice,
                                ),
                                hosted_instrument_move: None,
                                reorder_track: None,
                            }))
                    },
                );
            }
        }
        let running_resident =
            self.audio_mode() == DocumentAudioMode::Resident && sink.resident_playing();
        self.stage_resident_graph_change(
            context,
            sink,
            admission,
            current,
            fence,
            None,
            None,
            None,
            None,
            document_intent,
            |session| {
                if let Some(edge) = replacement {
                    return Ok(Some(StagedResidentChange {
                        edit: StagedChange::History(edge),
                        operation: Operation::HostedHistory(GraphEditOperation::ReplaceDevice),
                        hosted_instrument_move: None,
                        reorder_track: None,
                    }));
                }
                let hosted = match detached_history::stage(&mut session.editor, redo)? {
                    Some(edge) => Some(edge),
                    None => match hosted_effect_history::stage(&mut session.editor, redo)? {
                        Some(edge) => Some(edge),
                        None => hosted_batch_history::stage(&mut session.editor, redo)?,
                    },
                };
                if let Some((edge, operation)) = hosted {
                    return Ok(Some(StagedResidentChange {
                        edit: StagedChange::History(edge),
                        operation: Operation::HostedHistory(operation),
                        hosted_instrument_move: None,
                        reorder_track: None,
                    }));
                }
                if running_resident
                    && let Some((track, edge)) =
                        session.editor.stage_track_device_reorder_history(redo)?
                    && hosted_effect_reorder::supports_history(
                        session.project(),
                        edge.project(),
                        track,
                    )
                {
                    return Ok(Some(StagedResidentChange {
                        edit: StagedChange::History(edge),
                        operation: Operation::ResidentMoveHistory,
                        hosted_instrument_move: None,
                        reorder_track: Some(track),
                    }));
                }
                Ok(
                    move_history::stage(&mut session.editor, redo, running_resident)?.map(
                        |staged| StagedResidentChange {
                            edit: StagedChange::History(staged.edge),
                            operation: Operation::ResidentMoveHistory,
                            hosted_instrument_move: staged.hosted_instrument_move,
                            reorder_track: None,
                        },
                    ),
                )
            },
        )
    }

    #[allow(clippy::too_many_arguments)] // Both edit kinds share exact source and receipt custody.
    fn stage_resident_graph_change(
        &mut self,
        context: hex_engine::AudioSourceContext,
        sink: &mut dyn WorkerAudioSink,
        admission: sampler_export::Admission<'_>,
        current: Option<&Snapshot>,
        fence: Option<ResidentEditFence>,
        power_on: Option<ResidentPowerOn>,
        running_power_off: Option<ResidentRunningPowerOff>,
        plugin: Option<&PluginEffectControl>,
        proposal_control: Option<&PluginEffectControl>,
        document_intent: u64,
        stage: impl FnOnce(&mut Self) -> Result<Option<StagedResidentChange>, SessionError>,
    ) -> Result<Option<Pending>, SessionError> {
        let preparation_deadline = device_edit_preparation_deadline();
        let staged = (|| {
            let Some(StagedResidentChange {
                edit,
                operation,
                hosted_instrument_move,
                reorder_track,
            }) = stage(self)?
            else {
                return Ok(None);
            };
            let installed = sink
                .resident_runtime_loop(context)
                .map_err(SessionError::NativeAudio)?
                .filter(|actual| {
                    // A delayed open may install the canonical offline graph
                    // on a fresh output without updating the Session submission.
                    // The sink supplies and revalidates the actual output/revision.
                    current.is_some_and(|snapshot| {
                        actual.audio_revision != 0
                            && actual.source_context == Some(snapshot.prepared_context)
                            && matches!(
                                actual.source_origin,
                                ResidentSourceOrigin::Unknown
                                    | ResidentSourceOrigin::CanonicalCandidate
                            )
                    })
                })
                .ok_or(SessionError::Invalid(
                    if matches!(operation, Operation::Device(GraphEditOperation::MoveTrack)) {
                        "track move needs the current installed audio graph"
                    } else if matches!(operation, Operation::HostedClipRange) {
                        "clip activation needs the current installed audio graph"
                    } else {
                        "device edit needs the current installed audio graph"
                    },
                ))?;
            let stopped_fence = match fence {
                Some(ResidentEditFence::Stopped(stopped)) => Some(stopped),
                Some(ResidentEditFence::RunningHistory(source)) => {
                    if installed.output_identity != source.output_identity
                        || installed.audio_revision != source.audio_revision
                        || installed.source_context != Some(source.context)
                    {
                        return Err(SessionError::Invalid(
                            "running replacement history source changed",
                        ));
                    }
                    None
                }
                None => None,
            };
            if let Some(power) = power_on
                && let ResidentPowerOnInterval::Running { owner, source } = power.interval()
                && (installed.output_identity != source.output_identity
                    || installed.audio_revision != source.audio_revision
                    || installed.source_context != Some(source.context))
            {
                return Err(SessionError::Invalid(
                    if owner == hex_engine::ProcessorChainOwner::Main {
                        "running main power on source changed"
                    } else {
                        "running return power on source changed"
                    },
                ));
            }
            let context = hex_engine::AudioSourceContext {
                editor_revision: context.editor_revision.saturating_add(1),
                ..context
            };
            let inputs = Inputs {
                preparing_edit: plugin.is_none(),
                reload_plugin_device: None,
                power_on,
                running_power_off,
                hosted_move: hosted_instrument_move
                    .and_then(|intent| {
                        use audio_sink::ResidentHostedMove;
                        intent
                            .preparation(self.project(), edit.project(), installed)
                            .map(ResidentHostedMove::Instrument)
                            .or_else(|| {
                                if !sink.resident_playing() {
                                    return None;
                                }
                                intent
                                    .track_effect_preparation(
                                        self.project(),
                                        edit.project(),
                                        installed,
                                    )
                                    .map(ResidentHostedMove::TrackEffect)
                            })
                    })
                    .or_else(|| {
                        let track = reorder_track?;
                        if !sink.resident_playing() {
                            return None;
                        }
                        hosted_effect_reorder::preparation(
                            self.project(),
                            edit.project(),
                            track,
                            installed,
                        )
                        .map(audio_sink::ResidentHostedMove::Reorder)
                    }),
                device_insert_control: proposal_control,
                ..self.resident_seek_inputs(admission, current, None)?
            };
            let media = self.media_bank();
            let mut snapshot = inputs.prepare_transition(
                self.project(),
                edit.project(),
                false,
                sink,
                CompileResources {
                    media: &media,
                    table: self.sine_table(),
                    transforms: &self.audio_transforms,
                    waveforms: &self.audio_clip_waveforms,
                },
                context,
            )?;
            snapshot.source_origin = ResidentSourceOrigin::CanonicalCandidate;
            if plugin
                .or(proposal_control)
                .is_some_and(PluginEffectControl::is_cancelled)
            {
                return Err(SessionError::Invalid("device insertion was cancelled"));
            }
            let metadata = canonical_metadata(&snapshot, context);
            inputs.publish_tagged_with_policy(
                &mut snapshot,
                edit.project(),
                sink,
                metadata,
                ResidentPublicationPolicy::DeviceInsert {
                    predecessor: installed,
                    hosted: plugin.is_some(),
                    stopped_fence,
                    confirmation: None,
                    preparation_deadline,
                },
            )?;
            let receipt = insert_receipt(&snapshot, sink)?;
            let publish_created = matches!(edit, StagedChange::Command(_));
            Ok(Some(Pending {
                edit,
                prepared: Prepared::Resident(Box::new(Resident {
                    snapshot,
                    receipt: Receipt(receipt),
                    predecessor: installed,
                    stopped_fence,
                    live_return_power_off: running_power_off.is_some_and(|intent| {
                        matches!(intent.owner, hex_engine::ProcessorChainOwner::Return(_))
                    }),
                })),
                confirmation: None,
                operation,
                cut_devices: None,
                cut_tracks: None,
                document_intent,
                plugin: None,
                proposal_control: None,
                publish_created,
            }))
        })();
        if staged.is_err() {
            sink.finish_resident_effect_edit(
                hex_engine::AudioSourceContext {
                    editor_revision: context.editor_revision.saturating_add(1),
                    ..context
                },
                false,
            );
        }
        staged
    }
}

#[cfg(test)]
mod tests;
