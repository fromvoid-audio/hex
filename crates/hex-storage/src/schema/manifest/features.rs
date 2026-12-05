//! Capability feature registry, schema version selection, and legacy refusal checks.
use super::capabilities::{
    contains_auto_first_section, contains_automation_curves_and_freeze, contains_clap_device_state,
    contains_device_output_routes, contains_fade_endpoint_floors, contains_linked_scene_placements,
    contains_midi_expression, contains_midi_processor, contains_session_follow_action,
    contains_track_focal_ranges, contains_track_io_routing, contains_track_mark_types,
};
use crate::{CAPABILITY_MANIFEST_SCHEMA_VERSION, Project, StorageError};

/// Single source of truth for post-schema-63 capabilities, schema versions,
/// post-112 wrapper counts, and legacy encoder refusals.
///
/// Kept strictly sorted by `capability` so [`capabilities_for`] emits a
/// deterministic sorted manifest without sorting at runtime, and so
/// [`crate::schema_version_for`], [`capabilities_for`], and legacy refusal
/// cannot drift when a new schema capability is added.
pub(crate) struct SchemaFeature {
    pub(crate) capability: &'static str,
    pub(crate) schema_version: u32,
    pub(crate) post_112_wrapper: bool,
    pub(crate) legacy_refusal: &'static str,
    pub(crate) present: fn(&Project) -> bool,
}

fn has_arrangement_locators(project: &Project) -> bool {
    !project.arrangement_locators().is_empty()
}

fn has_free_lfo_rate_route(project: &Project) -> bool {
    crate::schema::device_modulation::lfo_rate_route_schema(project)
        == Some(crate::LFO_RATE_ROUTE_SCHEMA_VERSION)
}

fn has_tempo_lfo_rate_route(project: &Project) -> bool {
    crate::schema::device_modulation::lfo_rate_route_schema(project)
        == Some(crate::TEMPO_LFO_RATE_ROUTE_SCHEMA_VERSION)
}

fn has_long_granular(project: &Project) -> bool {
    crate::schema::long_granular::contains(
        project,
        crate::schema::long_granular::LongWarpSchema::Granular,
    )
}

fn has_long_inactive_warp(project: &Project) -> bool {
    crate::schema::long_granular::contains(
        project,
        crate::schema::long_granular::LongWarpSchema::Inactive,
    )
}

fn has_sidechains(project: &Project) -> bool {
    !project.sidechains().is_empty()
}

