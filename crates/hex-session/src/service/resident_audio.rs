//! Ordinary resident preparation and final worker publication inside canonical transactions.
//! Original-bank owners, derived clip PCM and fixed factory/runtime allowances remain distinct.
//! A queue/refusal leaves authored state/history unchanged; accepted offline custody is explicit
//! and never reports a callback-applied revision. No source set or Playback is emitted to UI.
use super::audio_sink::native_sampler::NativeSamplerSources;
use super::*;
use crate::MediaBank;
use hex_engine::native_device_resources::{
    DeviceResourceAdmission, DeviceResourcePhase, PreparedDeviceResources,
};
use std::time::{Duration, Instant};

mod bounce;
pub(super) mod device_insert;
mod documents;
mod prepare;
mod publish;
mod runtime_inputs;
mod session_ops;
pub(super) use bounce::{
    ResidentBounceContext, ResidentBouncePreparation, bounce_arrangement, bounce_clip,
    bounce_history, collect_samples,
};
pub(super) use documents::{
    DecodedDeviceRelinks, ImportPlayback, PreparedDocumentReplacement, PrivateRender,
    adopt_document_snapshot, can_retry_replacement_file_backed, decode_device_relinks,
    decode_relinks, import_file, import_frame_allowance, open_document,
    open_document_with_file_backing, partition_relinks, prepare_bounce_import,
    prepare_document_media, prepare_document_replacement, prepare_document_replacement_with_cancel,
    prepare_import, prepare_import_playback, prepare_private_export, prepare_private_render,
    relink_files, verify_reference_relinks,
};
pub(super) use publish::{
    execute_command, execute_command_timed, execute_command_with_originals, execute_midi_take,
    execute_paste_command, poll_pending,
};
use publish::{
    inherited_runtime, playback_with_loop, runtime_allowance, runtime_allowance_with_loop,
};
pub(super) use runtime_inputs::{LIVE_EXPRESSION_UNSUPPORTED, RequiredInput, RuntimeInputs};

/// Pass-local timing, scoped to the installed submission and this transport run.
#[derive(Clone, Copy)]
pub(super) struct RecordingDelay {
    epoch: u64,
    track: hex_project::TrackId,
    frames: u32,
}

pub(super) struct Snapshot {
    /// Preparation origin is descriptive, not a source or installation proof.
    pub(super) source_origin: ResidentSourceOrigin,
    /// Exact context used to prepare this graph. A retained overlay based on an
    /// older editor revision may still need accounting while it is rebased.
    pub(super) prepared_context: hex_engine::AudioSourceContext,
    /// Latest submission of this exact prepared owner; never an application ACK.
    pub(super) submission: Option<ResidentGraphSubmission>,
    /// First submission of this owner. A seek can submit it again, and only a
    /// callback that stayed before all of them never installed it.
    pub(super) first_submission: Option<ResidentGraphSubmission>,
    /// Applied predecessor named by a saved Loop switch. This can keep a
    /// writer open but cannot prove delivery of the successor's audio.
    pub(super) loop_predecessor: Option<ResidentGraphSubmission>,
    pub(super) recording_delay: Option<RecordingDelay>,
    pub(super) prepared: Arc<PreparedRevision>,
    /// Graph whose foreign programs this one continues. It keeps playing if
    /// the callback refuses this one, so the next edit must continue it too.
    /// Released once this graph is installed.
    pub(super) continues: Option<Arc<PreparedRevision>>,
    pub(super) resources: PreparedDeviceResources,
    pub(super) inputs: RuntimeInputs,
    pub(super) file_sources: Option<ResidentFileSet>,
}
impl Snapshot {
    pub(super) fn record_submission(
        &mut self,
        context: hex_engine::AudioSourceContext,
        acceptance: ResidentPublicationAcceptance,
    ) {
        let next = match acceptance {
            ResidentPublicationAcceptance::Submitted {
                output_identity,
                audio_revision,
            } if context == self.prepared_context
                && output_identity != 0
                && audio_revision != 0 =>
            {
                Some(ResidentGraphSubmission {
                    output_identity,
                    audio_revision,
                    context,
                })
            }
            _ => None,
        };
        if self.submission != next {
            self.submission = next;
        }
        if self.first_submission.is_none_or(|first| {
            next.is_some_and(|next| next.output_identity != first.output_identity)
        }) {
            self.first_submission = next;
        }
    }

