//! Single-pass unified capability-manifest encode and decode.
use super::audio::{AliasesSer, SessionSer};
use super::capabilities::{
    capabilities_for, contains_auto_first_section, contains_automation_curves_and_freeze,
    contains_clap_device_state, contains_device_output_routes, contains_fade_endpoint_floors,
    contains_linked_scene_placements, contains_midi_expression, contains_midi_processor,
    contains_session_follow_action, contains_track_focal_ranges, contains_track_io_routing,
    contains_track_mark_types, validate_declared_capabilities,
};
use super::devices::{
    AssetDe, AssetSer, AudioFeedDto, DeviceDe, DeviceOutputRouteDto, DeviceSer, FrozenTrackDto,
    LocatorSer, LoopRegionDto, MeterPointDto, MidiRouteDto, NativeSourceDe, NativeSourceSer,
    ProvenanceDe, ProvenanceSer, ReturnFeedDto, ReturnTrackDe, ReturnTrackSer, SectionDe,
    SectionSer, SidechainDto, TempoPointDto, TrackIoDto, TrackMixerAutomationDto, TrackSer,
};
use super::dto::{
    AutoFirstSectionDto, DocumentDe, DocumentSer, FocalRangeDto, MarkTypeDto, ProjectSer,
    SceneFollowActionDto, TrackFocalRangesDto, TrackMidiProcessorSer,
};
use super::{SliceSeq, invalid};
use crate::{
    AUTO_FIRST_SECTION_SCHEMA_VERSION, AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION,
    CAPABILITY_MANIFEST_SCHEMA_VERSION, CLAP_DEVICE_STATE_SCHEMA_VERSION,
    DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION, FADE_ENDPOINT_FLOORS_SCHEMA_VERSION,
    LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION, MAX_PROJECT_DOCUMENT_BYTES,
    MIDI_EXPRESSION_SCHEMA_VERSION, MIDI_PROCESSOR_SCHEMA_VERSION,
    NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION, Project, SESSION_FOLLOW_ACTION_SCHEMA_VERSION,
    StorageError, TRACK_FOCAL_RANGES_SCHEMA_VERSION, TRACK_IO_ROUTING_SCHEMA_VERSION,
    TRACK_MARK_TYPES_SCHEMA_VERSION,
};
use hex_project::{MeterPoint, Snapshot, TempoPoint};
use std::collections::{BTreeMap, BTreeSet};