/// Strictly sorted unified feature table covering all post-schema-63 capabilities (`64..=129`).
pub(crate) const SCHEMA_FEATURES: &[SchemaFeature] = &[
    SchemaFeature {
        capability: "adsr_modulator",
        schema_version: crate::ADSR_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save adsr modulation",
        present: crate::schema::device_modulation::contains_adsr,
    },
    SchemaFeature {
        capability: "ahd_release_modulator",
        schema_version: crate::AHD_RELEASE_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save ahd modulation",
        present: crate::schema::device_modulation::contains_ahd_release,
    },
    SchemaFeature {
        capability: "arrangement_locators",
        schema_version: crate::ARRANGEMENT_LOCATOR_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save arrangement locators",
        present: has_arrangement_locators,
    },
    SchemaFeature {
        capability: "arrangement_steps",
        schema_version: crate::ARRANGEMENT_STEPS_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save arrangement steps modulation",
        present: crate::schema::device_modulation::contains_arrangement_steps,
    },
    SchemaFeature {
        capability: "audio_rate_modulator",
        schema_version: crate::AUDIO_RATE_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save audio-rate modulation",
        present: crate::schema::device_modulation::contains_audio_rate,
    },
    SchemaFeature {
        capability: "auto_first_section",
        schema_version: crate::AUTO_FIRST_SECTION_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save automatic first-section state",
        present: contains_auto_first_section,
    },
    SchemaFeature {
        capability: "automation_curves_and_freeze",
        schema_version: crate::AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save automation curves, mixer automation, or frozen tracks",
        present: contains_automation_curves_and_freeze,
    },
    SchemaFeature {
        capability: "bound_source_effects",
        schema_version: crate::BOUND_SOURCE_EFFECT_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save bound source effects",
        present: crate::schema::bound_source_effects::contains,
    },
    SchemaFeature {
        capability: "button_modulator",
        schema_version: crate::BUTTON_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save button modulation",
        present: crate::schema::device_modulation::contains_button,
    },
    SchemaFeature {
        capability: "buttons_modulator",
        schema_version: crate::BUTTONS_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save buttons modulation",
        present: crate::schema::device_modulation::contains_buttons,
    },
    SchemaFeature {
        capability: "clap_device_state",
        schema_version: crate::CLAP_DEVICE_STATE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save clap device state envelopes",
        present: contains_clap_device_state,
    },
    SchemaFeature {
        capability: "coincident_automation",
        schema_version: crate::COINCIDENT_AUTOMATION_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save coincident device automation points",
        present: crate::schema::coincident_automation::contains,
    },
    SchemaFeature {
        capability: "content_view_resampler",
        schema_version: crate::CONTENT_VIEW_RESAMPLER_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save explicit content view resampler laws",
        present: crate::schema::content_view_resampler::contains_explicit,
    },
    SchemaFeature {
        capability: "device_automation_touch",
        schema_version: crate::DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save device automation touches",
        present: crate::schema::device_automation_touch::contains,
    },
    SchemaFeature {
        capability: "device_modulation",
        schema_version: crate::DEVICE_MODULATION_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save device modulation",
        present: crate::schema::device_modulation::contains,
    },
    SchemaFeature {
        capability: "device_output_routes",
        schema_version: crate::DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save multi-output device routes",
        present: contains_device_output_routes,
    },
    SchemaFeature {
        capability: "device_state",
        schema_version: crate::DEVICE_STATE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save newer native device states",
        present: crate::schema::sampler_crossfade::contains_newer_states,
    },
    SchemaFeature {
        capability: "event_warp_sources",
        schema_version: crate::EVENT_WARP_SOURCE_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save event warp sources",
        present: crate::schema::event_warp_sources::contains,
    },
    SchemaFeature {
        capability: "extended_automation_touch",
        schema_version: crate::EXTENDED_AUTOMATION_TOUCH_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save extended automation touches",
        present: crate::schema::device_automation_touch::contains_extended,
    },
    SchemaFeature {
        capability: "extended_frame_events",
        schema_version: crate::EXTENDED_FRAME_EVENTS_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save an extended frame event root",
        present: crate::contains_extended_frame_events,
    },
    SchemaFeature {
        capability: "fade_endpoint_floors",
        schema_version: crate::FADE_ENDPOINT_FLOORS_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save lifted fade endpoint floors",
        present: contains_fade_endpoint_floors,
    },
    SchemaFeature {
        capability: "free_lfo_rate_route",
        schema_version: crate::LFO_RATE_ROUTE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save free lfo rate modulation routes",
        present: has_free_lfo_rate_route,
    },
    SchemaFeature {
        capability: "group_output_mute",
        schema_version: crate::GROUP_OUTPUT_MUTE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save group output mute ranges",
        present: crate::schema::group_output_mute::contains,
    },
    SchemaFeature {
        capability: "instrument_modulation",
        schema_version: crate::INSTRUMENT_MODULATION_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save instrument modulation",
        present: crate::schema::device_modulation::contains_instrument_modulation,
    },
    SchemaFeature {
        capability: "large_vst3_state",
        schema_version: crate::LARGE_VST3_STATE_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save large vst3 device states",
        present: crate::schema::large_vst3_state::contains,
    },
    SchemaFeature {
        capability: "leading_audio_once",
        schema_version: crate::LEADING_AUDIO_ONCE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save leading silent musical one-shots",
        present: crate::contains_leading_audio_once,
    },
    SchemaFeature {
        capability: "lfo_shape",
        schema_version: crate::LFO_SHAPE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save newer lfo shapes",
        present: crate::schema::device_modulation::contains_newer_lfo,
    },
    SchemaFeature {
        capability: "linked_scene_placements",
        schema_version: crate::LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save linked arrangement scene placements",
        present: contains_linked_scene_placements,
    },
    SchemaFeature {
        capability: "long_granular",
        schema_version: crate::LONG_GRANULAR_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save long granular warp edits",
        present: has_long_granular,
    },
    SchemaFeature {
        capability: "long_inactive_warp",
        schema_version: crate::LONG_INACTIVE_WARP_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save long inactive warp edits",
        present: has_long_inactive_warp,
    },
    SchemaFeature {
        capability: "long_pitch",
        schema_version: crate::LONG_PITCH_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save long plain pitch edits",
        present: crate::schema::long_pitch::contains,
    },
    SchemaFeature {
        capability: "long_pitch_fade",
        schema_version: crate::LONG_PITCH_FADE_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save long pitch fade edits",
        present: crate::schema::long_pitch_fade::contains,
    },
    SchemaFeature {
        capability: "long_reverse",
        schema_version: crate::LONG_REVERSE_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save long plain reverse edits",
        present: crate::schema::long_reverse::contains,
    },
    SchemaFeature {
        capability: "macro_four_modulator",
        schema_version: crate::MACRO_FOUR_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save macro-four modulation",
        present: crate::schema::device_modulation::contains_macro_four,
    },
    SchemaFeature {
        capability: "math_modulator",
        schema_version: crate::MATH_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save math modulation",
        present: crate::schema::device_modulation::contains_math,
    },
    SchemaFeature {
        capability: "midi_expression",
        schema_version: crate::MIDI_EXPRESSION_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save midi cc or mpe expression",
        present: contains_midi_expression,
    },
    SchemaFeature {
        capability: "midi_processor",
        schema_version: crate::MIDI_PROCESSOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save track midi processors",
        present: contains_midi_processor,
    },
    SchemaFeature {
        capability: "mix_modulator",
        schema_version: crate::MIX_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save mix modulation",
        present: crate::schema::device_modulation::contains_mix,
    },
    SchemaFeature {
        capability: "modulation_slot_color",
        schema_version: crate::MODULATION_SLOT_COLOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save modulation slot colors",
        present: crate::schema::device_modulation::contains_colors,
    },
    SchemaFeature {
        capability: "musical_event_source",
        schema_version: crate::MUSICAL_EVENT_SOURCE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save a retained musical event source",
        present: crate::schema::musical_event_source::contains,
    },
    SchemaFeature {
        capability: "native_instrument_touch",
        schema_version: crate::NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save native instrument automation touches",
        present: crate::schema::device_automation_touch::contains_native_instrument,
    },
    SchemaFeature {
        capability: "native_source_effect_touch",
        schema_version: crate::NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save native source effect automation touches",
        present: crate::schema::device_automation_touch::contains_native_source_effect,
    },
    SchemaFeature {
        capability: "note_counter_modulator",
        schema_version: crate::NOTE_COUNTER_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save note-counter modulation",
        present: crate::schema::device_modulation::contains_note_counter,
    },
    SchemaFeature {
        capability: "note_pressure_modulator",
        schema_version: crate::NOTE_PRESSURE_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save note-pressure modulation",
        present: crate::schema::device_modulation::contains_note_pressure,
    },
    SchemaFeature {
        capability: "note_snapshots_modulator",
        schema_version: crate::NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save note-snapshots modulation",
        present: crate::schema::device_modulation::contains_note_snapshots,
    },
    SchemaFeature {
        capability: "operator_modulation",
        schema_version: crate::OPERATOR_MODULATION_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save operator modulation",
        present: crate::schema::device_modulation::contains_operator_modulation,
    },
    SchemaFeature {
        capability: "outer_clip_fades",
        schema_version: crate::OUTER_CLIP_FADE_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save outer clip fades",
        present: crate::schema::outer_clip_fades::contains,
    },
    SchemaFeature {
        capability: "ramp_modulator",
        schema_version: crate::RAMP_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save ramp modulation",
        present: crate::schema::device_modulation::contains_ramp,
    },
    SchemaFeature {
        capability: "retained_receiver",
        schema_version: crate::RETAINED_RECEIVER_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save a retained source path",
        present: crate::schema::retained_receiver::contains,
    },
    SchemaFeature {
        capability: "s_curve_fades",
        schema_version: crate::S_CURVE_FADE_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save s-curve fades",
        present: crate::schema::s_curve_fades::contains,
    },
    SchemaFeature {
        capability: "sample_rate_mode",
        schema_version: crate::SAMPLE_RATE_MODE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save the project sample rate mode",
        present: crate::schema::sample_rate_mode::contains,
    },
    SchemaFeature {
        capability: "sampler_modulation",
        schema_version: crate::SAMPLER_MODULATION_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save sampler modulation",
        present: crate::schema::device_modulation::contains_sampler_modulation,
    },
    SchemaFeature {
        capability: "scoped_musical_events",
        schema_version: crate::SCOPED_MUSICAL_EVENTS_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save scoped musical event sources",
        present: crate::schema::musical_event_source::contains_scoped,
    },
    SchemaFeature {
        capability: "serial_devices",
        schema_version: crate::SERIAL_DEVICE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save serial device units",
        present: crate::schema::serial_units::contains,
    },
    SchemaFeature {
        capability: "session_follow_action",
        schema_version: crate::SESSION_FOLLOW_ACTION_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save session scene follow actions",
        present: contains_session_follow_action,
    },
    SchemaFeature {
        capability: "sidechain",
        schema_version: crate::SIDECHAIN_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save a compressor sidechain",
        present: has_sidechains,
    },
    SchemaFeature {
        capability: "silent_repeat",
        schema_version: crate::SILENT_REPEAT_SCHEMA_VERSION,
        post_112_wrapper: true,
        legacy_refusal: "older schema cannot save independent audio repeat periods",
        present: crate::schema::silent_repeat::contains,
    },
    SchemaFeature {
        capability: "sinc_v2",
        schema_version: crate::SINC_V2_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save sinc v2 resampled assets",
        present: crate::schema::conversion_v2::contains_v2,
    },
    SchemaFeature {
        capability: "steps_modulator",
        schema_version: crate::STEPS_MODULATOR_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save steps modulation",
        present: crate::schema::device_modulation::contains_steps,
    },
    SchemaFeature {
        capability: "tempo_lfo_rate_route",
        schema_version: crate::TEMPO_LFO_RATE_ROUTE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save tempo-synced lfo rate modulation routes",
        present: has_tempo_lfo_rate_route,
    },
    SchemaFeature {
        capability: "track_focal_ranges",
        schema_version: crate::TRACK_FOCAL_RANGES_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save track focal ranges",
        present: contains_track_focal_ranges,
    },
    SchemaFeature {
        capability: "track_io_routing",
        schema_version: crate::TRACK_IO_ROUTING_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save track output routing or input monitoring",
        present: contains_track_io_routing,
    },
    SchemaFeature {
        capability: "track_mark_types",
        schema_version: crate::TRACK_MARK_TYPES_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save track mark types",
        present: contains_track_mark_types,
    },
    SchemaFeature {
        capability: "track_tags",
        schema_version: crate::TRACK_TAGS_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save track tags",
        present: crate::schema::track_tags::contains,
    },
    SchemaFeature {
        capability: "vst3_automation",
        schema_version: crate::VST3_AUTOMATION_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save vst3 automation",
        present: crate::schema::vst3_automation::contains,
    },
    SchemaFeature {
        capability: "vst3_automation_touch",
        schema_version: crate::VST3_AUTOMATION_TOUCH_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save vst3 automation touches",
        present: crate::schema::device_automation_touch::contains_vst3,
    },
    SchemaFeature {
        capability: "vst3_state_size",
        schema_version: crate::VST3_STATE_SIZE_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save a larger vst3 device state; save with the current format",
        present: crate::contains_larger_device_state,
    },
    SchemaFeature {
        capability: "warp_resampler",
        schema_version: crate::WARP_RESAMPLER_SCHEMA_VERSION,
        post_112_wrapper: false,
        legacy_refusal: "older schema cannot save explicit warp resampler laws",
        present: crate::schema::warp_resampler::contains_explicit,
    },
];

