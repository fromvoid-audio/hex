//! Preparation-only Arrangement and opt-in sealed Session/revision assembly.
//! Not a storage-complete graph, publication admission or lifetime authority.
//! The audio host must retain this custody through cancellation and abandonment.
use crate::audio_only_inputs::*;
mod arrangement_clips;
pub(crate) use arrangement_clips::sampler_workspace_bound;
mod storage;
pub(crate) mod transformed;
pub(crate) use arrangement_clips::ArrangementClips;
pub(crate) use transformed::transformed_audio_quote;
#[cfg(test)]
#[path = "session_inventory_assembly_tests.rs"]
mod assembly_tests;
#[cfg(test)]
#[path = "session_audio_preparation_tests.rs"]
mod session_source_tests;
#[cfg(test)]
#[path = "session_shared_preparation_tests.rs"]
mod shared_tests;
#[cfg(test)]
#[path = "session_structure_preparation_tests.rs"]
mod structure_tests;
#[cfg(test)]
#[path = "session_tempo_preparation_tests.rs"]
mod tempo_tests;
pub use arrangement_clips::{
    ArrangementClipCapacity, ArrangementRootCapacity,
    returns::{ArrangementReturnCapacity, ArrangementReturnMetadata, ReturnFeedCapacity},
    tracks::{ArrangementTrackCapacity, ArrangementTrackMetadata},
};
#[cfg(test)]
mod arrangement_clip_tests;
mod construct;
mod lifecycle;
mod reserve;
#[cfg(test)]
mod tests;
use std::{
    any::Any,
    mem,
    panic::{AssertUnwindSafe, catch_unwind},
};

