//! Control worker loop, shared dispatch context, view-state builders and domain routing.
mod barrier;
mod bootstrap;
pub(in crate::service) mod cache_warmer;
mod clip_ops;
mod device_ops;
mod dispatch;
mod document_ops;
pub(super) mod export_worker;
mod live_input;
mod publish;
mod resolve;
mod scheduling;
mod view_state;

use crate::service::*;
#[cfg(test)]
pub(crate) use clip_ops::import;
#[cfg(test)]
pub(crate) use device_ops::arrangement_device_command;
pub(crate) use device_ops::{device_track_command, native_device_name};
use document_ops::tuning_library_directory;
pub(crate) use document_ops::{DocumentHandle, SaveCurrentCommit, bind_new_save, save_document_as};
#[cfg(test)]
pub(crate) use document_ops::{
    TuningLibraryContext, apply_current_save_outcome, run_tuning_library_operation_in,
    run_tuning_library_operation_in_using,
};
#[cfg(test)]
pub(crate) use export_worker::run_export_worker;
pub(crate) use export_worker::{
    ExportWorkerConfig, export_destination_is_original_media, latest_timeline_content_end,
    matches_reserved_paths, run_export_worker_with_recovery,
};
pub(crate) use live_input::{
    TuningInputPublication, TuningInputState, compile, native_playback,
    prepare_tuning_input_publication,
};

/// A same-request gesture barrier may have committed a live parameter or tuning
/// drag just before this request runs. Accept its original revision only across
/// that serialized barrier commit; earlier queued project edits remain stale.
pub(super) fn reconcile_barrier_revision(
    captured_revision: u64,
    revision_before_request: u64,
    current_revision: u64,
) -> u64 {
    if captured_revision == revision_before_request {
        current_revision
    } else {
        captured_revision
    }
}

pub(super) enum ArrangementClipboard {
    Range(Arc<hex_project::RangeClipboard>),
    Clips(Arc<hex_project::ClipClipboard>),
}

/// Document, persistence, recovery, and editing-clipboard state owned by the worker.
pub(super) struct WorkerDocumentState<'a> {
    pub(super) session: Session,
    pub(super) history_capacity: usize,
    pub(super) document_intent: Arc<std::sync::atomic::AtomicU64>,
    pub(super) revision: u64,
    pub(super) unsaved: bool,
    pub(super) project_generation: u64,
    pub(super) state: Arc<ViewState>,
    pub(super) document: Option<DocumentHandle>,
    pub(super) media_base: Option<PathBuf>,
    pub(super) recovery: Option<PathBuf>,
    pub(super) journal: Option<hex_storage::Journal>,
    pub(super) recovery_tracker: recovery::RecoveryTracker,
    pub(super) range_clipboard: Option<ArrangementClipboard>,
    pub(super) track_clipboard: Option<Arc<hex_project::TrackClipboard>>,
    pub(super) device_clipboard: Option<Arc<hex_project::DeviceClipboard>>,
    pub(super) automation_locked: Arc<AtomicBool>,
    pub(super) auto_color_group_tracks: Arc<AtomicBool>,
    pub(super) defaults_root: Option<&'a Path>,
}

/// Compiled audio, resident preview, import decode, and live-input state owned by the worker.
pub(super) struct WorkerMediaState {
    pub(super) midi_preview: Arc<hex_engine::MidiArrangementPreview>,
    pub(super) resident_seek: Option<resident_seek::Lane>,
    pub(super) compiled: Option<(u64, Arc<PreparedRevision>)>,
    pub(super) current_sources: Option<hex_engine::native_device_resources::ControlSamplerSources>,
    pub(super) resident_snapshot: Option<resident_audio::Snapshot>,
    pub(super) resident_preview: Option<resident_preview::Preview>,
    pub(super) import_decode: truncated_import::ImportDecode,
    pub(super) keyboard_activation: Option<(
        u64,
        u64,
        hex_project::TrackId,
        Arc<hex_live_input::ComputerKeyboardInput>,
    )>,
    pub(super) keyboard_tuning_hint:
        Option<hex_engine::live_keyboard_runtime::ComputerKeyboardTuningHint>,
    pub(super) audition_activation: Option<Arc<hex_engine::tuning_audition::TuningAuditionInput>>,
    pub(super) live_expression: Option<Arc<hex_engine::live_expression::LiveExpressionInput>>,
}

