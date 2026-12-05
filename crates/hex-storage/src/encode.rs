//! Project encoding dispatch across canonical capability-manifest and historical schemas.

use crate::versions::*;
use crate::{StorageError, encode_document, schema};
use hex_project::Project;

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

/// Encode `project` using the legacy stacked post-112 wrapper chain (`113..=125`)
/// to generate historical migration fixtures in tests.
#[cfg(test)]
pub(crate) fn encode_stacked_legacy(project: &Project) -> Result<Vec<u8>, StorageError> {
    use schema::long_granular::{self, LongWarpSchema};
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

pub fn encode(project: &Project) -> Result<Vec<u8>, StorageError> {
    let version = schema_version_for(project);
    if is_capability_manifest_schema(version) {
        return schema::manifest::encode(project);
    }
    refuse_unsupported_fade_clocks(project)?;
    encode_document(&encode_pre_manifest_value(project, version)?)
}

/// Build the existing pre-manifest JSON object (`63..=112`) before a historical
/// outer envelope is serialized.
#[cfg(test)]
pub(crate) fn encode_prior(project: &Project) -> Result<serde_json::Value, StorageError> {
    let version = schema_version_for(project);
    encode_pre_manifest_value(project, version)
}

/// Encode an existing layer without adding the bound-source envelope again.
pub(crate) fn encode_base(project: &Project) -> Result<Vec<u8>, StorageError> {
    let version = schema::manifest::pre_manifest_schema_version_below(
        project,
        BOUND_SOURCE_EFFECT_SCHEMA_VERSION,
    );
    encode_document(&encode_pre_manifest_value(project, version)?)
}

fn encode_with_version(
    mut value: serde_json::Value,
    version: u32,
) -> Result<serde_json::Value, StorageError> {
    value["version"] = version.into();
    Ok(value)
}

/// Dispatch pre-manifest schemas (`63..=112`) directly from the canonical
/// registry-computed `version` without cascading feature-predicate chains.
fn encode_pre_manifest_value(
    project: &Project,
    version: u32,
) -> Result<serde_json::Value, StorageError> {
    match version {
        CURRENT_SCHEMA_VERSION => schema::track_name_origin::encode(project),
        SINC_V2_SCHEMA_VERSION => schema::conversion_v2::encode(project),
        WARP_RESAMPLER_SCHEMA_VERSION => schema::warp_resampler::encode(project),
        CONTENT_VIEW_RESAMPLER_SCHEMA_VERSION => schema::content_view_resampler::encode(project),
        DEVICE_STATE_SCHEMA_VERSION => schema::sampler_crossfade::encode(project),
        RETAINED_RECEIVER_SCHEMA_VERSION => schema::retained_receiver::encode(project),
        SIDECHAIN_SCHEMA_VERSION => schema::sidechain::encode(project),
        MUSICAL_EVENT_SOURCE_SCHEMA_VERSION => schema::musical_event_source::encode(project),
        EXTENDED_FRAME_EVENTS_SCHEMA_VERSION => {
            encode_with_version(schema::musical_event_source::encode(project)?, version)
        }
        TRACK_TAGS_SCHEMA_VERSION => schema::track_tags::encode(project),
        LEADING_AUDIO_ONCE_SCHEMA_VERSION => {
            encode_with_version(schema::track_tags::encode(project)?, version)
        }
        GROUP_OUTPUT_MUTE_SCHEMA_VERSION => schema::group_output_mute::encode(project),
        VST3_STATE_SIZE_SCHEMA_VERSION => {
            encode_with_version(schema::group_output_mute::encode(project)?, version)
        }
        SAMPLE_RATE_MODE_SCHEMA_VERSION => schema::sample_rate_mode::encode(project),
        VST3_AUTOMATION_SCHEMA_VERSION => schema::vst3_automation::encode(project),
        DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION | VST3_AUTOMATION_TOUCH_SCHEMA_VERSION => {
            schema::device_automation_touch::encode(project)
        }
        SERIAL_DEVICE_SCHEMA_VERSION => schema::serial_units::encode(project),
        BOUND_SOURCE_EFFECT_SCHEMA_VERSION => schema::bound_source_effects::encode(project),
        NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION => {
            schema::device_automation_touch::encode_native_instrument(project)
        }
        EXTENDED_AUTOMATION_TOUCH_SCHEMA_VERSION => {
            schema::device_automation_touch::encode_extended(project)
        }
        NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_ADSR_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION
        | SOURCE_EFFECT_TOUCH_WITH_OPERATOR_MODULATION_SCHEMA_VERSION => {
            schema::device_automation_touch::encode_native_source_effect(project)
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
        | OPERATOR_MODULATION_SCHEMA_VERSION => schema::device_modulation::encode(project),
        _ => Err(StorageError::Invalid(
            "unsupported pre-manifest project schema",
        )),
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
