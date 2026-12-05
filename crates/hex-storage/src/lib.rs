//! # Purpose
//! Own strict canonical project metadata serialization, recoverable file and folder publication and independent
//! source-bound automation recording drafts and disposable playback extents. Drafts are not canonical lane references.
//!
//! # Dependencies
//! Uses hex-project, hex-text, hex-tuning, hex-lattice-contract, hex-plugin-state, base64, serde/serde_json, sha2 and fs2, plus
//! tempfile for anonymous scratch storage, libc errno/flags, rustix's safe exclusive rename for create-new publication and its safe
//! xattr calls to keep a replaced project's extended attributes, and same-file on Windows
//! for hardlink/alias file identity checks.
//!
//! # Does not own
//! Does not decode PCM, construct DSP, access callback state or silently convert unsupported
//! formats. Unsupported/malformed input refuses without rewriting the original file.
//! Interrupted-save temporaries remain for deliberate inspection: their names and ages do not
//! establish ownership or authorize deletion.
pub mod automation_draft;
pub mod device_packages;
pub mod factory_library;
mod files;
mod journal;
pub mod preset;
pub mod project_folder;
pub mod project_name;
mod publication;
pub use hex_text as text;
pub mod tuning_library;
pub use journal::{
    Journal, JournalFingerprint, JournalRestartOutcome, JournalRestartToken, MAX_UNTITLED_SLOTS,
    UntitledSlotClaim, journal_lock_path, journal_path, load_journal, restart_journal,
    untitled_owner_path, untitled_slot_path,
};
mod audio_edit;
mod extended_attributes;
pub mod playback_cache;
mod replacement;
mod schema;
pub mod temporaries;
#[cfg(test)]
pub(crate) mod test_temp;
pub mod wav_analysis;
pub use extended_attributes::MetadataWarning;
pub use files::{
    FileToken, SaveNewOutcome, load, load_with_token, matches_any_existing_file,
    same_existing_file, save_new, save_new_with_outcome, save_new_with_token,
};
use hex_project::Project;
pub use replacement::{
    PreparedReplacement, RecoveryDocument, ReplaceOutcome, ReplaceWarning, load_recovery,
    prepare_replacement_within, recovery_path, replace_confirmed, replace_existing,
};
use std::{fmt, io, path::PathBuf};
pub use temporaries::{
    AbandonedStage, AbandonedStageKind, discard_verified_stage, inspect_abandoned_stages,
    recover_abandoned_stage_as,
};

/// Current saved-project schema for projects without sinc v2 media; independent
/// of the application version. Such projects keep the layout older readers open.
/// Schema63 records automatic track names; earlier names migrate as user-set.
/// Schema62 adds independent MIDI clip gain; schema61 migrates at unity.
/// Schema59 is a reserved incompatible development layout and remains unsupported.
pub const CURRENT_SCHEMA_VERSION: u32 = 63;

/// Schema written only for projects containing `SINC_CONVERSION_V2` assets:
/// schema63 plus each catalog row's actual conversion version. Readers before
/// schema64 refuse it as newer, so saving one over an older file needs consent.
pub const SINC_V2_SCHEMA_VERSION: u32 = 64;

/// Schema written only for projects whose audio content names a warp resampler
/// law other than the one its pitch/warp state implies (in practice, content
/// rendered with the v2 law): schema64 (or schema63) plus an optional
/// `warp_resampler` domain field. See `schema::warp_resampler` for migration.
/// Readers before schema65 refuse it as newer, so such a save needs consent.
pub const WARP_RESAMPLER_SCHEMA_VERSION: u32 = 65;

/// Schema written only for projects with a directed audio content view whose
/// read resampler law differs from the one its clip clock implies (in practice,
/// a new musical-clock view read with v2): the schema65-or-older layout plus an
/// optional `read_resampler` view field. See `schema::content_view_resampler`.
/// Readers before schema66 refuse it as newer, so such a save needs consent.
pub const CONTENT_VIEW_RESAMPLER_SCHEMA_VERSION: u32 = 66;

/// Schema written only for projects containing a saved native device state
/// newer than schema66 readers decode (in practice a Sampler v3 state with a
/// loop crossfade): the schema66-or-older layout, unchanged. See
/// `schema::sampler_crossfade`. Readers before schema67 refuse it as newer, so
/// such a save needs consent.
pub const DEVICE_STATE_SCHEMA_VERSION: u32 = 67;

/// Schema68 stores receiver-owned retained source paths; earlier readers refuse
/// these projects, so overwriting an older-format file requires consent.
pub const RETAINED_RECEIVER_SCHEMA_VERSION: u32 = 68;
/// Schema69 stores the Compressor's authored stereo sidechain source.
pub const SIDECHAIN_SCHEMA_VERSION: u32 = 69;
/// Newest schema this build opens; anything above it is refused as newer.
pub const NEWEST_SCHEMA_VERSION: u32 = CLAP_DEVICE_STATE_SCHEMA_VERSION;
/// Schema139 persists bounded opaque CLAP device state envelopes (`hex.clap`,
/// `clap_device_state` capability) on top of the unified capability manifest
/// layout. Older schema138 readers refuse schema139 cleanly, and projects
/// without CLAP device states keep their oldest compatible schema.
pub const CLAP_DEVICE_STATE_SCHEMA_VERSION: u32 = 139;
/// Schema138 persists note-triggered parameter snapshot modulators
/// (`note_snapshots_modulator` capability) on top of the unified capability
/// manifest layout. Older schema137 readers refuse schema138 cleanly, and
/// projects without note-snapshot modulators keep their oldest compatible schema.
pub const NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION: u32 = 138;
/// Schema137 persists project-defined visual mark types (`track_mark_types`
/// capability) and binds each track focal range to a `MarkTypeId` on top of
/// the unified capability manifest layout. Older schema136 readers refuse
/// schema137 cleanly; historical schemas `135..=136` with untyped
/// `track_focal_ranges` migrate explicitly by synthesizing one `"focus"` mark
/// type, and projects without mark types keep their oldest compatible schema.
pub const TRACK_MARK_TYPES_SCHEMA_VERSION: u32 = 137;
/// Schema136 persists non-zero vertical fade endpoint floor gains
/// (`fade_endpoint_floors` capability) on top of the unified capability
/// manifest layout. Older schema135 readers refuse schema136 cleanly, and
/// historical schemas `<= 135` migrate with zero endpoint floors.
pub const FADE_ENDPOINT_FLOORS_SCHEMA_VERSION: u32 = 136;
/// Schema135 persists per-track visual Arrangement focal ranges
/// (`track_focal_ranges` capability) on top of the unified capability
/// manifest layout. Older schema134 readers refuse schema135 cleanly, and
/// historical schemas `<= 134` migrate with empty focal ranges.
pub const TRACK_FOCAL_RANGES_SCHEMA_VERSION: u32 = 135;
/// Schema134 persists automatic first-section lifecycle state
/// (`auto_first_section` capability) on top of the unified capability
/// manifest layout. Older schema133 readers refuse schema134 cleanly, and
/// historical schemas `<= 133` migrate as `AutoFirstSection::Manual`.
pub const AUTO_FIRST_SECTION_SCHEMA_VERSION: u32 = 134;
/// Schema133 adds canonical multi-output device bus routes
/// (`device_output_routes` capability) on top of the unified capability
/// manifest layout. Older schema132 readers refuse schema133 cleanly.
pub const DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION: u32 = 133;
/// Schema132 adds optional per-track pre-instrument native MIDI processors
/// (`midi_processor` capability) on top of the unified capability manifest
/// layout. Older schema131 readers refuse schema132 cleanly.
pub const MIDI_PROCESSOR_SCHEMA_VERSION: u32 = 132;
/// Schema131 adds optional `linked_scene_id` references on Arrangement sections
/// (`linked_scene_placements` capability) on top of the unified capability
/// manifest layout. Older schema130 readers refuse schema131 cleanly.
pub const LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION: u32 = 131;
/// Schema130 adds bounded deterministic next-scene Session follow actions
/// (`session_follow_action` capability) on top of the unified capability
/// manifest layout. Older schema129 readers refuse schema130 cleanly.
pub const SESSION_FOLLOW_ACTION_SCHEMA_VERSION: u32 = 130;
/// Schema129 adds canonical per-track exclusive output routing and In/Auto/Off
/// input monitoring (`track_io_routing` capability) on top of the unified
/// capability manifest layout. Older schema128 readers refuse schema129 cleanly.
pub const TRACK_IO_ROUTING_SCHEMA_VERSION: u32 = 129;
/// Schema128 adds automation curve tension, canonical track mixer automation
/// lanes (balance/pan, mute, return sends), and persisted reversible track
/// freeze (`automation_curves_and_freeze` capability) on top of the unified
/// capability manifest layout. Older schema127 readers refuse schema128 cleanly.
pub const AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION: u32 = 128;
/// Schema127 adds bounded clip MIDI CC/pitch-bend lanes and per-note MPE
/// expression (`midi_expression` capability) on top of the unified capability
/// manifest layout. Older schema126 readers refuse schema127 cleanly.
pub const MIDI_EXPRESSION_SCHEMA_VERSION: u32 = 127;
/// Schema126 consolidates multi-feature projects into a single-pass canonical
/// layout with an explicit sorted capability manifest header. Schema125 is
/// already frozen as [`LARGE_VST3_STATE_SCHEMA_VERSION`].
pub const CAPABILITY_MANIFEST_SCHEMA_VERSION: u32 = 126;
/// Schema125 keeps large opaque VST3 envelopes outside the predecessor document.
pub const LARGE_VST3_STATE_SCHEMA_VERSION: u32 = 125;
/// Schema124 adds event-owned marker forks over an unchanged live source clock.
pub const EVENT_WARP_SOURCE_SCHEMA_VERSION: u32 = 124;
/// Schema123 admits an independent musical event source alongside a finite scope.
pub const SCOPED_MUSICAL_EVENTS_SCHEMA_VERSION: u32 = 123;
/// Schema122 preserves the instance fade's unwrapped destination clock.
pub const OUTER_CLIP_FADE_SCHEMA_VERSION: u32 = 122;
/// Schema121 stores long raw clips with retained inactive Warp settings.
pub const LONG_INACTIVE_WARP_SCHEMA_VERSION: u32 = 121;
/// Schema120 stores bounded long Tones/Texture roots over a valid prior document.
/// Older readers refuse this extension; see `schema::long_granular`.
pub const LONG_GRANULAR_SCHEMA_VERSION: u32 = 120;
/// Full-source long pitch with its retained frame-clock fade.
pub const LONG_PITCH_FADE_SCHEMA_VERSION: u32 = 119;
/// Independent frame-clock audio repeat periods containing silence.
pub const SILENT_REPEAT_SCHEMA_VERSION: u32 = 118;
/// Exact plain pitch of full frame domains beyond the resident transform cap.
pub const LONG_PITCH_SCHEMA_VERSION: u32 = 117;
/// Exact plain reversals of frame domains beyond the resident transform cap.
pub const LONG_REVERSE_SCHEMA_VERSION: u32 = 116;
/// Adds ordered pairs of device automation points at the same beat.
pub const COINCIDENT_AUTOMATION_SCHEMA_VERSION: u32 = 115;
/// Schema114 persists frame-anchored arrangement locators.
pub const ARRANGEMENT_LOCATOR_SCHEMA_VERSION: u32 = 114;
/// Schema113 stores the explicit S-curve laws over a complete prior project.
pub const S_CURVE_FADE_SCHEMA_VERSION: u32 = 113;

