//! Exact control-side products for one accepted canonical project revision.
//!
//! Arrangement, Session inventory and display summaries are prepared together before the canonical
//! edit/history transaction commits. Preparation failure leaves the previous project, IDs, redo
//! and accepted audio source intact. Musical compatibility uses authored source/device identity,
//! not equal filenames or display metadata. A private resource_scope binds source-bearing sampler
//! coefficients to their sealed ControlSamplerSources sidecar; an ordinary runtime constructor
//! refuses that private graph. The separate device_resource_scope stores only the exact registered
//! resource-set identity: ordinary runtime construction must receive that matching set and retain
//! actual source leases before playback.
use crate::{
    Invalid, MidiArrangementPreview, PreparedSessionInventory, Project as PlaybackProject,
    compile::PreparedAudioSource,
};
use hex_devices::SineTable;
pub(crate) mod assembly;
mod authored_midi;
mod device_resources;
pub(crate) mod foreign_programs;
mod incremental;
mod powered_off;
mod prepare;
mod queries;
pub(crate) mod wave_precompute;
pub use foreign_programs::CompiledVst3DeviceState;
use hex_project::{
    AssetId, Device, DeviceId, MAX_CLIPS, MAX_DEVICES_PER_TRACK, MAX_TRACKS, MidiSourceIdentity,
    Project, SceneId, TrackId,
};
#[cfg(test)]
pub(crate) use prepare::RegistrySamplerPrepareInputs;
use prepare::prepare_mutable_track_revisions;
use queries::keyboard_source_facts_match;
use std::{collections::BTreeMap, num::NonZeroU64, sync::Arc};

/// Verified audio source catalog plus separately verified full-source pitch
/// metadata and their shared positive stream generation.
#[derive(Clone, Copy)]
pub struct PreparedPitchSources<'a> {
    pub sources: &'a BTreeMap<AssetId, PreparedAudioSource>,
    pub pitched: &'a BTreeMap<crate::StreamSourceKey, Arc<crate::StreamedSourceMetadata>>,
    pub expected_generation: u64,
}

/// Borrowed control-side preparation inputs shared by registered
/// device-resource revision compilers.
pub struct PreparedDeviceResourcesInputs<'a> {
    pub sine_table: Arc<SineTable>,
    pub previous_session: Option<&'a PreparedSessionInventory>,
    pub transforms: &'a crate::audio_transform::AudioTransformPreparation,
    pub resources: &'a crate::native_device_resources::PreparedDeviceResources,
    pub max_scan_frames: u64,
    pub cancel: &'a std::sync::atomic::AtomicBool,
}

#[derive(Clone, PartialEq, Eq)]
struct PreparedDeviceIdentity {
    id: DeviceId,
    parent: Option<DeviceId>,
    state: hex_lattice_contract::NativeDeviceState,
    bypassed: bool,
}