pub(crate) fn validate_constructor_project(
    project: &hex_project::Project,
) -> Result<(), AudioStorageError> {
    validate_constructor_project_with_effects(project, None)
}
pub(crate) fn validate_constructor_project_with_effects(
    project: &hex_project::Project,
    effects: Option<&hex_lattice::NativeDeviceRegistry<'_>>,
) -> Result<(), AudioStorageError> {
    crate::device_modulation::validate_source_owners(project)
        .map_err(|_| AudioStorageError::UnsupportedGraph)?;
    // Bound suffixes use the ordinary receiver publication, whose recipe owns
    // the source program. The sealed root does not retain these recipes.
    if project.native_sources().iter().any(|source| {
        source.receiver().is_some()
            && source
                .post_instrument_effects()
                .iter()
                .any(|effect| !effect.modulation().is_empty())
    }) {
        return Err(AudioStorageError::UnsupportedGraph);
    }
    let supported = |d: &hex_project::Device| {
        d.state().asset_references().is_empty()
            && (d.state().type_id() == hex_devices::utility::UTILITY_TYPE_ID
                || effects.is_some_and(|r| r.definition(d.state().type_id()).is_some()))
    };
    if effects.is_some()
        && project
            .tracks()
            .iter()
            .flat_map(|t| t.devices())
            .chain(project.return_tracks().iter().flat_map(|r| r.devices()))
            .chain(project.main_devices())
            .any(|d| !supported(d))
    {
        return Err(AudioStorageError::UnsupportedGraph);
    }
    let sampler = if effects.is_some() {
        crate::native_device_resources::current_sampler::validate_project_with_effects(
            project, true,
        )?
    } else {
        crate::native_device_resources::current_sampler::validate_project(project)?
    };
    if sampler {
        crate::gain_envelope::validate_project(project)
            .map_err(|_| AudioStorageError::UnsupportedGraph)?;
        return Ok(());
    }
    if project.tracks().iter().any(|t| {
        t.devices().iter().any(|d| !supported(d))
            || t.instrument().is_some()
            || !t.midi_clips().is_empty()
    }) || project
        .return_tracks()
        .iter()
        .any(|t| t.devices().iter().any(|d| !supported(d)))
        || project.main_devices().iter().any(|d| !supported(d))
    {
        return Err(AudioStorageError::UnsupportedGraph);
    }
    if effects.is_none()
        && (!project.main_devices().is_empty()
            || project
                .return_tracks()
                .iter()
                .any(|r| !r.devices().is_empty()))
    {
        return Err(AudioStorageError::UnsupportedGraph);
    }
    // Authored feeds use rooted graph custody. Stream demand independently
    // checks its supported source and routing class.
    if !project.midi_routes().is_empty()
        || project
            .tracks()
            .iter()
            .any(|track| !track.gain_lane().spans().is_empty())
    {
        return Err(AudioStorageError::UnsupportedGraph);
    }
    crate::gain_envelope::validate_project(project)
        .map_err(|_| AudioStorageError::UnsupportedGraph)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioPreparationPhase {
    Vacant,
    Constructing,
    ArrangementSources,
    ArrangementAndSessionSources,
    Cleaning,
    Recoverable,
    FailedIncomplete,
}
/// Nonowning, sealed root/incarnation identity. It cannot read or reclaim owners
/// without the matching live custodian. No Clone or public scalar constructor.
pub struct AudioPreparationToken {
    root: u64,
    incarnation: u64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
/// Accepted-stage declarations/actual backing observations, not whole graph or
/// process memory. Refusals may contain only partially collected observations;
/// aggregate fields are authoritative only after successful full preflight.
pub struct AudioArrangementCapacity {
    pub source_slot_capacity: usize,
    pub source_slot_bytes: usize,
    pub previous_slot_backing_bytes: usize,
    pub custodian_inline_bytes: usize,
    pub input_container_bytes: usize,
    pub declared_source_bytes: usize,
    pub retained_stage_bytes: usize,
    pub construction_peak_bytes: usize,
    pub session: crate::SessionSourceCapacity,
    pub structure: crate::SessionStructureCapacity,
    pub tempo: crate::SessionTempoCapacity,
    pub shared: crate::SessionSharedCapacity,
    pub assembly: crate::SessionAssemblyCapacity,
    pub arrangement_clips: ArrangementClipCapacity,
    pub revision_roots: crate::AudioRevisionRootCapacity,
    pub native_source_metadata_bytes: usize,
    pub native_compiler_workspace_bytes: usize,
}
pub struct AudioArrangementRefusal {
    pub reason: AudioStorageError,
    pub inputs: OwnedAudioInputs,
    pub capacity: AudioArrangementCapacity,
}
/// A nonowning refusal: the caller's in-place bank remains in its original
/// persistent destination, including when partially reserved preparation fails.
#[derive(Debug)]
pub struct AudioArrangementStartRefusal {
    pub reason: AudioStorageError,
    pub capacity: AudioArrangementCapacity,
}
/// Borrowed compiler selections, not source custody or publication authority.
#[derive(Clone, Copy, Default)]
struct ConstructorResources<'a> {
    sampler: Option<(u64, &'a std::sync::atomic::AtomicBool)>,
    effects: Option<&'a hex_lattice::NativeDeviceRegistry<'a>>,
    native_input: Option<crate::device_automation::NativeParameterInputTarget>,
}
/// Borrowed effect-registry and optional sampler/parameter-input selections for
/// in-place control-side preparation.
#[derive(Clone, Copy)]
pub(crate) struct EffectRevisionResources<'a> {
    pub(crate) sampler: Option<(u64, &'a std::sync::atomic::AtomicBool)>,
    pub(crate) effects: &'a hex_lattice::NativeDeviceRegistry<'a>,
    pub(crate) native_input: Option<crate::device_automation::NativeParameterInputTarget>,
}
struct ReservedStages {
    slots: Vec<SourceSlot>,
    capacity: AudioArrangementCapacity,
    next: u64,
    signal_graph: bool,
}
#[derive(Clone, Copy, Default)]
struct Stages {
    include_session: bool,
    assemble_session: bool,
    assemble_arrangement: bool,
    assemble_tracks: bool,
    assemble_returns: bool,
    assemble_preview: bool,
    assemble_project: bool,
    assemble_revision: bool,
}
/// Canonical source correlation captured with the actual control-side project.
/// These numbers are not ownership or publication authority. Source-catalog
/// generation is a separate identity and may differ from document generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioSourceContext {
    pub project_generation: u64,
    pub editor_revision: u64,
}
/// Borrowed canonical metadata plus consumed bank; no audio/stream dependency
/// enters the engine. A host need not depend on hex-project to accept this input.
pub struct AudioArrangementInput<'a> {
    project: &'a hex_project::Project,
    generation: u64,
    inputs: OwnedAudioInputs,
    stages: Stages,
    source_context: Option<AudioSourceContext>,
    effects: Option<&'a hex_lattice::NativeDeviceRegistry<'a>>,
    native_input: Option<crate::device_automation::NativeParameterInputTarget>,
}
impl<'a> AudioArrangementInput<'a> {
    pub fn sample_rate(&self) -> u32 {
        self.project.sample_rate()
    }
    pub fn new(
        project: &'a hex_project::Project,
        generation: u64,
        inputs: OwnedAudioInputs,
    ) -> Self {
        Self {
            project,
            generation,
            inputs,
            stages: Stages::default(),
            source_context: None,
            effects: None,
            native_input: None,
        }
    }
    /// Borrow foreign effect facts for the same closed constructor. No provider
    /// owner survives preparation and no native source/publication is admitted.
    pub fn with_effect_registry(
        mut self,
        effects: &'a hex_lattice::NativeDeviceRegistry<'a>,
    ) -> Self {
        self.effects = Some(effects);
        self
    }
    /// Select one already validated native input for this exact canonical project.
    /// The constructor revalidates it before reservation or source-bank consumption.
    pub fn with_native_parameter_input(
        mut self,
        input: crate::device_automation::NativeParameterInputTarget,
    ) -> Self {
        self.native_input = Some(input);
        self
    }
    /// Low-level correlation bridge. Prefer a Session-owned immutable snapshot
    /// that derives the Project and these counters together; this grants no
    /// constructor, source lease, readiness or native ownership authority.
    pub fn with_source_context(mut self, context: AudioSourceContext) -> Self {
        self.source_context = Some(context);
        self
    }
    /// Explicitly add the new persistent Session audio source/name stage.
    /// Previous legacy inventories are never adopted; cache aliases originate
    /// only in this same input bank and remain in the same preparation custodian.
    pub fn with_session_sources(mut self) -> Self {
        self.stages.include_session = true;
        self
    }
    /// Explicit sealed final Session assembly. No legacy inventory/clip/Arc is
    /// returned; publication and complete accounting remain unavailable.
    pub fn with_session_inventory(mut self) -> Self {
        self.stages.include_session = true;
        self.stages.assemble_session = true;
        self
    }
    /// Explicit private Arrangement clip targets plus the sealed Session stage.
    /// No Track/Project/PreparedRevision or publication capability is exposed.
    pub fn with_audio_clip_inventory(mut self) -> Self {
        self.stages.include_session = true;
        self.stages.assemble_session = true;
        self.stages.assemble_arrangement = true;
        self
    }
    /// Add sealed private Track targets; no Project/PreparedRevision/publication.
    pub fn with_audio_track_inventory(self) -> Self {
        let mut input = self.with_audio_clip_inventory();
        input.stages.assemble_tracks = true;
        input
    }
    /// Add sealed Return buses/feed plan; no Project/root publication capability.
    pub fn with_audio_return_inventory(self) -> Self {
        let mut input = self.with_audio_track_inventory();
        input.stages.assemble_returns = true;
        input
    }
    /// Assemble an actual sealed empty MIDI preview for the audio-only class.
    /// Root/shared-graph assembly, complete accounting and admission stay gated.
    pub fn with_audio_preview_inventory(self) -> Self {
        let mut input = self.with_audio_return_inventory();
        input.stages.assemble_preview = true;
        input
    }
    /// Assemble a sealed private Arrangement root from the already reserved
    /// audio-only children. No Project/Arc/publication capability is exposed.
    pub fn with_audio_project_inventory(self) -> Self {
        let mut input = self.with_audio_preview_inventory();
        input.stages.assemble_project = true;
        input
    }
    /// Compose the actual private PreparedRevision from the already constructed
    /// audio-only Project, Session and preview. No owner/publication escape.
    pub fn with_audio_prepared_revision(self) -> Self {
        let mut input = self.with_audio_project_inventory();
        input.stages.assemble_revision = true;
        input
    }
    pub fn refuse(self, reason: AudioStorageError) -> Box<AudioArrangementRefusal> {
        Box::new(AudioArrangementRefusal {
            reason,
            inputs: self.inputs,
            capacity: AudioArrangementCapacity::default(),
        })
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Disposal {
    #[default]
    Unstarted,
    Pending,
    Complete,
    Transferred,
}
// One exact handle location per Arrangement clip, not a content/key identity.
// Geometry is a compiler intermediate; no source owner escapes through views.
struct SourceSlot {
    active: bool,
    track: hex_project::TrackId,
    clip: hex_project::ClipId,
    source: usize,
    handle: u64,
    start: u64,
    end: u64,
    source_offset: usize,
    source_length: usize,
    phase: u64,
    gain: f32,
    looping: bool,
    reversed: bool,
    fade: hex_project::ClipFade,
    // Semantic compilation may keep a nonneutral canonical envelope in final
    // metadata. Reserve its existing box before constructing transformed PCM.
    reserve_fade: bool,
    // Only this projected source phase may be installed late by compilation.
    reserved_phase: Option<std::num::NonZeroU64>,
    // Constant-tempo beat-locked loop schedule reserved for late installation.
    section_cycle: Option<crate::clip::SectionCycle>,
    frame_view: Option<crate::clip::FrameView>,
    event_fades: Option<crate::clip::EventFades>,
    musical_repeat: Option<crate::audio_transform::RepeatSchedule>,
    owner: Option<OwnedAudioSource>,
    // Fresh constructor root stays here after its distinct graph alias moves.
    prepared_origin: Option<OwnedAudioSource>,
    sparse_frames: Option<usize>,
    sparse: Option<std::sync::Arc<crate::SparseFrameMap>>,
    transformed: bool,
    disposal: Disposal,
    #[cfg(test)]
    probe: Option<DropProbe>,
}
impl SourceSlot {
    fn source_owner<'a>(
        &'a self,
        bank: &'a OwnedAudioInputs,
    ) -> Result<&'a OwnedAudioSource, AudioStorageError> {
        match (self.transformed, self.prepared_origin.as_ref()) {
            (true, Some(origin)) if origin.handle != self.handle => Ok(origin),
            (false, None) => bank
                .sources
                .get(self.source)
                .map(|(_, source)| source)
                .ok_or(AudioStorageError::SourceMismatch),
            _ => Err(AudioStorageError::SourceMismatch),
        }
    }
}
#[cfg(test)]
impl Drop for SourceSlot {
    fn drop(&mut self) {
        drop(self.probe.take());
    }
}
#[cfg(test)]
pub(super) struct DropProbe(Option<Box<dyn FnOnce() + Send>>);
#[cfg(test)]
impl Drop for DropProbe {
    fn drop(&mut self) {
        // The actual owned slot field destructor is exercised by cleanup tests.
        if let Some(call) = self.0.take() {
            call();
        }
    }
}
/// Persistent owner storage. No Drop implementation performs cleanup or joins.
/// An incomplete custody must remain rooted in the existing lifecycle quarantine;
/// callers must not detach it to a UI handle. No public raw owner getter exists.
pub struct AudioPreparationCustody {
    root: u64,
    source_context: Option<AudioSourceContext>,
    incarnation: u64,
    phase: AudioPreparationPhase,
    bank: Option<OwnedAudioInputs>,
    current_sampler: crate::native_device_resources::current_sampler::CurrentSamplerConstruction,
    slots: Vec<SourceSlot>,
    next_disposal: usize,
    first_panic: Option<Box<dyn Any + Send>>,
    capacity: AudioArrangementCapacity,
    reason: Option<AudioStorageError>,
    session: crate::session_audio_preparation::SessionSourceConstruction,
    structure: crate::session_structure_preparation::SessionStructureConstruction,
    tempo: crate::session_tempo_preparation::SessionTempoConstruction,
    shared: crate::session_shared_preparation::SessionSharedConstruction,
    assembly: crate::session_inventory::audio_assembly::SessionAssembly,
    arrangement_clips: arrangement_clips::ArrangementClips,
    revision: crate::prepared_revision::assembly::RevisionAssembly,
    #[cfg(test)]
    fail_after: Option<usize>,
    #[cfg(test)]
    panic_after: Option<usize>,
}
impl AudioPreparationCustody {
    pub(crate) fn native_sampler_pcm_capacity_frames(&self) -> Result<u64, AudioStorageError> {
        self.resident_pcm_capacity_frames()
    }
    pub(crate) fn resident_pcm_capacity_frames(&self) -> Result<u64, AudioStorageError> {
        let bank = self
            .current_sampler
            .bank()
            .or(self.bank.as_ref())
            .ok_or(AudioStorageError::SourceMismatch)?;
        let bank_frames =
            bank.sources
                .iter()
                .enumerate()
                .try_fold(0u64, |n, (i, (_, source))| {
                    let SourceKind::Resident(audio) = &source.kind else {
                        return Ok(n);
                    };
                    if bank.sources[..i]
                        .iter()
                        .any(|(_, old)| crate::audio_input_storage::same(old, source))
                    {
                        return Ok(n);
                    }
                    n.checked_add(
                        u64::try_from(audio.pcm_capacity_frames())
                            .map_err(|_| AudioStorageError::Overflow)?,
                    )
                    .ok_or(AudioStorageError::Overflow)
                })?;
        self.slots
            .iter()
            .enumerate()
            .try_fold(bank_frames, |n, (index, slot)| {
                let Some(origin) = slot.prepared_origin.as_ref() else {
                    return Ok(n);
                };
                let SourceKind::Resident(audio) = &origin.kind else {
                    return Err(AudioStorageError::SourceMismatch);
                };
                if !slot.transformed {
                    return Err(AudioStorageError::SourceMismatch);
                }
                if bank
                    .sources
                    .iter()
                    .any(|(_, old)| crate::audio_input_storage::same(old, origin))
                    || self.slots[..index]
                        .iter()
                        .filter_map(|slot| slot.prepared_origin.as_ref())
                        .any(|old| crate::audio_input_storage::same(old, origin))
                {
                    return Ok(n);
                }
                n.checked_add(
                    u64::try_from(audio.pcm_capacity_frames())
                        .map_err(|_| AudioStorageError::Overflow)?,
                )
                .ok_or(AudioStorageError::Overflow)
            })
    }
    pub(crate) fn native_sampler_source_capacity(&self) -> Option<usize> {
        self.current_sampler
            .bank()
            .map(|bank| bank.sources.capacity())
    }
    pub(crate) fn native_sampler_capture(
        &self,
    ) -> Result<
        Option<(
            crate::owned_shared::OwnedShared<
                crate::native_device_resources::current_sampler::CurrentSamplerSources,
            >,
            u64,
        )>,
        AudioStorageError,
    > {
        self.current_sampler.runtime_capture()
    }
    pub(crate) fn candidate_sources(&self) -> impl Iterator<Item = &crate::StreamedSourceMetadata> {
        self.revision.candidate_sources()
    }
    pub(crate) fn candidate_root(
        &self,
        token: &AudioPreparationToken,
    ) -> Result<(u64, u64, std::sync::Arc<crate::PreparedRevision>), AudioStorageError> {
        if !self.matches(token) || self.phase != AudioPreparationPhase::ArrangementAndSessionSources
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        Ok((self.root, self.incarnation, self.revision.candidate_root()?))
    }

