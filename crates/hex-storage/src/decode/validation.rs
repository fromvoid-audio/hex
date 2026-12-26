//! Post-decode historical schema contract validation and feature predicates.

use crate::versions::*;
use crate::{StorageError, schema};
use hex_project::Project;

pub(crate) fn contains_locator_review(p: &Project) -> bool {
    p.arrangement_locators()
        .iter()
        .any(|l| l.review().is_some())
}
pub(crate) fn contains_sampler_v4(project: &Project) -> bool {
    contains_sampler_version(project, 4)
}
pub(crate) fn contains_multiband_switches(project: &Project) -> bool {
    const MULTIBAND: hex_lattice_contract::DeviceTypeId =
        hex_lattice_contract::DeviceTypeId::from_static("hex.multiband_dynamics");
    schema::device_assets::authored_states(project)
        .any(|s| s.type_id() == MULTIBAND && s.state_version() >= 2)
}
pub(crate) fn contains_sampler_v5(project: &Project) -> bool {
    contains_sampler_version(project, 5)
}
pub(crate) fn contains_sampler_v6(project: &Project) -> bool {
    contains_sampler_version(project, 6)
}
fn contains_sampler_version(project: &Project, version: u32) -> bool {
    const SAMPLER: hex_lattice_contract::DeviceTypeId =
        hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.sampler");
    schema::device_assets::authored_states(project)
        .any(|s| s.type_id() == SAMPLER && s.state_version() >= version)
}

pub(crate) fn contains_drum_pad_effects(project: &Project) -> bool {
    schema::device_assets::authored_states(project)
        .any(|s| s.type_id() == hex_lattice_contract::DRUM_RACK_TYPE_ID && s.state_version() >= 5)
}

pub(crate) fn contains_drum_pad_flags(project: &Project) -> bool {
    schema::device_assets::authored_states(project)
        .any(|s| s.type_id() == hex_lattice_contract::DRUM_RACK_TYPE_ID && s.state_version() >= 4)
}

pub(crate) fn contains_full_drum_grid(project: &Project) -> bool {
    schema::device_assets::authored_states(project)
        .any(|s| s.type_id() == hex_lattice_contract::DRUM_RACK_TYPE_ID && s.state_version() >= 3)
}

pub(crate) fn contains_large_drum_rack(project: &Project) -> bool {
    schema::device_assets::authored_states(project).any(|s| {
        s.type_id() == hex_lattice_contract::DRUM_RACK_TYPE_ID
            && s.payload().len() > hex_lattice_contract::MAX_NATIVE_DEVICE_STATE_BYTES
    })
}

pub(crate) fn contains_larger_device_state(project: &Project) -> bool {
    schema::device_assets::authored_states(project)
        .any(|state| state.payload().len() > hex_lattice_contract::MAX_NATIVE_DEVICE_STATE_BYTES)
}