/// Active device/tuning gestures and in-flight device mutations owned by the worker.
pub(super) struct WorkerDeviceState<'a> {
    pub(super) device_gesture: GestureMachine,
    pub(super) tuning_gesture: TuningGestureMachine,
    pub(super) pending_sampler_parameter: Option<SamplerEdit>,
    pub(super) pending_plugin_effect: Option<plugin_effect::Pending>,
    pub(super) pending_device_insert: Option<resident_audio::device_insert::Pending>,
    pub(super) pending_stopped_restore: Option<hex_engine::AudioSourceContext>,
    pub(super) comparison_binding: &'a Option<ComparisonAudioBinding>,
}

/// Worker request/event channels, export lane, and automation recording lanes.
pub(super) struct WorkerIoState<'a> {
    pub(super) requests: Receiver<QueuedRequest>,
    pub(super) events: WorkerEvents,
    pub(super) export_lane: ExportLane,
    pub(super) native_automation_take: native_automation_recording::Lane,
    pub(super) plugin_recording: plugin_recording::State,
    pub(super) cache_warmer: cache_warmer::CacheWarmer,
    pub(super) open_progress: &'a Arc<open_progress::ProjectOpenTracker>,
    pub(super) adopted_device_draft:
        &'a Option<(PathBuf, native_automation_recording::TakePublication)>,
}

/// Long-lived worker state and borrowed request context carried across dispatch,
/// decomposed into four cohesive subsystem owners.
pub(super) struct WorkerState<'a> {
    pub(super) doc: WorkerDocumentState<'a>,
    pub(super) media: WorkerMediaState,
    pub(super) devices: WorkerDeviceState<'a>,
    pub(super) io: WorkerIoState<'a>,
}

/// Canonical project revision, created-item selection, and cut-clipboard outputs
/// shared by any mutating request family.
#[derive(Default)]
pub(super) struct CanonicalOutcome {
    pub(super) replacement_revision: Option<Arc<PreparedRevision>>,
    pub(super) replacement_sources:
        Option<Option<hex_engine::native_device_resources::ControlSamplerSources>>,
    pub(super) installed_verified_source: Option<Arc<CanonicalAudioSourceSnapshot>>,
    pub(super) comparison_changed: bool,
    pub(super) project_replaced: bool,
    pub(super) created: Option<Created>,
    pub(super) cut_clipboard: Option<Arc<hex_project::TrackClipboard>>,
    pub(super) cut_device_clipboard: Option<Arc<hex_project::DeviceClipboard>>,
    pub(super) failed_plugin_publication_confirmed: bool,
    pub(super) resident_edit_source_unavailable: Option<hex_engine::AudioSourceContext>,
}

/// Gesture protocol acknowledgements, preview artifacts, and non-canonical
/// playback restoration that can run during admission barriers, dispatch, or
/// post-dispatch gesture rebase alongside any domain request.
#[derive(Default)]
pub(super) struct PlaybackPreviewOutcome {
    pub(super) gesture_ack: Option<GestureAck>,
    pub(super) gesture_request: bool,
    pub(super) tuning_gesture_ack: Option<TuningGestureAck>,
    pub(super) tuning_gesture_request: bool,
    pub(super) gesture_protocol_ack: bool,
    pub(super) preview_prepared: Option<Arc<PreparedRevision>>,
    pub(super) preview_project: Option<Arc<Project>>,
    pub(super) restore_prepared: Option<Arc<PreparedRevision>>,
    pub(super) live_input_playback: Option<Playback>,
    pub(super) tuning_input_publication: Option<TuningInputPublication>,
}

/// Asynchronous background-lane completions that may fire during admission,
/// dispatch, or post-dispatch cleanup alongside another request family.
#[derive(Default)]
pub(super) struct AsyncLaneCompletions {
    pub(super) plugin_effect_complete: Vec<PluginEffectCompletion>,
    pub(super) sampler_edit_complete: Option<u64>,
    pub(super) stopped_playback_restore_complete: bool,
    pub(super) stopped_playback_restore_cancelled: bool,
}

