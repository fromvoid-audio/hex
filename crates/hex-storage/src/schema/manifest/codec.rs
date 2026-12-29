//! Single-pass unified capability-manifest encode and decode.
use super::audio::{AliasesSer, SessionSer};
use super::capabilities::{capabilities_for, validate_declared_capabilities};
use super::devices::{
    AssetDe, AssetSer, AudioFeedDto, DeviceDe, DeviceOutputRouteDto, DeviceSer, FrozenTrackDto,
    LocatorSer, LoopRegionDto, MeterPointDto, MidiRouteDto, NativeSourceDe, NativeSourceSer,
    ProvenanceDe, ProvenanceSer, ReturnFeedDto, ReturnTrackDe, ReturnTrackSer, SectionDe,
    SectionSer, SidechainDto, TempoPointDto, TrackIoDto, TrackMixerAutomationDto, TrackSer,
};
use super::dto::{
    AutoFirstSectionDto, AutomationModeEntryDto, AutomationWriteStyleDto, ClipFollowActionDto,
    DeviceChainOutSectionDto, DocumentDe, DocumentSer, FocalRangeDto, GroupTrackLimitDto,
    MarkTypeDto, ProjectSer, ReferenceTrackDto, SceneFollowActionDto, SceneLeadInDto,
    SceneRecallDto, TrackFocalRangesDto, TrackMidiProcessorSer,
};
use super::features::{validate_manifest_post_decode, validate_manifest_pre_decode};
use super::scene_metronome::{MetronomeSettingsDto, SceneMetronomeDto};
use super::{SliceSeq, invalid};
use crate::{
    CAPABILITY_MANIFEST_SCHEMA_VERSION, MAX_PROJECT_DOCUMENT_BYTES, Project, StorageError,
    TRACK_MARK_TYPES_SCHEMA_VERSION,
};
use hex_project::{MeterPoint, Snapshot, TempoPoint};
use std::collections::{BTreeMap, BTreeSet};