/// Schema70 stores an independent original source span for signed musical event placement.
pub const MUSICAL_EVENT_SOURCE_SCHEMA_VERSION: u32 = 70;
/// Schema71 extends the accepted frame extent for sparse one-shot Arrangement
/// event roots. Historical schemas keep the original dense extent contract.
pub const EXTENDED_FRAME_EVENTS_SCHEMA_VERSION: u32 = 71;
/// Schema72 adds canonical track tag assignments to the complete event layout.
pub const TRACK_TAGS_SCHEMA_VERSION: u32 = 72;
/// Schema73 stores a leading silent gate for a finite musical one-shot.
pub const LEADING_AUDIO_ONCE_SCHEMA_VERSION: u32 = 73;
/// Schema74 adds authored Arrangement group output mute ranges.
pub const GROUP_OUTPUT_MUTE_SCHEMA_VERSION: u32 = 74;
/// Schema75 preserves VST3 device envelopes beyond the historical 4 KiB bound.
pub const VST3_STATE_SIZE_SCHEMA_VERSION: u32 = 75;
/// Schema76 persists Follow Interface with its last applied effective rate.
/// Fixed-rate projects keep the oldest compatible schema.
pub const SAMPLE_RATE_MODE_SCHEMA_VERSION: u32 = 76;
/// Class-bound raw VST3 automation targets use a separate required inventory.
pub const VST3_AUTOMATION_SCHEMA_VERSION: u32 = 77;
/// Native Arrangement touch overlays above the original authored envelope.
pub const DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION: u32 = 78;
/// Class-bound raw VST3 touch overlays; schema78 retains its native-only contract.
pub const VST3_AUTOMATION_TOUCH_SCHEMA_VERSION: u32 = 79;
/// Schema80 adds bounded canonical serial-device parent membership.
pub const SERIAL_DEVICE_SCHEMA_VERSION: u32 = 80;
/// Schema81 retains device-local module configuration and source/route identities
/// over the complete prior envelope; older projects migrate with empty banks.
pub const DEVICE_MODULATION_SCHEMA_VERSION: u32 = 81;
/// Schema82 adds a required semantic color on every modulator slot.
pub const MODULATION_SLOT_COLOR_SCHEMA_VERSION: u32 = 82;
/// Schema83 opts in to bound source units with serial native effects.
pub const BOUND_SOURCE_EFFECT_SCHEMA_VERSION: u32 = 83;
/// Schema84 admits newer LFO payloads and retains full slot colors and bound units.
pub const LFO_SHAPE_SCHEMA_VERSION: u32 = 84;
/// Schema85 admits the typed free LFO rate destination in the existing source bank.
pub const LFO_RATE_ROUTE_SCHEMA_VERSION: u32 = 85;
/// Schema86 admits rate assignments to tempo-synced LFO slots.
pub const TEMPO_LFO_RATE_ROUTE_SCHEMA_VERSION: u32 = 86;
/// Schema87 admits the Audio Rate source alongside every prior bank configuration.
pub const AUDIO_RATE_MODULATOR_SCHEMA_VERSION: u32 = 87;
/// Native instrument touches retain their exact source role and base read mode.
pub const NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION: u32 = 88;
/// A device touch lane may exceed the original combined point limit.
pub const EXTENDED_AUTOMATION_TOUCH_SCHEMA_VERSION: u32 = 89;
/// FM4 source banks retain their complete underlying automation envelope.
pub const INSTRUMENT_MODULATION_SCHEMA_VERSION: u32 = 90;
/// Occurrence-owned pressure slots require a reader with the native voice grant.
pub const NOTE_PRESSURE_MODULATOR_SCHEMA_VERSION: u32 = 91;
/// A modulation inventory containing a latched Button source.
pub const BUTTON_MODULATOR_SCHEMA_VERSION: u32 = 92;
/// Schema93 admits the four-output Macro-4 module.
pub const MACRO_FOUR_MODULATOR_SCHEMA_VERSION: u32 = 93;
/// Schema94 requires a reader that can play a loaded Sampler modulation bank.
pub const SAMPLER_MODULATION_SCHEMA_VERSION: u32 = 94;
/// Schema95 admits the two-input Math source.
pub const MATH_MODULATOR_SCHEMA_VERSION: u32 = 95;
/// Schema96 admits the two-output Buttons source.
pub const BUTTONS_MODULATOR_SCHEMA_VERSION: u32 = 96;
/// Schema97 admits the three-input Mix source.
pub const MIX_MODULATOR_SCHEMA_VERSION: u32 = 97;
/// Schema98 admits a note-event Note Counter source.
pub const NOTE_COUNTER_MODULATOR_SCHEMA_VERSION: u32 = 98;
/// Schema100 retains native post-instrument source effect touch rows over the
/// complete prior codec, including modulation and other touch lanes.
pub const NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION: u32 = 100;
/// Schema101 admits the note-triggered Ramp source.
pub const RAMP_MODULATOR_SCHEMA_VERSION: u32 = 101;
/// Schema102 preserves source effect touches around a schema101 Ramp bank.
pub const SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION: u32 = 102;
/// Schema103 admits the note-off AHD source.
pub const AHD_RELEASE_MODULATOR_SCHEMA_VERSION: u32 = 103;
/// Schema104 preserves recorded source effect touches with an AHD bank.
pub const SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION: u32 = 104;
/// Schema105 admits the receiving-instrument ADSR source.
pub const ADSR_MODULATOR_SCHEMA_VERSION: u32 = 105;
/// Schema106 preserves recorded source effect touches with an ADSR bank.
pub const SOURCE_EFFECT_TOUCH_WITH_ADSR_SCHEMA_VERSION: u32 = 106;
/// Schema107 admits the signed Steps provider.
pub const STEPS_MODULATOR_SCHEMA_VERSION: u32 = 107;
/// Schema108 preserves recorded source effect touches with a Steps bank.
pub const SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION: u32 = 108;
/// Schema109 admits Arrangement-synced Steps alongside free-running patterns.
pub const ARRANGEMENT_STEPS_SCHEMA_VERSION: u32 = 109;
/// Schema110 preserves recorded source effect touches with Arrangement Steps.
pub const SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION: u32 = 110;
/// Schema111 admits playable mutable Operator modulation banks.
pub const OPERATOR_MODULATION_SCHEMA_VERSION: u32 = 111;
/// Schema112 preserves recorded source effect touches with an Operator bank.
pub const SOURCE_EFFECT_TOUCH_WITH_OPERATOR_MODULATION_SCHEMA_VERSION: u32 = 112;

