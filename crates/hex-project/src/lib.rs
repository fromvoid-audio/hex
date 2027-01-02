//! # Purpose
//! Own the canonical control-side audio/MIDI model, stable IDs, validated edits, snapshots and
//! transactional history. Native source definitions retain complete authored
//! device chains and media references independently of track/history lifetime.
//! Tracks bind immutable views of retained sources and may share one source.
//! Each source names one optional bound audio receiver; other bindings contribute
//! MIDI while keeping local processing separate. Engine admission owns DSP and
//! enforces simultaneous playback capacity. Main-lane song sections are stable named/color/range
//! objects, separate from DSP clips. Structural reorder permutes complete
//! supported song content atomically through retained source/history contracts.
//! Clip-local MIDI volume has independent immutable identity
//! from note/source data, with bounded current-format and history fidelity.
//! Each ordinary track shares one TrackId and mixer across audio and MIDI.
//! Clip kind selects editing and playback. Moves and imports use the same
//! combined identity and admission limits regardless of existing clip kinds.
//! Arrangement occupancy uses project frames for audio and beats for MIDI.
//! Each track/scene pair holds at most one audio, MIDI or Stop cell.
//! Ordinary Arrangement placement on a hybrid TrackId replaces occupied
//! half-open intervals; retained fragments preserve their processing/source domains.
//! A selection-fitted crossfade may admit at most two overlapping audio voices
//! when opposing authored ramps cover their full intersection. MIDI and unfaded
//! or triple-voice overlaps refuse. Group edits resolve all incoming members
//! together. Loading validates this law without normalizing source documents;
//! storage retains older schemas' strictly disjoint contract. Source events and
//! DSP tails retain their own owners and are not top-level occupancy.
//!
//! Track hierarchy is one bounded preorder inventory with typed kind/parent IDs.
//! Group subtrees are indivisible for structural edits and clipboard membership;
//! group rows own mixer/effect state, never clips, instruments or Console cells.
//! Playback admission is owned by hex-engine and may refuse unsupported hierarchy.
//!
//! # Dependencies
//! Uses hex-tuning and neutral hex-lattice-contract metadata/state. The pure
//! hex-plugin-state codec validates class identity for VST3 lanes and state
//! replacements. This crate never loads a plug-in or depends on DSP implementations.
//!
//! # Does not own
//! Does not render DSP, access audio devices or maintain a parallel UI editing model. Audio
//! placement uses project-rate frames; MIDI uses checked Q32.32 quarter-note beats. Failed
//! preparation must preserve project, IDs and history.
pub use midi::{
    MAX_MIDI_CC_LANES, MAX_MIDI_EXPRESSION_POINTS, MAX_NOTE_EXPRESSION_POINTS,
    MAX_NOTE_PITCH_OFFSET_CENTS, MIN_NOTE_PITCH_OFFSET_CENTS, MidiExpressionLane, MidiLaneKind,
    MidiLanePoint, NoteExpression, NoteExpressionPoint,
};
mod automation_mode;
pub use automation_mode::{
    AutomationMode, AutomationModeOwner, AutomationModeOwnerSnapshot, AutomationModeSnapshot,
    AutomationWriteStyle, MAX_AUTOMATION_MODE_ENTRIES,
};
mod device_output_routing;
pub use device_output_routing::{
    DeviceOutputDestination, DeviceOutputRoute, DeviceOutputRouteSnapshot, MAX_DEVICE_OUTPUT_BUSES,
    MAX_DEVICE_OUTPUT_ROUTES,
};
mod sidechain;
pub use sidechain::{MAX_SIDECHAIN_ROUTES, SidechainRoute, SidechainRouteSnapshot};
mod focal_points;
pub use focal_points::{
    DEFAULT_MARK_TYPES, FocalMarkTarget, FocalRange, FocalRangeSnapshot,
    MAX_FOCAL_RANGES_PER_TRACK, MAX_MARK_TYPE_BYTES, MAX_MARK_TYPE_CHARS, MAX_MARK_TYPES, MarkType,
    MarkTypeSnapshot, TrackFocalRangesSnapshot,
};
mod arrangement_locators;
mod arrangement_occupancy;
pub use arrangement_locators::{
    ArrangementLocator, ArrangementLocatorAppearance, ArrangementLocatorSnapshot, LocatorReview,
    MAX_ARRANGEMENT_LOCATORS,
};
mod arrangement_sections;
pub use arrangement_sections::{
    ArrangementSection, ArrangementSectionSnapshot, AutoFirstSection, AutoFirstSectionSnapshot,
    MAX_ARRANGEMENT_SECTIONS, SceneTimeClipboard, SceneTimeEdit, SectionClipboard,
    SectionReorderPreview, SectionSplicePreview,
};
mod audio_event_fade;
mod audio_events;
pub use audio_event_fade::AudioEventFade;
mod project_rate;
pub use project_rate::SampleRateMode;
mod project_tempo;
mod reference_track;
pub use reference_track::{
    MAX_REFERENCE_SLOT_LABEL_BYTES, REFERENCE_GAIN_MAX_MILLIDB, REFERENCE_GAIN_MIN_MILLIDB,
    REFERENCE_SLOT_COUNT, ReferenceSlot, ReferenceTrack, ReferenceTrackAssetImport,
    ReferenceTrackSnapshot,
};
mod track_gain_group;
pub use track_gain_group::RelativeTrackGains;
mod retained_audio;
pub use retained_audio::MAX_RETAINED_AUDIO_DEPTH;
mod drum_pad;
mod track_groups;
mod track_name;
mod track_tags;
pub use track_tags::{
    MAX_PROJECT_TAG_COLORS, MAX_TRACK_TAG_BYTES, MAX_TRACK_TAG_CHARS, MAX_TRACK_TAGS, TrackTag,
};
mod track_order;
pub use audio_events::{
    AudioEvent, AudioEventEdit, AudioEventSampleTarget, AudioEventTransform, AudioEventWarpSource,
    AudioEvents, MAX_AUDIO_EVENTS, MAX_AUDIO_SECTIONS, RetainedAudioRoot,
};
pub use track_groups::{
    MAX_GROUP_DEPTH, TrackDestination, TrackHierarchy, TrackHierarchyRow, TrackKind,
};
pub use track_order::TrackSelectionIds;
mod audio_edit;
mod clip_activation;
pub use clip_activation::ClearMutedClipsScope;
mod clip_alias;
mod clip_alias_commands;
mod clip_alias_edit;
pub use clip_alias::{
    AliasContentSnapshot, AliasMemberSnapshot, AliasSourceSnapshot, ClipAliasesSnapshot,
};
mod audio_event_group;
mod normalized_audio;
pub use normalized_audio::{NormalizeTarget, NormalizedSample};
mod audio_event_placement_preview;
mod audio_event_timeline;
pub use audio_event_placement_preview::AudioEventPlacementPreview;
mod clip_fade_split;
mod clip_fade_trim;
mod clip_length;
mod clip_split_length;
pub use clip_length::MIN_CLIP_LENGTH;
mod clip_name;
pub use clip_name::{audio_file_stem, imported_clip_name, sample_track_name};
mod clip_selection_edit;
mod content_window;
mod selection_fades;
mod source_ranges;
pub use audio_edit::{
    AudioClipContent, AudioClipDomain, AudioClipEdit, AudioClipFadeClock, AudioClipTiming,
    AudioContentView, AudioDomainClock, AudioFadeProjection, AudioImportWarp,
    AudioProcessingProjection, AudioViewMode, AudioViewOccurrence, AudioViewPlacement,
    AudioViewProjection, AudioViewResize, AudioViewResizeOperation, BeatsPreserve, BeatsTail,
    DirectedFadeClock, MAX_AUDIO_DOMAIN_FRAMES, MAX_AUDIO_POINTS, MAX_SOURCE_GAIN,
    MAX_SPARSE_AUDIO_TIMELINE_FRAMES, MusicalEventSource, ProjectedAudioCycles, ProjectedAudioFade,
    ProjectedOuterAudioFade, SOURCE_GAIN_UNITY, SourceGainPoint, WarpMarker, WarpMode,
    WarpResampler, WarpSettings, audio_projection_beat, audio_projection_frame,
    audio_projection_frame_q32, default_audio_warp, preview_audio_clip_stretch,
    preview_audio_view_resize, preview_view_resize,
};
pub use clip_selection_edit::{ClipCommandScope, ClipEdit, ClipFadeEdit, WarpAdjustment};
pub use content_window::{ContentWindow, RepeatBoundaryPlan, RepeatCycles};
mod appearance;
mod bounce;
mod clip_conversion;
pub use appearance::{ClipFlavor, ElementColor};
pub use bounce::{
    BounceAdoption, BounceDrop, BounceFile, BounceMergeSource, BouncePasteSource, BounceSource,
    BounceTarget, BounceTrack, MAX_ARRANGEMENT_BOUNCE_FRAMES, MergeIntoPlan,
};
pub use clip_conversion::AUDIO_TO_MIDI_UNSUPPORTED;
mod track_clipboard;
pub use track_clipboard::{ClipTrackSetup, TrackClipboard};
mod clip_clipboard;
mod clip_consolidate;
pub use clip_consolidate::{LoopStep, TimeRangeGrouping};
mod clip_copy;
mod clip_duplicate;
mod clip_group;
mod clip_group_preview;
mod clip_reverse;
mod clip_silence;
pub use clip_clipboard::{ArrangementClipboard, ClipClipboard};
pub use clip_group::{ClipGroupContent, ClipGroupPosition, ClipGroupPreview, RepeatEdge};
pub use clip_group_preview::ClipGroupMovePreview;
pub use clip_silence::ClipSilencePlan;
mod clip_fragment;
mod conversion;
mod device;
mod device_automation;
mod device_modulation;
pub use device_modulation::{
    AudioModulationInput, DeviceModulation, DeviceModulationRoute,
    MAX_MODULATION_ROUTES_PER_DEVICE, MAX_MODULATORS_PER_DEVICE, MAX_PROJECT_MODULATION_ROUTES,
    MAX_PROJECT_MODULATOR_STATE_BYTES, MAX_PROJECT_MODULATORS, MixerModulationTarget,
    ModulationAmount, ModulationDestination, ModulationOutputId, ModulationRange,
    ModulationRouteId, ModulationScale, ModulationSourceId, Modulator,
};
mod device_inventory;
pub use device_inventory::{DeviceLocation, DeviceOwner};
mod device_unit_template;
mod track_template;
pub use device_automation::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue,
    CurveTension, DeviceAutomation, DeviceAutomationReplacement, DeviceAutomationTarget,
    DeviceAutomationTouchSpan, DeviceAutomationTouchStep, MAX_DEVICE_AUTOMATION_LANES,
    MAX_DEVICE_AUTOMATION_POINTS, MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
    MAX_DEVICE_AUTOMATION_TOUCH_SPANS, MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE,
    MAX_PROJECT_DOCUMENT_BYTES, validate_device_automation,
};
pub use track_template::TrackTemplate;
mod freeze;
mod shared_source_groups;
pub use shared_source_groups::SharedSourceConversion;
mod group_instruments;
mod track_device_automation;
pub use freeze::{FrozenTrackSnapshot, TrackFreezeState};
pub use track_device_automation::{
    EditedLane, ParameterReader, ParameterReading, TrackDeviceAutomation,
    TrackDeviceAutomationSnapshot,
};
mod mixer_automation;
pub use device_inventory::MAX_SERIAL_DEVICE_DEPTH;
pub use device_unit_template::{
    DeviceUnitClass, MAX_PORTABLE_DEVICE_UNIT_ASSETS, MAX_PORTABLE_DEVICE_UNIT_NODES,
    MAX_PORTABLE_DEVICE_UNIT_PAYLOAD_BYTES, PortableDeviceAsset, PortableDeviceNode,
    PortableDeviceUnit,
};
pub use mixer_automation::{
    MAX_MIXER_AUTOMATION_POINTS, MAX_MIXER_AUTOMATION_POINTS_PER_LANE, MixerAutomationLane,
    MixerAutomationPoint, MixerLaneTarget, SendAutomationSnapshot, TrackMixerAutomationSnapshot,
    validate_mixer_points,
};
mod device_clipboard;
pub use device_clipboard::{
    DeviceChainOwner, DeviceChainSection, DeviceClipboard, DeviceSelectionIds,
};
mod device_comparison;
mod sound_bank;
pub use sound_bank::TrackSound;
mod device_initialization;
pub use device_initialization::{
    DeviceInitialization, RegisterUnitOriginal, ReservedUnitOriginal, UnitAssetResolution,
};
mod main_devices;
pub use device_comparison::{DeviceComparison, DeviceComparisonAction, DeviceVariant};
mod native_sources;
pub use native_sources::{
    MAX_NATIVE_SOURCES, MAX_SOURCE_DEVICES, NativeSource, NativeSourceSnapshot,
};
mod device_assets;
pub use device::{
    Device, MAX_DEVICES, MAX_DEVICES_PER_TRACK, MAX_MIDI_PROCESSORS_PER_TRACK,
    TEST_INSTRUMENT_TYPE_ID, test_instrument_state,
};
mod edit;
pub use clip_fragment::{preview_clip_fragment, preview_clip_fragment_with_tempo};
pub use conversion::{
    IDENTITY_CONVERSION, SINC_CONVERSION_V1, SINC_CONVERSION_V2, converted_frame_count,
    import_conversion_version, validate_conversion_metadata,
};
mod history;
mod instrument_history;
mod midi_history;
pub use midi_history::MidiHistoryEffect;
mod provenance;
pub use provenance::{ImportProvenance, MAX_IMPORT_DOCUMENT_BYTES};
mod time_range;
pub use time_range::{RangeClipboard, TimeRange};
mod gain_envelope;
mod gain_touch;
mod group_output_mute;
pub use gain_touch::{
    GAIN_TOUCH_UNSUPPORTED, GainLane, GainTouchContext, GainTouchSpan, GainTouchStep,
    MAX_GAIN_TOUCH_SPANS_PER_TRACK, MAX_GAIN_TOUCH_STEPS_PER_SPAN, validate_gain_lane_parts,
};
pub use group_output_mute::{GroupOutputMuteRange, MAX_GROUP_OUTPUT_MUTE_RANGES};
pub mod generator;
mod midi;
mod midi_batch;
mod midi_note_overwrite;
mod midi_playback;
mod midi_source_prefix;
mod midi_source_range;
mod midi_stretch;
pub use midi_stretch::MidiClipStretch;
mod midi_volume;
pub use gain_envelope::{
    AUTOMATION_EDIT_UNSUPPORTED, GainInterpolation, GainPoint, MAX_GAIN_POINTS,
    MAX_GAIN_POINTS_PER_TRACK, validate_gain_envelope,
};
pub use midi_volume::{
    MAX_MIDI_VOLUME_POINTS, MAX_MIDI_VOLUME_POINTS_PER_CLIP, MidiClipGain, MidiClipVolume,
    MidiClipVolumePoint,
};
mod playable_routing;
pub(crate) use playable_routing::RoutingSnapshotSlices;
mod return_feeds;
mod returns;
mod routing;
pub use playable_routing::{
    AudioFeed, AudioFeedSnapshot, InputMonitoring, MAX_AUDIO_FEEDS, MAX_MIDI_ROUTES, MidiRoute,
    MidiRouteSnapshot, TrackIoSnapshot, TrackOutputDestination,
};
pub use return_feeds::{MAX_RETURN_FEEDS, ReturnFeed, ReturnFeedSnapshot};
pub use routing::{
    MAX_AUTHORED_ROUTES, ROUTING_UNSUPPORTED, RoutingEdge, RoutingOwner, RoutingSignal,
};
mod console_performance;
mod console_to_arrangement;
pub use console_performance::{ConsoleElapsed, ConsoleTake, ConsoleTakeClip, grid_beat_at_frame};
pub use console_to_arrangement::ConsolePlacement;
mod groove;
pub use groove::{Groove, GrooveEdit, GroovePool, GrooveSettings, MAX_GROOVE_HITS, MAX_GROOVES};
mod metronome;
pub use metronome::{MetronomePattern, MetronomeSettings, MetronomeSound};
mod scene_metronome;
pub use scene_metronome::{MetronomePrint, SceneMetronome};
mod session;
mod session_cell_block;
mod snapshot;
mod split_tracks;
pub use session::{
    ClipFollowAction, ClipFollowActionSnapshot, ClipFollowTarget, ClipFollowTargetSnapshot,
    ConsolePad, ConsolePadAction, ConsolePadControl, ConsolePadSnapshot, MAX_CLIP_FOLLOW_PASSES,
    MAX_CONSOLE_PAD_PORT_BYTES, MAX_CONSOLE_PADS, MAX_SCENE_FOLLOW_BARS, MAX_SCENE_MORPH_BARS,
    MAX_SCENE_RECALL_VALUES, Scene, SceneFollowAction, SceneFollowActionSnapshot,
    SceneLeadInSnapshot, SceneRecallSnapshot, SceneRecallTarget, SceneRecallValue,
    SceneRecallValueSnapshot, SceneTimeline, SessionAudioClip, SessionAudioLoop,
    SessionAudioRepeat, SessionCell, SessionCellContent, SessionClipPlacement, SessionColumnTarget,
    SessionGrid, SessionMidiClip, SessionSceneTarget, TrackFollowOrder, session_audio_source_frame,
};
pub mod timebase;
pub use edit::{
    AutomationCommand, CapturedNoteBatch, ClipCommand, Command, Created, DeviceCommand,
    InstrumentAssetOwner, InstrumentLoadDestination, InstrumentLoadPlacement, LinkedSourceEdit,
    MidiCommand, MidiExpressiveNoteInsert, MidiNoteInsert, MidiNoteUpdate, RoutingCommand,
    SectionCommand, SplitTarget, TrackCommand, TrackDeviceSlot,
};
pub use history::{
    CapturedAudioCell, CapturedMidiCell, Editor, HistoryRemoval, SampleRateHistoryAction,
    StagedProjectEdit, StagedProjectHistory,
};
mod import_existing;
pub use import_existing::ExistingAudioPlacement;
pub use instrument_history::{
    InstrumentAssetHistoryDelta, InstrumentHistoryDelta, InstrumentHistoryOwner,
};
pub use midi::{
    MidiClip, MidiClipTrim, MidiContent, MidiNote, MidiOneShotBoundary, MidiSource,
    MidiSourceIdentity, MidiSourceWeakIdentity, TrackContent,
};
mod midi_loop_resize;
pub use midi_loop_resize::{MidiClipLoopResize, MidiViewResizeOperation};
pub use midi_note_overwrite::{
    MidiNoteOverwriteChange, MidiNoteOverwriteGeometry, MidiNoteOverwritePreview,
};
pub use midi_playback::{
    MidiNoteOccurrence, MidiNoteOccurrenceIter, MidiNoteOccurrencePlan, MidiSourcePlayback,
};
pub use returns::{MAX_RETURN_SENDS_PER_TRACK, MAX_RETURN_TRACKS, ReturnTrack, SendLevel};
pub use snapshot::{
    AssetSnapshot, ClipSnapshot, DeviceChainOutSectionSnapshot, DeviceChainOwnerSnapshot,
    DeviceSnapshot, GroupTrackLimitSnapshot, MidiClipSnapshot, MidiNoteSnapshot,
    MidiSourceSnapshot, ReturnTrackSnapshot, SceneSnapshot, SceneTimelineSnapshot,
    SendLevelSnapshot, SessionAudioClipSnapshot, SessionCellContentSnapshot, SessionCellSnapshot,
    SessionMidiClipSnapshot, SessionSnapshot, Snapshot, TrackContentSnapshot,
    TrackMidiProcessorSnapshot, TrackSnapshot,
};
use std::{fmt, path::PathBuf, sync::Arc};
pub use timebase::{
    AUTOMATION_PROJECTION_VERSION, BeatPulse, BeatTime, CapturedAutomationProjection,
    InputQuantization, MAX_METER_POINTS, MAX_TEMPO_POINTS, Meter, MeterMap, MeterMapCopyCustody,
    MeterMapCopyError, MeterMapCopyPhase, MeterMapOwnedAllocationLayout, MeterPoint, MeterPosition,
    MusicalGridSegment, ResolvedInputGrid, Tempo, TempoMap, TempoMapCopyCustody, TempoMapCopyError,
    TempoMapCopyPhase, TempoMapOwnedAllocationLayout, TempoPoint, query_beat_pulses,
    visit_automation_projection_identity,
};

