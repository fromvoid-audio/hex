//! Source-bound effect preparation and borrowed graph processing on the existing
//! copied transport. Native ABI/child custody stays in hex-plugin-host; joining
//! worker custody stays in plugin_worker. These constructor pairs are resources,
//! not Root/publication admission. The output owner must retain the matching
//! workers through actual callback terminal return and final control disposal.
//! No canonical edits, defaults, scheduler or native DSP runs here on callback.
use crate::plugin_worker::{NativeWorker, NativeWorkerStartFailure};
use hex_lattice::{
    ProcessorChainOwner, ProcessorInstanceIdentity, foreign::ForeignModulationSamples,
    foreign::ForeignNote, foreign::ForeignNoteKind, foreign::ForeignProcessorNode,
    foreign::ForeignProcessors, foreign::PreparedForeignProcessor,
};
use hex_lattice_contract::{
    DeviceContractError, ForeignProcessorBinding as Binding, MAX_FOREIGN_AUTOMATION_TARGETS,
    NativeDeviceState,
};
use hex_plugin_host::{
    Error,
    native::Prepared,
    transport::{
        AcceptedManualParameter, AuthoredSegment, Callback, EffectSegmentOrigins, Fault,
        InputEvents, MAX_FRAMES, ManualParameterOrigin, MidiEvent, ProcessTiming, SegmentTiming,
    },
};

pub use hex_plugin_host::clap::{ClapRestore, InstalledClapSource};
pub use hex_plugin_state::clap as clap_state;
mod clap;
pub use clap::{ClapEffect, ClapEffectDefinition};
mod automation;
pub use automation::AuthoredSelection;
mod bypass;
mod callback_endpoint;
/// Accepted dry audio in playback order, split where the delay ring wraps.
pub(crate) type CommittedDry<'a> = (&'a [hex_engine::Frame], &'a [hex_engine::Frame]);
mod definition;
mod prepare;
mod segment;
pub(crate) use segment::SegmentInput;
mod tail;
mod transport;
pub use definition::{
    NativeEffectDefinition, PoweredOffEffect, RetainedTrackEffectSource, UnavailableEffect,
};
use prepare::renewal_preserves_state_authority;
use transport::EffectTransport;
mod hosting;
mod offline_preparation;
pub use offline_preparation::OfflineEffectPreparation;
pub(crate) mod manual_base_capture;
pub use hex_lattice_contract::ForeignProcessorBinding as EffectBinding;
pub use hex_plugin_host::native::StartupTimings as EffectStartupTimings;
pub use hex_plugin_host::protocol::{
    Presentation as EffectPresentationReceipt, PresentationPlan as EffectPresentationPlan,
};
pub use hosting::{
    BeginEffectRequest, EffectPresentation, EffectSelection, Hosting, OfflineEffectRequest,
    PluginProfile,
};
pub(crate) use manual_base_capture::BaseCaptureSource;
pub use manual_base_capture::{ManualBaseCapture, ManualBaseCaptureError};
mod canonical_bases;
pub use canonical_bases::{CanonicalBasesCapture, CapturedCanonicalBases};
mod control;
mod parameter_extension;
mod state_approval;
pub(crate) use control::{NativeEffectControl, NativeEffectReference};
mod source_metadata;
pub use source_metadata::EffectSourceMetadata;
mod callbacks;
pub use callbacks::NativeEffectCallbacks;
pub(crate) use callbacks::{NativeEffectCycle, NativeEffectEntry};

#[derive(Clone)]
struct Configuration {
    identity: ProcessorInstanceIdentity,
    binding: Binding,
    sample_rate: u32,
    state: NativeDeviceState,
    prepared: PreparedForeignProcessor,
    authored: automation::SourceCapabilities,
    dense_raw_id: Option<u32>,
    manual_persistence: state_approval::ManualPersistenceTracker,
    program_revision: std::num::NonZeroU64,
    state_verifier: Option<hex_lattice_contract::Vst3StateVerifier>,
}

impl Configuration {
    fn matches_processing_state(&self, state: &NativeDeviceState) -> bool {
        self.state_verifier
            .is_some_and(|verifier| verifier.approves_processing(state))
            || state.processing_eq(&self.state)
    }