fn contains_larger_device_state(project: &Project) -> bool {
    schema::device_assets::authored_states(project)
        .any(|state| state.payload().len() > hex_lattice_contract::MAX_NATIVE_DEVICE_STATE_BYTES)
}

fn contains_leading_audio_once(project: &Project) -> bool {
    project
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .flat_map(|clip| {
            std::iter::once(clip).chain(clip.retained_audio_roots().map(|root| &root.clip))
        })
        .any(|clip| {
            clip.audio_edit()
                .and_then(|edit| edit.placement)
                .is_some_and(|placement| {
                    matches!(placement.mode, hex_project::AudioViewMode::OnceWithLead(_))
                })
        })
}

fn contains_extended_frame_events(project: &Project) -> bool {
    project
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .any(|clip| {
            clip.audio_edit().is_some_and(|edit| {
                matches!(edit.domain.clock, hex_project::AudioDomainClock::Frames(length)
                if length > hex_project::MAX_AUDIO_DOMAIN_FRAMES)
            })
        })
}

/// Schema [`encode`] writes for `project`:
/// [`LONG_PITCH_SCHEMA_VERSION`] for exact long plain pitch,
/// [`LONG_REVERSE_SCHEMA_VERSION`] for an exact long plain reversal,
/// [`VST3_AUTOMATION_SCHEMA_VERSION`] when VST3 lanes are present,
/// [`SAMPLE_RATE_MODE_SCHEMA_VERSION`] when the mode is Follow Interface,
/// [`VST3_STATE_SIZE_SCHEMA_VERSION`] when any VST3 state exceeds 4 KiB,
/// [`GROUP_OUTPUT_MUTE_SCHEMA_VERSION`] when a group output has authored mute ranges,
/// [`LEADING_AUDIO_ONCE_SCHEMA_VERSION`] for a finite musical placement with a silent lead,
/// [`TRACK_TAGS_SCHEMA_VERSION`] when track tags are present,
/// [`EXTENDED_FRAME_EVENTS_SCHEMA_VERSION`] for an extended frame-event root,
/// [`MUSICAL_EVENT_SOURCE_SCHEMA_VERSION`] for an independent musical event source,
/// [`SIDECHAIN_SCHEMA_VERSION`] when an authored sidechain is present,
/// [`RETAINED_RECEIVER_SCHEMA_VERSION`] when a retained source path is present,
/// [`DEVICE_STATE_SCHEMA_VERSION`] when a device state is newer than schema66
/// readers decode, [`CONTENT_VIEW_RESAMPLER_SCHEMA_VERSION`] when a directed view names an
/// explicit read law, [`WARP_RESAMPLER_SCHEMA_VERSION`]
/// when content names an explicit warp resampler law,
/// [`SINC_V2_SCHEMA_VERSION`] when it contains sinc v2 media, otherwise
/// [`CURRENT_SCHEMA_VERSION`].
/// Serial membership uses schema80 over its exact compatible flat envelope.
/// Bound source effects use schema83 over their existing membership and state codecs.
/// Non-sine LFOs use schema84 with complete slot colors and any bound source effects.
/// Free LFO rate assignments require schema85 and tempo-synced rate assignments
/// require schema86 regardless of oscillator shape. Audio Rate uses schema87.
/// Native instrument touches use schema88 over the exact prior codec.
/// Long touch lanes use schema89. FM4 source banks use schema90 over the
/// prior project codec, including any instrument or long touch envelope.
/// Note pressure on FM4 uses schema91. Button uses schema92. Macro-4 uses schema93.
/// Loaded Sampler banks use schema94. Math uses schema95. Buttons uses schema96.
/// Mix uses schema97. Note Counter uses schema98.
/// Native source effect touches use schema100. Ramp uses schema101, or
/// schema102 in a project with recorded native source effect touches.
/// AHD on Release uses schema103, or schema104 alongside those touches.
/// ADSR uses schema105, or schema106 alongside those touches.
/// Free-running Steps uses schema107, or schema108 alongside those touches.
/// Arrangement Steps uses schema109, or schema110 alongside those touches.
/// Mutable Operator banks use schema111, or schema112 alongside those touches.
/// Schema123 wraps the appropriate prior document for scoped musical event sources.
/// Schema122 wraps the appropriate prior document for checked outer clip fades.
/// Schema120 wraps a valid prior document and restores complete long granular edits.
/// Schema119 wraps a prior document for full-source long pitch with a fade.
/// Schema118 wraps the appropriate prior document for independent audio repeat periods.
/// Schema117 wraps the appropriate prior document for exact full-source long pitch.
/// Schema116 wraps the appropriate prior document for exact long plain reversals.
/// Schema115 wraps the appropriate prior document only when an authored device
/// lane has two points at one beat. Projects with unique beats retain their format.
pub fn schema_version_for(project: &Project) -> u32 {
    schema::manifest::schema_version_for(project)
}

/// Older readers rejected documents above this size. This is compatibility
/// metadata for overwrite consent, never an admission limit for this reader.
pub const LEGACY_READER_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;
/// Largest project document this build writes or opens. Valid projects stay far
/// below it: the largest contributors are names (tracks, scenes, clips, devices
/// at up to 1 KiB each, at most six JSON bytes per escaped byte), asset paths
/// and 65,536-entry note/point inventories. Asset paths have no separate model
/// bound, so this is a declared admission limit rather than a computed maximum.
/// Encoding refuses a larger document, so hex never saves a project it would
/// then refuse to open; reading refuses a wrong or sparse multi-gigabyte file
/// before allocating for it.
pub const MAX_PROJECT_DOCUMENT_BYTES: usize = 512 * 1024 * 1024;
/// Visible checkpoint state when releasing journal ownership failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalChange {
    Unchanged,
    CheckpointPublished,
    CheckpointCleared,
}

