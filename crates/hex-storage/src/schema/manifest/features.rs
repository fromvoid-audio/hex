//! Capability feature registry, schema version selection, legacy refusal checks,
//! and unified capability-manifest version gates.
use super::capabilities::{
    contains_audio_clip_loop_lead_in, contains_auto_first_section,
    contains_automation_curves_and_freeze, contains_automation_modes,
    contains_automation_write_style, contains_clap_device_state, contains_device_bypass_automation,
    contains_device_chain_out_section, contains_device_output_routes,
    contains_fade_endpoint_floors, contains_group_track_limit, contains_linked_scene_placements,
    contains_main_mono, contains_midi_expression, contains_midi_processor,
    contains_midi_processor_chain, contains_processing_bypass, contains_project_target_gain,
    contains_reference_track, contains_session_follow_action, contains_solo_lock,
    contains_track_focal_ranges, contains_track_io_routing, contains_track_mark_types,
};
use super::dto::ProjectDe;
use crate::{CAPABILITY_MANIFEST_SCHEMA_VERSION, Project, StorageError};

/// Decode-time version gate for post-schema-126 manifest capabilities.
#[derive(Clone, Copy)]
pub(super) enum ManifestGate {
    /// Refuse before `schema_version` when the capability is declared in the header.
    CapabilityOnly { refusal: &'static str },
    /// Refuse before `schema_version` when the capability is declared in the header
    /// or its wire DTO field is populated before snapshot construction.
    Dto {
        refusal: &'static str,
        present: fn(&ProjectDe<'_>) -> bool,
    },
    /// Refuse before `schema_version` when the capability is declared in the header
    /// or `(feature.present)(&project)` holds after snapshot construction.
    DecodedProject { refusal: &'static str },
}

impl ManifestGate {
    const fn refusal(self) -> &'static str {
        match self {
            Self::CapabilityOnly { refusal }
            | Self::Dto { refusal, .. }
            | Self::DecodedProject { refusal } => refusal,
        }
    }
}

/// Single source of truth for post-schema-63 capabilities, schema versions,
/// post-112 wrapper counts, legacy encoder refusals, and manifest decode gates.
///
/// Kept strictly sorted by `capability` so [`super::capabilities::capabilities_for`]
/// emits a deterministic sorted manifest without sorting at runtime, and so
/// [`crate::schema_version_for`], [`SUPPORTED_CAPABILITIES`], legacy refusal,
/// and manifest decode gates cannot drift when a new schema capability is added.
pub(crate) struct SchemaFeature {
    pub(crate) capability: &'static str,
    pub(crate) schema_version: u32,
    pub(crate) post_112_wrapper: bool,
    pub(crate) legacy_refusal: &'static str,
    pub(crate) present: fn(&Project) -> bool,
    pub(super) manifest_gate: Option<ManifestGate>,
}

impl SchemaFeature {
    const fn legacy(
        capability: &'static str,
        schema_version: u32,
        legacy_refusal: &'static str,
        present: fn(&Project) -> bool,
    ) -> Self {
        Self {
            capability,
            schema_version,
            post_112_wrapper: false,
            legacy_refusal,
            present,
            manifest_gate: None,
        }
    }

    const fn post_112(
        capability: &'static str,
        schema_version: u32,
        legacy_refusal: &'static str,
        present: fn(&Project) -> bool,
    ) -> Self {
        Self {
            capability,
            schema_version,
            post_112_wrapper: true,
            legacy_refusal,
            present,
            manifest_gate: None,
        }
    }

    const fn manifest(
        capability: &'static str,
        schema_version: u32,
        legacy_refusal: &'static str,
        present: fn(&Project) -> bool,
        gate: ManifestGate,
    ) -> Self {
        Self {
            capability,
            schema_version,
            post_112_wrapper: false,
            legacy_refusal,
            present,
            manifest_gate: Some(gate),
        }
    }
}

fn has_clip_rgb(project: &Project) -> bool {
    use hex_project::{ClipFlavor, SessionCellContent};
    let custom = |flavor| matches!(flavor, ClipFlavor::Rgb(_));
    project.tracks().iter().any(|track| {
        track.clips().iter().any(|clip| custom(clip.flavor()))
            || track.midi_clips().iter().any(|clip| custom(clip.flavor()))
    }) || project
        .session_cells()
        .iter()
        .any(|cell| match cell.content() {
            SessionCellContent::Audio(clip) => custom(clip.flavor()),
            SessionCellContent::Midi(clip) => custom(clip.flavor()),
            _ => false,
        })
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

/// Strictly sorted unified feature table covering all post-schema-63 capabilities
/// (`SINC_V2_SCHEMA_VERSION..=NEWEST_SCHEMA_VERSION`).
pub(crate) const SCHEMA_FEATURES: &[SchemaFeature] = &[
    SchemaFeature::legacy(
        "adsr_modulator",
        crate::ADSR_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save adsr modulation",
        crate::schema::device_modulation::contains_adsr,
    ),
    SchemaFeature::legacy(
        "ahd_release_modulator",
        crate::AHD_RELEASE_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save ahd modulation",
        crate::schema::device_modulation::contains_ahd_release,
    ),
    SchemaFeature::manifest(
        "alternatives",
        crate::SECTION_ALTERNATIVE_SCHEMA_VERSION,
        "older schema cannot save section alternatives",
        |project| {
            project
                .scenes()
                .iter()
                .any(|s| s.alternative_origin().is_some())
        },
        ManifestGate::DecodedProject {
            refusal: "schemas before 156 cannot carry section alternatives",
        },
    ),
    SchemaFeature::post_112(
        "arrangement_locators",
        crate::ARRANGEMENT_LOCATOR_SCHEMA_VERSION,
        "older schema cannot save arrangement locators",
        has_arrangement_locators,
    ),
    SchemaFeature::manifest(
        "arrangement_review_markers",
        crate::REVIEW_MARKERS_SCHEMA_VERSION,
        "older schema cannot save review markers",
        |project| !project.review_markers().is_empty(),
        ManifestGate::DecodedProject {
            refusal: "schemas before 166 cannot carry review markers",
        },
    ),
    SchemaFeature::legacy(
        "arrangement_steps",
        crate::ARRANGEMENT_STEPS_SCHEMA_VERSION,
        "older schema cannot save arrangement steps modulation",
        crate::schema::device_modulation::contains_arrangement_steps,
    ),
    SchemaFeature::manifest(
        "asset_fingerprints",
        crate::ASSET_FINGERPRINT_SCHEMA_VERSION,
        "older schema cannot save audio source fingerprints",
        |project| {
            project
                .assets()
                .any(|asset| asset.source_fingerprint().is_some())
        },
        ManifestGate::Dto {
            refusal: "schemas before 148 cannot carry audio source fingerprints",
            present: |project| {
                project
                    .assets
                    .iter()
                    .any(|asset| asset.has_source_fingerprint())
            },
        },
    ),
    SchemaFeature::manifest(
        "audio_clip_loop_lead_in",
        crate::AUDIO_CLIP_LOOP_LEAD_IN_SCHEMA_VERSION,
        "older schema cannot save audio clip loop ranges or repeat lead-in",
        contains_audio_clip_loop_lead_in,
        ManifestGate::DecodedProject {
            refusal: "schemas before 144 cannot carry audio_clip_loop_lead_in",
        },
    ),
    SchemaFeature::manifest(
        "audio_loop_capacity",
        crate::AUDIO_LOOP_CAPACITY_SCHEMA_VERSION,
        "older schema cannot save this many retained audio loop sections",
        super::capabilities::requires_audio_loop_capacity,
        ManifestGate::DecodedProject {
            refusal: "schemas before 174 cannot carry audio_loop_capacity",
        },
    ),
    SchemaFeature::manifest(
        "audio_loop_repeat",
        crate::AUDIO_SECTION_REPEAT_SCHEMA_VERSION,
        "older schema cannot save repeated large audio section programs",
        super::capabilities::requires_audio_loop_repeat,
        ManifestGate::DecodedProject {
            refusal: "schemas before 176 cannot carry audio_loop_repeat",
        },
    ),
    SchemaFeature::manifest(
        "audio_loop_sections",
        crate::AUDIO_LOOP_SECTIONS_SCHEMA_VERSION,
        "older schema cannot save large consolidated audio loops",
        super::capabilities::contains_audio_loop_sections,
        ManifestGate::DecodedProject {
            refusal: "schemas before 173 cannot carry audio_loop_sections",
        },
    ),
    SchemaFeature::manifest(
        "audio_loop_splice",
        crate::RECONSOLIDATED_AUDIO_SCHEMA_VERSION,
        "older schema cannot save combined audio loop sections",
        super::capabilities::requires_audio_loop_splice,
        ManifestGate::DecodedProject {
            refusal: "schemas before 175 cannot carry audio_loop_splice",
        },
    ),
    SchemaFeature::legacy(
        "audio_rate_modulator",
        crate::AUDIO_RATE_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save audio-rate modulation",
        crate::schema::device_modulation::contains_audio_rate,
    ),
    SchemaFeature::manifest(
        "auto_first_section",
        crate::AUTO_FIRST_SECTION_SCHEMA_VERSION,
        "older schema cannot save automatic first-section state",
        contains_auto_first_section,
        ManifestGate::Dto {
            refusal: "schemas before 134 cannot carry auto_first_section",
            present: |project| project.auto_first_section.is_some(),
        },
    ),
    SchemaFeature::manifest(
        "automation_curves_and_freeze",
        crate::AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION,
        "older schema cannot save automation curves, mixer automation, or frozen tracks",
        contains_automation_curves_and_freeze,
        ManifestGate::CapabilityOnly {
            refusal: "schemas before 128 cannot declare automation_curves_and_freeze capability",
        },
    ),
    SchemaFeature::manifest(
        "automation_modes",
        crate::AUTOMATION_MODES_SCHEMA_VERSION,
        "older schema cannot save console automation modes",
        contains_automation_modes,
        ManifestGate::Dto {
            refusal: "schemas before 159 cannot carry automation_modes",
            present: |project| !project.automation_modes.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "automation_write_style",
        crate::AUTOMATION_WRITE_STYLE_SCHEMA_VERSION,
        "older schema cannot save the automation write style",
        contains_automation_write_style,
        ManifestGate::Dto {
            refusal: "schemas before 178 cannot carry automation_write_style",
            present: |project| project.automation_write_style.is_some(),
        },
    ),
    SchemaFeature::legacy(
        "bound_source_effects",
        crate::BOUND_SOURCE_EFFECT_SCHEMA_VERSION,
        "older schema cannot save bound source effects",
        crate::schema::bound_source_effects::contains,
    ),
    SchemaFeature::legacy(
        "button_modulator",
        crate::BUTTON_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save button modulation",
        crate::schema::device_modulation::contains_button,
    ),
    SchemaFeature::legacy(
        "buttons_modulator",
        crate::BUTTONS_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save buttons modulation",
        crate::schema::device_modulation::contains_buttons,
    ),
    SchemaFeature::manifest(
        "clap_device_state",
        crate::CLAP_DEVICE_STATE_SCHEMA_VERSION,
        "older schema cannot save clap device state envelopes",
        contains_clap_device_state,
        ManifestGate::DecodedProject {
            refusal: "schemas before 139 cannot carry clap_device_state",
        },
    ),
    SchemaFeature::manifest(
        "clip_follow_action",
        crate::CLIP_FOLLOW_ACTION_SCHEMA_VERSION,
        "older schema cannot save clip follow actions",
        Project::has_clip_follow_actions,
        ManifestGate::Dto {
            refusal: "schemas before 182 cannot carry clip follow actions",
            present: |project| !project.clip_follow_actions.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "clip_follow_pool",
        crate::CLIP_FOLLOW_POOL_SCHEMA_VERSION,
        "older schema cannot save random clip follow pools",
        Project::has_clip_follow_pools,
        ManifestGate::Dto {
            refusal: "schemas before 183 cannot carry random clip follow pools",
            present: |project| {
                let mut actions = project.clip_follow_actions.iter();
                actions.any(|action| action.pool.is_some())
            },
        },
    ),
    SchemaFeature::manifest(
        "clip_rgb",
        crate::CLIP_RGB_SCHEMA_VERSION,
        "older schema cannot save custom clip colors",
        has_clip_rgb,
        ManifestGate::DecodedProject {
            refusal: "schemas before 167 cannot carry custom clip colors",
        },
    ),
    SchemaFeature::post_112(
        "coincident_automation",
        crate::COINCIDENT_AUTOMATION_SCHEMA_VERSION,
        "older schema cannot save coincident device automation points",
        crate::schema::coincident_automation::contains,
    ),
    SchemaFeature::manifest(
        "console_audio_periods",
        crate::CONSOLE_AUDIO_PERIOD_SCHEMA_VERSION,
        "older schema cannot save console audio periods",
        |project| {
            project.session_cells().iter().any(|cell| {
                matches!(cell.content(), hex_project::SessionCellContent::Audio(clip)
                if clip.loop_range().and_then(hex_project::SessionAudioLoop::period).is_some())
            })
        },
        ManifestGate::DecodedProject {
            refusal: "schemas before 200 cannot carry console audio periods",
        },
    ),
    SchemaFeature::manifest(
        "console_audio_placements",
        crate::CONSOLE_AUDIO_PLACEMENT_SCHEMA_VERSION,
        "older schema cannot save console audio placements",
        |project| project.session_audio_placements().next().is_some(),
        ManifestGate::DecodedProject {
            refusal: "schemas before 197 cannot carry console audio placements",
        },
    ),
    SchemaFeature::manifest(
        "console_midi_spans",
        crate::CONSOLE_MIDI_SPAN_SCHEMA_VERSION,
        "older schema cannot save console midi spans",
        |project| {
            project.session_cells().iter().any(|cell| matches!(cell.content(),hex_project::SessionCellContent::Midi(clip) if clip.return_length().is_some()))
        },
        ManifestGate::DecodedProject {
            refusal: "schemas before 198 cannot carry console midi spans",
        },
    ),
    SchemaFeature::manifest(
        "console_midi_windows",
        crate::CONSOLE_MIDI_WINDOW_SCHEMA_VERSION,
        "older schema cannot save console midi windows",
        |project| {
            project.session_cells().iter().any(|cell| matches!(cell.content(),hex_project::SessionCellContent::Midi(clip) if clip.content_view().is_some()))
        },
        ManifestGate::DecodedProject {
            refusal: "schemas before 199 cannot carry console midi windows",
        },
    ),
    SchemaFeature::manifest(
        "console_pads",
        crate::CONSOLE_PADS_SCHEMA_VERSION,
        "older schema cannot save console midi pads",
        |project| !project.console_pads().is_empty(),
        ManifestGate::Dto {
            refusal: "schemas before 185 cannot carry console midi pads",
            present: |project| !project.console_pads.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "console_recording_pads",
        crate::CONSOLE_RECORDING_PAD_SCHEMA_VERSION,
        "older schema cannot save console recording pads",
        |project| {
            use hex_project::ConsolePadAction as Action;
            project.console_pads().iter().any(|pad| {
                matches!(
                    pad.action,
                    Action::RecordSelected | Action::StopSelected | Action::CancelSelected
                )
            })
        },
        ManifestGate::DecodedProject {
            refusal: "schemas before 201 cannot carry console recording pads",
        },
    ),
    SchemaFeature::legacy(
        "content_view_resampler",
        crate::CONTENT_VIEW_RESAMPLER_SCHEMA_VERSION,
        "older schema cannot save explicit content view resampler laws",
        crate::schema::content_view_resampler::contains_explicit,
    ),
    SchemaFeature::manifest(
        "daw_wide_modulation",
        crate::DAW_WIDE_MODULATION_SCHEMA_VERSION,
        "older schema cannot save daw-wide modulation routes",
        crate::schema::device_modulation::contains_daw_wide_modulation,
        ManifestGate::DecodedProject {
            refusal: "schemas before 162 cannot carry daw-wide modulation routes",
        },
    ),
    SchemaFeature::manifest(
        "device_automation_capacity",
        crate::DEVICE_AUTOMATION_CAPACITY_SCHEMA_VERSION,
        "older schema cannot save large automation inventories",
        crate::schema::device_automation::requires_shared_budget,
        ManifestGate::DecodedProject {
            refusal: "schemas before 177 cannot carry device_automation_capacity",
        },
    ),
    SchemaFeature::legacy(
        "device_automation_touch",
        crate::DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION,
        "older schema cannot save device automation touches",
        crate::schema::device_automation_touch::contains,
    ),
    SchemaFeature::manifest(
        "device_bypass_automation",
        crate::DEVICE_BYPASS_AUTOMATION_SCHEMA_VERSION,
        "older schema cannot save device bypass automation",
        contains_device_bypass_automation,
        ManifestGate::DecodedProject {
            refusal: "schemas before 140 cannot carry device_bypass_automation",
        },
    ),
    SchemaFeature::manifest(
        "device_chain_out_section",
        crate::DEVICE_CHAIN_OUT_SECTION_SCHEMA_VERSION,
        "older schema cannot save device chain out sections",
        contains_device_chain_out_section,
        ManifestGate::Dto {
            refusal: "schemas before 142 cannot carry device_chain_out_section",
            present: |project| !project.device_chain_out_sections.is_empty(),
        },
    ),
    SchemaFeature::legacy(
        "device_modulation",
        crate::DEVICE_MODULATION_SCHEMA_VERSION,
        "older schema cannot save device modulation",
        crate::schema::device_modulation::contains,
    ),
    SchemaFeature::manifest(
        "device_output_routes",
        crate::DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION,
        "older schema cannot save multi-output device routes",
        contains_device_output_routes,
        ManifestGate::Dto {
            refusal: "schemas before 133 cannot carry device_output_routes",
            present: |project| !project.device_output_routes.is_empty(),
        },
    ),
    SchemaFeature::legacy(
        "device_state",
        crate::DEVICE_STATE_SCHEMA_VERSION,
        "older schema cannot save newer native device states",
        crate::schema::sampler_crossfade::contains_newer_states,
    ),
    SchemaFeature::manifest(
        "drum_pad_channels",
        crate::DRUM_PAD_CHANNELS_SCHEMA_VERSION,
        "older schema cannot save drum pad channels",
        |project| project.tracks().iter().any(hex_project::Track::is_drum_pad),
        ManifestGate::DecodedProject {
            refusal: "schemas before 192 cannot carry drum pad channels",
        },
    ),
    SchemaFeature::manifest(
        "drum_pad_effects",
        crate::DRUM_PAD_EFFECTS_SCHEMA_VERSION,
        "older schema cannot save drum pad effects",
        crate::decode::validation::contains_drum_pad_effects,
        ManifestGate::DecodedProject {
            refusal: "schemas before 157 cannot carry drum rack v5",
        },
    ),
    SchemaFeature::manifest(
        "drum_pad_flags",
        crate::DRUM_PAD_FLAGS_SCHEMA_VERSION,
        "older schema cannot save drum pad flags",
        crate::decode::validation::contains_drum_pad_flags,
        ManifestGate::DecodedProject {
            refusal: "schemas before 153 cannot carry drum rack v4",
        },
    ),
    SchemaFeature::post_112(
        "event_warp_sources",
        crate::EVENT_WARP_SOURCE_SCHEMA_VERSION,
        "older schema cannot save event warp sources",
        crate::schema::event_warp_sources::contains,
    ),
    SchemaFeature::legacy(
        "extended_automation_touch",
        crate::EXTENDED_AUTOMATION_TOUCH_SCHEMA_VERSION,
        "older schema cannot save extended automation touches",
        crate::schema::device_automation_touch::contains_extended,
    ),
    SchemaFeature::manifest(
        "extended_device_modulation",
        crate::EXTENDED_DEVICE_MODULATION_SCHEMA_VERSION,
        "older schema cannot save extended device modulation",
        crate::schema::device_modulation::contains_extended_device_modulation,
        ManifestGate::CapabilityOnly {
            refusal: "schemas before 161 cannot declare extended_device_modulation capability",
        },
    ),
    SchemaFeature::legacy(
        "extended_frame_events",
        crate::EXTENDED_FRAME_EVENTS_SCHEMA_VERSION,
        "older schema cannot save an extended frame event root",
        crate::contains_extended_frame_events,
    ),
    SchemaFeature::manifest(
        "fade_endpoint_floors",
        crate::FADE_ENDPOINT_FLOORS_SCHEMA_VERSION,
        "older schema cannot save lifted fade endpoint floors",
        contains_fade_endpoint_floors,
        ManifestGate::DecodedProject {
            refusal: "schemas before 136 cannot carry fade_endpoint_floors",
        },
    ),
    SchemaFeature::legacy(
        "free_lfo_rate_route",
        crate::LFO_RATE_ROUTE_SCHEMA_VERSION,
        "older schema cannot save free lfo rate modulation routes",
        has_free_lfo_rate_route,
    ),
    SchemaFeature::manifest(
        "full_drum_grid",
        crate::FULL_DRUM_GRID_SCHEMA_VERSION,
        "older schema cannot save full drum grids",
        crate::decode::validation::contains_full_drum_grid,
        ManifestGate::DecodedProject {
            refusal: "schemas before 152 cannot carry drum rack v3",
        },
    ),
    SchemaFeature::manifest(
        "full_note_snapshots",
        crate::FULL_NOTE_SNAPSHOTS_SCHEMA_VERSION,
        "older schema cannot save more than 24 notes per snapshot slot",
        crate::schema::device_modulation::contains_full_note_snapshots,
        ManifestGate::DecodedProject {
            refusal: "schemas before 191 cannot carry full_note_snapshots",
        },
    ),
    SchemaFeature::manifest(
        "groove_links",
        crate::GROOVE_LINKS_SCHEMA_VERSION,
        "older schema cannot save clip groove links",
        |project| project.has_groove_links(),
        ManifestGate::Dto {
            refusal: "schemas before 190 cannot carry clip groove links",
            present: |body| !body.groove_links.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "groove_pool",
        crate::GROOVE_POOL_SCHEMA_VERSION,
        "older schema cannot save the groove pool",
        |project| !project.grooves().is_empty(),
        ManifestGate::Dto {
            refusal: "schemas before 189 cannot carry the groove pool",
            present: |body| !body.groove_pool.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "group_device_automation",
        crate::GROUP_DEVICE_AUTOMATION_SCHEMA_VERSION,
        "older schema cannot save automation of a group's devices on the tracks inside",
        Project::has_group_device_automation,
        ManifestGate::Dto {
            refusal: "schemas before 180 cannot carry automation of a group's devices on the tracks inside",
            present: |body| !body.group_device_automation.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "group_instrument",
        crate::GROUP_INSTRUMENT_SCHEMA_VERSION,
        "older schema cannot save a group instrument",
        |project| {
            project
                .tracks()
                .iter()
                .any(|track| track.is_group() && track.instrument().is_some())
        },
        ManifestGate::DecodedProject {
            refusal: "schemas before 179 cannot carry a group instrument",
        },
    ),
    SchemaFeature::legacy(
        "group_output_mute",
        crate::GROUP_OUTPUT_MUTE_SCHEMA_VERSION,
        "older schema cannot save group output mute ranges",
        crate::schema::group_output_mute::contains,
    ),
    SchemaFeature::manifest(
        "group_track_limit",
        crate::GROUP_TRACK_LIMIT_SCHEMA_VERSION,
        "older schema cannot save group track limits",
        contains_group_track_limit,
        ManifestGate::Dto {
            refusal: "schemas before 143 cannot carry group_track_limits",
            present: |project| !project.group_track_limits.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "grouped_gain",
        crate::GROUPED_GAIN_SCHEMA_VERSION,
        "older schema cannot save grouped audio gain envelopes",
        |project| {
            let automated = |clip: &hex_project::Clip| {
                clip.has_retained_audio_roots()
                    && clip
                        .audio_edit()
                        .is_some_and(|edit| !edit.domain.source_gain.is_empty())
            };
            project
                .tracks()
                .iter()
                .flat_map(|track| track.clips())
                .any(|clip| {
                    automated(clip)
                        || clip
                            .retained_audio_roots()
                            .any(|root| automated(&root.clip))
                })
        },
        ManifestGate::DecodedProject {
            refusal: "schemas before 169 cannot carry grouped audio gain envelopes",
        },
    ),
    SchemaFeature::legacy(
        "instrument_modulation",
        crate::INSTRUMENT_MODULATION_SCHEMA_VERSION,
        "older schema cannot save instrument modulation",
        crate::schema::device_modulation::contains_instrument_modulation,
    ),
    SchemaFeature::manifest(
        "large_drum_rack",
        crate::LARGE_DRUM_RACK_SCHEMA_VERSION,
        "older schema cannot save large drum racks",
        crate::decode::validation::contains_large_drum_rack,
        ManifestGate::DecodedProject {
            refusal: "schemas before 151 cannot carry large drum racks",
        },
    ),
    SchemaFeature::post_112(
        "large_vst3_state",
        crate::LARGE_VST3_STATE_SCHEMA_VERSION,
        "older schema cannot save large vst3 device states",
        crate::schema::large_vst3_state::contains,
    ),
    SchemaFeature::legacy(
        "leading_audio_once",
        crate::LEADING_AUDIO_ONCE_SCHEMA_VERSION,
        "older schema cannot save leading silent musical one-shots",
        crate::contains_leading_audio_once,
    ),
    SchemaFeature::legacy(
        "lfo_shape",
        crate::LFO_SHAPE_SCHEMA_VERSION,
        "older schema cannot save newer lfo shapes",
        crate::schema::device_modulation::contains_newer_lfo,
    ),
    SchemaFeature::manifest(
        "linked_scene_placements",
        crate::LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION,
        "older schema cannot save linked arrangement scene placements",
        contains_linked_scene_placements,
        ManifestGate::Dto {
            refusal: "schemas before 131 cannot carry linked_scene_placements",
            present: |project| {
                project
                    .arrangement_sections
                    .iter()
                    .any(|section| section.linked_scene_id.is_some())
            },
        },
    ),
    SchemaFeature::manifest(
        "locator_review",
        crate::LOCATOR_REVIEW_SCHEMA_VERSION,
        "older schema cannot save locator reviews",
        crate::decode::validation::contains_locator_review,
        ManifestGate::DecodedProject {
            refusal: "schemas before 154 cannot carry locator reviews",
        },
    ),
    SchemaFeature::post_112(
        "long_granular",
        crate::LONG_GRANULAR_SCHEMA_VERSION,
        "older schema cannot save long granular warp edits",
        has_long_granular,
    ),
    SchemaFeature::post_112(
        "long_inactive_warp",
        crate::LONG_INACTIVE_WARP_SCHEMA_VERSION,
        "older schema cannot save long inactive warp edits",
        has_long_inactive_warp,
    ),
    SchemaFeature::post_112(
        "long_pitch",
        crate::LONG_PITCH_SCHEMA_VERSION,
        "older schema cannot save long plain pitch edits",
        crate::schema::long_pitch::contains,
    ),
    SchemaFeature::post_112(
        "long_pitch_fade",
        crate::LONG_PITCH_FADE_SCHEMA_VERSION,
        "older schema cannot save long pitch fade edits",
        crate::schema::long_pitch_fade::contains,
    ),
    SchemaFeature::post_112(
        "long_reverse",
        crate::LONG_REVERSE_SCHEMA_VERSION,
        "older schema cannot save long plain reverse edits",
        crate::schema::long_reverse::contains,
    ),
    SchemaFeature::legacy(
        "macro_four_modulator",
        crate::MACRO_FOUR_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save macro-four modulation",
        crate::schema::device_modulation::contains_macro_four,
    ),
    SchemaFeature::manifest(
        "main_mono",
        crate::MAIN_MONO_SCHEMA_VERSION,
        "older schema cannot save main track mono summing",
        contains_main_mono,
        ManifestGate::Dto {
            refusal: "schemas before 147 cannot carry main_mono",
            present: |project| project.main_mono,
        },
    ),
    SchemaFeature::legacy(
        "math_modulator",
        crate::MATH_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save math modulation",
        crate::schema::device_modulation::contains_math,
    ),
    SchemaFeature::manifest(
        "metronome_settings",
        crate::METRONOME_SETTINGS_SCHEMA_VERSION,
        "older schema cannot save metronome settings",
        |project| {
            super::scene_metronome::MetronomeSettingsDto::from_model(project.metronome_settings())
                .is_some()
        },
        ManifestGate::Dto {
            refusal: "schemas before 194 cannot carry metronome settings",
            present: |project| project.metronome_settings.is_some(),
        },
    ),
    SchemaFeature::manifest(
        "midi_expression",
        crate::MIDI_EXPRESSION_SCHEMA_VERSION,
        "older schema cannot save midi cc or mpe expression",
        contains_midi_expression,
        ManifestGate::CapabilityOnly {
            refusal: "schema 126 cannot declare midi_expression capability",
        },
    ),
    SchemaFeature::manifest(
        "midi_generators",
        crate::MIDI_GENERATOR_SCHEMA_VERSION,
        "older schema cannot save live midi generators",
        super::capabilities::contains_midi_generators,
        ManifestGate::DecodedProject {
            refusal: "schemas before 202 cannot carry midi generators",
        },
    ),
    SchemaFeature::manifest(
        "midi_pattern_lengths",
        crate::MIDI_PATTERN_LENGTHS_SCHEMA_VERSION,
        "older schema cannot save midi pattern lengths",
        super::capabilities::contains_midi_pattern_lengths,
        ManifestGate::DecodedProject {
            refusal: "schemas before 164 cannot carry midi_pattern_lengths",
        },
    ),
    SchemaFeature::manifest(
        "midi_pattern_mode",
        crate::MIDI_PATTERN_MODE_SCHEMA_VERSION,
        "older schema cannot save midi pattern mode",
        super::capabilities::contains_midi_pattern_mode,
        ManifestGate::DecodedProject {
            refusal: "schemas before 165 cannot carry midi_pattern_mode",
        },
    ),
    SchemaFeature::manifest(
        "midi_processor",
        crate::MIDI_PROCESSOR_SCHEMA_VERSION,
        "older schema cannot save track midi processors",
        contains_midi_processor,
        ManifestGate::Dto {
            refusal: "schemas before 132 cannot carry midi_processor",
            present: |project| !project.track_midi_processors.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "midi_processor_chain",
        crate::MIDI_PROCESSOR_CHAIN_SCHEMA_VERSION,
        "older schema cannot save multi-stage track midi processor chains",
        contains_midi_processor_chain,
        ManifestGate::Dto {
            refusal: "schemas before 163 cannot carry midi_processor_chain",
            present: |project| {
                project
                    .track_midi_processors
                    .windows(2)
                    .any(|pair| pair[0].track == pair[1].track)
            },
        },
    ),
    SchemaFeature::legacy(
        "mix_modulator",
        crate::MIX_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save mix modulation",
        crate::schema::device_modulation::contains_mix,
    ),
    SchemaFeature::manifest(
        "modulation_audio_input",
        crate::MODULATION_AUDIO_INPUT_SCHEMA_VERSION,
        "older schema cannot save modulation input tracks",
        crate::schema::device_modulation::contains_audio_inputs,
        ManifestGate::DecodedProject {
            refusal: "schemas before 196 cannot carry modulation input tracks",
        },
    ),
    SchemaFeature::manifest(
        "modulation_gain_depth",
        crate::GAIN_MODULATION_SCHEMA_VERSION,
        "older schema cannot save fixed decibel modulation",
        crate::schema::device_modulation::contains_gain_depth,
        ManifestGate::DecodedProject {
            refusal: "schemas before 195 cannot carry fixed decibel modulation",
        },
    ),
    SchemaFeature::manifest(
        "modulation_scale",
        crate::MODULATION_SCALE_SCHEMA_VERSION,
        "older schema cannot save modulator scale",
        crate::schema::device_modulation::contains_scale,
        ManifestGate::DecodedProject {
            refusal: "schemas before 193 cannot carry modulator scale",
        },
    ),
    SchemaFeature::legacy(
        "modulation_slot_color",
        crate::MODULATION_SLOT_COLOR_SCHEMA_VERSION,
        "older schema cannot save modulation slot colors",
        crate::schema::device_modulation::contains_colors,
    ),
    SchemaFeature::manifest(
        "multiband_switches",
        crate::MULTIBAND_SWITCHES_SCHEMA_VERSION,
        "older schema cannot save multiband band switches",
        crate::decode::validation::contains_multiband_switches,
        ManifestGate::DecodedProject {
            refusal: "schemas before 181 cannot carry multiband band switches",
        },
    ),
    SchemaFeature::legacy(
        "musical_event_source",
        crate::MUSICAL_EVENT_SOURCE_SCHEMA_VERSION,
        "older schema cannot save a retained musical event source",
        crate::schema::musical_event_source::contains,
    ),
    SchemaFeature::legacy(
        "native_instrument_touch",
        crate::NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION,
        "older schema cannot save native instrument automation touches",
        crate::schema::device_automation_touch::contains_native_instrument,
    ),
    SchemaFeature::legacy(
        "native_source_effect_touch",
        crate::NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION,
        "older schema cannot save native source effect automation touches",
        crate::schema::device_automation_touch::contains_native_source_effect,
    ),
    SchemaFeature::legacy(
        "note_counter_modulator",
        crate::NOTE_COUNTER_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save note-counter modulation",
        crate::schema::device_modulation::contains_note_counter,
    ),
    SchemaFeature::legacy(
        "note_pressure_modulator",
        crate::NOTE_PRESSURE_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save note-pressure modulation",
        crate::schema::device_modulation::contains_note_pressure,
    ),
    SchemaFeature::manifest(
        "note_snapshots_modulator",
        crate::NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save note-snapshots modulation",
        crate::schema::device_modulation::contains_note_snapshots,
        ManifestGate::DecodedProject {
            refusal: "schemas before 138 cannot carry note_snapshots_modulator",
        },
    ),
    SchemaFeature::legacy(
        "operator_modulation",
        crate::OPERATOR_MODULATION_SCHEMA_VERSION,
        "older schema cannot save operator modulation",
        crate::schema::device_modulation::contains_operator_modulation,
    ),
    SchemaFeature::post_112(
        "outer_clip_fades",
        crate::OUTER_CLIP_FADE_SCHEMA_VERSION,
        "older schema cannot save outer clip fades",
        crate::schema::outer_clip_fades::contains,
    ),
    SchemaFeature::manifest(
        "pre_fader_returns",
        crate::PRE_FADER_RETURNS_SCHEMA_VERSION,
        "older schema cannot save pre-fader return sends",
        |project| {
            project
                .return_tracks()
                .iter()
                .any(hex_project::ReturnTrack::pre_fader)
        },
        ManifestGate::Dto {
            refusal: "schemas before 150 cannot carry pre-fader return sends",
            present: |project| project.return_tracks.iter().any(|bus| bus.pre_fader),
        },
    ),
    SchemaFeature::manifest(
        "processing_bypass",
        crate::PROCESSING_BYPASS_SCHEMA_VERSION,
        "older schema cannot save track or main processing bypass",
        contains_processing_bypass,
        ManifestGate::Dto {
            refusal: "schemas before 146 cannot carry processing_bypass",
            present: |project| {
                !project.processing_bypassed_tracks.is_empty() || project.main_processing_bypassed
            },
        },
    ),
    SchemaFeature::manifest(
        "project_target_gain",
        crate::TARGET_GAIN_SCHEMA_VERSION,
        "older schema cannot save project target gain",
        contains_project_target_gain,
        ManifestGate::Dto {
            refusal: "schemas before 141 cannot carry target_gain_db",
            present: |project| project.target_gain_db.is_some(),
        },
    ),
    SchemaFeature::legacy(
        "ramp_modulator",
        crate::RAMP_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save ramp modulation",
        crate::schema::device_modulation::contains_ramp,
    ),
    SchemaFeature::manifest(
        "reference_track",
        crate::REFERENCE_TRACK_SCHEMA_VERSION,
        "older schema cannot save a project reference track",
        contains_reference_track,
        ManifestGate::Dto {
            refusal: "schemas before 160 cannot carry reference_track",
            present: |project| project.reference_track.is_some(),
        },
    ),
    SchemaFeature::legacy(
        "retained_receiver",
        crate::RETAINED_RECEIVER_SCHEMA_VERSION,
        "older schema cannot save a retained source path",
        crate::schema::retained_receiver::contains,
    ),
    SchemaFeature::post_112(
        "s_curve_fades",
        crate::S_CURVE_FADE_SCHEMA_VERSION,
        "older schema cannot save s-curve fades",
        crate::schema::s_curve_fades::contains,
    ),
    SchemaFeature::legacy(
        "sample_rate_mode",
        crate::SAMPLE_RATE_MODE_SCHEMA_VERSION,
        "older schema cannot save the project sample rate mode",
        crate::schema::sample_rate_mode::contains,
    ),
    SchemaFeature::legacy(
        "sampler_modulation",
        crate::SAMPLER_MODULATION_SCHEMA_VERSION,
        "older schema cannot save sampler modulation",
        crate::schema::device_modulation::contains_sampler_modulation,
    ),
    SchemaFeature::manifest(
        "sampler_v4",
        crate::SAMPLER_V4_SCHEMA_VERSION,
        "older schema cannot save sampler v4 state",
        crate::decode::validation::contains_sampler_v4,
        ManifestGate::DecodedProject {
            refusal: "schemas before 158 cannot carry sampler v4",
        },
    ),
    SchemaFeature::manifest(
        "sampler_v5",
        crate::SAMPLER_V5_SCHEMA_VERSION,
        "older schema cannot save sampler tempo sync",
        crate::decode::validation::contains_sampler_v5,
        ManifestGate::DecodedProject {
            refusal: "schemas before 171 cannot carry sampler v5",
        },
    ),
    SchemaFeature::manifest(
        "sampler_v6",
        crate::SAMPLER_V6_SCHEMA_VERSION,
        "older schema cannot save sampler grains",
        crate::decode::validation::contains_sampler_v6,
        ManifestGate::DecodedProject {
            refusal: "schemas before 172 cannot carry sampler v6",
        },
    ),
    SchemaFeature::manifest(
        "scene_lead_in",
        crate::SCENE_LEAD_IN_SCHEMA_VERSION,
        "older schema cannot save scene lead-in clips",
        |project| !project.scene_lead_ins().is_empty(),
        ManifestGate::Dto {
            refusal: "schemas before 184 cannot carry scene lead-in clips",
            present: |project| !project.scene_lead_ins.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "scene_metronome",
        crate::SCENE_METRONOME_SCHEMA_VERSION,
        "older schema cannot save a scene metronome",
        |project| project.scene_metronome().is_some(),
        ManifestGate::Dto {
            refusal: "schemas before 188 cannot carry a scene metronome",
            present: |project| project.scene_metronome.is_some(),
        },
    ),
    SchemaFeature::manifest(
        "scene_morph",
        crate::SCENE_MORPH_SCHEMA_VERSION,
        "older schema cannot save scene morphs",
        |project| project.scenes().iter().any(|scene| scene.morph_bars() > 0),
        ManifestGate::Dto {
            refusal: "schemas before 187 cannot carry scene morphs",
            present: |project| {
                let mut recalls = project.scene_recalls.iter();
                recalls.any(|recall| recall.morph_bars > 0)
            },
        },
    ),
    SchemaFeature::manifest(
        "scene_recall",
        crate::SCENE_RECALL_SCHEMA_VERSION,
        "older schema cannot save scene values",
        |project| !project.scene_recalls().is_empty(),
        ManifestGate::Dto {
            refusal: "schemas before 186 cannot carry scene values",
            present: |project| !project.scene_recalls.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "scene_timeline",
        crate::SCENE_TIMELINE_SCHEMA_VERSION,
        "older schema cannot save timed console scenes",
        |project| {
            project
                .scenes()
                .iter()
                .any(|scene| scene.timeline().is_some())
        },
        ManifestGate::DecodedProject {
            refusal: "schemas before 170 cannot carry timed console scenes",
        },
    ),
    SchemaFeature::post_112(
        "scoped_musical_events",
        crate::SCOPED_MUSICAL_EVENTS_SCHEMA_VERSION,
        "older schema cannot save scoped musical event sources",
        crate::schema::musical_event_source::contains_scoped,
    ),
    SchemaFeature::legacy(
        "serial_devices",
        crate::SERIAL_DEVICE_SCHEMA_VERSION,
        "older schema cannot save serial device units",
        crate::schema::serial_units::contains,
    ),
    SchemaFeature::manifest(
        "session_follow_action",
        crate::SESSION_FOLLOW_ACTION_SCHEMA_VERSION,
        "older schema cannot save session scene follow actions",
        contains_session_follow_action,
        ManifestGate::Dto {
            refusal: "schemas before 130 cannot carry session_follow_action",
            present: |project| !project.scene_follow_actions.is_empty(),
        },
    ),
    SchemaFeature::legacy(
        "sidechain",
        crate::SIDECHAIN_SCHEMA_VERSION,
        "older schema cannot save a compressor sidechain",
        has_sidechains,
    ),
    SchemaFeature::post_112(
        "silent_repeat",
        crate::SILENT_REPEAT_SCHEMA_VERSION,
        "older schema cannot save independent audio repeat periods",
        crate::schema::silent_repeat::contains,
    ),
    SchemaFeature::legacy(
        "sinc_v2",
        crate::SINC_V2_SCHEMA_VERSION,
        "older schema cannot save sinc v2 resampled assets",
        crate::schema::conversion_v2::contains_v2,
    ),
    SchemaFeature::manifest(
        "solo_lock",
        crate::SOLO_LOCK_SCHEMA_VERSION,
        "older schema cannot save locked solo tracks",
        contains_solo_lock,
        ManifestGate::Dto {
            refusal: "schemas before 145 cannot carry solo_lock",
            present: |project| !project.solo_locked_tracks.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "sound_banks",
        crate::TRACK_SOUND_SCHEMA_VERSION,
        "older schema cannot save track sounds",
        |project| !project.track_sounds().is_empty(),
        ManifestGate::Dto {
            refusal: "schemas before 155 cannot carry track sounds",
            present: |project| !project.track_sounds.is_empty(),
        },
    ),
    SchemaFeature::legacy(
        "steps_modulator",
        crate::STEPS_MODULATOR_SCHEMA_VERSION,
        "older schema cannot save steps modulation",
        crate::schema::device_modulation::contains_steps,
    ),
    SchemaFeature::legacy(
        "tempo_lfo_rate_route",
        crate::TEMPO_LFO_RATE_ROUTE_SCHEMA_VERSION,
        "older schema cannot save tempo-synced lfo rate modulation routes",
        has_tempo_lfo_rate_route,
    ),
    SchemaFeature::manifest(
        "track_focal_ranges",
        crate::TRACK_FOCAL_RANGES_SCHEMA_VERSION,
        "older schema cannot save track focal ranges",
        contains_track_focal_ranges,
        ManifestGate::Dto {
            refusal: "schemas before 135 cannot carry track_focal_ranges",
            present: |project| !project.track_focal_ranges.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "track_io_routing",
        crate::TRACK_IO_ROUTING_SCHEMA_VERSION,
        "older schema cannot save track output routing or input monitoring",
        contains_track_io_routing,
        ManifestGate::Dto {
            refusal: "schemas before 129 cannot carry track_io_routing",
            present: |project| !project.track_io.is_empty(),
        },
    ),
    SchemaFeature::manifest(
        "track_mark_types",
        crate::TRACK_MARK_TYPES_SCHEMA_VERSION,
        "older schema cannot save track mark types",
        contains_track_mark_types,
        ManifestGate::Dto {
            refusal: "schemas before 137 cannot carry track_mark_types",
            present: |project| {
                !project.mark_types.is_empty()
                    || project
                        .track_focal_ranges
                        .iter()
                        .any(|entry| entry.ranges.iter().any(|range| range.mark_type.is_some()))
            },
        },
    ),
    SchemaFeature::manifest(
        "track_mute_marks",
        crate::TRACK_MUTE_MARKS_SCHEMA_VERSION,
        "older schema cannot save active mute marks",
        |project| {
            project
                .tracks()
                .iter()
                .any(|track| track.mute_marks().next().is_some())
        },
        ManifestGate::Dto {
            refusal: "schemas before 149 cannot carry active mute marks",
            present: |project| {
                project.track_focal_ranges.iter().any(|entry| {
                    entry
                        .ranges
                        .iter()
                        .any(|range| range.mark_type == Some(hex_project::MarkTypeId::MUTE.value()))
                })
            },
        },
    ),
    SchemaFeature::manifest(
        "track_tag_colors",
        crate::TRACK_TAG_COLORS_SCHEMA_VERSION,
        "older schema cannot save track tag colors",
        |project| !project.tag_colors().is_empty(),
        ManifestGate::DecodedProject {
            refusal: "schemas before 168 cannot carry track tag colors",
        },
    ),
    SchemaFeature::legacy(
        "track_tags",
        crate::TRACK_TAGS_SCHEMA_VERSION,
        "older schema cannot save track tags",
        crate::schema::track_tags::contains,
    ),
    SchemaFeature::legacy(
        "vst3_automation",
        crate::VST3_AUTOMATION_SCHEMA_VERSION,
        "older schema cannot save vst3 automation",
        crate::schema::vst3_automation::contains,
    ),
    SchemaFeature::legacy(
        "vst3_automation_touch",
        crate::VST3_AUTOMATION_TOUCH_SCHEMA_VERSION,
        "older schema cannot save vst3 automation touches",
        crate::schema::device_automation_touch::contains_vst3,
    ),
    SchemaFeature::legacy(
        "vst3_state_size",
        crate::VST3_STATE_SIZE_SCHEMA_VERSION,
        "older schema cannot save a larger vst3 device state; save with the current format",
        crate::contains_larger_device_state,
    ),
    SchemaFeature::legacy(
        "warp_resampler",
        crate::WARP_RESAMPLER_SCHEMA_VERSION,
        "older schema cannot save explicit warp resampler laws",
        crate::schema::warp_resampler::contains_explicit,
    ),
];

const fn build_supported_capabilities() -> [&'static str; SCHEMA_FEATURES.len()] {
    let mut capabilities = [""; SCHEMA_FEATURES.len()];
    let mut index = 0;
    while index < SCHEMA_FEATURES.len() {
        capabilities[index] = SCHEMA_FEATURES[index].capability;
        index += 1;
    }
    capabilities
}

const SUPPORTED_CAPABILITIES_ARRAY: [&str; SCHEMA_FEATURES.len()] = build_supported_capabilities();

/// Sorted canonical list of all capabilities recognized by this build,
/// derived directly from [`SCHEMA_FEATURES`].
pub(crate) const SUPPORTED_CAPABILITIES: &[&str] = &SUPPORTED_CAPABILITIES_ARRAY;

/// Validate declared capabilities and raw DTO fields against `version` for all
/// manifest-gated features in [`SCHEMA_FEATURES`].
pub(super) fn validate_manifest_pre_decode(
    version: u32,
    capabilities: &[String],
    project: &ProjectDe<'_>,
) -> Result<(), StorageError> {
    for feature in SCHEMA_FEATURES {
        let Some(gate) = feature.manifest_gate else {
            continue;
        };
        if version >= feature.schema_version {
            continue;
        }
        let declared = capabilities.iter().any(|cap| cap == feature.capability);
        let dto_present = match gate {
            ManifestGate::Dto { present, .. } => present(project),
            ManifestGate::CapabilityOnly { .. } | ManifestGate::DecodedProject { .. } => false,
        };
        if declared || dto_present {
            return Err(StorageError::Invalid(gate.refusal()));
        }
    }
    Ok(())
}

/// Validate decoded project features against `version` for manifest-gated
/// features whose presence is verified on the constructed [`Project`].
pub(super) fn validate_manifest_post_decode(
    version: u32,
    project: &Project,
) -> Result<(), StorageError> {
    for feature in SCHEMA_FEATURES {
        let Some(ManifestGate::DecodedProject { refusal }) = feature.manifest_gate else {
            continue;
        };
        if version < feature.schema_version && (feature.present)(project) {
            return Err(StorageError::Invalid(refusal));
        }
    }
    Ok(())
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiband_switches_need_overwrite_consent_and_cannot_be_downgraded() {
        use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
        use hex_project::{Editor, TrackCommand, TrackDeviceSlot};
        let project = |version| {
            let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
            let state = NativeDeviceState::new(
                DeviceTypeId::from_static("hex.multiband_dynamics"),
                version,
                vec![1; 4],
            )
            .unwrap();
            editor
                .execute(
                    TrackCommand::InsertTrackWithDevice {
                        name: "bus".into(),
                        before_track: None,
                        slot: TrackDeviceSlot::Effect,
                        state,
                    }
                    .into(),
                )
                .unwrap();
            editor.project().clone()
        };
        let (old, new) = (project(1), project(2));
        let dir = crate::test_temp::TempDir::new("multiband-states");
        let path = dir.join("old.hex");
        crate::save_new(&path, &old).unwrap();
        let original = std::fs::read(&path).unwrap();
        let (loaded, token) = crate::load_with_token(&path).unwrap();
        assert_eq!(loaded, old);
        assert!(!token.requires_schema_upgrade_for(&old));
        assert!(
            token.requires_schema_upgrade_for(&new),
            "confirm before replacing v1"
        );
        let copy = dir.join("new.hex");
        crate::save_new(&copy, &new).unwrap();
        assert_eq!(crate::load(&copy).unwrap(), new);
        assert_eq!(std::fs::read(path).unwrap(), original);
        let mut wire: serde_json::Value =
            serde_json::from_slice(&std::fs::read(copy).unwrap()).unwrap();
        assert_eq!(wire["version"], 181);
        wire["version"] = 180.into();
        wire["capabilities"]
            .as_array_mut()
            .unwrap()
            .retain(|v| v != "multiband_switches");
        assert!(crate::decode(&serde_json::to_vec(&wire).unwrap()).is_err());
    }

    #[test]
    fn manifest_gates_match_post_126_schema_versions_exactly() {
        for feature in SCHEMA_FEATURES {
            if feature.schema_version > CAPABILITY_MANIFEST_SCHEMA_VERSION {
                assert!(
                    feature.manifest_gate.is_some(),
                    "post-126 feature `{}` (schema {}) must declare a ManifestGate",
                    feature.capability,
                    feature.schema_version
                );
                assert!(
                    !feature.post_112_wrapper,
                    "post-126 feature `{}` must not be marked post_112_wrapper",
                    feature.capability
                );
            } else {
                assert!(
                    feature.manifest_gate.is_none(),
                    "pre-127 feature `{}` (schema {}) must not declare a ManifestGate",
                    feature.capability,
                    feature.schema_version
                );
            }
        }
        for version in (CAPABILITY_MANIFEST_SCHEMA_VERSION + 1)..=crate::NEWEST_SCHEMA_VERSION {
            assert!(
                SCHEMA_FEATURES
                    .iter()
                    .any(|feature| feature.schema_version == version),
                "post-126 schema {version} must have an entry in SCHEMA_FEATURES"
            );
        }
    }
}