pub(crate) fn contains_leading_audio_once(project: &Project) -> bool {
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

pub(crate) fn contains_extended_frame_events(project: &Project) -> bool {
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

pub(super) fn validate_decoded_schema(
    project: &Project,
    version: u32,
    inside_envelope: bool,
) -> Result<(), StorageError> {
    use schema::long_granular::{self, LongWarpSchema};

    if version < MULTIBAND_SWITCHES_SCHEMA_VERSION && contains_multiband_switches(project) {
        return Err(StorageError::Invalid(
            "multiband band switches require schema 181",
        ));
    }
    if version < SAMPLER_V4_SCHEMA_VERSION && contains_sampler_v4(project) {
        return Err(StorageError::Invalid("sampler v4 requires schema 158"));
    }
    if version < DRUM_PAD_EFFECTS_SCHEMA_VERSION && contains_drum_pad_effects(project) {
        return Err(StorageError::Invalid("drum rack v5 requires schema 157"));
    }
    if version < SECTION_ALTERNATIVE_SCHEMA_VERSION
        && project
            .scenes()
            .iter()
            .any(|s| s.alternative_origin().is_some())
    {
        return Err(StorageError::Invalid(
            "section alternatives require schema 156",
        ));
    }
    if version < TRACK_SOUND_SCHEMA_VERSION && !project.track_sounds().is_empty() {
        return Err(StorageError::Invalid("track sounds require schema 155"));
    }
    if version < LOCATOR_REVIEW_SCHEMA_VERSION && contains_locator_review(project) {
        return Err(StorageError::Invalid("locator reviews require schema 154"));
    }
    if version < DRUM_PAD_FLAGS_SCHEMA_VERSION && contains_drum_pad_flags(project) {
        return Err(StorageError::Invalid("drum rack v4 requires schema 153"));
    }
    if version < FULL_DRUM_GRID_SCHEMA_VERSION && contains_full_drum_grid(project) {
        return Err(StorageError::Invalid("drum rack v3 requires schema 152"));
    }
    if version < LARGE_DRUM_RACK_SCHEMA_VERSION && contains_large_drum_rack(project) {
        return Err(StorageError::Invalid("large drum rack requires schema 151"));
    }
    if long_granular::contains(project, LongWarpSchema::Inactive) {
        return Err(StorageError::Invalid(
            "long inactive warp roots require their current project schema",
        ));
    }
    if long_granular::contains(project, LongWarpSchema::Granular) {
        return Err(StorageError::Invalid(
            "long granular roots require their current project schema",
        ));
    }
    if schema::long_pitch_fade::contains(project) {
        return Err(StorageError::Invalid(
            "long pitch with fade requires its current project schema",
        ));
    }
    if schema::long_pitch::contains(project) {
        return Err(StorageError::Invalid(
            "long plain pitch requires its current project schema",
        ));
    }
    if schema::long_reverse::contains(project) {
        return Err(StorageError::Invalid(
            "long plain reversal requires its current project schema",
        ));
    }
    if schema::coincident_automation::contains(project) {
        return Err(StorageError::Invalid(
            "coincident automation points require their current project schema",
        ));
    }
    if version < SAMPLE_RATE_MODE_SCHEMA_VERSION
        && contains_larger_device_state(project) != (version == VST3_STATE_SIZE_SCHEMA_VERSION)
    {
        return Err(StorageError::Invalid(
            "project schema disagrees with vst3 device state size; original file unchanged",
        ));
    }
    if version < GROUP_OUTPUT_MUTE_SCHEMA_VERSION
        && contains_leading_audio_once(project) != (version == LEADING_AUDIO_ONCE_SCHEMA_VERSION)
    {
        return Err(StorageError::Invalid(
            "project schema disagrees with its leading musical one-shot; original file unchanged",
        ));
    }
    if version < TRACK_TAGS_SCHEMA_VERSION
        && contains_extended_frame_events(project)
            != (version == EXTENDED_FRAME_EVENTS_SCHEMA_VERSION)
    {
        return Err(StorageError::Invalid(
            "project schema disagrees with extended frame event roots; original file unchanged",
        ));
    }
    if version < DEVICE_STATE_SCHEMA_VERSION
        && schema::sampler_crossfade::require_older_states(project).is_err()
    {
        return Err(StorageError::Invalid(
            "historical project schema contains a newer device state; original file unchanged",
        ));
    }
    if version < CONTENT_VIEW_RESAMPLER_SCHEMA_VERSION
        && schema::content_view_resampler::require_implied(project).is_err()
    {
        return Err(StorageError::Invalid(
            "historical project schema contains a directed view resampler version; original file unchanged",
        ));
    }
    if version < WARP_RESAMPLER_SCHEMA_VERSION
        && schema::warp_resampler::require_implied(project).is_err()
    {
        return Err(StorageError::Invalid(
            "historical project schema contains a warp resampler version; original file unchanged",
        ));
    }
    if version < SINC_V2_SCHEMA_VERSION
        && schema::conversion_v2::require_v1_conversions(project).is_err()
    {
        return Err(StorageError::Invalid(
            "historical project schema contains unsupported media conversion metadata; original file unchanged",
        ));
    }
    if version < 52 {
        schema::clip_aliases::require_legacy_compatible(project)?;
    }
    if version < 51 {
        schema::crossfades::require_legacy_disjoint(project)?;
    }
    if version < 47 && requires_schema47_audio_placement(project)? {
        return Err(StorageError::Invalid(
            "historical project schema contains unsupported audio placement; open a copy with the hex build that saved it; original file unchanged",
        ));
    }
    if !inside_envelope
        && version < BOUND_SOURCE_EFFECT_SCHEMA_VERSION
        && schema::bound_source_effects::contains(project)
    {
        return Err(StorageError::Invalid(
            "bound source effects require their current project schema",
        ));
    }
    if !matches!(
        version,
        NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_ADSR_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION
            | SOURCE_EFFECT_TOUCH_WITH_OPERATOR_MODULATION_SCHEMA_VERSION
    ) && schema::device_automation_touch::contains_native_source_effect(project)
    {
        return Err(StorageError::Invalid(
            "recorded source effect touches require their current project schema",
        ));
    }
    Ok(())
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