#[derive(Debug)]
pub enum StorageError {
    Io(io::Error),
    Json(serde_json::Error),
    /// Another owner currently holds the automation draft's exclusive lock.
    AutomationDraftBusy(io::Error),
    /// The operation's visible state is retained; lock cleanup failed.
    JournalLockRelease {
        path: PathBuf,
        change: JournalChange,
        operation_error: Option<Box<StorageError>>,
        source: io::Error,
    },
    Invalid(&'static str),
    /// The project document bytes differ from the snapshot captured when it was
    /// loaded, typically because another hex instance or editor saved it. Its
    /// message names the next steps: save as, then reopen or compare.
    Conflict {
        path: PathBuf,
    },
    /// A recovery journal slot differs from the bytes this writer last owned.
    /// The slot is left untouched; the open project stays in memory.
    JournalConflict {
        path: PathBuf,
    },
    /// A complete destination exists, but cleanup or directory durability failed.
    PublishedButNotDurable {
        path: PathBuf,
        operation: &'static str,
        source: io::Error,
    },
    /// Recovery bytes were published, but the target replacement did not commit.
    RecoveryBackupPublished {
        path: PathBuf,
        recovery_path: PathBuf,
        operation: &'static str,
        source: io::Error,
    },
}
impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::JournalLockRelease {
                path,
                change,
                operation_error,
                source,
            } => {
                let state = match change {
                    JournalChange::Unchanged => "checkpoint unchanged",
                    JournalChange::CheckpointPublished => "checkpoint published",
                    JournalChange::CheckpointCleared => "checkpoint cleared",
                };
                write!(
                    f,
                    "{state} at {}; journal lock release failed: {source}",
                    crate::text::verbatim(path.display())
                )?;
                if let Some(error) = operation_error {
                    write!(f, "; operation reported: {error}")?;
                }
                Ok(())
            }
            Self::Io(error) => write!(f, "project file error: {error}"),
            Self::AutomationDraftBusy(error) => {
                write!(f, "automation draft is busy; try again: {error}")
            }
            Self::Json(error) => write!(f, "invalid project json: {error}"),
            Self::Invalid(reason) => f.write_str(reason),
            Self::Conflict { path } => write!(
                f,
                "project changed outside hex at {}; your version was not saved. \
                 use save as to keep it under a new name, then reopen the original \
                 to load or compare the outside changes",
                crate::text::verbatim(path.display())
            ),
            Self::JournalConflict { path } => write!(
                f,
                "project changed outside hex at {}",
                crate::text::verbatim(path.display())
            ),
            Self::PublishedButNotDurable {
                path,
                operation,
                source,
            } => write!(
                f,
                "project was published at {} but could not {operation}: {source}",
                crate::text::verbatim(path.display())
            ),
            Self::RecoveryBackupPublished {
                path,
                recovery_path,
                operation,
                source,
            } => write!(
                f,
                "recovery copy for {} was published at {}, but could not {operation}: {source}",
                crate::text::verbatim(path.display()),
                crate::text::verbatim(recovery_path.display())
            ),
        }
    }
}
impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::JournalLockRelease { source, .. } => Some(source),
            Self::Io(e) | Self::AutomationDraftBusy(e) => Some(e),
            Self::Json(e) => Some(e),
            Self::Invalid(_) | Self::Conflict { .. } | Self::JournalConflict { .. } => None,
            Self::PublishedButNotDurable { source, .. }
            | Self::RecoveryBackupPublished { source, .. } => Some(source),
        }
    }
}
impl From<io::Error> for StorageError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
impl From<serde_json::Error> for StorageError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

/// Encode the current schema with complete hierarchy, audio roots, event fades,
/// directed views, activation, MIDI, tuning, device state and retained native sources
/// with explicit per-track source bindings, Console audio cycles and bounded
/// faded Arrangement overlaps, explicit shared clip content (schema52), and
/// typed host gain envelopes (schema53), per-lane read selection (schema55),
/// independent MIDI note activation (schema56), and independent audio event
/// activation, including retained roots (schema57), and bounded nested audio
/// sources (schema58), consistent shared audio event projections (schema60),
/// independent audio event gain (schema61), MIDI clip gain (schema62),
/// and automatic track name origin (schema63). Only a project containing sinc
/// v2 media is written as schema64 (see [`schema_version_for`]); every other
/// project stays schema63, byte-compatible with older readers. Only content
/// naming an explicit warp resampler law makes a project schema65, and only a
/// directed view naming an explicit read law makes it schema66, and only a
/// device state newer than schema66 readers decode makes it schema67. A retained
/// receiver path makes it schema68; absent paths migrate as ordinary bindings.
/// A Compressor sidechain makes it schema69; older projects open disconnected.
/// An independent musical event source makes it schema70. A frame-event root
/// beyond the dense processing limit makes it schema71. Tags make it schema72.
/// A leading musical one-shot makes it schema73 and group mute ranges schema74.
/// A VST3 state beyond 4 KiB uses schema75, including inactive A/B variants.
/// Schema59 is reserved and explicitly refused.
/// There is no blanket byte ceiling; typed model limits still apply. Owned output growth is fallible,
/// but the codec materializes metadata and is not a streaming or OOM-proof reader.
/// Nonempty serial units use schema80; flat projects retain their prior layout.
/// Deterministic, strictly sorted capability manifest required by `project`.
pub fn capabilities_for(project: &Project) -> Vec<&'static str> {
    schema::manifest::capabilities_for(project)
}

/// Encode `project` directly as a single-pass unified schema 126 capability-manifest document.
pub fn encode_capability_manifest(project: &Project) -> Result<Vec<u8>, StorageError> {
    schema::manifest::encode(project)
}

#[cfg(test)]
std::thread_local! {
    static FORCE_STACKED_LEGACY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn encode_stacked_legacy(project: &Project) -> Result<Vec<u8>, StorageError> {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE_STACKED_LEGACY.with(|flag| flag.set(self.0));
        }
    }
    let previous = FORCE_STACKED_LEGACY.with(|flag| flag.replace(true));
    let _reset = Reset(previous);
    encode(project)
}

pub fn encode(project: &Project) -> Result<Vec<u8>, StorageError> {
    use schema::long_granular::{self, LongWarpSchema};
    #[cfg(test)]
    let force_stacked = FORCE_STACKED_LEGACY.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let force_stacked = false;
    if !force_stacked && schema::manifest::requires_manifest_schema(project) {
        return schema::manifest::encode(project);
    }
    if schema::large_vst3_state::contains(project) {
        return schema::large_vst3_state::encode(project);
    }
    if schema::event_warp_sources::contains(project) {
        return schema::event_warp_sources::encode(project);
    }
    if schema::musical_event_source::contains_scoped(project) {
        return schema::musical_event_source::encode_scoped(project);
    }
    if schema::outer_clip_fades::contains(project) {
        return schema::outer_clip_fades::encode(project);
    }
    refuse_unsupported_fade_clocks(project)?;
    if long_granular::contains(project, LongWarpSchema::Inactive) {
        return long_granular::encode(project, LongWarpSchema::Inactive);
    }
    if long_granular::contains(project, LongWarpSchema::Granular) {
        return long_granular::encode(project, LongWarpSchema::Granular);
    }
    if schema::long_pitch_fade::contains(project) {
        return schema::long_pitch_fade::encode(project);
    }
    if schema::silent_repeat::contains(project) {
        return schema::silent_repeat::encode(project);
    }
    if schema::long_pitch::contains(project) {
        return schema::long_pitch::encode(project);
    }
    if schema::long_reverse::contains(project) {
        return schema::long_reverse::encode(project);
    }
    if schema::coincident_automation::contains(project) {
        return schema::coincident_automation::encode(project);
    }
    if !project.arrangement_locators().is_empty() {
        return schema::arrangement_locators::encode(project);
    }
    if schema::s_curve_fades::contains(project) {
        return schema::s_curve_fades::encode(project);
    }
    encode_document(&encode_prior(project)?)
}