/// Builtin/staged device-insert proposal, confirmation, and completion fields.
#[derive(Default)]
pub(super) struct DeviceInsertOutcomePayload {
    pub(super) proposal: Option<Arc<PluginEffectControl>>,
    pub(super) proposal_accepted: bool,
    pub(super) confirmation: Option<DeviceInsertConfirmation>,
    pub(super) complete: Option<DeviceInsertCompletion>,
}

/// Read-only plugin parameter query and conversion results.
pub(super) enum PluginQueryOutcome {
    Parameters(PluginParameterResult),
    ParameterConversion(PluginParameterConversionResult),
}

/// Clip, MIDI take, audio batch, and clip-duplicate receipts.
pub(super) enum ClipOutcome {
    MidiTake(MidiTakeCompletion),
    AudioBatch {
        complete: Option<Arc<AudioBatchControl>>,
        failure: Option<AudioBatchMemberFailure>,
    },
    DuplicateComplete,
}

/// Live-input, resident seek, and playback-restore receipts.
pub(super) enum LiveInputOutcome {
    SeekSubmitted,
    ComputerKeyboard {
        request_id: u64,
    },
    TuningAudition(Arc<hex_engine::tuning_audition::TuningAuditionInput>),
    LiveExpression {
        input: Arc<hex_engine::live_expression::LiveExpressionInput>,
        note_only: bool,
    },
    RestorePlayback {
        generation: u64,
    },
}

/// Document lifecycle, save, export, and tuning-library receipts.
pub(super) enum DocumentOutcome {
    OpenComplete,
    Save { confirmation_required: bool },
    ExportJob(Box<ExportJob>),
    ExportCompletion(ExportEvent),
    TuningLibrary(TuningLibraryResult),
}

/// Request-family-specific typed outcome payload. Mutually exclusive across
/// request families; cross-cutting canonical commits, gesture/preview state,
/// and async lane completions live beside this payload on [`RequestOutcome`].
#[derive(Default)]
pub(super) enum OutcomePayload {
    #[default]
    None,
    DeviceInsert(DeviceInsertOutcomePayload),
    PluginQuery(PluginQueryOutcome),
    Clip(ClipOutcome),
    LiveInput(LiveInputOutcome),
    Document(DocumentOutcome),
}

/// Per-request outcome, acknowledgement, and publication fields grouped by
/// lifecycle owner and request family.
#[derive(Default)]
pub(super) struct RequestOutcome {
    pub(super) status: Option<String>,
    pub(super) error: Option<String>,
    pub(super) request_complete: bool,
    pub(super) canonical: CanonicalOutcome,
    pub(super) playback: PlaybackPreviewOutcome,
    pub(super) async_lanes: AsyncLaneCompletions,
    pub(super) payload: OutcomePayload,
}

impl RequestOutcome {
    pub(super) fn new(request_complete: bool) -> Self {
        Self {
            request_complete,
            ..Self::default()
        }
    }

    pub(super) fn with_device_insert(
        &mut self,
        update: impl FnOnce(&mut DeviceInsertOutcomePayload),
    ) {
        let mut insert = match std::mem::take(&mut self.payload) {
            OutcomePayload::DeviceInsert(existing) => existing,
            _ => DeviceInsertOutcomePayload::default(),
        };
        update(&mut insert);
        self.payload = OutcomePayload::DeviceInsert(insert);
    }

    pub(super) fn device_insert_proposal(&self) -> Option<&Arc<PluginEffectControl>> {
        match &self.payload {
            OutcomePayload::DeviceInsert(insert) => insert.proposal.as_ref(),
            _ => None,
        }
    }

    pub(super) fn take_device_insert_proposal(&mut self) -> Option<Arc<PluginEffectControl>> {
        match &mut self.payload {
            OutcomePayload::DeviceInsert(insert) => insert.proposal.take(),
            _ => None,
        }
    }

    pub(super) fn midi_take_mut(&mut self) -> Option<&mut MidiTakeCompletion> {
        match &mut self.payload {
            OutcomePayload::Clip(ClipOutcome::MidiTake(completion)) => Some(completion),
            _ => None,
        }
    }

    pub(super) fn audio_batch_control(&self) -> Option<&Arc<AudioBatchControl>> {
        match &self.payload {
            OutcomePayload::Clip(ClipOutcome::AudioBatch { complete, .. }) => complete.as_ref(),
            _ => None,
        }
    }
}