    pub(crate) fn candidate_root_view(
        &self,
        token: &AudioPreparationToken,
    ) -> Result<&std::sync::Arc<crate::PreparedRevision>, AudioStorageError> {
        if !self.matches(token) || self.phase != AudioPreparationPhase::ArrangementAndSessionSources
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        self.revision.candidate_root_view()
    }
    pub(crate) fn source_context(&self) -> Option<AudioSourceContext> {
        self.source_context
    }
    pub fn phase(&self) -> AudioPreparationPhase {
        self.phase
    }
    pub fn reason(&self) -> Option<AudioStorageError> {
        self.reason
    }
    pub fn capacity_report(&self) -> AudioArrangementCapacity {
        self.capacity
    }
    pub fn matches(&self, token: &AudioPreparationToken) -> bool {
        token.root == self.root
            && token.incarnation == self.incarnation
            && self.phase != AudioPreparationPhase::Vacant
    }
    pub fn audio_prepared_revision_metadata(&self) -> Option<crate::AudioPreparedRevisionMetadata> {
        if self.phase != AudioPreparationPhase::ArrangementAndSessionSources {
            return None;
        }
        self.revision.metadata()
    }
    pub fn audio_preview_metadata(&self) -> Option<crate::AudioPreviewMetadata> {
        if self.phase != AudioPreparationPhase::ArrangementAndSessionSources {
            return None;
        }
        self.arrangement_clips
            .preview_metadata_at(self.revision.storage_view().ok()?.preview)
    }
    pub fn arrangement_return_metadata(&self) -> Option<ArrangementReturnMetadata<'_>> {
        if self.phase != AudioPreparationPhase::ArrangementAndSessionSources {
            return None;
        }
        self.arrangement_clips
            .return_metadata_at(self.revision.storage_view().ok()?.arrangement)
    }
    pub fn arrangement_track_metadata(&self, index: usize) -> Option<ArrangementTrackMetadata<'_>> {
        if self.phase != AudioPreparationPhase::ArrangementAndSessionSources {
            return None;
        }
        self.arrangement_clips
            .track_metadata_at(index, self.revision.storage_view().ok()?.arrangement)
    }
    pub fn session_inventory_metadata(&self) -> Option<crate::SessionInventoryMetadata<'_>> {
        if self.phase != AudioPreparationPhase::ArrangementAndSessionSources {
            return None;
        }
        self.assembly
            .metadata_at(self.revision.storage_view().ok()?.session)
    }
    pub fn installed_session_source_bindings(&self) -> (usize, usize) {
        let (clips, cache) = self.session.counts();
        (
            clips
                + self.assembly.installed_clip_handles_at(
                    self.revision
                        .storage_view()
                        .ok()
                        .and_then(|view| view.session),
                ),
            cache,
        )
    }
    /// Structural metadata counts only: not a renderable/prepared Session or
    /// storage/lifetime/admission completeness capability.
    pub fn session_structure_counts(&self) -> (usize, usize, usize) {
        self.structure.counts()
    }
    /// Scalar audit of this compiler stage, not complete storage/admission.
    pub fn installed_source_bindings(&self) -> usize {
        self.arrangement_clips.installed_at(
            self.revision
                .storage_view()
                .ok()
                .and_then(|view| view.arrangement),
        ) + self
            .slots
            .iter()
            .filter(|slot| {
                let geometry = slot.end > slot.start
                    && slot.source_length > 0
                    && (!slot.looping || slot.phase < (slot.source_length as u64));
                // IDs/offset are retained exact location/geometry, not alias identity.
                let _location = (slot.track, slot.clip, slot.source_offset, slot.fade);
                geometry
                    && slot
                        .owner
                        .as_ref()
                        .is_some_and(|owner| owner.handle == slot.handle)
            })
            .count()
    }
}

#[cfg(test)]
pub(crate) fn candidate_test_project() -> hex_project::Project {
    tests::fixture(1).0
}

#[cfg(test)]
pub(crate) fn candidate_test_fixture(
    streamed: bool,
) -> Option<(AudioPreparationCustody, AudioPreparationToken, usize, usize)> {
    if !session_source_tests::supported("actual_candidate_disposal") {
        return None;
    }
    let (project, bank, _) = arrangement_clip_tests::fixture(streamed, false, 2);
    let pointer = bank.sources.as_ptr() as usize;
    let capacity = bank.sources.capacity();
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let token = custody
        .begin_input_on_control(
            AudioArrangementInput::new(&project, 11, bank).with_audio_prepared_revision(),
        )
        .ok()
        .unwrap();
    Some((custody, token, pointer, capacity))
}