pub const MAX_TRACKS: usize = 256;
pub const MAX_ASSETS: usize = 4_096;
pub const MAX_CLIPS: usize = 16_384;
mod midi_capacity;
pub use midi_capacity::midi_note_capacity;
pub const MAX_NAME_BYTES: usize = 1_024;
pub const MAX_SCENES: usize = 256;
pub const MAX_SESSION_CELLS: usize = 65_536;

macro_rules! identifier {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(u64);
        impl $name {
            pub fn value(self) -> u64 {
                self.0
            }
        }
    };
}
identifier!(TrackId);
identifier!(AssetId);
identifier!(ClipId);
identifier!(AliasSourceId);
identifier!(NoteId);
identifier!(SceneId);
identifier!(DeviceId);
identifier!(ReturnId);
identifier!(RouteId);
identifier!(SectionId);
identifier!(LocatorId);
identifier!(SourceId);
identifier!(MarkTypeId);

/// Optional half-open timeline region used by prepared playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopRegion {
    start: u64,
    end: u64,
    enabled: bool,
}
impl LoopRegion {
    pub fn new(start: u64, end: u64, enabled: bool) -> Result<Self, Invalid> {
        if start >= end {
            return Err(Invalid("loop region start must be before its end"));
        }
        Ok(Self {
            start,
            end,
            enabled,
        })
    }
    pub fn start(self) -> u64 {
        self.start
    }
    pub fn end(self) -> u64 {
        self.end
    }
    pub fn enabled(self) -> bool {
        self.enabled
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub &'static str);
impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Invalid {}

/// Expected normalized original PCM content. Presence marks a device-original
/// asset, never an ordinary clip derivative. Values grant no native custody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OriginalSourceFacts {
    law_version: u32,
    content_digest: [u8; 32],
}
impl OriginalSourceFacts {
    /// Domain/rate/frame/f32-bit law owned by the native resource catalog.
    pub const LAW_VERSION: u32 = 1;
    pub fn new(law_version: u32, content_digest: [u8; 32]) -> Result<Self, Invalid> {
        if law_version != Self::LAW_VERSION {
            return Err(Invalid("unsupported original source content law"));
        }
        Ok(Self {
            law_version,
            content_digest,
        })
    }
    pub fn law_version(self) -> u32 {
        self.law_version
    }
    pub fn content_digest(self) -> [u8; 32] {
        self.content_digest
    }
}

/// Exact file-content identity used to recover a relocated audio source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AssetFingerprint {
    byte_len: u64,
    sha256: [u8; 32],
}