pub(super) struct WorkerDispatch<'a> {
    pub(super) meta: &'a mut RequestMeta,
    pub(super) worker: WorkerState<'a>,
    pub(super) outcome: RequestOutcome,
}

pub(in crate::service) use scheduling::defers_behind_resident_publication;
use scheduling::{PendingExportEvents, control_lanes_pending, is_section_copy, is_track_switch};
pub(crate) use view_state::preview_view_state;
use view_state::{view_state, view_state_bound};

/// Long-lived worker loop owner split across channels (`events`, `requests`) and
/// mutable session/audio/recovery state (`core`) so control-poll closures can
/// borrow `core` disjointly from `events`.
struct WorkerLoop {
    pub(super) events: WorkerEvents,
    pub(super) requests: Receiver<QueuedRequest>,
    pub(super) export_events: SyncSender<ExportEvent>,
    pub(super) track_switch_views: track_switch_views::Sender,
    pub(super) arrangement_edit_views: arrangement_edit_views::Sender,
    pub(super) clip_audition: Arc<clip_audition::Mailbox>,
    pub(super) open_progress: Arc<open_progress::ProjectOpenTracker>,
    pub(super) worker_diagnostics: Arc<diagnostics::Hooks>,
    pub(super) core: WorkerLoopCore,
}

/// Persistent document, revision, clipboard, and recovery state owned by [`WorkerLoopCore`].
struct CoreDocumentState {
    session: Session,
    history_capacity: usize,
    document_intent: Arc<std::sync::atomic::AtomicU64>,
    revision: u64,
    unsaved: bool,
    project_generation: u64,
    state: Arc<ViewState>,
    document: Option<DocumentHandle>,
    media_base: Option<PathBuf>,
    recovery: Option<PathBuf>,
    journal: Option<hex_storage::Journal>,
    recovery_tracker: recovery::RecoveryTracker,
    range_clipboard: Option<ArrangementClipboard>,
    track_clipboard: Option<Arc<hex_project::TrackClipboard>>,
    device_clipboard: Option<Arc<hex_project::DeviceClipboard>>,
    automation_locked: Arc<AtomicBool>,
    auto_color_group_tracks: Arc<AtomicBool>,
    pending_recovery_notifications: Vec<recovery::CompletedCheckpoint>,
}

/// Persistent audio compilation, resident playback, live-input, and audition state owned by [`WorkerLoopCore`].
struct CoreMediaState {
    midi_preview: Arc<hex_engine::MidiArrangementPreview>,
    resident_seek: Option<resident_seek::Lane>,
    compiled: Option<(u64, Arc<PreparedRevision>)>,
    current_sources: Option<hex_engine::native_device_resources::ControlSamplerSources>,
    resident_snapshot: Option<resident_audio::Snapshot>,
    resident_preview: Option<resident_preview::Preview>,
    keyboard_activation: Option<(
        u64,
        u64,
        hex_project::TrackId,
        Arc<hex_live_input::ComputerKeyboardInput>,
    )>,
    keyboard_tuning_hint: Option<hex_engine::live_keyboard_runtime::ComputerKeyboardTuningHint>,
    audition_activation: Option<Arc<hex_engine::tuning_audition::TuningAuditionInput>>,
    live_expression: Option<Arc<hex_engine::live_expression::LiveExpressionInput>>,
    clip_audition_lane: clip_audition::Lane,
    verified_clip_audition_lane: clip_audition::VerifiedLane,
    verified_gain_lane: clip_audition::VerifiedGainLane,
    verified_play_start_lane: clip_audition::VerifiedPlayStartLane,
}

/// Persistent device/tuning gesture and pending device-operation state owned by [`WorkerLoopCore`].
struct CoreDeviceState {
    device_gesture: GestureMachine,
    tuning_gesture: TuningGestureMachine,
    pending_sampler_parameter: Option<SamplerEdit>,
    pending_plugin_effect: Option<plugin_effect::Pending>,
    pending_device_insert: Option<resident_audio::device_insert::Pending>,
    pending_stopped_restore: Option<hex_engine::AudioSourceContext>,
}

/// Persistent asynchronous export and recording lane state owned by [`WorkerLoopCore`].
struct CoreLaneState {
    export_lane: ExportLane,
    native_automation_take: native_automation_recording::Lane,
    plugin_recording: plugin_recording::State,
    cache_warmer: cache_warmer::CacheWarmer,
    recording_barrier: recording_barrier::State,
    pending_export_events: PendingExportEvents,
}

