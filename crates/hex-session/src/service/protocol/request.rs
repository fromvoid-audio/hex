//! Bounded control-worker `Request` enum.
use super::*;

/// The worker resolves tempo against the same snapshot it publishes.
#[derive(Clone, Debug, Default)]
pub struct BuildTarget {
    pub chosen: Option<PathBuf>,
    pub include_bpm: bool,
}

/// Bounded requests accepted by the control worker.
#[derive(Debug)]
pub enum Request {
    /// Replace a single independent clip from a resident-compatible browser file.
    /// The worker checks the captured document before decoding or admitting media.
    ReplaceClipSampleFile {
        project_generation: u64,
        revision: u64,
        clip: hex_project::ClipId,
        event: Option<u64>,
        expected_asset: hex_project::AssetId,
        path: PathBuf,
    },
    /// Place an exact current-project asset using the captured import destination.
    /// Ordinary projects can reuse resident PCM or a verified file. Generation
    /// and revision must still match. Offline and device-owned media are refused.
    /// The caller captures warp, new-track gain and optional browser audition
    /// timing. Placement is one undo step.
    InsertProjectSample {
        project_generation: u64,
        revision: u64,
        asset: hex_project::AssetId,
        destination: crate::import_batch::AudioBatchDestination,
        new_track_gain: Option<f32>,
        warp: hex_project::AudioImportWarp,
        audition_timing: Option<hex_engine::playback::BrowserAuditionTiming>,
    },
    /// Bind an unassigned track to an existing source only while the captured
    /// project generation and revision are still current. This never replaces
    /// an existing instrument; successful edits use normal publication/history.
    /// Callers must also reject while they own an unsent parameter gesture;
    /// this request does not finalize one on the caller's behalf.
    BindUnassignedNativeSource {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        source: hex_project::SourceId,
    },
    /// Append a neutral Utility to the captured bound source. The worker
    /// validates the project stamps, track binding, instrument and Utility suffix;
    /// callers must reject their own unsent gestures before submitting.
    AppendSourceUtility {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        source: hex_project::SourceId,
        instrument: hex_project::DeviceId,
    },
    /// Remove one exact leaf Utility from a captured bound Utility source.
    /// Publication retains the live/quiet retirement guard and Undo history.
    RemoveSourceUtility {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        source: hex_project::SourceId,
        instrument: hex_project::DeviceId,
        effect: hex_project::DeviceId,
    },
    /// Move one captured leaf Utility across its exact adjacent leaf sibling.
    /// The worker revalidates ownership, order and project stamps; live/quiet
    /// publication remains with the prepared source stage.
    MoveSourceUtility {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        source: hex_project::SourceId,
        instrument: hex_project::DeviceId,
        effect: hex_project::DeviceId,
        neighbor: hex_project::DeviceId,
        direction: SourceUtilityMove,
    },
    /// Explicitly change a captured track binding, including unlinking. A shared
    /// source's receiver must first be moved when other contributors remain.
    /// Callers must reject unsent gestures; this request never finalizes them.
    RebindNativeSource {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        expected_source: Option<hex_project::SourceId>,
        source: Option<hex_project::SourceId>,
    },
    /// Explicitly move a source's audio receiver to an already linked track.
    /// The captured receiver and project stamps must still match. Callers must
    /// reject unsent gestures; this request does not finalize them.
    ChooseNativeSourceReceiver {
        project_generation: u64,
        revision: u64,
        source: hex_project::SourceId,
        expected_receiver: Option<hex_project::TrackId>,
        track: hex_project::TrackId,
    },
    /// Rename a captured retained source without finalizing a caller-owned gesture.
    RenameRetainedSource {
        project_generation: u64,
        revision: u64,
        source: hex_project::SourceId,
        name: String,
    },
    /// Explicitly delete a captured, unreferenced retained source.
    DeleteRetainedSource {
        project_generation: u64,
        revision: u64,
        source: hex_project::SourceId,
    },
    /// Create an unassigned source from a registered native instrument default.
    /// The project stamps must still match; callers must reject unsent gestures.
    CreateRetainedNativeSource {
        project_generation: u64,
        revision: u64,
        type_id: Box<hex_lattice_contract::DeviceTypeId>,
        name: String,
    },
    /// Source-bound Arrangement paint; resolves through the canonical overwrite command.
    PaintMidiClip(PaintMidiClip),
    /// Replace one device's bank against the displayed canonical revision.
    /// Resolve before touching a gesture or preparing a new playback graph.
    ReplaceDeviceModulation {
        project_generation: u64,
        revision: u64,
        device: hex_project::DeviceId,
        modulation: hex_project::DeviceModulation,
    },
    DeviceClipboard {
        project_generation: u64,
        revision: u64,
        action: DeviceClipboardAction,
    },
    /// Append the exact captured track selection in one prepared history edit.
    MoveTrackDevices {
        project_generation: u64,
        revision: u64,
        source: hex_project::TrackId,
        selected: hex_project::DeviceSelectionIds,
        destination: hex_project::TrackId,
    },
    /// Reorder the exact captured selection within its chain in one edit.
    ReorderDevices {
        project_generation: u64,
        revision: u64,
        owner: hex_project::DeviceChainOwner,
        selected: hex_project::DeviceSelectionIds,
        before: Option<hex_project::DeviceId>,
    },
    /// Reorder or move the captured selection into an explicit chain section (`Main` or `Out`).
    ReorderDevicesInSection {
        project_generation: u64,
        revision: u64,
        owner: hex_project::DeviceChainOwner,
        section: hex_project::DeviceChainSection,
        selected: hex_project::DeviceSelectionIds,
        before: Option<hex_project::DeviceId>,
    },
    TrackClipboard {
        project_generation: u64,
        revision: u64,
        action: TrackClipboardAction,
    },
    /// Captured ordinary-track block move. Immutable membership contains at most
    /// MAX_TRACKS IDs (2048 ID bytes); clones share that allocation. With the
    /// 32-slot FIFO, queued reorders retain at most 65536 ID bytes; the active
    /// gesture and worker each retain their own bounded payload separately.
    /// Identities and source revision must match before MoveTracksBefore.
    ReorderTracks {
        project_generation: u64,
        revision: u64,
        tracks: hex_project::TrackSelectionIds,
        before: Option<hex_project::TrackId>,
    },
    /// Captured complete-subtree move to an explicit canonical parent/boundary.
    /// Uses the same bounded selection and source revision as `ReorderTracks`.
    ReparentTracks {
        project_generation: u64,
        revision: u64,
        tracks: hex_project::TrackSelectionIds,
        destination: hex_project::TrackDestination,
    },
    /// Captured Main-lane intent. Never retarget to a newer document/revision.
    EditArrangementSection {
        project_generation: u64,
        revision: u64,
        command: Command,
    },
    /// Existing clip drag release, bound to the gesture's source. Existing and
    /// new-track move/copy commands are accepted; unrelated work may precede it,
    /// but an intervening canonical edit must refuse rather than retarget it.
    /// Resident playback parks this request in FIFO order for at most 500 ms
    /// behind an in-flight publication; output replacement, refusal, project
    /// replacement or timeout refuses the edit without changing the project.
    MoveExistingClips {
        project_generation: u64,
        revision: u64,
        command: Command,
    },
    /// Whole-clip duplicate intent bound to one canonical source, never retargeted.
    DuplicateClips {
        project_generation: u64,
        revision: u64,
        clips: Vec<hex_project::ClipId>,
    },
    DuplicateAliasClips {
        project_generation: u64,
        revision: u64,
        clips: Vec<hex_project::ClipId>,
    },
    DuplicateSessionCell {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        scene: hex_project::SceneId,
        alias: bool,
    },
    /// Captured Arrangement selection to consolidate as one clip. The project
    /// command validates track and media-kind representability atomically.
    GroupClips {
        project_generation: u64,
        revision: u64,
        clips: Vec<hex_project::ClipId>,
    },
    /// Captured Arrangement time span; split and grouping share one transaction.
    GroupTimeRange {
        project_generation: u64,
        revision: u64,
        range: hex_project::TimeRange,
        mode: hex_project::TimeRangeGrouping,
    },
    /// Peak-normalize one audio clip, or one local event within it.
    NormalizeAudio {
        project_generation: u64,
        revision: u64,
        clip: hex_project::ClipId,
        event: Option<u64>,
    },
    /// Captured range in the focused lower audio-event editor.
    GroupAudioEvents {
        project_generation: u64,
        revision: u64,
        clip: hex_project::ClipId,
        start: u64,
        end: u64,
    },
    /// Explicitly confirmed recovery storage action, scoped to one observed failure.
    RestartRecovery(RecoveryRestart),
    /// Scalar native seek; all candidate/source owners remain on control workers.
    ResidentArrangementSeek(ResidentArrangementSeekIntent),
    /// Dedicated reference tone, independent of selected-track instruments.
    PrepareTuningAudition {
        revision: u64,
        input: Arc<hex_engine::tuning_audition::TuningAuditionInput>,
    },
    PrepareLiveExpression {
        input: Arc<hex_engine::live_expression::LiveExpressionInput>,
        revision: u64,
    },
    /// Reopen the worker-owned output for this canonical document generation.
    /// This does not edit the Project or replay transport/publication state.
    RestartAudio {
        project_generation: u64,
        request_id: u64,
    },
    /// Ephemeral same-revision audition graph; no project/history mutation.
    /// An output-bound hardware note input also requests expression on the
    /// selected instrument when supported. Both share the keyboard receipt.
    PrepareComputerKeyboard {
        project_generation: u64,
        revision: u64,
        request_id: u64,
        track: hex_project::TrackId,
        input: Arc<hex_live_input::ComputerKeyboardInput>,
    },
    SaveChainPreset {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        selected: hex_project::DeviceSelectionIds,
        path: PathBuf,
    },
    AppendChainPreset {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        path: PathBuf,
    },
    SaveDevicePreset {
        owner: preset::Owner,
        path: PathBuf,
    },
    LoadPackagePreset {
        owner: preset::Owner,
        index: usize,
    },
    LoadDevicePreset {
        owner: preset::Owner,
        path: PathBuf,
    },
    SaveDeviceUnitPreset {
        owner: preset::Owner,
        path: PathBuf,
    },
    SaveDeviceUnitDefault {
        owner: preset::Owner,
        root: PathBuf,
    },
    /// Capture one regular track on the canonical worker. A successful save
    /// returns the exact published preference once, before the terminal event.
    SaveTrackDefault {
        project_generation: u64,
        revision: u64,
        track: Option<hex_project::TrackId>,
        root: PathBuf,
        reply: std::sync::mpsc::SyncSender<Option<Arc<hex_project::TrackTemplate>>>,
    },
    /// Save provider settings on the control worker, without changing the project.
    /// Root is the configured app data directory, never an external preset path.
    SaveDeviceDefault {
        owner: preset::Owner,
        root: PathBuf,
    },
    /// Browser Enter: worker-owned default construction and created-track selection.
    InsertBrowserInstrumentTrack {
        project_generation: u64,
        revision: u64,
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
        new_track_gain: Option<f32>,
        control: Option<Arc<PluginEffectControl>>,
    },
    /// Captured VST3 catalog choice; native preparation remains on the canonical worker.
    InsertPluginEffect(PluginEffectInsertion),
    /// Worker-internal wakeup; never a FIFO request completion.
    ContinuePluginEffect,
    #[doc(hidden)]
    ContinueDeviceInsert,
    /// Worker-internal wakeup for a completed recovery publication.
    ContinueRecovery,
    TogglePluginEditor {
        project_generation: u64,
        device: hex_project::DeviceId,
    },
    /// Respawn one degraded VST3 plugin from its last confirmed canonical state
    /// and re-admit it into the live audio graph without interrupting healthy tracks.
    ReloadPlugin {
        project_generation: u64,
        device: hex_project::DeviceId,
    },
    ContinuePluginEditor,
    #[doc(hidden)]
    ContinueRetiringEditorReplay,
    QueryPluginParameters(PluginParameterQuery),
    ContinuePluginParameters,
    QueryPluginParameterConversion(PluginParameterConversionQuery),
    ContinuePluginParameterConversion,
    /// Internal fresh-output state restoration; no authored edit or revision.
    ContinuePluginStateRestore,
    /// Catalog effect insertion; defaults and target admission belong to the worker.
    InsertEffectBusDevice {
        project_generation: u64,
        revision: u64,
        destination: EffectBusDestination,
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
        before: Option<hex_project::DeviceId>,
        control: Option<Arc<PluginEffectControl>>,
    },
    /// Catalog nested child effect insertion under one canonical parent device.
    InsertNestedCatalogDevice {
        project_generation: u64,
        revision: u64,
        parent: hex_project::DeviceId,
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
        control: Option<Arc<PluginEffectControl>>,
    },
    /// Catalog device or preset on a captured Arrangement lane or before-track anchor.
    DropBrowserDeviceOnArrangement {
        project_generation: u64,
        revision: u64,
        source: ArrangementDeviceSource,
        destination: ArrangementDeviceDestination,
        new_track_gain: Option<f32>,
        control: Option<Arc<PluginEffectControl>>,
    },
    /// Copy one captured Arrangement source to a new normal Console column.
    /// Resolve stamps before any gesture barrier, source preparation or history.
    CopyArrangementClipToConsoleTrack {
        project_generation: u64,
        revision: u64,
        source: hex_project::ClipId,
        before_track: Option<hex_project::TrackId>,
        scene: hex_project::SessionSceneTarget,
        initial_gain: Option<f32>,
    },
    /// Retains the take through preparation; every path echoes request_id.
    CommitMidiTake {
        request_id: u64,
        project_generation: u64,
        revision: u64,
        binding: Arc<crate::midi_recording::MidiTakeBinding>,
        notes: Arc<[crate::midi_recording::RecordedMidiNote]>,
        author_order: Option<Arc<crate::midi_recording::MidiAuthorOrder>>,
        expressions: Arc<[crate::midi_recording::RecordedNoteExpression]>,
        stop_frame: u64,
    },
    DeviceAutomationTake {
        request_id: u64,
        scope: DeviceAutomationTakeScope,
        action: DeviceAutomationTakeAction,
    },
    /// Bind and open a durable draft before enabling the original editor scope.
    StartPluginEditorRecording {
        request_id: u64,
        input: PluginEditorRecordingInput,
    },
    StopPluginEditorRecording {
        request_id: u64,
        key: crate::device_gesture::GestureKey,
    },
    ContinuePluginEditorRecording {
        request_id: u64,
    },
    /// Read the retained VST3 take identity without changing its custody.
    QueryFailedPluginAutomation {
        request_id: u64,
    },
    /// Inspect one selected, completed automation draft without changing history.
    InspectSealedAutomationRecovery {
        request_id: u64,
        path: PathBuf,
    },
    /// Observe earlier device-automation custody in worker order. The caller
    /// must prevent later admissions until it acts on this response.
    QueryDeviceAutomationCloseSafety {
        request_id: u64,
    },
    /// Hold the original native editor producers while this exact close
    /// attempt is alive. A later poll must present the same attempt.
    PreparePluginEditorClose {
        request_id: u64,
        context: hex_engine::AudioSourceContext,
        attempt: std::sync::Weak<PluginEditorCloseAttempt>,
    },
    /// Recover one completed device take without reconstructing its old worker.
    /// Current context fences publication; expected target/provenance bind only
    /// the immutable file. A selected verified copy is revalidated under
    /// the same reader used for adoption. Every path echoes request_id.
    RecoverDeviceAutomationTake {
        request_id: u64,
        context: hex_engine::AudioSourceContext,
        target: hex_storage::automation_draft::DraftTarget,
        expected: automation_draft::DraftProvenance,
        path: PathBuf,
        identity: AutomationRecoveryFileIdentity,
    },
    ArmNativeParameterRecording {
        project_generation: u64,
        revision: u64,
        target: Option<(
            hex_project::DeviceId,
            hex_lattice_contract::DeviceAutomationTarget,
        )>,
    },
    /// Explicit synchronization barrier to flush all active/latched console
    /// automation lanes for the current project generation and revision.
    FlushAutomationPass {
        project_generation: u64,
        revision: u64,
    },
    /// Explicit synchronization barrier to flush active/latched console
    /// automation lanes belonging to a single owner (`Track`, `Return`, or `Main`).
    FlushOwnerAutomation {
        project_generation: u64,
        revision: u64,
        owner: hex_project::AutomationModeOwner,
    },
    /// Atomically commit a flushed multi-lane Touch, Latch, or Write automation
    /// pass as one Undo/Redo step (followed by any `WriteEndBehavior` downgrade).
    CommitAutomationPass {
        project_generation: u64,
        revision: u64,
        pass: crate::automation_pass::AutomationPassCommit,
    },
    ArmGainRecording {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
    },
    /// Prepare a stopped monitor for the exact observed graph, with one
    /// nonblocking reply. The caller supplies an empty one-slot reply channel.
    PreparePausedInputMonitor {
        request: PausedInputMonitorRequest,
        reply: SyncSender<Result<hex_engine::PausedTrackMonitor, String>>,
    },
    /// Check all stamps before preparation or history, including requests delayed in either queue.
    GainLane {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        edit: GainLaneEdit,
    },
    /// Resolve source stamps before any gesture barrier or canonical edit.
    DeviceAutomation {
        project_generation: u64,
        revision: u64,
        /// Edit this track's own lane for a device of the group it plays.
        track: Option<hex_project::TrackId>,
        device: hex_project::DeviceId,
        target: hex_lattice_contract::DeviceAutomationTarget,
        vst3_class: Option<[u8; 16]>,
        points: Vec<hex_project::AutomationPoint>,
    },
    /// The same bounded source-stamped Edit seam for manual values/read selection.
    DeviceAutomationControl {
        project_generation: u64,
        revision: u64,
        edit: DeviceAutomationControlEdit,
    },
    DeviceGesture(Box<GestureRequest>),
    TuningGesture(TuningGestureRequest),
    TuningLibrary {
        project_generation: u64,
        revision: u64,
        operation_id: u64,
        operation: TuningLibraryOperation,
    },
    /// One metadata-only browser/rail device drop, admitted only against the
    /// exact project generation and canonical revision captured at drag start.
    DropNativeDevice {
        project_generation: u64,
        revision: u64,
        source: NativeDeviceDropSource,
        track: hex_project::TrackId,
        before: Option<hex_project::DeviceId>,
        replace: Option<hex_project::DeviceId>,
        control: Option<Arc<PluginEffectControl>>,
    },
    AddNativeDevice {
        track: hex_project::TrackId,
        class: hex_engine::NativeDeviceClass,
        type_id: Box<hex_lattice_contract::DeviceTypeId>,
        before: Option<hex_project::DeviceId>,
    },
    ReplaceNativeDevice {
        device: hex_project::DeviceId,
        class: hex_engine::NativeDeviceClass,
        type_id: Box<hex_lattice_contract::DeviceTypeId>,
    },
    /// A picker load follows the captured track/slot through catalog defaults,
    /// preparation, and the exact callback install receipt.
    LoadTrackCatalogDevice {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
        placement: TrackCatalogPlacement,
        control: Arc<PluginEffectControl>,
    },
    CompareDevice {
        owner: preset::Owner,
        expected: hex_project::DeviceVariant,
        action: hex_project::DeviceComparisonAction,
    },
    SamplerEdit(SamplerEdit),
    /// Worker-local continuation after a bounded native callback fence.
    ContinueSamplerEdit,
    /// Patch the latest canonical device state. On resident output this waits
    /// behind the current publication before preparing an edit of its own.
    SetDeviceParameter {
        device: hex_project::DeviceId,
        parameter: hex_lattice_contract::ParameterId,
        value: hex_lattice_contract::ParameterValue,
    },
    Import(PathBuf),
    /// Validate and import an audio file as the project's reference track in one undoable edit.
    ImportReferenceTrack {
        path: PathBuf,
    },
    /// Repeat one single-file import, explicitly recovering the readable whole
    /// frames of a truncated WAV into resident media; see `truncated_import`.
    RecoverTruncatedImport(TruncatedImportRecovery),
    /// Point offline assets at found files as one undoable edit. The files are
    /// decoded on the worker and must match the saved rate and frame count.
    RelinkMedia(BTreeMap<hex_project::AssetId, PathBuf>),
    /// Decode and atomically admit an unassigned original native source.
    ImportDeviceAsset {
        path: PathBuf,
        cancel: Arc<AtomicBool>,
    },
    /// Prepare and publish a loaded new sampler or fill an exact empty sampler.
    LoadFirstSampler {
        request_id: u64,
        project_generation: u64,
        revision: u64,
        target: SamplerLoadTarget,
        path: PathBuf,
        cancel: Arc<AtomicBool>,
    },
    /// Assign an existing admitted original source through the selected consumer transaction.
    AssignSampler {
        track: hex_project::TrackId,
        asset: hex_project::AssetId,
    },
    ImportAudioBatch {
        work: crate::import_batch_decode::AudioBatchWork,
        paths: Vec<PathBuf>,
        destination: AudioBatchDestination,
        context: AudioBatchContext,
        control: Arc<AudioBatchControl>,
        options: crate::import_batch::AudioImportOptions,
        /// A single browser Enter import captured while Arrangement is playing.
        audition_timing: Option<hex_engine::playback::BrowserAuditionTiming>,
    },
    ImportToTrack {
        path: PathBuf,
        track: hex_project::TrackId,
        start: u64,
    },
    ImportToTrackWithOverwrite {
        path: PathBuf,
        track: hex_project::TrackId,
        start: u64,
    },
    ImportToNewTrack {
        path: PathBuf,
        before_track: Option<hex_project::TrackId>,
        start: u64,
    },
    /// FIFO single-file import with an admission-time captured new-track gain.
    ImportToNewTrackWithGain {
        path: PathBuf,
        before_track: Option<hex_project::TrackId>,
        start: u64,
        gain: f32,
    },
    ImportToSession {
        path: PathBuf,
        track: hex_project::TrackId,
        scene: hex_project::SceneId,
    },
    /// Change the current project clock through a prepared history edge.
    ChangeProjectSampleRate {
        project_generation: u64,
        revision: u64,
        choice: ProjectSampleRate,
    },
    /// Select a fresh document mode before any media preparation.
    NewWithAudioMode {
        mode: DocumentAudioMode,
        reservation: Option<SourcePlanReservation>,
    },
    OpenWithAudioMode {
        source: ProjectSource,
        relinks: BTreeMap<hex_project::AssetId, PathBuf>,
        mode: DocumentAudioMode,
        reservation: Option<SourcePlanReservation>,
    },
    Open(PathBuf),
    /// Recovery/relink opens prepare a complete candidate before adoption.
    OpenWith {
        source: ProjectSource,
        relinks: BTreeMap<hex_project::AssetId, PathBuf>,
    },
    Edit(Command),
    /// Bounce selected Arrangement clips or an explicit range. `adoption`
    /// selects new tracks, muted sources or a clip drop (one adoption edit).
    /// At most MAX_CLIPS captured IDs or MAX_TRACKS range rows in the existing
    /// 32-slot FIFO. One synchronous control-worker job; Escape cancels via the
    /// shared control without waiting for that FIFO. No audio/UI thread rendering.
    BounceArrangement {
        project_generation: u64,
        revision: u64,
        target: hex_project::BounceTarget,
        in_place: bool,
        adoption: hex_project::BounceAdoption,
        control: hex_export::ExportControl,
    },
    /// Render individual Arrangement audio clips to an existing browser folder.
    /// This job publishes WAV files without adopting project media.
    CollectBouncedSamples {
        project_generation: u64,
        revision: u64,
        clips: Vec<hex_project::ClipId>,
        directory: PathBuf,
        control: hex_export::ExportControl,
    },
    /// Bounce the exact selected MIDI clip; stale actions and audio-to-MIDI refuse.
    ConvertClip {
        project_generation: u64,
        revision: u64,
        clip: hex_project::ClipId,
        to_audio: bool,
    },
    /// Read one short Arrangement pass through a private runtime. The caller
    /// owns a capacity-one response channel and cancels superseded requests.
    PreviewArrangementRange {
        project_generation: u64,
        revision: u64,
        start: u64,
        end: u64,
        cancel: Arc<std::sync::atomic::AtomicBool>,
        reply: std::sync::mpsc::SyncSender<Result<hex_engine::Audio, String>>,
    },
    /// Scan selected Arrangement audio clips for audible silence and remove
    /// silent regions/clips in one atomic, undoable edit. Stale targets refuse.
    /// When `time_range` is `Some((start, end))`, only each clip's overlap with
    /// `[start, end)` is scanned; portions outside the range remain untouched.
    RemoveClipSilence {
        project_generation: u64,
        revision: u64,
        clips: Vec<hex_project::ClipId>,
        time_range: Option<(u64, u64)>,
        config: crate::remove_silence::SilenceScanConfig,
        action: crate::remove_silence::SilenceAction,
    },
    CopyTimeRange(hex_project::TimeRange),
    CopyClips(Vec<hex_project::ClipId>),
    CutClips(Vec<hex_project::ClipId>),
    CutTimeRange(hex_project::TimeRange),
    /// Paste the worker clipboard. Clip clipboard completions report an
    /// inclusive `Created::Clips` range, including a single birth.
    PasteTimeRange {
        track: hex_project::TrackId,
        frame: u64,
    },
    /// Render the worker clipboard through its source track(s) into one stereo
    /// bounced audio clip and paste it onto `track` at `frame` (`Shift+V`),
    /// overwriting `[frame, frame + span)` while keeping `track`'s devices live.
    PasteBounce {
        project_generation: u64,
        revision: u64,
        track: hex_project::TrackId,
        frame: u64,
        control: hex_export::ExportControl,
    },
    /// Paste the worker clipboard at the live playhead (`'v'`). When playing in
    /// `DocumentAudioMode::Resident`, `audition_timing` arms live onset audition
    /// on the newly pasted resident audio clip so worker latency, backward grid
    /// snapping, and loop wraps do not cut off its onset or tail.
    PasteInPlace {
        track: hex_project::TrackId,
        frame: u64,
        audition_timing: Option<hex_engine::playback::BrowserAuditionTiming>,
    },
    /// Fill a target time selection with the worker clipboard (tiling patterns
    /// or extending continuous looped clips while respecting source tracks).
    PasteTimeRangeInto(hex_project::TimeRange),
    /// Ripple-insert the worker clipboard with the same birth receipt as paste.
    InsertTimeRange {
        track: hex_project::TrackId,
        frame: u64,
    },
    Undo,
    Redo,
    /// Undo a clip split without keeping it for Redo, for a held cut key.
    /// Changes nothing unless that split is still the newest edit at exactly
    /// this revision.
    TakeBackSplit {
        project_generation: u64,
        revision: u64,
    },
    SaveNew(PathBuf),
    /// Ordinary desktop Save. Supply the chosen base only for an untitled
    /// document. Reuse the latest build for one hour, then advance once.
    SaveVersion(BuildTarget),
    /// Save a fresh numbered build with all used sample files in the project.
    /// Only untitled projects supply a chosen path.
    CollectSamples(BuildTarget),
    /// Desktop Save As with project-folder placement and managed samples.
    SaveProjectAs {
        path: PathBuf,
        include_bpm: bool,
        extension_added: bool,
    },
    /// Save the canonical project to a new destination with the matching built-in
    /// parameter preview excluded. The reply carries the published path or refusal.
    /// This never rebinds the current document or completes an ordinary save.
    SaveCommittedParameterCopy {
        path: PathBuf,
        revision: u64,
        key: crate::device_gesture::GestureKey,
        sequence: u64,
        reply: SyncSender<Result<PathBuf, String>>,
    },
    SaveCurrent,
    /// Explicit user consent to lose older-reader compatibility through a schema
    /// upgrade or document growth. Bound to the selected document and project
    /// generation; normal exact-byte file-token checks still apply.
    SaveCurrentWithFormatUpgrade {
        project_generation: u64,
        path: PathBuf,
    },
    /// Save how released automation moves end with the project. A preference:
    /// it marks the project unsaved but adds no Undo step and no audio work.
    SetAutomationWriteStyle {
        project_generation: u64,
        style: hex_project::AutomationWriteStyle,
    },
    /// Save the current project as Hex's default template without rebinding the
    /// active document path or clearing its unsaved state.
    SaveDefaultTemplate,
    /// Remove the saved default template so future new projects start blank.
    ResetDefaultTemplate,
    RestorePlayback {
        generation: u64,
    },
    /// Republish the current canonical sound through ordinary inheritance after
    /// the callback refused it while playing (a latency-layout change). The
    /// caller sends it once the transport is paused, where the engine applies
    /// the new layout at the kept cursor. It is not part of output recovery.
    RepublishPausedPlayback,
    /// Reprepare the current canonical sound after the caller explicitly stops.
    RestoreStoppedPlayback,
    /// Worker-local continuation of the existing stopped restoration request.
    ContinueStoppedPlaybackRestore,
    /// Whole-project Main export: exactly `ExportRange { start: 0, frames: None }`
    /// on Main, default (dithered PCM16) format, create-new, so its causal
    /// length includes declared finite tails.
    Export(PathBuf),
    /// Explicit half-open Arrangement range; worker captures the current revision.
    /// `format` applies to the single file or to every stem file of a batch.
    /// It is a per-request choice and is never saved in the project.
    /// Capture publication policy when the caller confirms the destination, before queuing.
    ExportRange {
        path: PathBuf,
        start: u64,
        frames: Option<u64>,
        signal: hex_export::ExportSignal,
        control: hex_export::ExportControl,
        format: hex_export::ExportFormat,
        publication: ExportPublication,
        options: hex_export::ExportOptions,
    },
}