    /// Graph that a new edit must continue: this one, unless the callback
    /// refused it and still plays its predecessor.
    pub(super) fn playing_graph(
        &self,
        readiness: ResidentPublicationReadiness,
    ) -> &Arc<PreparedRevision> {
        self.continues
            .as_ref()
            .filter(|_| {
                self.first_submission
                    .is_some_and(|first| first.was_refused(readiness))
            })
            .unwrap_or(&self.prepared)
    }

    fn release_installed_predecessor(&mut self, sink: &mut dyn WorkerAudioSink) {
        if self.continues.is_some()
            && self.submission.is_some_and(|submission| {
                submission.matches_applied(sink.resident_publication_readiness())
            })
        {
            self.continues = None;
        }
    }
    pub(super) fn include_file_sources<'a>(
        &'a self,
        view: DeviceResourceAdmission<'a>,
    ) -> DeviceResourceAdmission<'a> {
        self.file_sources
            .as_ref()
            .map_or(view, |files| files.include_requirements(view))
    }
    fn file_requirements(&self) -> DeviceResourceAdmission<'_> {
        self.include_file_sources(DeviceResourceAdmission::default())
    }
    pub(super) fn admission(&self) -> DeviceResourceAdmission<'_> {
        self.include_file_sources(DeviceResourceAdmission::prepared_on_control(
            &self.resources,
            &self.prepared,
        ))
    }
}

/// Borrowed media/waveform compilation inputs shared by resident snapshot preparation.
pub(super) struct CompileResources<'a> {
    pub(super) media: &'a MediaBank,
    pub(super) table: Arc<hex_devices::SineTable>,
    pub(super) transforms: &'a hex_engine::audio_transform::AudioTransformPreparation,
    pub(super) waveforms: &'a std::cell::RefCell<BTreeMap<hex_project::ClipId, AudioClipWaveform>>,
}

#[derive(Default)]
pub(super) struct PrepareOptions<'a> {
    pub(super) import_cancellation: Option<&'a RequestCancellation>,
    pub(super) gain_recording: Option<hex_project::TrackId>,
    pub(super) tuning_source: Option<(&'a Project, bool)>,
    pub(super) offline: Option<&'a dyn super::OfflineBounceSource>,
    pub(super) is_offline_bounce: bool,
}

/// Borrowed sink, audio context, and resource admission shared by resident transitions.
pub(super) struct ResidentSinkContext<'a> {
    pub(super) context: hex_engine::AudioSourceContext,
    pub(super) sink: &'a mut dyn WorkerAudioSink,
    pub(super) admission: sampler_export::Admission<'a>,
}

/// Publication metadata and policy paired for runtime publication calls.
#[derive(Clone, Copy)]
pub(super) struct PublicationDirective {
    pub(super) metadata: ResidentPublicationMetadata,
    pub(super) policy: ResidentPublicationPolicy,
}

/// Borrowed sink, admission, and publication directive for resident seek/input publication.
pub(super) struct ResidentPublishContext<'a> {
    pub(super) sink: &'a mut dyn WorkerAudioSink,
    pub(super) admission: sampler_export::Admission<'a>,
    pub(super) metadata: ResidentPublicationMetadata,
    pub(super) policy: ResidentPublicationPolicy,
}

/// Borrowed worker event sink and admission context for resident worker helpers.
pub(super) struct ResidentWorkerContext<'a> {
    pub(super) events: &'a mut WorkerEvents,
    pub(super) admission: sampler_export::Admission<'a>,
}

/// Document-opening parameters bundled for resident media preparation.
pub(super) struct OpenDocumentSpec<'a> {
    pub(super) history_capacity: usize,
    pub(super) source: &'a ProjectSource,
    pub(super) relinks: &'a BTreeMap<hex_project::AssetId, PathBuf>,
    pub(super) mode: DocumentAudioMode,
    pub(super) reservation: Option<SourcePlanReservation>,
    pub(super) progress: Option<&'a open_progress::ProjectOpenGuard>,
    pub(super) deferred_cache: Option<&'a mut Vec<worker::cache_warmer::DeferredCacheTask>>,
}