/// Encode `project` directly as a single-pass unified schema 126 document.
pub(crate) fn encode(project: &Project) -> Result<Vec<u8>, StorageError> {
    let aliases_snapshot = project.clip_aliases_snapshot();
    let capabilities = capabilities_for(project);
    let payload_bytes: usize = crate::schema::device_assets::authored_states(project)
        .map(|s| s.payload().len())
        .sum();
    let note_count: usize = project
        .tracks()
        .iter()
        .flat_map(|t| t.midi_clips())
        .map(|c| c.source().notes().len())
        .sum();
    let estimated_capacity = 8_192usize
        .saturating_add(payload_bytes.div_ceil(3).saturating_mul(4))
        .saturating_add(project.tracks().len().saturating_mul(1_024))
        .saturating_add(note_count.saturating_mul(96));
    let body = ProjectSer {
        sample_rate: project.sample_rate(),
        sample_rate_mode: project.sample_rate_mode().into(),
        next_id: project.next_identity(),
        master_gain: project.master_gain(),
        loop_region: project.loop_region().map(LoopRegionDto::from),
        tempo_points: SliceSeq(project.tempo_map().points(), TempoPointDto::from),
        meter_points: SliceSeq(project.meter_map().points(), MeterPointDto::from),
        tuning: project.tuning().into(),
        import_provenance: project.import_provenance().map(ProvenanceSer::from),
        assets: project
            .assets()
            .map(AssetSer::from_model)
            .collect::<Result<Vec<_>, _>>()?,
        native_sources: project
            .native_sources()
            .iter()
            .map(NativeSourceSer::from_model)
            .collect::<Result<Vec<_>, _>>()?,
        tracks: project
            .tracks()
            .iter()
            .map(|t| TrackSer::from_model(project, t))
            .collect::<Result<Vec<_>, _>>()?,
        return_tracks: project
            .return_tracks()
            .iter()
            .map(ReturnTrackSer::from_model)
            .collect::<Result<Vec<_>, _>>()?,
        main_devices: project
            .main_devices()
            .iter()
            .map(DeviceSer::from_model)
            .collect::<Result<Vec<_>, _>>()?,
        session: SessionSer::from_model(project),
        aliases: AliasesSer::from_snapshot(&aliases_snapshot)?,
        return_feeds: SliceSeq(project.return_feeds(), ReturnFeedDto::from),
        audio_feeds: SliceSeq(project.audio_feeds(), AudioFeedDto::from),
        midi_routes: SliceSeq(project.midi_routes(), MidiRouteDto::from),
        sidechains: SliceSeq(project.sidechains(), SidechainDto::from),
        arrangement_sections: SliceSeq(project.arrangement_sections(), SectionSer::from),
        arrangement_locators: SliceSeq(project.arrangement_locators(), LocatorSer::from),
        mixer_automation: {
            let mut entries: Vec<_> = project
                .tracks()
                .iter()
                .filter(|track| track.has_mixer_automation())
                .map(TrackMixerAutomationDto::from_model)
                .collect();
            entries.sort_by_key(|entry| entry.track);
            entries
        },
        frozen_tracks: {
            let mut entries: Vec<_> = project
                .tracks()
                .iter()
                .filter_map(FrozenTrackDto::from_model)
                .collect();
            entries.sort_by_key(|entry| entry.track);
            entries
        },
        track_io: {
            let mut entries: Vec<_> = project
                .tracks()
                .iter()
                .filter_map(TrackIoDto::from_model)
                .collect();
            entries.sort_by_key(|entry| entry.track);
            entries
        },
        scene_follow_actions: {
            let mut entries: Vec<_> = project
                .scenes()
                .iter()
                .filter_map(|scene| match scene.follow_action() {
                    hex_project::SceneFollowAction::None => None,
                    hex_project::SceneFollowAction::NextScene { after_bars } => {
                        Some(SceneFollowActionDto {
                            scene: scene.id().value(),
                            after_bars,
                        })
                    }
                })
                .collect();
            entries.sort_by_key(|entry| entry.scene);
            entries
        },
        track_midi_processors: {
            let mut entries = Vec::new();
            for track in project.tracks() {
                if let Some(device) = track.midi_processor() {
                    entries.push(TrackMidiProcessorSer {
                        track: track.id().value(),
                        device: DeviceSer::from_model(device)?,
                    });
                }
            }
            entries.sort_by_key(|entry| entry.track);
            entries
        },
        device_output_routes: project
            .device_output_routes()
            .iter()
            .map(DeviceOutputRouteDto::from)
            .collect(),
        auto_first_section: AutoFirstSectionDto::from_model(project.auto_first_section()),
        mark_types: project
            .mark_types()
            .iter()
            .map(|mt| MarkTypeDto {
                id: mt.id().value(),
                name: mt.name().to_owned(),
                color: mt.color().key().to_owned(),
            })
            .collect(),
        track_focal_ranges: {
            let mut entries = Vec::new();
            for track in project.tracks() {
                if !track.focal_ranges().is_empty() {
                    entries.push(TrackFocalRangesDto {
                        track: track.id().value(),
                        ranges: track
                            .focal_ranges()
                            .iter()
                            .map(|range| FocalRangeDto {
                                start_raw: range.start().raw(),
                                end_raw: range.end().raw(),
                                mark_type: Some(range.mark_type().value()),
                            })
                            .collect(),
                    });
                }
            }
            entries.sort_by_key(|entry| entry.track);
            entries
        },
    };
    let version = if contains_clap_device_state(project) {
        CLAP_DEVICE_STATE_SCHEMA_VERSION
    } else if crate::schema::device_modulation::contains_note_snapshots(project) {
        NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION
    } else if contains_track_mark_types(project) {
        TRACK_MARK_TYPES_SCHEMA_VERSION
    } else if contains_fade_endpoint_floors(project) {
        FADE_ENDPOINT_FLOORS_SCHEMA_VERSION
    } else if contains_track_focal_ranges(project) {
        TRACK_FOCAL_RANGES_SCHEMA_VERSION
    } else if contains_auto_first_section(project) {
        AUTO_FIRST_SECTION_SCHEMA_VERSION
    } else if contains_device_output_routes(project) {
        DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION
    } else if contains_midi_processor(project) {
        MIDI_PROCESSOR_SCHEMA_VERSION
    } else if contains_linked_scene_placements(project) {
        LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION
    } else if contains_session_follow_action(project) {
        SESSION_FOLLOW_ACTION_SCHEMA_VERSION
    } else if contains_track_io_routing(project) {
        TRACK_IO_ROUTING_SCHEMA_VERSION
    } else if contains_automation_curves_and_freeze(project) {
        AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION
    } else if contains_midi_expression(project) {
        MIDI_EXPRESSION_SCHEMA_VERSION
    } else {
        CAPABILITY_MANIFEST_SCHEMA_VERSION
    };
    crate::encode_document_with_capacity(
        &DocumentSer {
            format: "hex-project",
            version,
            capabilities,
            project: body,
        },
        estimated_capacity,
    )
}

