//! Immutable control-side inventory of every canonical Session cell.
pub(crate) mod audio_assembly;
mod instrument_automation;
mod prepare;
mod queries;
mod routed_midi;
#[cfg(test)]
mod tests;
use crate::prepared_tempo::{PreparedPeriodicSessionTempo, PreparedTempoError, SessionTimingView};
use crate::{
    Audio, MidiTemplateError, MidiTiming, PreparedMidiInstrumentTemplate,
    PreparedMidiSourceTemplate, PreparedTempoMap, compile::PreparedAudioSource,
    midi_template::MIDI_SPAN_BUFFER_CAPACITY,
};
use hex_devices::SineTable;
use hex_lattice::{
    InstrumentHistoryRetargetPreparation, PreparedInstrumentHistoryRetarget,
    PreparedMutableInstrumentRuntime, PreparedNativeInstrument,
};
use hex_project::{
    AssetId, ClipId, DeviceId, MidiSourceIdentity, Project, SceneId, SessionCellContent, TrackId,
};
pub(crate) use prepare::SessionSourceBankOptions;
use prepare::{arrangement_midi_envelope, clone_string, template_error, work_for};
use routed_midi::{RoutedMidiPlan, account_template, prepare_clip};
use std::{collections::BTreeMap, sync::Arc};

use crate::compile::{PreparedAudioSourceRef, resolve_prepared, resolve_resident};

fn requires_shared_source_admission(
    receiver: Option<TrackId>,
    contributors: impl IntoIterator<Item = TrackId>,
) -> bool {
    receiver.is_some_and(|receiver| contributors.into_iter().any(|track| track != receiver))
}

struct PreparedTrackMidiProcessor {
    identity: std::num::NonZeroU64,
    bypassed: bool,
    bypass_automation: Option<hex_lattice::PreparedParameterAutomation>,
    modulation: Option<hex_lattice::PreparedModulationState>,
    factory: Box<dyn hex_lattice::midi_processor::PreparedNativeMidiProcessor>,
}

struct PreparedTrackInstrumentConfig {
    automation: Option<instrument_automation::Program>,
    track: TrackId,
    config: Option<Arc<dyn PreparedNativeInstrument>>,
    mutable_limits: Option<crate::midi_compile::MutableInstrumentLimits>,
    foreign_events: bool,
    device_id: Option<DeviceId>,
    tuning_identity: crate::shared_analytic::TuningIdentity,
    state: Option<hex_lattice_contract::NativeDeviceState>,
    bypassed: bool,
    note_bank: Option<Arc<crate::midi_note_bank::PreparedMidiNoteBank>>,
    mutable_runtime: Option<Box<dyn PreparedMutableInstrumentRuntime>>,
    midi_processors: Vec<PreparedTrackMidiProcessor>,
    source_midi_processors: Vec<PreparedTrackMidiProcessor>,
    resource_factory_inline_bound: Option<usize>,
    history_retarget_target: Option<Box<dyn PreparedInstrumentHistoryRetarget>>,
    history_retarget_requires_quiescence: bool,
}

impl PreparedTrackInstrumentConfig {
    fn instrument_enabled(&self) -> bool {
        !self.bypassed && (self.config.is_some() || self.foreign_events)
    }

    fn clip_instrument_enabled(&self, clip: &hex_project::SessionMidiClip) -> bool {
        clip.active()
            && self.instrument_enabled()
            && (!self.foreign_events || clip.volume().is_unity())
    }
}

struct PreparedMutableTrackInstrument {
    // Capture the same limits used by the full Arrangement compiler. Arming
    // live controls can subsequently widen the factory's release bound.
    authored_limits: crate::midi_compile::MutableInstrumentLimits,
    automation: Option<instrument_automation::Program>,
    track: TrackId,
    factory: Box<dyn PreparedMutableInstrumentRuntime>,
    midi_processors: Vec<PreparedTrackMidiProcessor>,
    source_midi_processors: Vec<PreparedTrackMidiProcessor>,
    resource_factory_inline_bound: Option<usize>,
    history_retarget_target: Option<Box<dyn PreparedInstrumentHistoryRetarget>>,
    history_retarget_requires_quiescence: bool,
}