/// Sorted canonical list of all capabilities recognized by this build.
pub(crate) const SUPPORTED_CAPABILITIES: &[&str] = &[
    "adsr_modulator",
    "ahd_release_modulator",
    "arrangement_locators",
    "arrangement_steps",
    "audio_rate_modulator",
    "auto_first_section",
    "automation_curves_and_freeze",
    "bound_source_effects",
    "button_modulator",
    "buttons_modulator",
    "clap_device_state",
    "coincident_automation",
    "content_view_resampler",
    "device_automation_touch",
    "device_modulation",
    "device_output_routes",
    "device_state",
    "event_warp_sources",
    "extended_automation_touch",
    "extended_frame_events",
    "fade_endpoint_floors",
    "free_lfo_rate_route",
    "group_output_mute",
    "instrument_modulation",
    "large_vst3_state",
    "leading_audio_once",
    "lfo_shape",
    "linked_scene_placements",
    "long_granular",
    "long_inactive_warp",
    "long_pitch",
    "long_pitch_fade",
    "long_reverse",
    "macro_four_modulator",
    "math_modulator",
    "midi_expression",
    "midi_processor",
    "mix_modulator",
    "modulation_slot_color",
    "musical_event_source",
    "native_instrument_touch",
    "native_source_effect_touch",
    "note_counter_modulator",
    "note_pressure_modulator",
    "note_snapshots_modulator",
    "operator_modulation",
    "outer_clip_fades",
    "ramp_modulator",
    "retained_receiver",
    "s_curve_fades",
    "sample_rate_mode",
    "sampler_modulation",
    "scoped_musical_events",
    "serial_devices",
    "session_follow_action",
    "sidechain",
    "silent_repeat",
    "sinc_v2",
    "steps_modulator",
    "tempo_lfo_rate_route",
    "track_focal_ranges",
    "track_io_routing",
    "track_mark_types",
    "track_tags",
    "vst3_automation",
    "vst3_automation_touch",
    "vst3_state_size",
    "warp_resampler",
];