/// Build the existing JSON object before an outer envelope is serialized.
fn encode_prior(project: &Project) -> Result<serde_json::Value, StorageError> {
    if schema::device_automation_touch::contains_native_source_effect(project) {
        return schema::device_automation_touch::encode_native_source_effect(project);
    }
    if schema::device_modulation::contains_operator_modulation(project)
        || schema::device_modulation::contains_steps(project)
        || schema::device_modulation::contains_adsr(project)
        || schema::device_modulation::contains_ahd_release(project)
        || schema::device_modulation::contains_ramp(project)
        || schema::device_modulation::contains_note_counter(project)
        || schema::device_modulation::contains_mix(project)
        || schema::device_modulation::contains_buttons(project)
        || schema::device_modulation::contains_math(project)
        || schema::device_modulation::contains_sampler_modulation(project)
        || schema::device_modulation::contains_macro_four(project)
        || schema::device_modulation::contains_instrument_modulation(project)
    {
        return schema::device_modulation::encode(project);
    }
    if schema::device_automation_touch::contains_extended(project) {
        return schema::device_automation_touch::encode_extended(project);
    }
    if schema::device_automation_touch::contains_native_instrument(project) {
        return schema::device_automation_touch::encode_native_instrument(project);
    }
    if schema::device_modulation::contains_audio_rate(project)
        || schema::device_modulation::lfo_rate_route_schema(project).is_some()
        || schema::device_modulation::contains_newer_lfo(project)
    {
        schema::device_modulation::encode(project)
    } else if schema::bound_source_effects::contains(project) {
        schema::bound_source_effects::encode(project)
    } else {
        encode_base_value(project)
    }
}

/// Encode an existing layer without adding the bound-source envelope again.
fn encode_base(project: &Project) -> Result<Vec<u8>, StorageError> {
    encode_document(&encode_base_value(project)?)
}

fn encode_base_value(project: &Project) -> Result<serde_json::Value, StorageError> {
    if schema::device_modulation::contains(project) {
        schema::device_modulation::encode(project)
    } else if schema::serial_units::contains(project) {
        schema::serial_units::encode(project)
    } else if schema::device_automation_touch::contains(project) {
        schema::device_automation_touch::encode(project)
    } else if schema::vst3_automation::contains(project) {
        schema::vst3_automation::encode(project)
    } else if schema::sample_rate_mode::contains(project) {
        schema::sample_rate_mode::encode(project)
    } else if contains_larger_device_state(project) {
        let mut value = schema::group_output_mute::encode(project)?;
        value["version"] = VST3_STATE_SIZE_SCHEMA_VERSION.into();
        Ok(value)
    } else if schema::group_output_mute::contains(project) {
        schema::group_output_mute::encode(project)
    } else if contains_leading_audio_once(project) {
        let mut value = schema::track_tags::encode(project)?;
        value["version"] = LEADING_AUDIO_ONCE_SCHEMA_VERSION.into();
        Ok(value)
    } else if schema::track_tags::contains(project) {
        schema::track_tags::encode(project)
    } else if contains_extended_frame_events(project) {
        let mut value = schema::musical_event_source::encode(project)?;
        value["version"] = EXTENDED_FRAME_EVENTS_SCHEMA_VERSION.into();
        Ok(value)
    } else if schema::musical_event_source::contains(project) {
        schema::musical_event_source::encode(project)
    } else if !project.sidechains().is_empty() {
        schema::sidechain::encode(project)
    } else if schema::retained_receiver::contains(project) {
        schema::retained_receiver::encode(project)
    } else if schema::sampler_crossfade::contains_newer_states(project) {
        schema::sampler_crossfade::encode(project)
    } else if schema::content_view_resampler::contains_explicit(project) {
        schema::content_view_resampler::encode(project)
    } else if schema::warp_resampler::contains_explicit(project) {
        schema::warp_resampler::encode(project)
    } else if schema::conversion_v2::contains_v2(project) {
        schema::conversion_v2::encode(project)
    } else {
        schema::track_name_origin::encode(project)
    }
}

/// Explicit schema22 encoding; newer playable routing is refused.
pub fn encode_schema22(project: &Project) -> Result<Vec<u8>, StorageError> {
    refuse_legacy_routes(project)?;
    encode_document(&schema::gain_touch::DocumentV22::from_project(project)?)
}

/// Explicit schema20 encoding, including empty-feed projects.
pub fn encode_schema20(project: &Project) -> Result<Vec<u8>, StorageError> {
    refuse_legacy_routes(project)?;
    encode_document(&schema::return_feeds::DocumentV20::from_project(project)?)
}

/// Check before a feature wrapper can remove unsupported metadata from its base.
fn refuse_unsupported_fade_clocks(project: &Project) -> Result<(), StorageError> {
    for clip in project.tracks().iter().flat_map(|track| track.clips()) {
        for clip in std::iter::once(clip).chain(clip.retained_audio_roots().map(|root| &root.clip))
        {
            if let Some(edit) = clip.audio_edit() {
                edit.domain
                    .fade_clock
                    .require_supported()
                    .map_err(|error| StorageError::Invalid(error.0))?;
            }
        }
    }
    Ok(())
}

fn refuse_legacy_routes(project: &Project) -> Result<(), StorageError> {
    refuse_unsupported_fade_clocks(project)?;
    // Refuse every post-schema-63 capability from the unified schema feature table
    // (covers schemas 64..=129 including M9 MIDI expression, automation curves/freeze,
    // track I/O routing, and all post-112 features).
    schema::manifest::refuse_post_63_features(project)?;
    schema::track_name_origin::require_user_names(project)?;
    schema::midi_clip_gain::require_unity(project)?;
    schema::event_gain::require_unity(project)?;
    schema::event_activation::require_all_active(project)?;
    schema::note_activation::require_all_active(project)?;
    schema::clip_aliases::require_legacy_compatible(project)?;
    schema::crossfades::require_legacy_disjoint(project)?;
    if project.has_device_automation() {
        return Err(StorageError::Invalid(
            "older schema cannot save device automation",
        ));
    }
    schema::session_audio_loops::refuse_legacy(project)?;
    if !project.native_sources().is_empty() {
        return Err(StorageError::Invalid(
            "older schema cannot save retained native sources",
        ));
    }
    schema::track_groups::require_legacy_compatible(project)?;
    schema::grouped_audio::require_legacy_compatible(project)?;
    schema::audio_events::require_legacy_compatible(project)?;
    schema::content_views::require_legacy_compatible(project)?;
    schema::clip_activation::require_legacy_compatible(project)?;
    if project.tracks().iter().flat_map(|track| track.midi_clips()).any(|clip| clip.source().one_shot_boundary() != hex_project::MidiOneShotBoundary::SourceEnd)
        || project.session_cells().iter().any(|cell| matches!(cell.content(), hex_project::SessionCellContent::Midi(clip) if clip.source().one_shot_boundary() != hex_project::MidiOneShotBoundary::SourceEnd)) {
        return Err(StorageError::Invalid("older schema cannot save midi one-shot boundaries"));
    }

    if !project.arrangement_sections().is_empty() {
        return Err(StorageError::Invalid(
            "older schema cannot save arrangement sections",
        ));
    }
    if project.tracks().iter().flat_map(|track| track.midi_clips()).any(|clip| !clip.volume().points().is_empty())
        || project.session_cells().iter().any(|cell| matches!(cell.content(), hex_project::SessionCellContent::Midi(clip) if !clip.volume().points().is_empty()))
    {
        return Err(StorageError::Invalid("older schema cannot save midi clip volume"));
    }
    if project
        .assets()
        .any(|asset| asset.original_source().is_some())
    {
        return Err(StorageError::Invalid(
            "older schema cannot save device-original source identities",
        ));
    }
    if !project.main_devices().is_empty() {
        return Err(StorageError::Invalid(
            "older schema cannot save main devices",
        ));
    }
    if project.tuning() != hex_tuning::ProjectTuning::default() {
        return Err(StorageError::Invalid(
            "older schema cannot save project tuning",
        ));
    }
    schema::device_assets::refuse_legacy(project)?;
    if project.tracks().iter().any(|t| {
        t.clips().iter().any(|c| c.name() != "clip")
            || t.midi_clips().iter().any(|c| c.name() != "clip")
    }) {
        return Err(StorageError::Invalid(
            "older schema cannot save arrangement clip names",
        ));
    }
    schema::appearance::refuse_legacy(project)?;
    schema::musical_audio::refuse_legacy_audio(project)?;
    if !project.audio_feeds().is_empty() || !project.midi_routes().is_empty() {
        return Err(StorageError::Invalid(
            "older schema cannot save playable routing",
        ));
    }
    Ok(())
}

fn encode_document(document: &impl serde::Serialize) -> Result<Vec<u8>, StorageError> {
    encode_document_with_capacity(document, 0)
}