/// Resource proofs need an audited actual ownership shape, rather than trusting
/// the provider's byte declaration. The sampler and rack scalar proofs own no
/// PCM, source lease or child allocation; arbitrary resource proofs still refuse.
fn resource_retarget_inline_bytes(
    entry: &PreparedMutableTrackInstrument,
) -> Result<usize, crate::AudioStorageError> {
    let Some(proof) = entry.history_retarget_target.as_deref() else {
        return Ok(0);
    };
    if entry
        .factory
        .as_any()
        .is::<hex_devices::sampler::PreparedSamplerRuntime>()
    {
        hex_devices::sampler::PreparedSamplerRuntime::history_retarget_inline_bytes(proof)
    } else {
        hex_lattice::drum_rack::DrumRackRuntime::history_retarget_inline_bytes(
            entry.factory.as_ref(),
            proof,
        )
        .or_else(|| {
            hex_lattice::instrument_rack::InstrumentRackRuntime::history_retarget_inline_bytes(
                entry.factory.as_ref(),
                proof,
            )
        })
    }
    .filter(|bytes| {
        *bytes > 0 && *bytes <= crate::mutable_instrument::MAX_INSTRUMENT_RETARGET_PROOF_BYTES
    })
    .ok_or(crate::AudioStorageError::UnknownStorage)
}

/// Structural work envelope. Guard ceilings are not physical CPU budgets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionWorkEnvelope {
    pub active_voices: usize,
    pub query_onsets: usize,
    pub span_hits: usize,
    pub query_visit_ceiling: usize,
    pub period_window_ceiling: usize,
}

impl SessionWorkEnvelope {
    fn component_max(self, other: Self) -> Self {
        Self {
            active_voices: self.active_voices.max(other.active_voices),
            query_onsets: self.query_onsets.max(other.query_onsets),
            span_hits: self.span_hits.max(other.span_hits),
            query_visit_ceiling: self.query_visit_ceiling.max(other.query_visit_ceiling),
            period_window_ceiling: self.period_window_ceiling.max(other.period_window_ceiling),
        }
    }