/// Persistent session, playback, gesture, and pending-lane state owned by [`WorkerLoop`].
struct WorkerLoopCore {
    doc: CoreDocumentState,
    media: CoreMediaState,
    devices: CoreDeviceState,
    lanes: CoreLaneState,
}

/// Per-request metadata carried across admission, source resolution, barrier, dispatch, and publication.
pub(super) struct RequestMeta {
    pub(super) request_document_intent: u64,
    pub(super) open_token: Option<u64>,
    pub(super) suppress_request_complete: bool,
    pub(super) revision_before_request: u64,
    pub(super) save_correlation: Option<SaveCorrelation>,
    pub(super) defaults_directory: Option<Arc<PathBuf>>,
    pub(super) recording_barrier_completion: Option<recording_barrier::Completion>,
    pub(super) publication_wait_failure: Option<&'static str>,
    pub(super) retiring_editor_replacement_failure: Option<&'static str>,
    pub(super) repeated_device_insert: bool,
    pub(super) loading_track_catalog: bool,
    pub(super) replacing_catalog_instrument: bool,
    pub(super) time_range_copy: bool,
    pub(super) track_switch_request: bool,
    pub(super) midi_note_update: bool,
    pub(super) locator_add: bool,
    pub(super) arrangement_paste: bool,
    pub(super) arrangement_duplicate: bool,
    pub(super) seek_intent: Option<ResidentArrangementSeekIntent>,
    pub(super) rate_transition: Option<project_rate::Transition>,
    pub(super) private_sampler: bool,
    pub(super) plugin_parameter_observation: bool,
    pub(super) bounce_complete: Option<hex_export::ExportControl>,
    pub(super) import_decode: truncated_import::ImportDecode,
    pub(super) device_automation_take_complete: Option<DeviceAutomationTakeCompletion>,
    pub(super) adopted_device_draft:
        Option<(PathBuf, native_automation_recording::TakePublication)>,
    pub(super) failed_plugin_adoption: Option<plugin_recording::RecoveryAdoption>,
    pub(super) comparison_binding: Option<ComparisonAudioBinding>,
    pub(super) sampler_load_complete: Option<SamplerLoadCompletion>,
    pub(super) pending_unit_originals: Vec<(hex_project::AssetId, hex_media::DecodedAudio)>,
}

/// Combined per-request metadata and mutable outcome scratch.
struct RequestExecution {
    pub(super) meta: RequestMeta,
    pub(super) outcome: RequestOutcome,
}

/// Startup dependencies passed to [`run_worker`] and [`WorkerLoop::new`].
pub(super) struct WorkerInit {
    pub(super) session: Session,
    pub(super) history_capacity: usize,
    pub(super) requests: Receiver<QueuedRequest>,
    pub(super) document_intent: Arc<std::sync::atomic::AtomicU64>,
    pub(super) events: WorkerEvents,
    pub(super) export_lane: ExportLane,
    pub(super) export_events: SyncSender<ExportEvent>,
    pub(super) recovery: Option<PathBuf>,
    pub(super) resident_seek: Option<resident_seek::Lane>,
    pub(super) track_switch_views: track_switch_views::Sender,
    pub(super) arrangement_edit_views: arrangement_edit_views::Sender,
    pub(super) clip_audition: Arc<clip_audition::Mailbox>,
    pub(super) automation_locked: Arc<AtomicBool>,
    pub(super) auto_color_group_tracks: Arc<AtomicBool>,
    pub(super) open_progress: Arc<open_progress::ProjectOpenTracker>,
}