fn encode_document_with_capacity(
    document: &impl serde::Serialize,
    initial_capacity: usize,
) -> Result<Vec<u8>, StorageError> {
    encode_bounded::<MAX_PROJECT_DOCUMENT_BYTES>(document, initial_capacity)
}

fn encode_bounded<const LIMIT: usize>(
    document: &impl serde::Serialize,
    initial_capacity: usize,
) -> Result<Vec<u8>, StorageError> {
    struct Output<const LIMIT: usize>(Vec<u8>);
    impl<const LIMIT: usize> io::Write for Output<LIMIT> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let len = self.0.len();
            if bytes.len() > LIMIT - len {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            let needed = len + bytes.len();
            if needed > self.0.capacity() {
                // Preserve geometric growth without overshooting the ceiling.
                let capacity = self
                    .0
                    .capacity()
                    .saturating_mul(2)
                    .max(8)
                    .max(needed)
                    .min(LIMIT);
                self.0
                    .try_reserve_exact(capacity - len)
                    .map_err(io::Error::other)?;
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(initial_capacity.min(LIMIT))
        .map_err(io::Error::other)?;
    let mut output = Output::<LIMIT>(buffer);
    if let Err(error) = serde_json::to_writer(&mut output, document) {
        if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) {
            return Err(StorageError::Invalid(
                "project exceeds the 512 mib document limit; remove unused clips or assets",
            ));
        }
        return Err(error.into());
    }
    Ok(output.0)
}

#[test]
fn document_ceiling_stops_serialization_at_the_first_oversized_write() {
    let value = "a".repeat(29);
    let bytes = encode_bounded::<31>(&value, 17).unwrap();
    assert_eq!(bytes, serde_json::to_vec(&value).unwrap());
    assert_eq!(bytes.len(), 31);
    assert!(matches!(
        encode_bounded::<30>(&value, 64),
        Err(StorageError::Invalid(_))
    ));
    struct Unvisited;
    impl serde::Serialize for Unvisited {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            panic!("the writer should have stopped before visiting this field")
        }
    }
    assert!(matches!(
        encode_bounded::<16>(&(value, Unvisited), 0),
        Err(StorageError::Invalid(_))
    ));
}

/// Open current and evidenced historical schemas without file/media I/O.
/// Schema64 catalog rows may carry sinc v2 conversion; a v2 row in any earlier
/// schema refuses. Schema63 and older migrate their identity/v1 assets unchanged.
/// Schema55 requires authored/base read selection on every device envelope.
/// Schema53 and older select authored curves. Schema54 belongs to the evidenced
/// unmerged printed-output branch a4c1a99c2 and is explicitly unsupported here;
/// its role/silence fields must never be reinterpreted as read-selection metadata.
/// Schema53 requires a typed host-gain inventory; schema52 and older migrate
/// with no authored host targets. Provider numeric identities are unchanged.
/// Schema52 requires explicit shared source/member inventories; schema51 and older
/// acquire empty aliases while preserving their own strict format contracts.
/// Schemas1–33 select frozen readers and branch-aware adapters using the version
/// and complete field inventories. Only absent-by-design fields acquire their
/// original defaults; authored metadata is never discarded to accept a file.
/// Schema47 retains its evidenced receiverless source layout while allowing
/// retained processing projections on outer musical views and skipping inaudible
/// partial first cycles without rewriting authored cursors. Schema48 adds Console
/// audio cycles while retaining the receiverless singleton-source layout. Schema49
/// adds a required nullable source receiver and shared contributor bindings;
/// schemas46–48 infer a receiver only from their singleton binding.
/// Schema60 supports shared audio event projections that older readers refused.
/// Schema59 is reserved and unsupported. Schema58 retains nested audio sources;
/// earlier schemas migrate without nesting.
/// Schema57 retains inactive audio event identities; schemas1–56 migrate events
/// active. Schema56 retains inactive MIDI note identities; schemas1–55 migrate all notes
/// active. Schema50 adds ordered stable device/parameter envelopes with bounded normalized
/// points. Schemas1–49 migrate with no generic device automation; provider-owned
/// opaque state, including older EQ envelopes, is retained unchanged.
/// Schema45 retains
/// independent sources. Schemas1–44 migrate inline instruments
/// into retained singleton sources, preserving their device identities. Schema44
/// retains track hierarchy.
/// Schema43 retains independent audio sources and their captured processing tempos.
/// Schema42 adds source-clock event fades; schema41 inventories directed content views. The evidenced unmerged
/// grouped41 branch is selected by its disjoint complete inventory; mixed layouts refuse.
/// Earlier schemas migrate to empty root tables/source-zero events and identity views.
/// Pre40 schemas default clip activation to true and elapsed MIDI windows to
/// zero. Schema40 inventories every Arrangement/Session clip exactly once.
/// Pre38 schemas default horizontal fade positions to center, preserving their
/// original sample-exact rational laws.
/// Schemas34/35 predate sections;34 also predates MIDI clip volume (unity).
/// Schema36 had independent tempo and sections branches, selected by presence of
/// the section inventory. Historical audio timing, projection/offset and gain
/// seam/source metadata migrate by those exact branch contracts; other fields
/// remain strict. No tempo-map collapse,
/// overlap repair or opaque device-state conversion is performed. Older projects
/// violating current model invariants refuse rather than lose musical data.
/// Newer/unknown fields, duplicate keys and malformed inventories refuse.
/// Saving uses the current schema through existing atomic publication/recovery.
/// From schema30 through79 the migration chain parses the bytes once (after one
/// duplicate-field check) and each frozen layer adapts that single value in
/// place; those layers never re-serialize the document for the next one.
/// Schemas80 through87 materialize a compatible predecessor envelope before using that chain.
pub(crate) struct DecodedDocument {
    pub(crate) project: Project,
    pub(crate) version: u32,
    pub(crate) capabilities: Option<Vec<String>>,
}