    fn checked_sum(self, other: Self) -> Result<Self, crate::Invalid> {
        Ok(Self {
            active_voices: self
                .active_voices
                .checked_add(other.active_voices)
                .ok_or(crate::Invalid("session voice envelope overflow"))?,
            query_onsets: self
                .query_onsets
                .checked_add(other.query_onsets)
                .ok_or(crate::Invalid("session onset envelope overflow"))?,
            span_hits: self
                .span_hits
                .checked_add(other.span_hits)
                .ok_or(crate::Invalid("session span envelope overflow"))?,
            query_visit_ceiling: self
                .query_visit_ceiling
                .checked_add(other.query_visit_ceiling)
                .ok_or(crate::Invalid("session query envelope overflow"))?,
            period_window_ceiling: self
                .period_window_ceiling
                .checked_add(other.period_window_ceiling)
                .ok_or(crate::Invalid("session period envelope overflow"))?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedSessionScene {
    pub id: SceneId,
    pub name: String,
    pub follow_action: hex_project::SceneFollowAction,
    pub(crate) lead_in: Option<PreparedLeadIn>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreparedSessionCellContent {
    Stop,
    Midi(ClipId),
    Audio(ClipId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedSessionCell {
    pub track: TrackId,
    pub scene: SceneId,
    pub content: PreparedSessionCellContent,
    pub(crate) follow: Option<PreparedClipFollow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreparedSessionSceneCellRange {
    id: SceneId,
    start: usize,
    end: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreparedSessionTrack {
    pub id: TrackId,
    pub name: String,
    pub gain: f32,
    pub balance: f32,
    pub muted: bool,
    pub soloed: bool,
    /// Index after the last track inside this one. Children follow their group.
    pub subtree_end: usize,
    pub work: SessionWorkEnvelope,
}

/// Prepared source and instrument templates for one Session MIDI clip.
pub struct PreparedSessionMidiClip {
    pub active: bool,
    playback_offset: hex_project::BeatTime,
    pub id: ClipId,
    pub track: TrackId,
    pub scene: SceneId,
    pub name: String,
    source_identity: MidiSourceIdentity,
    source: Arc<PreparedMidiSourceTemplate>,
    // Empty canonical curves are unity and retain no metadata. A nonempty
    // program has its own revision identity, separate from sounding notes.
    volume: Option<crate::midi_clip_volume::PreparedMidiClipVolume>,
    instrument: Arc<PreparedMidiInstrumentTemplate>,
    instrument_id: Option<DeviceId>,
    instrument_state: Option<hex_lattice_contract::NativeDeviceState>,
    tuning_identity: crate::shared_analytic::TuningIdentity,
    instrument_enabled: bool,
    // Registry declarations affect event/voice admission even when the saved
    // device identity and state are unchanged, so they are part of template
    // reuse and runtime handoff compatibility.
    mutable_limits: Option<crate::midi_compile::MutableInstrumentLimits>,
    pub work: SessionWorkEnvelope,
}

/// Prepared frame-anchored Session source retaining its validated cycle and a
/// generation-validated streamed source binding.
#[derive(Clone)]
pub struct PreparedSessionAudioClip {
    pub(crate) placement: Option<Arc<AudioPlacement>>,
    /// Authored silence retains existing control-side media custody. Rendering
    /// and page demand test this flag before accessing the source.
    pub active: bool,
    pub id: ClipId,
    pub track: TrackId,
    pub scene: SceneId,
    pub name: String,
    pub asset: AssetId,
    pub source_start: u64,
    pub source_end: u64,
    pub loop_range: Option<hex_project::SessionAudioLoop>,
    pub(crate) gain: f32,
    source: PreparedAudioSource,
}
impl std::fmt::Debug for PreparedSessionAudioClip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedSessionAudioClip")
            .field("id", &self.id)
            .field("track", &self.track)
            .field("scene", &self.scene)
            .field("name", &self.name)
            .field("asset", &self.asset)
            .field("source_start", &self.source_start)
            .field("source_end", &self.source_end)
            .finish()
    }
}
mod audio_placement;
pub(crate) use audio_placement::AudioPlacement;
impl PreparedSessionAudioClip {
    pub fn placement_view(&self) -> Option<&crate::PreparedAudioClipView> {
        self.placement.as_deref()?.view.as_ref()
    }
    /// Constant-work source mapping; loops reduce elapsed before addition so a
    /// long-running cell cannot overflow or walk every intervening cycle.
    pub(crate) fn source_frame(&self, elapsed: u64) -> Option<u64> {
        hex_project::session_audio_source_frame(
            self.source_start,
            self.source_end,
            self.loop_range,
            elapsed,
        )
    }
    pub(crate) fn playback_end(&self) -> u64 {
        self.loop_range.map_or(self.source_end, |range| range.end())
    }

    pub fn source(&self) -> &PreparedAudioSource {
        &self.source
    }
    pub fn resident_audio(&self) -> Option<&Audio> {
        match &self.source {
            PreparedAudioSource::Resident(audio) => Some(audio),
            PreparedAudioSource::Streamed(_) => None,
        }
    }
    pub(crate) fn source_matches(&self, other: &Self) -> bool {
        let same_placement = match (&self.placement, &other.placement) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        same_placement
            && self.source_matches_facts(
                other.active,
                other.track,
                other.asset,
                other.source_start..other.source_end,
                other.loop_range,
                &other.source,
            )
    }

    fn source_matches_facts(
        &self,
        active: bool,
        track: TrackId,
        asset: AssetId,
        source_window: std::ops::Range<u64>,
        loop_range: Option<hex_project::SessionAudioLoop>,
        source: &PreparedAudioSource,
    ) -> bool {
        self.active == active
            && self.track == track
            && self.asset == asset
            && self.source_start == source_window.start
            && self.source_end == source_window.end
            && self.loop_range == loop_range
            && match (&self.source, source) {
                (PreparedAudioSource::Resident(old), PreparedAudioSource::Resident(new)) => {
                    old.shares_pcm_with(new)
                }
                (PreparedAudioSource::Streamed(old), PreparedAudioSource::Streamed(new)) => {
                    old.as_ref() == new.as_ref()
                }
                _ => false,
            }
    }
}

impl std::fmt::Debug for PreparedSessionMidiClip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedSessionMidiClip")
            .field("id", &self.id)
            .field("track", &self.track)
            .field("scene", &self.scene)
            .field("name", &self.name)
            .field("work", &self.work)
            .finish_non_exhaustive()
    }
}

impl PreparedSessionMidiClip {
    pub fn source_template(&self) -> &PreparedMidiSourceTemplate {
        &self.source
    }

    pub(crate) fn volume_program(
        &self,
    ) -> Option<&crate::midi_clip_volume::PreparedMidiClipVolume> {
        self.volume.as_ref()
    }

    pub fn instrument_template(&self) -> &PreparedMidiInstrumentTemplate {
        &self.instrument
    }

    pub(crate) fn instrument_enabled(&self) -> bool {
        self.instrument_enabled
    }

    pub(crate) fn source_content_matches(&self, other: &Self) -> bool {
        self.track == other.track
            && self.active == other.active
            && self.playback_offset == other.playback_offset
            && self.source_identity == other.source_identity
            && self.source.playback() == other.source.playback()
    }

    /// Edited notes in an otherwise unchanged clip. Loop, start and direction
    /// edits remap occurrences, so they do not qualify. Growing the source to
    /// fit a moved note may extend its length.
    pub(crate) fn edits_notes_of(&self, old: &Self) -> bool {
        let new_source = self.source.playback();
        let old_source = old.source.playback();
        self.active
            && old.active
            && self.track == old.track
            && self.scene == old.scene
            && self.playback_offset == old.playback_offset
            && self.source_identity != old.source_identity
            && new_source.loop_range() == old_source.loop_range()
            && new_source.source_start() == old_source.source_start()
            // Projected occurrence keys are local to one directed pass.
            && !new_source.playback_reversed() && !old_source.playback_reversed()
    }

    pub(crate) fn instrument_config_matches(&self, other: &Self) -> bool {
        self.tuning_identity == other.tuning_identity
            && self.instrument_id == other.instrument_id
            && self.instrument_state == other.instrument_state
            && self.instrument_enabled == other.instrument_enabled
            && self.mutable_limits == other.mutable_limits
    }

    /// Preserve clip/source identity and non-tail mutable admission limits while
    /// allowing the prepared native instrument's authored state and validated
    /// release tail bound to vary (`routed_midi` recompiles and density-checks
    /// any clip whose `max_release_tail_frames` changed).
    pub(crate) fn instrument_retarget_compatible(&self, other: &Self) -> bool {
        self.instrument_identity_matches(other)
            && self.instrument_enabled == other.instrument_enabled
            && match (self.mutable_limits, other.mutable_limits) {
                (Some(old), Some(new)) => {
                    old.max_events_per_query == new.max_events_per_query
                        && old.max_active_occurrences == new.max_active_occurrences
                        && old.supports_clip_volume == new.supports_clip_volume
                        && old.steals_releasing_voices == new.steals_releasing_voices
                }
                (None, None) => true,
                _ => false,
            }
    }

    pub(crate) fn instrument_identity_matches(&self, other: &Self) -> bool {
        self.instrument_id == other.instrument_id
    }

    pub(crate) fn occurrence_with_origin(
        &self,
        note: hex_project::NoteId,
        iteration: u64,
        origin: crate::SessionMidiOrigin,
    ) -> Option<super::midi_template::SourceOccurrence> {
        self.source.occurrence_with_origin(note, iteration, origin)
    }
}

/// Immutable inventory for all Session scenes, sparse cells and MIDI sources.
/// Arrangement rendering remains separate and does not activate these cells.
pub struct PreparedSessionInventory {
    meter_map: hex_project::MeterMap,
    timing: PreparedTempoMap,
    periodic_tempo: Option<PreparedPeriodicSessionTempo>,
    periodic_tempo_error: Option<PreparedTempoError>,
    source_admission_max_micro_bpm: u64,
    sine_table: Arc<SineTable>,
    scenes: Vec<PreparedSessionScene>,
    cells: Vec<PreparedSessionCell>,
    has_clip_follows: bool,
    scene_cell_indices: Vec<usize>,
    scene_cell_ranges: Vec<PreparedSessionSceneCellRange>,
    tracks: Vec<PreparedSessionTrack>,
    midi_clips: Vec<PreparedSessionMidiClip>,
    routed_midi_clips: Vec<PreparedSessionMidiClip>,
    midi_source_roots: Vec<(TrackId, TrackId)>,
    mutable_instruments: Vec<PreparedMutableTrackInstrument>,
    mutable_history_retarget_storage_bytes: usize,
    instrument_automation_storage_bytes: usize,
    instrument_automation_indices: [Option<u16>; hex_project::MAX_TRACKS],
    armed_instrument_index: Option<usize>,
    audio_clips: Vec<PreparedSessionAudioClip>,
    work: SessionWorkEnvelope,
    contains_streamed_sources: bool,
    midi_note_bank_storage_bytes: usize,
    midi_note_bank_reference_count: usize,
    shared_contexts:
        crate::owned_shared::OwnedShared<crate::shared_analytic::SharedAnalyticContextTable>,
}
pub(crate) mod clip_follow;
pub(crate) mod scene_lead_in;
use clip_follow::PreparedClipFollow;
use scene_lead_in::PreparedLeadIn;
mod readmission;
pub(crate) use readmission::{EffectiveSessionMidi, PreparedSessionMidiAdmission};

impl std::fmt::Debug for PreparedSessionInventory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedSessionInventory")
            .field("scene_count", &self.scenes.len())
            .field("cell_count", &self.cells.len())
            .field("scene_index_cell_count", &self.scene_cell_indices.len())
            .field("track_count", &self.tracks.len())
            .field("midi_clip_count", &self.midi_clips.len())
            .field("routed_midi_clip_count", &self.routed_midi_clips.len())
            .field("audio_clip_count", &self.audio_clips.len())
            .field("work", &self.work)
            .finish()
    }
}