pub(super) fn run_worker(init: WorkerInit) {
    let mut worker = WorkerLoop::new(init);
    if !worker.bootstrap_initial_event() {
        return;
    }
    while let Some(queued) = worker.next_queued_request() {
        let (request, mut exec) = match worker.admit_and_fence_request(queued) {
            barrier::AdmissionStep::Admitted(admitted) => *admitted,
            barrier::AdmissionStep::Skip => continue,
            barrier::AdmissionStep::Shutdown => break,
        };
        let (request, resolution_failure) = worker.resolve_source_bound_edit(request, &mut exec);
        let barrier_failure =
            worker.preflight_and_finalize_gesture_barrier(&request, resolution_failure, &mut exec);
        let (mut next_worker, exec, flow) =
            worker.dispatch_domain_request(request, barrier_failure, exec);
        if flow.is_break() {
            worker = next_worker;
            continue;
        }
        if !next_worker.publish_and_deliver(exec) {
            worker = next_worker;
            break;
        }
        worker = next_worker;
    }
    worker.flush_recovery_on_exit();
    if worker
        .core
        .lanes
        .pending_export_events
        .flush(&worker.export_events)
    {
        worker.events.wake_ui();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_export_event(revision: u64, name: &str, message: &str) -> ExportEvent {
        ExportEvent {
            revision,
            path: PathBuf::from(name),
            result: Err(ExportFailure::from(message)),
        }
    }

    #[test]
    fn pending_export_events_preserves_fifo_delivery_when_capacity_one_channel_is_full() {
        let (tx, rx) = mpsc::sync_channel::<ExportEvent>(EXPORT_EVENT_CAPACITY);
        // Simulate an unread prior export completion occupying the capacity-1 channel.
        tx.try_send(sample_export_event(1, "first.wav", "first"))
            .expect("prefill capacity-1 slot");

        let mut pending = PendingExportEvents::default();
        pending.push_and_flush(sample_export_event(2, "second.wav", "rejected"), &tx);
        pending.push_and_flush(sample_export_event(3, "third.wav", "completed"), &tx);
        assert!(!pending.is_empty());

        let first = rx.try_recv().expect("first event");
        assert_eq!(first.revision, 1);
        pending.flush(&tx);
        assert!(!pending.is_empty());

        let second = rx.try_recv().expect("second event delivered after drain");
        assert_eq!(second.revision, 2);
        pending.flush(&tx);
        assert!(pending.is_empty());

        let third = rx.try_recv().expect("third event delivered after drain");
        assert_eq!(third.revision, 3);
    }

    #[test]
    fn pending_export_events_clears_on_disconnected_receiver() {
        let (tx, rx) = mpsc::sync_channel::<ExportEvent>(EXPORT_EVENT_CAPACITY);
        tx.try_send(sample_export_event(1, "first.wav", "first"))
            .expect("prefill");
        let mut pending = PendingExportEvents::default();
        pending.push_and_flush(sample_export_event(2, "second.wav", "second"), &tx);
        assert!(!pending.is_empty());

        drop(rx);
        pending.flush(&tx);
        assert!(pending.is_empty());
    }

    #[test]
    fn service_delivers_second_synchronous_export_failure_when_first_event_is_unread() {
        let service = Service::new(48_000, 8, 1_024 * 1_024).expect("service");
        let _initial = service
            .events
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("initial event");

        // Trigger two synchronous export rejections (empty project has no timeline audio)
        // before draining export_events so the capacity-1 channel is full on the second one.
        service
            .submit(Request::Export(PathBuf::from("first-empty.wav")))
            .expect("submit first");
        let _first_reply = service
            .events
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("first reply");

        // Simulate the background export worker clearing export_busy while the
        // first ExportEvent is still unread in the capacity-1 export_events channel.
        service.export_busy.store(false, Ordering::Release);

        service
            .submit(Request::Export(PathBuf::from("second-empty.wav")))
            .expect("submit second");
        let _second_reply = service
            .events
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("second reply");

        let first_export = service
            .export_events
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("first export event");
        assert_eq!(first_export.path, PathBuf::from("first-empty.wav"));
        assert!(first_export.result.is_err());

        let second_export = service
            .export_events
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("second export event must not be dropped when channel was full");
        assert_eq!(second_export.path, PathBuf::from("second-empty.wav"));
        assert!(second_export.result.is_err());
    }

    #[test]
    fn track_switch_classification_matches_mute_and_solo_commands() {
        let mut session = Session::new(48_000, 4, 0).expect("session");
        let (hex_project::Created::Track(track), _) = session
            .command_prepared_revision(
                Command::from(hex_project::TrackCommand::AddTrack {
                    name: "audio".into(),
                }),
                None,
            )
            .expect("track")
        else {
            panic!("expected track");
        };
        assert!(is_track_switch(&Command::from(
            hex_project::TrackCommand::ToggleMute(track)
        )));
        assert!(!is_track_switch(&Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "other".into()
            }
        )));
    }
}