/// Count of active post-112 wrapper features on `project`.
#[cfg(test)]
pub(crate) fn post_112_feature_count(project: &Project) -> usize {
    SCHEMA_FEATURES
        .iter()
        .filter(|feature| feature.post_112_wrapper && (feature.present)(project))
        .count()
}

/// Refuse any post-schema-63 capability in [`SCHEMA_FEATURES`] when encoding to
/// a legacy format (`encode_schema22` / `encode_schema20`).
pub(crate) fn refuse_post_63_features(project: &Project) -> Result<(), StorageError> {
    if let Some(feature) = SCHEMA_FEATURES
        .iter()
        .filter(|feature| (feature.present)(project))
        .max_by_key(|feature| feature.schema_version)
    {
        return Err(StorageError::Invalid(feature.legacy_refusal));
    }
    Ok(())
}

/// Pre-manifest schema version selection bounded strictly below `max_exclusive`.
pub(crate) fn pre_manifest_schema_version_below(project: &Project, max_exclusive: u32) -> u32 {
    let mut max_version = crate::CURRENT_SCHEMA_VERSION;
    for feature in SCHEMA_FEATURES {
        if feature.schema_version < max_exclusive && (feature.present)(project) {
            max_version = max_version.max(feature.schema_version);
        }
    }
    max_version
}

/// Unified schema version selection derived from [`SCHEMA_FEATURES`].
pub(crate) fn schema_version_for(project: &Project) -> u32 {
    let mut max_version = crate::CURRENT_SCHEMA_VERSION;
    let mut post_112_count = 0_usize;
    for feature in SCHEMA_FEATURES {
        if (feature.present)(project) {
            max_version = max_version.max(feature.schema_version);
            if feature.post_112_wrapper {
                post_112_count += 1;
            }
        }
    }
    if max_version >= CAPABILITY_MANIFEST_SCHEMA_VERSION {
        return max_version;
    }
    if post_112_count >= 1 {
        return CAPABILITY_MANIFEST_SCHEMA_VERSION;
    }
    if max_version >= crate::S_CURVE_FADE_SCHEMA_VERSION {
        return max_version;
    }
    if crate::schema::device_automation_touch::contains_native_source_effect(project) {
        return crate::schema::device_automation_touch::source_effect_schema_version(project);
    }
    max_version
}