    fn reserve_program_revision_on_control(
        &mut self,
    ) -> Result<std::num::NonZeroU64, &'static str> {
        let next = self
            .program_revision
            .get()
            .checked_add(1)
            .and_then(std::num::NonZeroU64::new)
            .ok_or("native automation program revisions exhausted")?;
        self.program_revision = next;
        Ok(next)
    }
}

struct NativeEffectInner {
    worker: NativeWorker,
    source_metadata: EffectSourceMetadata,
    state_authority: hex_lattice_contract::Vst3StateAuthority,
    canonical_state_data_bytes: usize,
}

/// One actually prepared native source and its exact constructor-paired queues.
/// Borrow this owner during graph preparation; split only when transferring the
/// worker and callback to the output's respective existing custody owners.
pub struct NativeEffect {
    inner: Box<NativeEffectInner>,
    callback: NativeEffectCallback,
}

/// Original-source facts retained by Root or private offline preparation while
/// the same SDK lease renews.
/// No copied metadata or external caller can construct this authority packet.
pub(crate) struct NativeEffectRenewal {
    binding: Binding,
    identity: ProcessorInstanceIdentity,
    sample_rate: u32,
    prepared: PreparedForeignProcessor,
    authored: automation::SourceCapabilities,
    dense_raw_id: Option<u32>,
    unpersisted: state_approval::UnpersistedParameters,
    state_authority: hex_lattice_contract::Vst3StateAuthority,
    canonical_state: NativeDeviceState,
}

/// Listed constructor backing of the original unsplit effect. Inline effect
/// storage belongs to the host cell. When the configuration state aliases the
/// actual worker source's restored/captured payload, it adds one handle and
/// zero separate payload bytes; when a live-move worker restores a captured
/// runtime state while retaining a distinct canonical project state, those
/// separate payload bytes are listed in `canonical_state_data_bytes`. Copied
/// source paths/digests add listed control DATA and no shared handles;
/// temporary query copies belong to their caller. Diagnostics and
/// construction/exchange peaks remain separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeEffectStorage {
    pub worker: crate::plugin_worker::NativeWorkerStorage,
    pub dry_data_bytes: usize,
    pub source_metadata_data_bytes: usize,
    pub canonical_state_data_bytes: usize,
    pub state_alias_handles: usize,
}

impl NativeEffectStorage {
    pub fn data_bytes(&self) -> Option<usize> {
        self.worker
            .data_bytes
            .checked_add(self.dry_data_bytes)?
            .checked_add(self.source_metadata_data_bytes)?
            .checked_add(self.canonical_state_data_bytes)
    }

    pub fn shared_handle_bound(&self) -> Option<usize> {
        self.worker
            .shared_handle_bound
            .checked_add(self.state_alias_handles)
    }
}

struct NativeEffectCallbackInner {
    configuration: Configuration,
    transport: EffectTransport,
    callback_clock: crate::callback_clock::CallbackClock,
    input: [[f32; 2]; MAX_FRAMES],
    dry_output: [[f32; 2]; MAX_FRAMES],
    dry: Vec<[f32; 2]>,
    dry_cursor: usize,
    concealed_output: bool,
    tail: tail::TailDrain,
    bypass: bypass::BypassMix,
    // Exclusive performance-frame end of the last staged Return bypass PCM.
    // The endpoint entry exposes it only after the physical callback accepts.
    return_bypass_frame: Option<std::num::NonZeroU64>,
    // Validated segment-relative MIDI output events emitted during the current
    // callback, preserving Note-Off / release events under ring overflow.
    output_events: segment::OutputMidiQueue,
    // Reusable scratch buffer for raw segment MIDI replies, avoiding per-call
    // stack zero-initialization on the audio callback.
    raw_output_events: hex_plugin_host::transport::Events,
}

/// One source's callback endpoint and aligned dry history. All storage is
/// allocated on control. Move/return this through the output's real carrier;
/// never finally destroy it or the matching worker on the callback lane.
pub struct NativeEffectCallback {
    inner: Box<NativeEffectCallbackInner>,
}

#[cfg(test)]
mod unit_tests;

crate::include_vst3_sdk_tests! {
    #[cfg(test)]
    #[path = "../tests/native_vst3_sdk/plugin_effects.rs"]
    mod tests;

    #[cfg(test)]
    #[path = "../tests/native_vst3_sdk/plugin_effects_dense.rs"]
    mod dense_tests;
}