/// Encode `project` directly as a single-pass unified capability-manifest document
/// (`CAPABILITY_MANIFEST_SCHEMA_VERSION..=NEWEST_SCHEMA_VERSION`).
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
        target_gain_db: project.target_gain_db(),
        automation_write_style: AutomationWriteStyleDto::saved(project.automation_write_style()),
        groove_links: project
            .groove_links()
            .map(|(id, index)| (id.value(), index))
            .collect(),
        groove_pool: project
            .grooves()
            .iter()
            .map(super::groove::GrooveDto::from)
            .collect(),
        metronome_settings: MetronomeSettingsDto::from_model(project.metronome_settings()),
        scene_metronome: project
            .scene_metronome()
            .map(SceneMetronomeDto::from_model)
            .transpose()?,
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
        session: SessionSer::from_model(project)?,
        aliases: AliasesSer::from_snapshot(&aliases_snapshot)?,
        return_feeds: SliceSeq(project.return_feeds(), ReturnFeedDto::from),
        audio_feeds: SliceSeq(project.audio_feeds(), AudioFeedDto::from),
        midi_routes: SliceSeq(project.midi_routes(), MidiRouteDto::from),
        sidechains: SliceSeq(project.sidechains(), SidechainDto::from),
        arrangement_sections: SliceSeq(project.arrangement_sections(), SectionSer::from),
        track_sounds: project
            .track_sounds()
            .iter()
            .map(super::dto::SoundDto::from_model)
            .collect::<Result<_, _>>()?,
        review_markers: project.review_markers(),
        arrangement_locators: SliceSeq(project.arrangement_locators(), LocatorSer::from),
        group_device_automation: {
            let mut entries = Vec::new();
            for track in project.tracks() {
                for entry in track.group_device_automation() {
                    entries.push(super::devices::GroupDeviceAutomationDto::from_model(
                        track.id(),
                        entry,
                    )?);
                }
            }
            entries.sort_by_key(|entry| (entry.track, entry.device));
            entries
        },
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
        clip_follow_actions: project
            .clip_follow_actions()
            .into_iter()
            .map(ClipFollowActionDto::new)
            .collect(),
        scene_recalls: project
            .scene_recalls()
            .into_iter()
            .map(SceneRecallDto::from_model)
            .collect::<Result<_, _>>()?,
        console_pads: project
            .snapshot_console_pads()
            .into_iter()
            .map(Into::into)
            .collect(),
        scene_lead_ins: project
            .scene_lead_ins()
            .into_iter()
            .map(|entry| SceneLeadInDto {
                scene: entry.scene,
                clip: entry.clip,
            })
            .collect(),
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
                for device in track.midi_processors() {
                    entries.push(TrackMidiProcessorSer {
                        track: track.id().value(),
                        device: DeviceSer::from_model(device)?,
                    });
                }
            }
            entries.sort_by_key(|entry| entry.track);
            entries
        },
        device_chain_out_sections: {
            let mut entries = Vec::new();
            if project.main_out_device_count() > 0 {
                entries.push(hex_project::DeviceChainOutSectionSnapshot {
                    owner: hex_project::DeviceChainOwnerSnapshot::Main,
                    count: project.main_out_device_count(),
                });
            }
            for ret in project.return_tracks() {
                if ret.out_device_count() > 0 {
                    entries.push(hex_project::DeviceChainOutSectionSnapshot {
                        owner: hex_project::DeviceChainOwnerSnapshot::Return(ret.id().value()),
                        count: ret.out_device_count(),
                    });
                }
            }
            for track in project.tracks() {
                if track.out_device_count() > 0 {
                    entries.push(hex_project::DeviceChainOutSectionSnapshot {
                        owner: hex_project::DeviceChainOwnerSnapshot::Track(track.id().value()),
                        count: track.out_device_count(),
                    });
                }
            }
            entries.sort_by_key(|entry| entry.owner);
            entries
                .into_iter()
                .map(DeviceChainOutSectionDto::from)
                .collect()
        },
        group_track_limits: {
            let mut entries: Vec<_> = project
                .tracks()
                .iter()
                .filter_map(|track| {
                    track.group_track_limit().map(|limit| GroupTrackLimitDto {
                        track: track.id().value(),
                        limit,
                    })
                })
                .collect();
            entries.sort_by_key(|entry| entry.track);
            entries
        },
        solo_locked_tracks: {
            let mut ids: Vec<_> = project
                .tracks()
                .iter()
                .filter(|track| track.solo_locked())
                .map(|track| track.id().value())
                .collect();
            ids.sort_unstable();
            ids
        },
        processing_bypassed_tracks: {
            let mut ids: Vec<_> = project
                .tracks()
                .iter()
                .filter(|track| track.processing_bypassed())
                .map(|track| track.id().value())
                .collect();
            ids.sort_unstable();
            ids
        },
        main_processing_bypassed: project.main_processing_bypassed(),
        main_mono: project.main_mono(),
        automation_modes: project
            .automation_mode_snapshot_entries()
            .into_iter()
            .map(AutomationModeEntryDto::from)
            .collect(),
        reference_track: project.reference_track().map(ReferenceTrackDto::from),
        device_output_routes: project
            .device_output_routes()
            .iter()
            .map(DeviceOutputRouteDto::from)
            .collect(),
        auto_first_section: AutoFirstSectionDto::from_model(project.auto_first_section()),
        tag_colors: project
            .tag_colors()
            .iter()
            .map(|(tag, color)| (tag.as_str(), color.key()))
            .collect(),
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
    let version = crate::schema_version_for(project).max(CAPABILITY_MANIFEST_SCHEMA_VERSION);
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
    if document.format != "hex-project" || !crate::is_capability_manifest_schema(document.version) {
        return Err(StorageError::Invalid(
            "invalid capability manifest project header",
        ));
    }
    validate_declared_capabilities(&document.capabilities)?;
    validate_manifest_pre_decode(document.version, &document.capabilities, &document.project)?;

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

    let scene_metronome = body
        .scene_metronome
        .map(SceneMetronomeDto::into_model)
        .transpose()?;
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
        track_sounds: body
            .track_sounds
            .into_iter()
            .map(super::dto::SoundDto::into_model)
            .collect::<Result<_, _>>()?,
        review_markers: body.review_markers,
        arrangement_locators: body
            .arrangement_locators
            .into_iter()
            .map(Into::into)
            .collect(),
        tuning: body.tuning.into_model()?,
        return_feeds: body.return_feeds.into_iter().map(Into::into).collect(),
        automatic_track_names: automatic_track_names.into_iter().collect(),
        retained_source_paths: retained_source_paths.into_iter().collect(),
        group_device_automation: body
            .group_device_automation
            .into_iter()
            .map(super::devices::GroupDeviceAutomationDto::into_snapshot)
            .collect::<Result<Vec<_>, _>>()?,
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
        clip_follow_actions: body
            .clip_follow_actions
            .into_iter()
            .map(ClipFollowActionDto::into_snapshot)
            .collect::<Result<_, _>>()?,
        scene_recalls: body
            .scene_recalls
            .into_iter()
            .map(SceneRecallDto::into_model)
            .collect::<Result<_, _>>()?,
        console_pads: body.console_pads.into_iter().map(Into::into).collect(),
        scene_lead_ins: body
            .scene_lead_ins
            .into_iter()
            .map(|entry| hex_project::SceneLeadInSnapshot {
                scene: entry.scene,
                clip: entry.clip,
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
        device_chain_out_sections: body
            .device_chain_out_sections
            .into_iter()
            .map(Into::into)
            .collect(),
        group_track_limits: body
            .group_track_limits
            .into_iter()
            .map(Into::into)
            .collect(),
        solo_locked_tracks: body.solo_locked_tracks,
        processing_bypassed_tracks: body.processing_bypassed_tracks,
        main_processing_bypassed: body.main_processing_bypassed,
        main_mono: body.main_mono,
        automation_modes: body.automation_modes.into_iter().map(Into::into).collect(),
        reference_track: body.reference_track.map(Into::into),
        tag_colors: {
            let mut colors = BTreeMap::new();
            for (name, key) in body.tag_colors {
                let tag = super::saved_tag(&name)?;
                if colors
                    .last_key_value()
                    .is_some_and(|(last, _)| last >= &tag)
                {
                    return Err(StorageError::Invalid(
                        "tag colors must be sorted and unique",
                    ));
                }
                colors.insert(
                    tag,
                    hex_project::ElementColor::from_key(&key).map_err(invalid)?,
                );
            }
            colors
        },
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
        groove_pool: super::groove::restore(body.groove_pool)?
            .with_links(body.groove_links)
            .map_err(invalid)?,
        metronome_settings: MetronomeSettingsDto::restore(
            body.metronome_settings,
            scene_metronome.as_ref(),
        )?,
        scene_metronome,
        loop_region: body
            .loop_region
            .map(hex_project::LoopRegion::try_from)
            .transpose()?,
        master_gain: body.master_gain,
        target_gain_db: body.target_gain_db,
        automation_write_style: body
            .automation_write_style
            .map(Into::into)
            .unwrap_or_default(),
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
    validate_manifest_post_decode(document.version, &project)?;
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