#[cfg(test)]
thread_local! {
    static JSON_PARSE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
pub(crate) fn record_json_parse() {
    #[cfg(test)]
    JSON_PARSE_COUNT.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
pub(crate) fn reset_json_parse_count() {
    JSON_PARSE_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn json_parse_count() -> usize {
    JSON_PARSE_COUNT.with(std::cell::Cell::get)
}

/// Zero-allocation prefix scanner that extracts top-level `"format"` and `"version"`
/// scalar fields from the beginning of a JSON project document without parsing the
/// entire JSON tree. Returns `None` if fields are out of order, escaped, or preceded
/// by another key so callers cleanly fall back to full `serde_json` deserialization.
pub(crate) fn inspect_document_header(bytes: &[u8]) -> Option<(&str, u32)> {
    fn skip_ws(bytes: &[u8], mut pos: usize) -> usize {
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
            pos += 1;
        }
        pos
    }
    fn read_simple_str(bytes: &[u8], mut pos: usize) -> Option<(&str, usize)> {
        if *bytes.get(pos)? != b'"' {
            return None;
        }
        pos += 1;
        let start = pos;
        while pos < bytes.len() {
            let b = bytes[pos];
            if b == b'"' {
                let s = std::str::from_utf8(&bytes[start..pos]).ok()?;
                return Some((s, pos + 1));
            }
            if b == b'\\' || b < 0x20 {
                return None;
            }
            pos += 1;
        }
        None
    }
    fn read_u32(bytes: &[u8], mut pos: usize) -> Option<(u32, usize)> {
        let start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == start {
            return None;
        }
        // Reject leading zero followed by digits or fractional/exponent parts.
        if pos - start > 1 && bytes[start] == b'0' {
            return None;
        }
        if matches!(bytes.get(pos), Some(b'.' | b'e' | b'E')) {
            return None;
        }
        let s = std::str::from_utf8(&bytes[start..pos]).ok()?;
        let val = s.parse::<u32>().ok()?;
        Some((val, pos))
    }

    let mut pos = skip_ws(bytes, 0);
    if *bytes.get(pos)? != b'{' {
        return None;
    }
    pos += 1;

    let mut format: Option<&str> = None;
    let mut version: Option<u32> = None;
    for _ in 0..2 {
        pos = skip_ws(bytes, pos);
        let (key, next) = read_simple_str(bytes, pos)?;
        pos = skip_ws(bytes, next);
        if *bytes.get(pos)? != b':' {
            return None;
        }
        pos = skip_ws(bytes, pos + 1);
        match key {
            "format" if format.is_none() => {
                let (val, after) = read_simple_str(bytes, pos)?;
                format = Some(val);
                pos = after;
            }
            "version" if version.is_none() => {
                let (val, after) = read_u32(bytes, pos)?;
                version = Some(val);
                pos = after;
            }
            _ => return None,
        }
        pos = skip_ws(bytes, pos);
        if let (Some(fmt), Some(ver)) = (format, version) {
            if matches!(bytes.get(pos), Some(b',' | b'}')) {
                return Some((fmt, ver));
            }
            return None;
        }
        if *bytes.get(pos)? != b',' {
            return None;
        }
        pos += 1;
    }
    None
}

pub fn decode(bytes: &[u8]) -> Result<Project, StorageError> {
    decode_impl(bytes, false).map(|decoded| decoded.project)
}

pub(crate) fn decode_with_metadata(bytes: &[u8]) -> Result<DecodedDocument, StorageError> {
    decode_impl(bytes, false)
}

/// Decode an inner envelope that the top-level reader will validate.
fn decode_base(bytes: &[u8]) -> Result<Project, StorageError> {
    decode_impl(bytes, true).map(|decoded| decoded.project)
}

fn decode_impl(bytes: &[u8], inside_envelope: bool) -> Result<DecodedDocument, StorageError> {
    decode_impl_within(bytes, inside_envelope, MAX_PROJECT_DOCUMENT_BYTES)
}

fn decode_impl_within(
    bytes: &[u8],
    inside_envelope: bool,
    max_document_bytes: usize,
) -> Result<DecodedDocument, StorageError> {
    use schema::long_granular::{self, LongWarpSchema};
    if bytes.len() > max_document_bytes {
        return Err(StorageError::Invalid(
            "project exceeds the document size limit",
        ));
    }
    #[derive(serde::Deserialize)]
    struct CurrentHeader<'a> {
        format: &'a str,
        version: u32,
    }
    let (format, version) = if let Some(fast) = inspect_document_header(bytes) {
        fast
    } else {
        record_json_parse();
        let header: CurrentHeader<'_> = serde_json::from_slice(bytes)?;
        (header.format, header.version)
    };
    if format != "hex-project" {
        return Err(StorageError::Invalid("unsupported project format"));
    }
    if matches!(
        version,
        CAPABILITY_MANIFEST_SCHEMA_VERSION
            | MIDI_EXPRESSION_SCHEMA_VERSION
            | AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION
            | TRACK_IO_ROUTING_SCHEMA_VERSION
            | SESSION_FOLLOW_ACTION_SCHEMA_VERSION
            | LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION
            | MIDI_PROCESSOR_SCHEMA_VERSION
            | DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION
            | AUTO_FIRST_SECTION_SCHEMA_VERSION
            | TRACK_FOCAL_RANGES_SCHEMA_VERSION
            | FADE_ENDPOINT_FLOORS_SCHEMA_VERSION
            | TRACK_MARK_TYPES_SCHEMA_VERSION
            | NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION
            | CLAP_DEVICE_STATE_SCHEMA_VERSION
    ) && !inside_envelope
    {
        return schema::manifest::decode_with_metadata(bytes);
    }
    let header = CurrentHeader { format, version };
    if header.version == LARGE_VST3_STATE_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::large_vst3_state::decode(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == EVENT_WARP_SOURCE_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::event_warp_sources::decode(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == SCOPED_MUSICAL_EVENTS_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::musical_event_source::decode_scoped(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == OUTER_CLIP_FADE_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::outer_clip_fades::decode(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == LONG_INACTIVE_WARP_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: long_granular::decode(bytes, LongWarpSchema::Inactive)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == LONG_GRANULAR_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: long_granular::decode(bytes, LongWarpSchema::Granular)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == LONG_PITCH_FADE_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::long_pitch_fade::decode(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == SILENT_REPEAT_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::silent_repeat::decode(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == LONG_PITCH_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::long_pitch::decode(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == LONG_REVERSE_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::long_reverse::decode(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == COINCIDENT_AUTOMATION_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::coincident_automation::decode(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == ARRANGEMENT_LOCATOR_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::arrangement_locators::decode(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    if header.version == S_CURVE_FADE_SCHEMA_VERSION && !inside_envelope {
        return Ok(DecodedDocument {
            project: schema::s_curve_fades::decode(bytes)?,
            version: header.version,
            capabilities: None,
        });
    }
    let project = match header.version {
        NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_ADSR_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_OPERATOR_MODULATION_SCHEMA_VERSION
            if !inside_envelope =>
        {
            schema::device_automation_touch::decode_native_source_effect(bytes, header.version)
        }
        EXTENDED_AUTOMATION_TOUCH_SCHEMA_VERSION if !inside_envelope => {
            schema::device_automation_touch::decode_extended(bytes)
        }
        NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION if !inside_envelope => {
            schema::device_automation_touch::decode_native_instrument(bytes)
        }
        BOUND_SOURCE_EFFECT_SCHEMA_VERSION if !inside_envelope => {
            schema::bound_source_effects::decode(bytes)
        }
        DEVICE_MODULATION_SCHEMA_VERSION
        | MODULATION_SLOT_COLOR_SCHEMA_VERSION
        | LFO_SHAPE_SCHEMA_VERSION
        | LFO_RATE_ROUTE_SCHEMA_VERSION
        | TEMPO_LFO_RATE_ROUTE_SCHEMA_VERSION
        | AUDIO_RATE_MODULATOR_SCHEMA_VERSION
        | INSTRUMENT_MODULATION_SCHEMA_VERSION
        | NOTE_PRESSURE_MODULATOR_SCHEMA_VERSION
        | BUTTON_MODULATOR_SCHEMA_VERSION
        | MACRO_FOUR_MODULATOR_SCHEMA_VERSION
        | SAMPLER_MODULATION_SCHEMA_VERSION
        | MATH_MODULATOR_SCHEMA_VERSION
        | BUTTONS_MODULATOR_SCHEMA_VERSION
        | MIX_MODULATOR_SCHEMA_VERSION
        | NOTE_COUNTER_MODULATOR_SCHEMA_VERSION
        | RAMP_MODULATOR_SCHEMA_VERSION
        | AHD_RELEASE_MODULATOR_SCHEMA_VERSION
        | ADSR_MODULATOR_SCHEMA_VERSION
        | STEPS_MODULATOR_SCHEMA_VERSION
        | ARRANGEMENT_STEPS_SCHEMA_VERSION
        | OPERATOR_MODULATION_SCHEMA_VERSION => {
            schema::device_modulation::decode(bytes, header.version)
        }
        SERIAL_DEVICE_SCHEMA_VERSION => schema::serial_units::decode(bytes, inside_envelope),
        DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION | VST3_AUTOMATION_TOUCH_SCHEMA_VERSION => {
            schema::device_automation_touch::decode(bytes, header.version)
        }
        VST3_AUTOMATION_SCHEMA_VERSION => schema::vst3_automation::decode(bytes),
        SAMPLE_RATE_MODE_SCHEMA_VERSION => schema::sample_rate_mode::decode(bytes),
        VST3_STATE_SIZE_SCHEMA_VERSION | GROUP_OUTPUT_MUTE_SCHEMA_VERSION => {
            schema::group_output_mute::decode(bytes, header.version)
        }
        LEADING_AUDIO_ONCE_SCHEMA_VERSION => {
            schema::track_tags::decode_with_version(bytes, LEADING_AUDIO_ONCE_SCHEMA_VERSION)
        }
        TRACK_TAGS_SCHEMA_VERSION => schema::track_tags::decode(bytes),
        EXTENDED_FRAME_EVENTS_SCHEMA_VERSION => {
            schema::musical_event_source::decode(bytes, EXTENDED_FRAME_EVENTS_SCHEMA_VERSION)
        }
        MUSICAL_EVENT_SOURCE_SCHEMA_VERSION => schema::track_tags::decode_schema70(bytes),
        SIDECHAIN_SCHEMA_VERSION => schema::sidechain::decode(bytes),
        RETAINED_RECEIVER_SCHEMA_VERSION => schema::retained_receiver::decode(bytes),
        DEVICE_STATE_SCHEMA_VERSION => schema::sampler_crossfade::decode(bytes),
        CONTENT_VIEW_RESAMPLER_SCHEMA_VERSION => schema::content_view_resampler::decode(bytes),
        WARP_RESAMPLER_SCHEMA_VERSION => schema::warp_resampler::decode(bytes),
        SINC_V2_SCHEMA_VERSION => schema::conversion_v2::decode(bytes),
        CURRENT_SCHEMA_VERSION => schema::track_name_origin::decode(bytes),
        62 => schema::midi_clip_gain::decode(bytes),
        61 => schema::event_gain::decode(bytes),
        60 => schema::alias_projection_v60::decode(bytes),
        59 => Err(StorageError::Invalid(
            "schema59 is reserved for an unsupported development layout; open a copy with the matching hex build and retain the original for recovery",
        )),
        58 => schema::nested_audio::decode(bytes),
        57 => schema::event_activation::decode(bytes),
        56 => schema::note_activation::decode(bytes),
        55 => schema::automation_read::decode(bytes),
        54 => Err(StorageError::Invalid(
            "schema54 belongs to the printed-output branch; open a copy with the matching hex build; original file unchanged",
        )),
        53 => schema::host_automation::decode(bytes),
        52 => schema::clip_aliases::decode(bytes),
        51 => schema::crossfades::decode(bytes),
        50 => schema::device_automation::decode(bytes),
        49 => schema::session_audio_loops::decode49(bytes),
        48 => schema::session_audio_loops::decode48(bytes),
        47 => schema::native_sources::decode47(bytes),
        46 => schema::native_sources::decode46(bytes),
        45 => schema::native_sources::decode45(bytes),
        44 => schema::track_groups::decode(bytes),
        43 => schema::grouped_audio::decode(bytes),
        42 => schema::event_fades::decode(bytes),
        41 => schema::grouped_audio::decode41(bytes),
        40 => schema::clip_activation::decode(bytes),
        39 => schema::midi_one_shot::decode(bytes),
        38 => schema::fade_curve_positions::decode(bytes),
        37 => schema::DocumentV11::decode(bytes),
        1..=33 => schema::legacy::decode(bytes, header.version),
        34..=36 => schema::tuning::decode_version(bytes, header.version),
        version if version > NEWEST_SCHEMA_VERSION => Err(StorageError::Invalid(
            "project uses a newer schema; open it with a newer hex version; original file unchanged",
        )),
        _ => Err(StorageError::Invalid(
            "unsupported older project schema; open a copy with the hex build that saved it and retain the original for recovery",
        )),
    }?;
    if long_granular::contains(&project, LongWarpSchema::Inactive) {
        return Err(StorageError::Invalid(
            "long inactive warp roots require their current project schema",
        ));
    }
    if long_granular::contains(&project, LongWarpSchema::Granular) {
        return Err(StorageError::Invalid(
            "long granular roots require their current project schema",
        ));
    }
    if schema::long_pitch_fade::contains(&project) {
        return Err(StorageError::Invalid(
            "long pitch with fade requires its current project schema",
        ));
    }
    if schema::long_pitch::contains(&project) {
        return Err(StorageError::Invalid(
            "long plain pitch requires its current project schema",
        ));
    }
    if schema::long_reverse::contains(&project) {
        return Err(StorageError::Invalid(
            "long plain reversal requires its current project schema",
        ));
    }
    if schema::coincident_automation::contains(&project) {
        return Err(StorageError::Invalid(
            "coincident automation points require their current project schema",
        ));
    }
    if header.version < SAMPLE_RATE_MODE_SCHEMA_VERSION
        && contains_larger_device_state(&project)
            != (header.version == VST3_STATE_SIZE_SCHEMA_VERSION)
    {
        return Err(StorageError::Invalid(
            "project schema disagrees with vst3 device state size; original file unchanged",
        ));
    }
    if header.version < GROUP_OUTPUT_MUTE_SCHEMA_VERSION
        && contains_leading_audio_once(&project)
            != (header.version == LEADING_AUDIO_ONCE_SCHEMA_VERSION)
    {
        return Err(StorageError::Invalid(
            "project schema disagrees with its leading musical one-shot; original file unchanged",
        ));
    }
    if header.version < TRACK_TAGS_SCHEMA_VERSION
        && contains_extended_frame_events(&project)
            != (header.version == EXTENDED_FRAME_EVENTS_SCHEMA_VERSION)
    {
        return Err(StorageError::Invalid(
            "project schema disagrees with extended frame event roots; original file unchanged",
        ));
    }
    if header.version < DEVICE_STATE_SCHEMA_VERSION
        && schema::sampler_crossfade::require_older_states(&project).is_err()
    {
        return Err(StorageError::Invalid(
            "historical project schema contains a newer device state; original file unchanged",
        ));
    }
    if header.version < CONTENT_VIEW_RESAMPLER_SCHEMA_VERSION
        && schema::content_view_resampler::require_implied(&project).is_err()
    {
        return Err(StorageError::Invalid(
            "historical project schema contains a directed view resampler version; original file unchanged",
        ));
    }
    if header.version < WARP_RESAMPLER_SCHEMA_VERSION
        && schema::warp_resampler::require_implied(&project).is_err()
    {
        return Err(StorageError::Invalid(
            "historical project schema contains a warp resampler version; original file unchanged",
        ));
    }
    if header.version < SINC_V2_SCHEMA_VERSION
        && schema::conversion_v2::require_v1_conversions(&project).is_err()
    {
        return Err(StorageError::Invalid(
            "historical project schema contains unsupported media conversion metadata; original file unchanged",
        ));
    }
    if header.version < 52 {
        schema::clip_aliases::require_legacy_compatible(&project)?;
    }
    if header.version < 51 {
        schema::crossfades::require_legacy_disjoint(&project)?;
    }
    if header.version < 47 && requires_schema47_audio_placement(&project)? {
        return Err(StorageError::Invalid(
            "historical project schema contains unsupported audio placement; open a copy with the hex build that saved it; original file unchanged",
        ));
    }
    if !inside_envelope
        && header.version < BOUND_SOURCE_EFFECT_SCHEMA_VERSION
        && schema::bound_source_effects::contains(&project)
    {
        return Err(StorageError::Invalid(
            "bound source effects require their current project schema",
        ));
    }
    if !matches!(
        header.version,
        NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_ADSR_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_OPERATOR_MODULATION_SCHEMA_VERSION
    ) && schema::device_automation_touch::contains_native_source_effect(&project)
    {
        return Err(StorageError::Invalid(
            "recorded source effect touches require their current project schema",
        ));
    }
    Ok(DecodedDocument {
        project,
        version: header.version,
        capabilities: None,
    })
}

/// Historical schemas admitted retained processing and outer placements as
/// separate states, and required a non-exhausted first occurrence to contain
/// frames. Apply that frozen contract after decoding into validated
/// project objects, including grouped retained source clips; opaque device state
/// is intentionally outside this audio-model check.
fn requires_schema47_audio_placement(project: &Project) -> Result<bool, StorageError> {
    let has_state =
        |clip: &hex_project::Clip, tempo: &hex_project::TempoMap| -> Result<bool, StorageError> {
            let Some(edit) = clip.audio_edit() else {
                return Ok(false);
            };
            if edit.processing_projection.is_some() && edit.placement.is_some() {
                return Ok(true);
            }
            if edit.placement.is_none() && edit.content_view.is_none() {
                return Ok(false);
            }
            let projection = hex_project::AudioViewProjection::new(clip, tempo)
                .map_err(|error| StorageError::Invalid(error.0))?;
            Ok(projection.has_subframe_intro())
        };
    for track in project.tracks() {
        for clip in track.clips() {
            if has_state(clip, project.tempo_map())? {
                return Ok(true);
            }
            if let Some(events) = clip
                .audio_edit()
                .and_then(|edit| edit.domain.events.as_ref())
            {
                for source in &events.sources {
                    if has_state(&source.clip, &source.tempo)? {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}