/// Decode a unified capability-manifest document in a single parse + validation
/// pass, returning the decoded project together with its schema version and
/// declared capability list so callers never re-parse the JSON for `FileToken`.
pub(crate) fn decode_with_metadata(bytes: &[u8]) -> Result<crate::DecodedDocument, StorageError> {
    if bytes.len() > MAX_PROJECT_DOCUMENT_BYTES {
        return Err(StorageError::Invalid(
            "project exceeds the document size limit",
        ));
    }
    crate::record_json_parse();
    let document: DocumentDe<'_> = serde_json::from_slice(bytes)?;
    if document.format != "hex-project"
        || !matches!(
            document.version,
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
        )
    {
        return Err(StorageError::Invalid(
            "invalid capability manifest project header",
        ));
    }
    validate_declared_capabilities(&document.capabilities)?;
    if document.version == CAPABILITY_MANIFEST_SCHEMA_VERSION
        && document
            .capabilities
            .iter()
            .any(|cap| cap == "midi_expression")
    {
        return Err(StorageError::Invalid(
            "schema 126 cannot declare midi_expression capability",
        ));
    }
    if document.version < AUTOMATION_CURVES_AND_FREEZE_SCHEMA_VERSION
        && document
            .capabilities
            .iter()
            .any(|cap| cap == "automation_curves_and_freeze")
    {
        return Err(StorageError::Invalid(
            "schemas before 128 cannot declare automation_curves_and_freeze capability",
        ));
    }
    if document.version < TRACK_IO_ROUTING_SCHEMA_VERSION
        && (document
            .capabilities
            .iter()
            .any(|cap| cap == "track_io_routing")
            || !document.project.track_io.is_empty())
    {
        return Err(StorageError::Invalid(
            "schemas before 129 cannot carry track_io_routing",
        ));
    }
    if document.version < SESSION_FOLLOW_ACTION_SCHEMA_VERSION
        && (document
            .capabilities
            .iter()
            .any(|cap| cap == "session_follow_action")
            || !document.project.scene_follow_actions.is_empty())
    {
        return Err(StorageError::Invalid(
            "schemas before 130 cannot carry session_follow_action",
        ));
    }
    if document.version < LINKED_SCENE_PLACEMENTS_SCHEMA_VERSION
        && (document
            .capabilities
            .iter()
            .any(|cap| cap == "linked_scene_placements")
            || document
                .project
                .arrangement_sections
                .iter()
                .any(|section| section.linked_scene_id.is_some()))
    {
        return Err(StorageError::Invalid(
            "schemas before 131 cannot carry linked_scene_placements",
        ));
    }
    if document.version < MIDI_PROCESSOR_SCHEMA_VERSION
        && (document
            .capabilities
            .iter()
            .any(|cap| cap == "midi_processor")
            || !document.project.track_midi_processors.is_empty())
    {
        return Err(StorageError::Invalid(
            "schemas before 132 cannot carry midi_processor",
        ));
    }
    if document.version < DEVICE_OUTPUT_ROUTES_SCHEMA_VERSION
        && (document
            .capabilities
            .iter()
            .any(|cap| cap == "device_output_routes")
            || !document.project.device_output_routes.is_empty())
    {
        return Err(StorageError::Invalid(
            "schemas before 133 cannot carry device_output_routes",
        ));
    }
    if document.version < AUTO_FIRST_SECTION_SCHEMA_VERSION
        && (document
            .capabilities
            .iter()
            .any(|cap| cap == "auto_first_section")
            || document.project.auto_first_section.is_some())
    {
        return Err(StorageError::Invalid(
            "schemas before 134 cannot carry auto_first_section",
        ));
    }
    if document.version < TRACK_FOCAL_RANGES_SCHEMA_VERSION
        && (document
            .capabilities
            .iter()
            .any(|cap| cap == "track_focal_ranges")
            || !document.project.track_focal_ranges.is_empty())
    {
        return Err(StorageError::Invalid(
            "schemas before 135 cannot carry track_focal_ranges",
        ));
    }
    if document.version < FADE_ENDPOINT_FLOORS_SCHEMA_VERSION
        && document
            .capabilities
            .iter()
            .any(|cap| cap == "fade_endpoint_floors")
    {
        return Err(StorageError::Invalid(
            "schemas before 136 cannot carry fade_endpoint_floors",
        ));
    }
    if document.version < TRACK_MARK_TYPES_SCHEMA_VERSION
        && (document
            .capabilities
            .iter()
            .any(|cap| cap == "track_mark_types")
            || !document.project.mark_types.is_empty()
            || document
                .project
                .track_focal_ranges
                .iter()
                .any(|entry| entry.ranges.iter().any(|range| range.mark_type.is_some())))
    {
        return Err(StorageError::Invalid(
            "schemas before 137 cannot carry track_mark_types",
        ));
    }

    if document.version < NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION
        && document
            .capabilities
            .iter()
            .any(|cap| cap == "note_snapshots_modulator")
    {
        return Err(StorageError::Invalid(
            "schemas before 138 cannot carry note_snapshots_modulator",
        ));
    }
    if document.version < CLAP_DEVICE_STATE_SCHEMA_VERSION
        && document
            .capabilities
            .iter()
            .any(|cap| cap == "clap_device_state")
    {
        return Err(StorageError::Invalid(
            "schemas before 139 cannot carry clap_device_state",
        ));
    }

    let body = document.project;
    let native_sources = body
        .native_sources
        .into_iter()
        .map(NativeSourceDe::into_snapshot)
        .collect::<Result<Vec<_>, _>>()?;

    let mut source_instruments = BTreeMap::new();
    for source in &native_sources {
        let Some(instrument) = source.devices.get(source.instrument_index) else {
            return Err(StorageError::Invalid(
                "native source instrument index out of range",
            ));
        };
        if source_instruments
            .insert(instrument.id, instrument.clone())
            .is_some()
        {
            return Err(StorageError::Invalid(
                "duplicate native source instrument identity",
            ));
        }
    }

    let mut tracks = Vec::with_capacity(body.tracks.len());
    let mut automatic_track_names = BTreeSet::new();
    let mut retained_source_paths = BTreeSet::new();
    for track_de in body.tracks {
        let (track, automatic, retained) = track_de.into_snapshot(&source_instruments)?;
        if automatic {
            automatic_track_names.insert(track.id);
        }
        if retained {
            retained_source_paths.insert(track.id);
        }
        tracks.push(track);
    }

    let (mark_types, track_focal_ranges, next_id, migrated_legacy_focal_ranges) = if document
        .version
        < TRACK_MARK_TYPES_SCHEMA_VERSION
        && !body.track_focal_ranges.is_empty()
    {
        // Explicit migration from schema 135..=136 untyped track_focal_ranges:
        // synthesize one `"focus"` mark type after the legacy ID cursor.
        let legacy_mark_type_id = body.next_id;
        let next_id = body.next_id.checked_add(1).ok_or(StorageError::Invalid(
            "next project id overflow during focal range migration",
        ))?;
        let mark_types = vec![hex_project::MarkTypeSnapshot {
            id: legacy_mark_type_id,
            name: "focus".to_owned(),
            color: hex_project::ElementColor::Amber,
        }];
        let ranges = body
            .track_focal_ranges
            .into_iter()
            .map(|entry| hex_project::TrackFocalRangesSnapshot {
                track: entry.track,
                ranges: entry
                    .ranges
                    .into_iter()
                    .map(|range| hex_project::FocalRangeSnapshot {
                        start: hex_project::BeatTime::from_raw(range.start_raw),
                        end: hex_project::BeatTime::from_raw(range.end_raw),
                        mark_type: legacy_mark_type_id,
                    })
                    .collect(),
            })
            .collect();
        (mark_types, ranges, next_id, true)
    } else {
        let mark_types = body
            .mark_types
            .into_iter()
            .map(|mt| {
                Ok::<_, StorageError>(hex_project::MarkTypeSnapshot {
                    id: mt.id,
                    name: mt.name,
                    color: hex_project::ElementColor::from_key(&mt.color).map_err(invalid)?,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ranges = body
            .track_focal_ranges
            .into_iter()
            .map(|entry| {
                let ranges = entry
                    .ranges
                    .into_iter()
                    .map(|range| {
                        let Some(mark_type) = range.mark_type else {
                            return Err(StorageError::Invalid(
                                "schema 137 track focal ranges require mark_type",
                            ));
                        };
                        Ok(hex_project::FocalRangeSnapshot {
                            start: hex_project::BeatTime::from_raw(range.start_raw),
                            end: hex_project::BeatTime::from_raw(range.end_raw),
                            mark_type,
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, StorageError>(hex_project::TrackFocalRangesSnapshot {
                    track: entry.track,
                    ranges,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        (mark_types, ranges, body.next_id, false)
    };

    let snapshot = Snapshot {
        aliases: body.aliases.into_snapshot()?,
        native_sources,
        arrangement_sections: body
            .arrangement_sections
            .into_iter()
            .map(SectionDe::into_snapshot)
            .collect::<Result<Vec<_>, _>>()?,
        auto_first_section: body
            .auto_first_section
            .map(AutoFirstSectionDto::into_snapshot)
            .unwrap_or_default(),
        arrangement_locators: body
            .arrangement_locators
            .into_iter()
            .map(Into::into)
            .collect(),
        tuning: body.tuning.into_model()?,
        return_feeds: body.return_feeds.into_iter().map(Into::into).collect(),
        automatic_track_names: automatic_track_names.into_iter().collect(),
        retained_source_paths: retained_source_paths.into_iter().collect(),
        mixer_automation: body
            .mixer_automation
            .into_iter()
            .map(TrackMixerAutomationDto::into_snapshot)
            .collect::<Result<Vec<_>, _>>()?,
        frozen_tracks: body.frozen_tracks.into_iter().map(Into::into).collect(),
        track_io: body.track_io.into_iter().map(Into::into).collect(),
        scene_follow_actions: body
            .scene_follow_actions
            .into_iter()
            .map(|entry| hex_project::SceneFollowActionSnapshot {
                scene: entry.scene,
                after_bars: entry.after_bars,
            })
            .collect(),
        track_midi_processors: body
            .track_midi_processors
            .into_iter()
            .map(|entry| {
                Ok::<_, StorageError>(hex_project::TrackMidiProcessorSnapshot {
                    track: entry.track,
                    device: entry.device.into_snapshot()?,
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        mark_types,
        track_focal_ranges,
        audio_feeds: body.audio_feeds.into_iter().map(Into::into).collect(),
        midi_routes: body.midi_routes.into_iter().map(Into::into).collect(),
        sidechains: body.sidechains.into_iter().map(Into::into).collect(),
        device_output_routes: body
            .device_output_routes
            .into_iter()
            .map(Into::into)
            .collect(),
        import_provenance: body
            .import_provenance
            .map(ProvenanceDe::into_model)
            .transpose()?,
        sample_rate: body.sample_rate,
        sample_rate_mode: body.sample_rate_mode.into(),
        next_id,
        assets: body
            .assets
            .into_iter()
            .map(AssetDe::into_snapshot)
            .collect::<Result<Vec<_>, _>>()?,
        tracks,
        return_tracks: body
            .return_tracks
            .into_iter()
            .map(ReturnTrackDe::into_snapshot)
            .collect::<Result<Vec<_>, _>>()?,
        session: body.session.into_snapshot()?,
        loop_region: body
            .loop_region
            .map(hex_project::LoopRegion::try_from)
            .transpose()?,
        master_gain: body.master_gain,
        main_devices: body
            .main_devices
            .into_iter()
            .map(DeviceDe::into_snapshot)
            .collect::<Result<Vec<_>, _>>()?,
        tempo_points: body
            .tempo_points
            .into_iter()
            .map(TempoPoint::try_from)
            .collect::<Result<Vec<_>, _>>()?,
        meter_points: body
            .meter_points
            .into_iter()
            .map(MeterPoint::try_from)
            .collect::<Result<Vec<_>, _>>()?,
    };

    let project = Project::from_snapshot(snapshot).map_err(invalid)?;
    if document.version < FADE_ENDPOINT_FLOORS_SCHEMA_VERSION
        && contains_fade_endpoint_floors(&project)
    {
        return Err(StorageError::Invalid(
            "schemas before 136 cannot carry fade_endpoint_floors",
        ));
    }
    if document.version < NOTE_SNAPSHOTS_MODULATOR_SCHEMA_VERSION
        && crate::schema::device_modulation::contains_note_snapshots(&project)
    {
        return Err(StorageError::Invalid(
            "schemas before 138 cannot carry note_snapshots_modulator",
        ));
    }
    if document.version < CLAP_DEVICE_STATE_SCHEMA_VERSION && contains_clap_device_state(&project) {
        return Err(StorageError::Invalid(
            "schemas before 139 cannot carry clap_device_state",
        ));
    }
    let mut actual = capabilities_for(&project);
    if migrated_legacy_focal_ranges {
        actual.retain(|cap| *cap != "track_mark_types");
    }
    if document.capabilities.len() != actual.len()
        || document
            .capabilities
            .iter()
            .zip(actual.iter())
            .any(|(declared, expected)| declared.as_str() != *expected)
    {
        return Err(StorageError::Invalid(
            "project capability manifest disagrees with decoded project features; original file unchanged",
        ));
    }
    Ok(crate::DecodedDocument {
        project,
        version: document.version,
        capabilities: Some(document.capabilities),
    })
}