impl AssetFingerprint {
    pub const MAX_BYTE_LEN: u64 = 4 * 1024 * 1024 * 1024;

    pub fn new(byte_len: u64, sha256: [u8; 32]) -> Result<Self, Invalid> {
        if !(1..=Self::MAX_BYTE_LEN).contains(&byte_len) {
            return Err(Invalid(
                "audio source fingerprint byte count is unsupported",
            ));
        }
        Ok(Self { byte_len, sha256 })
    }

    pub const fn byte_len(self) -> u64 {
        self.byte_len
    }

    pub const fn sha256(self) -> [u8; 32] {
        self.sha256
    }
}

/// Location and validated metadata. Paths/names retain the user's casing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub(crate) source_fingerprint: Option<AssetFingerprint>,
    pub(crate) original_source: Option<OriginalSourceFacts>,
    pub(crate) id: AssetId,
    pub(crate) path: PathBuf,
    pub(crate) source_sample_rate: u32,
    pub(crate) source_frames: u64,
    pub(crate) playback_frames: u64,
    pub(crate) conversion_version: u32,
}
impl Asset {
    pub fn source_fingerprint(&self) -> Option<AssetFingerprint> {
        self.source_fingerprint
    }
    pub fn original_source(&self) -> Option<OriginalSourceFacts> {
        self.original_source
    }
    pub fn id(&self) -> AssetId {
        self.id
    }
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
    pub fn frames(&self) -> u64 {
        self.playback_frames
    }
    /// Frame count in the original source file.
    pub fn source_frames(&self) -> u64 {
        self.source_frames
    }
    /// Sample rate of the original source file.
    pub fn source_sample_rate(&self) -> u32 {
        self.source_sample_rate
    }
    /// Frame count after conversion to the project rate.
    pub fn playback_frames(&self) -> u64 {
        self.playback_frames
    }
    /// Stable conversion algorithm identifier used to produce playback PCM.
    pub fn conversion_version(&self) -> u32 {
        self.conversion_version
    }
}

