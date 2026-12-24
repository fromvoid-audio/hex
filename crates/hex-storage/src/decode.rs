//! Project decoding dispatch across current capability-manifest and evidenced historical schemas.

pub(crate) mod validation;

use crate::versions::*;
use crate::{DecodedDocument, StorageError, inspect_document_header, record_json_parse, schema};
use hex_project::Project;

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
pub fn decode(bytes: &[u8]) -> Result<Project, StorageError> {
    decode_impl(bytes, false).map(|decoded| decoded.project)
}

pub(crate) fn decode_with_metadata(bytes: &[u8]) -> Result<DecodedDocument, StorageError> {
    decode_impl(bytes, false)
}

/// Decode an inner envelope that the top-level reader will validate.
pub(crate) fn decode_base(bytes: &[u8]) -> Result<Project, StorageError> {
    decode_impl(bytes, true).map(|decoded| decoded.project)
}

fn decode_impl(bytes: &[u8], inside_envelope: bool) -> Result<DecodedDocument, StorageError> {
    let decoded = decode_impl_within(bytes, inside_envelope, MAX_PROJECT_DOCUMENT_BYTES)?;
    if decoded.version < CAPABILITY_MANIFEST_SCHEMA_VERSION
        && schema::device_automation::requires_shared_budget(&decoded.project)
    {
        return Err(StorageError::Invalid(
            "automation inventory exceeds historical schema limits",
        ));
    }
    Ok(decoded)
}

pub(crate) fn decode_impl_within(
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
    if is_capability_manifest_schema(version) && !inside_envelope {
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
    validation::validate_decoded_schema(&project, header.version, inside_envelope)?;
    Ok(DecodedDocument {
        project,
        version: header.version,
        capabilities: None,
    })
}
