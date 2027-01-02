//! Saved-project schemas V9 through V13 (MIDI clips, Session grid, and tracks).
mod decoders;
pub(super) use decoders::{
    midi_v10_from_snapshot, midi_v10_into_snapshot, session_snapshot_to_v12,
    session_v12_into_snapshot,
};

use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentV9 {
    pub(super) format: String,
    pub(super) version: u32,
    pub(super) sample_rate: u32,
    pub(super) next_id: u64,
    pub(super) assets: Vec<AssetV2>,
    pub(super) tracks: Vec<TrackV9>,
    #[serde(deserialize_with = "deserialize_required_loop_region")]
    pub(super) loop_region: Option<LoopRegionDto>,
    pub(super) master_gain: f32,
    pub(super) tempo_points: Vec<TempoPointDto>,
    pub(super) meter_points: Vec<MeterPointDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentV10 {
    pub(super) format: String,
    pub(super) version: u32,
    pub(super) sample_rate: u32,
    pub(super) next_id: u64,
    pub(super) assets: Vec<AssetV2>,
    pub(super) tracks: Vec<TrackV10>,
    #[serde(deserialize_with = "deserialize_required_loop_region")]
    pub(super) loop_region: Option<LoopRegionDto>,
    pub(super) master_gain: f32,
    pub(super) tempo_points: Vec<TempoPointDto>,
    pub(super) meter_points: Vec<MeterPointDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentV11 {
    pub(super) format: String,
    pub(super) version: u32,
    pub(super) sample_rate: u32,
    pub(super) next_id: u64,
    pub(super) assets: Vec<AssetV2>,
    pub(super) tracks: Vec<TrackV10>,
    #[serde(deserialize_with = "deserialize_required_loop_region")]
    pub(super) loop_region: Option<LoopRegionDto>,
    pub(super) master_gain: f32,
    pub(super) tempo_points: Vec<TempoPointDto>,
    pub(super) meter_points: Vec<MeterPointDto>,
    pub(super) session: SessionDtoV11,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentV12 {
    pub(super) format: String,
    pub(super) version: u32,
    pub(super) sample_rate: u32,
    pub(super) next_id: u64,
    pub(super) assets: Vec<AssetV2>,
    pub(super) tracks: Vec<TrackV10>,
    #[serde(deserialize_with = "deserialize_required_loop_region")]
    pub(super) loop_region: Option<LoopRegionDto>,
    pub(super) master_gain: f32,
    pub(super) tempo_points: Vec<TempoPointDto>,
    pub(super) meter_points: Vec<MeterPointDto>,
    pub(super) session: SessionDtoV12,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentV13 {
    pub(super) format: String,
    pub(super) version: u32,
    pub(super) sample_rate: u32,
    pub(super) next_id: u64,
    pub(super) assets: Vec<AssetV2>,
    pub(super) tracks: Vec<TrackV13>,
    #[serde(deserialize_with = "deserialize_required_loop_region")]
    pub(super) loop_region: Option<LoopRegionDto>,
    pub(super) master_gain: f32,
    pub(super) tempo_points: Vec<TempoPointDto>,
    pub(super) meter_points: Vec<MeterPointDto>,
    pub(super) session: SessionDtoV12,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrackV13 {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) gain: f32,
    pub(super) balance: f32,
    pub(super) muted: bool,
    pub(super) soloed: bool,
    pub(super) audio_clips: Vec<ClipV7>,
    pub(super) midi_clips: Vec<MidiClipDtoV10>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionDtoV12 {
    pub(super) scenes: Vec<SceneDtoV11>,
    pub(super) cells: Vec<SessionCellDtoV12>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionCellDtoV12 {
    pub(super) track: u64,
    pub(super) scene: u64,
    pub(super) content: SessionContentDtoV12,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum SessionContentDtoV12 {
    Midi { clip: SessionMidiClipDtoV11 },
    Audio { clip: SessionAudioClipDtoV12 },
    Stop,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionAudioClipDtoV12 {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) asset: u64,
    pub(super) source_start: u64,
    pub(super) source_end: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionDtoV11 {
    pub(super) scenes: Vec<SceneDtoV11>,
    pub(super) cells: Vec<SessionCellDtoV11>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SceneDtoV11 {
    pub(super) id: u64,
    pub(super) name: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionCellDtoV11 {
    pub(super) track: u64,
    pub(super) scene: u64,
    pub(super) content: SessionContentDtoV11,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum SessionContentDtoV11 {
    Midi { clip: SessionMidiClipDtoV11 },
    Stop,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionMidiClipDtoV11 {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) source: MidiSourceDtoV11,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MidiSourceDtoV11 {
    pub(super) source_length_raw: u64,
    pub(super) source_start_raw: u64,
    pub(super) loop_start_raw: u64,
    pub(super) loop_end_raw: u64,
    pub(super) looping: bool,
    pub(super) notes: Vec<MidiNoteDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrackV9 {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) gain: f32,
    pub(super) balance: f32,
    pub(super) muted: bool,
    pub(super) soloed: bool,
    pub(super) content: ContentV9,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrackV10 {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) gain: f32,
    pub(super) balance: f32,
    pub(super) muted: bool,
    pub(super) soloed: bool,
    pub(super) content: ContentV10,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ContentV9 {
    Audio {
        clips: Vec<ClipV7>,
    },
    Instrument {
        loop_policy: String,
        clips: Vec<MidiClipDto>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ContentV10 {
    Audio { clips: Vec<ClipV7> },
    Instrument { clips: Vec<MidiClipDtoV10> },
}

impl DocumentV12 {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Project, StorageError> {
        let doc: Self = serde_json::from_slice(bytes)?;
        if doc.format != "hex-project" || doc.version != 12 {
            return Err(StorageError::Invalid(
                "unsupported project format or version",
            ));
        }
        let v10 = DocumentV10 {
            format: doc.format,
            version: 10,
            sample_rate: doc.sample_rate,
            next_id: doc.next_id,
            assets: doc.assets,
            tracks: doc.tracks,
            loop_region: doc.loop_region,
            master_gain: doc.master_gain,
            tempo_points: doc.tempo_points,
            meter_points: doc.meter_points,
        };
        let mut snapshot = v10.into_project()?.snapshot();
        snapshot.session = SessionSnapshot {
            scenes: doc
                .session
                .scenes
                .into_iter()
                .map(|scene| SceneSnapshot {
                    timeline: None,
                    alternative_origin: None,
                    id: scene.id,
                    name: scene.name,
                })
                .collect(),
            cells: doc
                .session
                .cells
                .into_iter()
                .map(|cell| SessionCellSnapshot {
                    track: cell.track,
                    scene: cell.scene,
                    content: match cell.content {
                        SessionContentDtoV12::Stop => SessionCellContentSnapshot::Stop,
                        SessionContentDtoV12::Audio { clip } => SessionCellContentSnapshot::Audio(
                            hex_project::SessionAudioClipSnapshot {
                                loop_range: None,
                                active: true,
                                flavor: hex_project::ClipFlavor::default(),
                                gain: hex_project::ClipGain::UNITY,
                                id: clip.id,
                                name: clip.name,
                                asset: clip.asset,
                                source_start: clip.source_start,
                                source_end: clip.source_end,
                            },
                        ),
                        SessionContentDtoV12::Midi { clip } => {
                            SessionCellContentSnapshot::Midi(SessionMidiClipSnapshot {
                                content_view: None,
                                return_length_raw: None,
                                active: true,
                                playback_offset_raw: 0,
                                volume: hex_project::MidiClipVolume::default(),
                                flavor: hex_project::ClipFlavor::default(),
                                id: clip.id,
                                name: clip.name,
                                source: MidiSourceSnapshot {
                                    one_shot_boundary: hex_project::MidiOneShotBoundary::SourceEnd,
                                    pattern_mode: false,
                                    generator: None,
                                    pattern_lengths: Vec::new(),
                                    source_length_raw: clip.source.source_length_raw,
                                    source_start_raw: clip.source.source_start_raw,
                                    loop_start_raw: clip.source.loop_start_raw,
                                    loop_end_raw: clip.source.loop_end_raw,
                                    looping: clip.source.looping,
                                    notes: clip
                                        .source
                                        .notes
                                        .into_iter()
                                        .map(|note| MidiNoteSnapshot {
                                            active: true,
                                            id: note.id,
                                            start_raw: note.start_raw,
                                            duration_raw: note.duration_raw,
                                            pitch: note.pitch,
                                            channel: note.channel,
                                            velocity: note.velocity,
                                            expression: hex_project::NoteExpression::default(),
                                            expression_points: Vec::new(),
                                        })
                                        .collect(),
                                    expression_lanes: Vec::new(),
                                },
                            })
                        }
                    },
                })
                .collect(),
        };
        Project::from_legacy_snapshot(snapshot).map_err(|error| StorageError::Invalid(error.0))
    }
}

impl DocumentV13 {
    pub(crate) fn from_project(project: &Project) -> Result<Self, StorageError> {
        let snapshot = project.snapshot();
        let assets = snapshot
            .assets
            .into_iter()
            .map(|asset| {
                Ok(AssetV2 {
                    id: asset.id,
                    path: path_to_string(asset.path)?,
                    source_sample_rate: asset.source_sample_rate,
                    source_frames: asset.source_frames,
                    playback_frames: asset.playback_frames,
                    conversion_version: asset.conversion_version,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let tracks = snapshot
            .tracks
            .into_iter()
            .map(|track| {
                let (audio, midi) = match track.content {
                    TrackContentSnapshot::Audio(audio) => (audio, Vec::new()),
                    TrackContentSnapshot::Instrument(midi) => (Vec::new(), midi),
                    TrackContentSnapshot::Hybrid {
                        audio_clips,
                        midi_clips,
                    } => (audio_clips, midi_clips),
                };
                Ok(TrackV13 {
                    id: track.id,
                    name: track.name,
                    gain: track.gain,
                    balance: track.balance,
                    muted: track.muted,
                    soloed: track.soloed,
                    audio_clips: audio.into_iter().map(clip_v7_from_snapshot).collect(),
                    midi_clips: midi.into_iter().map(midi_v10_from_snapshot).collect(),
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let session = session_snapshot_to_v12(snapshot.session)?;
        Ok(Self {
            format: "hex-project".into(),
            version: 13,
            sample_rate: snapshot.sample_rate,
            next_id: snapshot.next_id,
            assets,
            tracks,
            loop_region: snapshot.loop_region.map(|r| LoopRegionDto {
                start: r.start(),
                end: r.end(),
                enabled: r.enabled(),
            }),
            master_gain: snapshot.master_gain,
            tempo_points: snapshot
                .tempo_points
                .into_iter()
                .map(|p| TempoPointDto {
                    beat_raw: p.beat().raw(),
                    micro_bpm: p.tempo().micro_bpm(),
                })
                .collect(),
            meter_points: snapshot
                .meter_points
                .into_iter()
                .map(|p| MeterPointDto {
                    beat_raw: p.beat().raw(),
                    numerator: p.meter().numerator(),
                    denominator: p.meter().denominator(),
                })
                .collect(),
            session,
        })
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Project, StorageError> {
        let doc: Self = serde_json::from_slice(bytes)?;
        if doc.format != "hex-project" || doc.version != 13 {
            return Err(StorageError::Invalid(
                "unsupported project format or version",
            ));
        }
        let loop_region = doc
            .loop_region
            .map(|r| {
                hex_project::LoopRegion::new(r.start, r.end, r.enabled)
                    .map_err(|e| StorageError::Invalid(e.0))
            })
            .transpose()?;
        let tempo_points = doc
            .tempo_points
            .into_iter()
            .map(|p| {
                Ok(TempoPoint::new(
                    BeatTime::from_raw(p.beat_raw),
                    Tempo::new(p.micro_bpm).map_err(|e| StorageError::Invalid(e.0))?,
                ))
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let meter_points = doc
            .meter_points
            .into_iter()
            .map(|p| {
                Ok(MeterPoint::new(
                    BeatTime::from_raw(p.beat_raw),
                    Meter::new(p.numerator, p.denominator)
                        .map_err(|e| StorageError::Invalid(e.0))?,
                ))
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let tracks = doc
            .tracks
            .into_iter()
            .map(|track| {
                Ok(TrackSnapshot {
                    group_output_mutes: Vec::new(),
                    tags: Vec::new(),
                    kind: hex_project::TrackKind::Ordinary,
                    parent_group: None,
                    color: hex_project::ElementColor::default(),
                    gain_envelope: Vec::new(),
                    gain_touch_spans: Vec::new(),
                    gain_touch_epoch: 0,
                    id: track.id,
                    name: track.name,
                    gain: track.gain,
                    balance: track.balance,
                    muted: track.muted,
                    soloed: track.soloed,
                    devices: Vec::new(),
                    instrument: None,
                    instrument_position: None,
                    content: TrackContentSnapshot::Hybrid {
                        audio_clips: clips_v7_into_snapshot(track.audio_clips)?,
                        midi_clips: track
                            .midi_clips
                            .into_iter()
                            .map(midi_v10_into_snapshot)
                            .collect(),
                    },
                    sends: Vec::new(),
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let snapshot = Snapshot {
            automatic_track_names: Vec::new(),
            mixer_automation: Vec::new(),
            group_device_automation: Vec::new(),
            frozen_tracks: Vec::new(),
            track_io: Vec::new(),
            scene_follow_actions: Vec::new(),
            clip_follow_actions: Vec::new(),
            scene_lead_ins: Vec::new(),
            scene_recalls: Vec::new(),
            console_pads: Vec::new(),
            track_midi_processors: Vec::new(),
            device_chain_out_sections: Vec::new(),
            group_track_limits: Vec::new(),
            solo_locked_tracks: Vec::new(),
            processing_bypassed_tracks: Vec::new(),
            main_processing_bypassed: false,
            main_mono: false,
            automation_modes: Vec::new(),
            reference_track: None,
            tag_colors: Default::default(),
            mark_types: Vec::new(),
            track_focal_ranges: Vec::new(),
            retained_source_paths: Vec::new(),
            aliases: Default::default(),
            native_sources: Vec::new(),
            arrangement_sections: Vec::new(),
            auto_first_section: Default::default(),
            target_gain_db: None,
            automation_write_style: Default::default(),
            groove_pool: Default::default(),
            metronome_settings: Default::default(),
            scene_metronome: None,
            track_sounds: Vec::new(),
            review_markers: Default::default(),
            arrangement_locators: Vec::new(),
            main_devices: Vec::new(),
            tuning: Default::default(),
            return_feeds: Vec::new(),
            audio_feeds: Vec::new(),
            midi_routes: Vec::new(),
            sidechains: Vec::new(),
            device_output_routes: Vec::new(),
            import_provenance: None,
            sample_rate: doc.sample_rate,
            sample_rate_mode: Default::default(),
            next_id: doc.next_id,
            assets: doc
                .assets
                .into_iter()
                .map(|asset| AssetSnapshot {
                    original_source: None,
                    source_fingerprint: None,
                    id: asset.id,
                    path: asset.path.into(),
                    source_sample_rate: asset.source_sample_rate,
                    source_frames: asset.source_frames,
                    playback_frames: asset.playback_frames,
                    conversion_version: asset.conversion_version,
                })
                .collect(),
            tracks,
            session: session_v12_into_snapshot(doc.session),
            loop_region,
            master_gain: doc.master_gain,
            tempo_points,
            meter_points,
            return_tracks: Vec::new(),
        };
        Project::from_legacy_snapshot(snapshot).map_err(|error| StorageError::Invalid(error.0))
    }
}

#[derive(Deserialize)]
pub(super) struct HistoricalShape {
    #[serde(default, deserialize_with = "present_field")]
    pub(super) import_provenance: Option<serde::de::IgnoredAny>,
    #[serde(default, deserialize_with = "present_field")]
    pub(super) routing: Option<serde::de::IgnoredAny>,
}
pub(super) fn present_field<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde::de::IgnoredAny>, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(Some)
}