mod clip_fade;
pub use clip_fade::{ClipFade, FadeCurveLaw};

/// Edge used by clip trimming and structural section resizing.
/// Clip trim uses an absolute frame. Section resize changes the prefix/suffix
/// length while keeping its start fixed and rippling later song content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimEdge {
    /// Leading edge or section prefix.
    Left,
    /// Trailing edge or section suffix.
    Right,
}
/// Saved clip-local gain in integer millidecibels, before track processing.
/// The finite -60..=24 dB range does not imply normalization or output limiting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClipGain(i32);
impl ClipGain {
    pub const MIN_MILLIDB: i32 = -60_000;
    pub const MAX_MILLIDB: i32 = 24_000;
    pub const UNITY: Self = Self(0);

    pub fn new(millidb: i32) -> Result<Self, Invalid> {
        if !(Self::MIN_MILLIDB..=Self::MAX_MILLIDB).contains(&millidb) {
            return Err(Invalid("clip gain must be within -60..24 db"));
        }
        Ok(Self(millidb))
    }
    pub fn millidb(self) -> i32 {
        self.0
    }
    /// Control-side coefficient conversion; prepare once, never per audio sample.
    pub fn linear(self) -> f32 {
        if self == Self::UNITY {
            1.0
        } else {
            10.0_f64.powf(f64::from(self.0) / 20_000.0) as f32
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clip {
    pub(crate) active: bool,
    // Immutable authored label shared by private candidates/history. Rename
    // replaces this value; public snapshots retain their owned String contract.
    pub(crate) name: Arc<str>,
    pub(crate) flavor: crate::ClipFlavor,
    pub(crate) id: ClipId,
    pub(crate) asset: AssetId,
    pub(crate) start: u64,
    pub(crate) duration: u64,
    pub(crate) source_offset: u64,
    pub(crate) source_length: u64,
    pub(crate) looping: bool,
    pub(crate) source_phase: u64,
    pub(crate) fade: ClipFade,
    pub(crate) gain: ClipGain,
    pub(crate) edit: Option<Arc<AudioClipEdit>>,
}
impl Clip {
    /// Authored clip activation, independent of track mute or selection.
    pub fn active(&self) -> bool {
        self.active
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn flavor(&self) -> crate::ClipFlavor {
        self.flavor
    }
    pub fn id(&self) -> ClipId {
        self.id
    }
    pub fn asset(&self) -> AssetId {
        self.asset
    }
    pub fn start(&self) -> u64 {
        self.start
    }
    pub fn duration(&self) -> u64 {
        self.duration
    }
    pub fn source_offset(&self) -> u64 {
        self.source_offset
    }
    pub fn source_length(&self) -> u64 {
        self.source_length
    }
    pub fn looping(&self) -> bool {
        self.looping
    }
    /// Whether this audio clip repeats across its outer Arrangement span.
    ///
    /// When a retained outer view placement is present, its [`AudioViewMode`]
    /// governs repetition (`Repeat` vs `Once`/`OnceWithLead`); otherwise the
    /// source-level [`Self::looping`] policy applies.
    pub fn repeats(&self) -> bool {
        self.audio_edit()
            .and_then(|edit| edit.placement)
            .map_or(self.looping, |placement| {
                placement.mode == AudioViewMode::Repeat
            })
    }
    /// Source-relative playback position at the clip's timeline start.
    pub fn source_phase(&self) -> u64 {
        self.source_phase
    }
    pub fn fade(&self) -> ClipFade {
        self.fade
    }
    pub fn gain(&self) -> ClipGain {
        self.gain
    }
    /// Authored fade in its retained reference-frame domain. A musical fade is
    /// not a newly linear frame fade; use its read-only projected gain for geometry.
    pub fn retained_fade(&self) -> ClipFade {
        self.edit
            .as_ref()
            .map_or(self.fade, |edit| edit.domain.fade)
    }

    pub fn audio_edit(&self) -> Option<&AudioClipEdit> {
        self.edit.as_deref()
    }

    pub(crate) fn audio_edit_mut(&mut self) -> Option<&mut AudioClipEdit> {
        self.edit.as_mut().map(Arc::make_mut)
    }

    /// Trim the selected lower fade handle and its clip edge together. `frame`
    /// is the absolute edge (exclusive for the right edge), with source/domain
    /// bounds and the authored upper fade endpoint applied by the model.
    pub fn preview_fade_edge_trim(
        &self,
        edge: TrimEdge,
        frame: u64,
        asset_playback_frames: u64,
        tempo: &TempoMap,
    ) -> Result<Self, Invalid> {
        crate::clip_fade_trim::preview(self, edge, frame, asset_playback_frames, tempo)
    }

    /// Resize one Arrangement edge, carrying the instance fade with it.
    pub fn preview_edge_trim_with_tempo(
        &self,
        edge: TrimEdge,
        frame: u64,
        asset_playback_frames: u64,
        tempo: &TempoMap,
    ) -> Result<Self, Invalid> {
        self.preview_edge_crop_with_tempo(edge, frame, asset_playback_frames, tempo)?
            .with_resized_instance_fade(self, tempo)
    }

    /// Source geometry shared by interactive resize and the lower fade
    /// handle, whose upper fade point stays fixed independently.
    pub(crate) fn preview_edge_crop_with_tempo(
        &self,
        edge: TrimEdge,
        frame: u64,
        asset_playback_frames: u64,
        tempo: &TempoMap,
    ) -> Result<Self, Invalid> {
        if self.edit.is_some() {
            crate::audio_edit::trim_view(self, edge, frame, tempo)
        } else {
            self.preview_edge_trim(edge, frame, asset_playback_frames)
        }
    }

    /// Return canonical edge-trim metadata for UI preview without cloning the project.
    /// `frame` is an absolute timeline frame and `asset_playback_frames` is the
    /// prepared project-rate asset length.
    pub fn preview_edge_trim(
        &self,
        edge: TrimEdge,
        frame: u64,
        asset_playback_frames: u64,
    ) -> Result<Self, Invalid> {
        crate::edit::preview_edge_trim(self, edge, frame, asset_playback_frames)
    }
}

mod track_model;
pub(crate) use track_model::CowContent;
pub use track_model::{
    MAX_GROUP_TRACK_LIMIT, OrderedDeviceChain, Track, TrackData, TrackDeviceRef,
};
mod project_model;
pub use project_model::{
    DEFAULT_TARGET_GAIN_DB, MAX_TARGET_GAIN_DB, MIN_TARGET_GAIN_DB, Project,
    validate_target_gain_db,
};