/// Build an export-only graph from captured live plug-in state and private
/// processors. The canonical snapshot remains admitted and is never published
/// or mutated by this preparation.
fn canonical_metadata(
    snapshot: &Snapshot,
    context: hex_engine::AudioSourceContext,
) -> ResidentPublicationMetadata {
    ResidentPublicationMetadata {
        source_origin: ResidentSourceOrigin::Unknown,
        clip_preview: None,
        context,
        device_preview: None,
        tuning_preview: None,
        seek_request: None,
        stopped_restore: false,
        computer_keyboard_request: None,
        gain_recording_track: snapshot.prepared.gain_recording_track(),
        requires_preroll: snapshot.prepared.arrangement_seek_requires_preroll(),
    }
}
pub(super) struct Inputs<'a> {
    pub(super) native_parameter_input: Option<hex_engine::NativeParameterInputTarget>,
    pub(super) native: NativeSamplerSources<'a>,
    pub(super) limits: crate::ResidentNativeReservation,
    max_frames: u64,
    pub(super) shutdown: &'a AtomicBool,
    pub(super) cancel: Option<&'a AtomicBool>,
    pub(super) plugin_effect: Option<&'a PluginEffectControl>,
    pub(super) device_insert_control: Option<&'a PluginEffectControl>,
    pub(super) restoring_plugin_state: bool,
    pub(super) preparing_edit: bool,
    pub(super) reload_plugin_device: Option<u64>,
    pub(super) power_on: Option<ResidentPowerOn>,
    pub(super) running_power_off: Option<ResidentRunningPowerOff>,
    pub(super) hosted_move: Option<audio_sink::ResidentHostedMove>,
    pub(super) stopped_history: bool,
    pub(super) admission: sampler_export::Admission<'a>,
    pub(super) current: Option<&'a Snapshot>,
    pub(super) predecessor: Option<&'a Session>,
    legacy: Vec<&'a hex_engine::Audio>,
}
pub(super) enum PluginParameterCommit {
    Captured {
        device: hex_project::DeviceId,
        capture: Box<PluginParameterCapture>,
    },
    Override(Box<Command>),
}

/// Static track controls that preserve the input, routing and timing of
/// a take. The output must still verify the graph it actually installed.
pub fn is_recording_track_mix(command: &Command) -> bool {
    use hex_project::TrackCommand::*;
    matches!(
        command.as_track(),
        Some(
            Mute { .. }
                | ToggleMute(_)
                | ToggleTracksMute(_)
                | ToggleSolo { .. }
                | ToggleSoloTracks { .. }
                | IsolateSoloTracks { .. }
                | ClearAllSolos
                | ToggleSoloLock { .. }
                | ToggleSoloLockTracks { .. }
                | Gain { .. }
                | GainBy { .. }
                | SetTrackGains { .. }
                | Balance { .. }
                | BalanceBy { .. }
        )
    )
}

#[derive(Clone, Copy)]
enum RecordingChange {
    ToggleLoop,
    TrackMix,
}

enum Transition {
    AutomationPass(Vec<Command>),
    MidiOverdub {
        clip: hex_project::ClipId,
        passes: Vec<hex_project::CapturedNoteBatch>,
    },
    Command(Box<Command>),
    PasteAuditionCommand {
        command: Box<Command>,
        track: hex_project::TrackId,
        frame: u64,
        timing: hex_engine::playback::BrowserAuditionTiming,
    },
    DeviceAutomationTake {
        command: Box<Command>,
        target: super::native_automation_recording::TakePublication,
    },
    PluginParameter(PluginParameterCommit),
    PluginEffect {
        command: Box<Command>,
        control: Arc<PluginEffectControl>,
    },
    History {
        redo: bool,
    },
    MidiCommand(Box<Command>),
    SectionCommand {
        command: Box<Command>,
        cursor: Option<hex_project::BeatTime>,
        section_loop: Option<(hex_project::BeatTime, hex_project::BeatTime)>,
    },
    SectionHistory {
        redo: bool,
        cursor: Option<hex_project::BeatTime>,
        section_loop: Option<(hex_project::BeatTime, hex_project::BeatTime)>,
    },
    BounceHistory {
        redo: bool,
        position: ArrangementEditPosition,
    },
}

#[cfg(test)]
pub(super) mod tests;

fn project_has_vst3_devices(project: &Project) -> bool {
    let is_vst3 = |device: &hex_project::Device| {
        device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID
    };
    project.main_devices().iter().any(is_vst3)
        || project
            .return_tracks()
            .iter()
            .any(|bus| bus.devices().iter().any(is_vst3))
        || project.tracks().iter().any(|track| {
            track.instrument().is_some_and(is_vst3) || track.devices().iter().any(is_vst3)
        })
}