impl From<&Device> for PreparedDeviceIdentity {
    fn from(device: &Device) -> Self {
        Self {
            id: device.id(),
            parent: device.parent(),
            state: device.state().clone().without_host_gains(),
            bypassed: device.bypassed(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct PreparedArrangementMidiSource {
    content_view: Option<hex_project::ContentWindow>,
    active: bool,
    playback_offset: hex_project::BeatTime,
    id: hex_project::ClipId,
    start: hex_project::BeatTime,
    length: hex_project::BeatTime,
    end_frame: u64,
    loop_scope: Option<(hex_project::BeatTime, hex_project::BeatTime)>,
    source: MidiSourceIdentity,
}

#[derive(Clone, PartialEq, Eq)]
struct PreparedMutableTrackRevision {
    id: TrackId,
    /// Supplemental evidence is visible only to the bounded source query.
    continuity_only: bool,
    midi_source_track: TrackId,
    instrument: Option<PreparedDeviceIdentity>,
    instrument_position: Option<usize>,
    effects: Vec<PreparedDeviceIdentity>,
    arrangement_midi_sources: Vec<PreparedArrangementMidiSource>,
}

impl PreparedMutableTrackRevision {
    fn generator_matches(&self, other: &Self) -> bool {
        self.id == other.id
            && self.instrument == other.instrument
            && self.instrument_position == other.instrument_position
    }

    fn topology_matches(&self, other: &Self) -> bool {
        self.generator_matches(other) && self.effects == other.effects
    }

    /// Retargeting may change authored instrument state, but it may not alter
    /// the instrument identity, bypass/slot, position, effects, or track.
    fn retarget_topology_matches(&self, other: &Self) -> bool {
        self.id == other.id
            && self
                .instrument
                .as_ref()
                .zip(other.instrument.as_ref())
                .is_some_and(|(old, new)| old.id == new.id && old.bypassed == new.bypassed)
            && self.instrument_position == other.instrument_position
            && self.effects == other.effects
    }

    fn arrangement_sources_match(&self, other: &Self) -> bool {
        self.arrangement_midi_sources == other.arrangement_midi_sources
    }

    /// The same beat-anchored sources, ignoring the frame each clip ends at.
    /// Only an edited base tempo map may move those frames (Pulse #4117).
    fn arrangement_sources_match_retimed(&self, other: &Self) -> bool {
        self.arrangement_midi_sources.len() == other.arrangement_midi_sources.len()
            && self
                .arrangement_midi_sources
                .iter()
                .zip(&other.arrangement_midi_sources)
                .all(|(old, new)| old.same_beats(new))
    }
}

impl PreparedArrangementMidiSource {
    fn same_beats(&self, other: &Self) -> bool {
        let Self {
            content_view,
            active,
            playback_offset,
            id,
            start,
            length,
            end_frame: _,
            loop_scope,
            source,
        } = self;
        *content_view == other.content_view
            && *active == other.active
            && *playback_offset == other.playback_offset
            && *id == other.id
            && *start == other.start
            && *length == other.length
            && *loop_scope == other.loop_scope
            && *source == other.source
    }
}

static NEXT_TUNING_FAMILY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TuningContinuationFamily(u64);
impl TuningContinuationFamily {
    pub(crate) fn fresh() -> Result<Self, Invalid> {
        use std::sync::atomic::Ordering;
        NEXT_TUNING_FAMILY
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map(Self)
            .map_err(|_| Invalid("tuning continuation family exhausted"))
    }
}

/// Immutable compiled outputs prepared before a canonical revision is committed.
/// Arrangement playback and Session inventory share a stable instrument table;
/// runtime route ownership is maintained by the playback kernel.
pub struct PreparedRevision {
    source_routing: crate::PreparedSourceRouting,
    pub(crate) resource_scope: Option<u64>,
    pub(crate) device_resource_scope: Option<u64>,
    tuning_family: TuningContinuationFamily,
    pub(crate) authored_clock_epoch: NonZeroU64,
    arrangement: crate::owned_shared::OwnedShared<PlaybackProject>,
    session: crate::owned_shared::OwnedShared<PreparedSessionInventory>,
    midi_preview: crate::owned_shared::OwnedShared<MidiArrangementPreview>,
    mutable_track_revisions: Vec<PreparedMutableTrackRevision>,
    authored_midi_sources: Vec<authored_midi::Source>,
    gain_recording_track: Option<TrackId>,
    native_parameter_input: Option<crate::device_automation::NativeParameterInputTarget>,
    pub(crate) scalar_automation: Option<Box<[crate::scalar_automation::PreparedBinding]>>,
    pub(crate) foreign_automation: crate::foreign_automation::Programs,
    pub(crate) wave_precompute: wave_precompute::WaveParallelPrecompute,
    /// Apart from the console inventory, which outlives an edited control.
    pub(crate) scene_recalls: Vec<crate::scene_recall::PreparedSceneRecall>,
}

impl PreparedRevision {
    /// The values `scene` sets when it starts.
    pub(crate) fn scene_recall(&self, scene: SceneId) -> &[crate::scene_recall::PreparedRecall] {
        let mut recalls = self.scene_recalls.iter();
        recalls
            .find(|recall| recall.scene == scene)
            .map_or(&[], |recall| &recall.values)
    }

    pub(crate) fn refresh_wave_precompute(&mut self) {
        self.wave_precompute = wave_precompute::WaveParallelPrecompute::compute(
            self.arrangement(),
            self.scalar_automation.as_deref(),
        );
    }
}

impl std::fmt::Debug for PreparedRevision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedRevision")
            .field("arrangement_rate", &self.arrangement.sample_rate())
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
impl PreparedRevision {
    #[cfg(test)]
    pub(crate) fn test_install_source_effect_recipes(
        &mut self,
        recipes: Vec<crate::source_effect_stage::PreparedSourceEffects>,
    ) {
        let mut arrangement = self.arrangement().as_ref().clone();
        arrangement.source_effects = recipes;
        self.arrangement = crate::owned_shared::OwnedShared::new_owned(arrangement);
        self.refresh_wave_precompute();
    }

    #[cfg(test)]
    pub(crate) fn test_install_retained_receiver(
        &mut self,
        canonical: &Project,
        track: TrackId,
    ) -> Result<(), Invalid> {
        let mut arrangement = self.arrangement().as_ref().clone();
        let index = arrangement
            .tracks
            .iter()
            .position(|row| row.canonical_track_id() == Some(track))
            .ok_or(Invalid("receiver track is missing"))?;
        arrangement.tracks[index].source_input_enabled = false;
        arrangement.tracks[index].instrument_output_gain = 0.5;
        self.source_routing
            .test_exclude_receiver_contribution(index)?;
        let graph =
            crate::signal_graph::SignalGraph::test_printed_branch(&arrangement, canonical, index)?;
        arrangement.main_output_latency_frames = crate::main_chain::output_latency(
            graph.main_latency(),
            &arrangement.main_device_chain,
        )?;
        arrangement.signal_graph = Some(graph);
        for row in &mut arrangement.tracks {
            row.source_mix = crate::PreparedTrackMix::identity();
        }
        self.arrangement = crate::owned_shared::OwnedShared::new_owned(arrangement);
        self.refresh_wave_precompute();
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn test_install_group_graph(&mut self, canonical: &Project) {
        let mut arrangement = self.arrangement().as_ref().clone();
        arrangement.signal_graph =
            crate::signal_graph::SignalGraph::prepare(&arrangement, &[], canonical).unwrap();
        for track in &mut arrangement.tracks {
            track.source_mix = crate::PreparedTrackMix::identity();
        }
        self.arrangement = crate::owned_shared::OwnedShared::new_owned(arrangement);
        self.refresh_wave_precompute();
    }
}

#[cfg(test)]
mod ordinary_streaming_tests;

#[cfg(test)]
#[path = "prepared_revision/serial_unit_tests.rs"]
mod serial_unit_tests;
