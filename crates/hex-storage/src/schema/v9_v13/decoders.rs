//! Legacy v9–v11 document decoders and v10/v12 MIDI/session snapshot converters.
use super::*;

impl DocumentV11 {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Project, StorageError> {
        let header: Header = serde_json::from_slice(bytes)?;
        if header.format != "hex-project" {
            return Err(StorageError::Invalid(
                "unsupported project format or version",
            ));
        }
        if header.version == 30 {
            return Err(StorageError::Invalid("unsupported alpha project format 30"));
        }
        if header.version == 31 {
            return Err(StorageError::Invalid("unsupported alpha project format 31"));
        }
        if header.version == 32 {
            return Err(StorageError::Invalid("unsupported alpha project format 32"));
        }
        if header.version == 33 {
            return Err(StorageError::Invalid("unsupported alpha project format 33"));
        }
        if header.version == 37 {
            return tuning::decode(bytes);
        }
        if header.version == 29 {
            return fade_shapes::DocumentV29::decode(bytes);
        }
        if header.version == 28 {
            return audio_events::decode(bytes);
        }
        if header.version == 26 {
            return clip_names::DocumentV26::decode(bytes);
        }
        if header.version == 27 {
            let shape: serde_json::Value = serde_json::from_slice(bytes)?;
            return if shape.get("audio_event_state").is_some() {
                audio_events::decode_legacy(bytes)
            } else {
                appearance::DocumentV27::decode(bytes)
            };
        }
        if header.version == 25 {
            return musical_audio::DocumentV25::decode(bytes);
        }
        if matches!(header.version, 20 | 21) {
            let shape: HistoricalShape = serde_json::from_slice(bytes)?;
            match (shape.import_provenance.is_some(), shape.routing.is_some()) {
                (false, false) => return branch_audio::decode(bytes),
                (true, true) => {}
                _ => {
                    return Err(StorageError::Invalid(
                        "inconsistent historical project envelope",
                    ));
                }
            }
        }
        if header.version == 24 {
            return playable_routing::DocumentV24::decode(bytes);
        }
        if header.version == 23 {
            return host_gain::decode_historical(bytes, 23);
        }
        if header.version == 22 {
            return host_gain::decode_historical(bytes, 22);
        }
        if header.version == 21 {
            return gain_envelopes::DocumentV21::decode(bytes);
        }
        if header.version == 20 {
            return return_feeds::DocumentV20::decode(bytes);
        }
        if matches!(header.version, 18 | 19) {
            // These versions were written by independent development branches.
            // Select by explicit field presence, never by catching a parse error.
            let shape: HistoricalShape = serde_json::from_slice(bytes)?;
            match (shape.import_provenance.is_some(), shape.routing.is_some()) {
                (false, false) => return DocumentV19::decode(bytes),
                (true, false) if header.version == 18 => {
                    return provenance::DocumentV18::decode(bytes);
                }
                (true, true) if header.version == 19 => {
                    return routing::DocumentV19::decode(bytes);
                }
                _ => {
                    return Err(StorageError::Invalid(
                        "inconsistent historical project envelope",
                    ));
                }
            }
        }
        if header.version == 17 {
            return DocumentV19::decode(bytes);
        }
        if header.version == 16 {
            return DocumentV16::decode(bytes);
        }
        if header.version == 15 {
            return DocumentV15::decode(bytes);
        }
        let mut project = Self::decode_legacy(bytes)?;
        project
            .install_legacy_default_instruments()
            .map_err(|error| StorageError::Invalid(error.0))?;
        Ok(project)
    }

    pub(in crate::schema) fn decode_legacy(bytes: &[u8]) -> Result<Project, StorageError> {
        let header: Header = serde_json::from_slice(bytes)?;
        if header.format != "hex-project" {
            return Err(StorageError::Invalid(
                "unsupported project format or version",
            ));
        }
        if header.version == 14 {
            return DocumentV14::decode(bytes);
        }
        if header.version == 13 {
            return DocumentV13::decode(bytes);
        }
        if header.version == 12 {
            return DocumentV12::decode(bytes);
        }
        if header.version != 11 {
            return DocumentV10::decode(bytes);
        }
        let doc: Self = serde_json::from_slice(bytes)?;
        let Self {
            format,
            sample_rate,
            next_id,
            assets,
            tracks,
            loop_region,
            master_gain,
            tempo_points,
            meter_points,
            session,
            ..
        } = doc;
        let v10 = DocumentV10 {
            format,
            version: 10,
            sample_rate,
            next_id,
            assets,
            tracks,
            loop_region,
            master_gain,
            tempo_points,
            meter_points,
        };
        let mut snapshot = v10.into_project()?.snapshot();
        snapshot.session = SessionSnapshot {
            scenes: session
                .scenes
                .into_iter()
                .map(|scene| SceneSnapshot {
                    timeline: None,
                    alternative_origin: None,
                    id: scene.id,
                    name: scene.name,
                })
                .collect(),
            cells: session
                .cells
                .into_iter()
                .map(|cell| SessionCellSnapshot {
                    track: cell.track,
                    scene: cell.scene,
                    content: match cell.content {
                        SessionContentDtoV11::Stop => SessionCellContentSnapshot::Stop,
                        SessionContentDtoV11::Midi { clip } => {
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

impl DocumentV10 {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Project, StorageError> {
        let header: Header = serde_json::from_slice(bytes)?;
        if header.format != "hex-project" {
            return Err(StorageError::Invalid(
                "unsupported project format or version",
            ));
        }
        match header.version {
            10 => serde_json::from_slice::<Self>(bytes)?.into_project(),
            _ => DocumentV9::decode(bytes),
        }
    }

    pub(crate) fn into_project(self) -> Result<Project, StorageError> {
        let doc = self;
        if doc.format != "hex-project" || doc.version != 10 {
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
            .map(|t| {
                let content = match t.content {
                    ContentV10::Audio { clips } => {
                        TrackContentSnapshot::Audio(clips_v7_into_snapshot(clips)?)
                    }
                    ContentV10::Instrument { clips } => TrackContentSnapshot::Instrument(
                        clips
                            .into_iter()
                            .map(|c| MidiClipSnapshot {
                                content_view: None,
                                active: true,
                                playback_offset_raw: 0,
                                one_shot_boundary: hex_project::MidiOneShotBoundary::SourceEnd,
                                pattern_mode: false,
                                generator: None,
                                pattern_lengths: Vec::new(),
                                volume: hex_project::MidiClipVolume::default(),
                                name: "clip".into(),
                                flavor: hex_project::ClipFlavor::default(),
                                id: c.id,
                                start_raw: c.start_raw,
                                length_raw: c.length_raw,
                                source_length_raw: c.source_length_raw,
                                source_start_raw: c.source_start_raw,
                                loop_start_raw: c.loop_start_raw,
                                loop_end_raw: c.loop_end_raw,
                                looping: c.looping,
                                notes: c
                                    .notes
                                    .into_iter()
                                    .map(|n| MidiNoteSnapshot {
                                        active: true,
                                        id: n.id,
                                        start_raw: n.start_raw,
                                        duration_raw: n.duration_raw,
                                        pitch: n.pitch,
                                        channel: n.channel,
                                        velocity: n.velocity,
                                        expression: hex_project::NoteExpression::default(),
                                        expression_points: Vec::new(),
                                    })
                                    .collect(),
                                expression_lanes: Vec::new(),
                            })
                            .collect(),
                    ),
                };
                Ok(TrackSnapshot {
                    group_output_mutes: Vec::new(),
                    tags: Vec::new(),
                    kind: hex_project::TrackKind::Ordinary,
                    parent_group: None,
                    color: hex_project::ElementColor::default(),
                    gain_envelope: Vec::new(),
                    gain_touch_spans: Vec::new(),
                    gain_touch_epoch: 0,
                    id: t.id,
                    name: t.name,
                    gain: t.gain,
                    balance: t.balance,
                    muted: t.muted,
                    soloed: t.soloed,
                    devices: Vec::new(),
                    instrument: None,
                    instrument_position: None,
                    content,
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
                .map(|a| AssetSnapshot {
                    original_source: None,
                    source_fingerprint: None,
                    id: a.id,
                    path: a.path.into(),
                    source_sample_rate: a.source_sample_rate,
                    source_frames: a.source_frames,
                    playback_frames: a.playback_frames,
                    conversion_version: a.conversion_version,
                })
                .collect(),
            tracks,
            session: SessionSnapshot::default(),
            loop_region,
            master_gain: doc.master_gain,
            tempo_points,
            meter_points,
            return_tracks: Vec::new(),
        };
        Project::from_legacy_snapshot(snapshot).map_err(|e| StorageError::Invalid(e.0))
    }
}

impl DocumentV9 {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Project, StorageError> {
        let header: Header = serde_json::from_slice(bytes)?;
        if header.format != "hex-project" {
            return Err(StorageError::Invalid(
                "unsupported project format or version",
            ));
        }
        if header.version != 9 {
            return DocumentV8::decode(bytes);
        }
        let doc: Self = serde_json::from_slice(bytes)?;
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
            .map(|t| {
                let content = match t.content {
                    ContentV9::Audio { clips } => {
                        TrackContentSnapshot::Audio(clips_v7_into_snapshot(clips)?)
                    }
                    ContentV9::Instrument { loop_policy, clips } => {
                        if loop_policy != "one_shot" {
                            return Err(StorageError::Invalid("unsupported midi clip loop policy"));
                        }
                        TrackContentSnapshot::Instrument(
                            clips
                                .into_iter()
                                .map(|c| MidiClipSnapshot {
                                    content_view: None,
                                    active: true,
                                    playback_offset_raw: 0,
                                    one_shot_boundary: hex_project::MidiOneShotBoundary::SourceEnd,
                                    pattern_mode: false,
                                    generator: None,
                                    pattern_lengths: Vec::new(),
                                    volume: hex_project::MidiClipVolume::default(),
                                    name: "clip".into(),
                                    flavor: hex_project::ClipFlavor::default(),
                                    id: c.id,
                                    start_raw: c.start_raw,
                                    length_raw: c.length_raw,
                                    source_length_raw: c.length_raw,
                                    source_start_raw: 0,
                                    loop_start_raw: 0,
                                    loop_end_raw: c.length_raw,
                                    looping: false,
                                    notes: c
                                        .notes
                                        .into_iter()
                                        .map(|n| MidiNoteSnapshot {
                                            active: true,
                                            id: n.id,
                                            start_raw: n.start_raw,
                                            duration_raw: n.duration_raw,
                                            pitch: n.pitch,
                                            channel: n.channel,
                                            velocity: n.velocity,
                                            expression: hex_project::NoteExpression::default(),
                                            expression_points: Vec::new(),
                                        })
                                        .collect(),
                                    expression_lanes: Vec::new(),
                                })
                                .collect(),
                        )
                    }
                };
                Ok(TrackSnapshot {
                    group_output_mutes: Vec::new(),
                    tags: Vec::new(),
                    kind: hex_project::TrackKind::Ordinary,
                    parent_group: None,
                    color: hex_project::ElementColor::default(),
                    gain_envelope: Vec::new(),
                    gain_touch_spans: Vec::new(),
                    gain_touch_epoch: 0,
                    id: t.id,
                    name: t.name,
                    gain: t.gain,
                    balance: t.balance,
                    muted: t.muted,
                    soloed: t.soloed,
                    devices: Vec::new(),
                    instrument: None,
                    instrument_position: None,
                    content,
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
                .map(|a| AssetSnapshot {
                    original_source: None,
                    source_fingerprint: None,
                    id: a.id,
                    path: a.path.into(),
                    source_sample_rate: a.source_sample_rate,
                    source_frames: a.source_frames,
                    playback_frames: a.playback_frames,
                    conversion_version: a.conversion_version,
                })
                .collect(),
            tracks,
            session: SessionSnapshot::default(),
            loop_region,
            master_gain: doc.master_gain,
            tempo_points,
            meter_points,
            return_tracks: Vec::new(),
        };
        Project::from_legacy_snapshot(snapshot).map_err(|e| StorageError::Invalid(e.0))
    }
}

pub(in crate::schema) fn midi_v10_from_snapshot(clip: MidiClipSnapshot) -> MidiClipDtoV10 {
    MidiClipDtoV10 {
        id: clip.id,
        start_raw: clip.start_raw,
        length_raw: clip.length_raw,
        source_length_raw: clip.source_length_raw,
        source_start_raw: clip.source_start_raw,
        loop_start_raw: clip.loop_start_raw,
        loop_end_raw: clip.loop_end_raw,
        looping: clip.looping,
        notes: clip
            .notes
            .into_iter()
            .map(|note| MidiNoteDto {
                id: note.id,
                start_raw: note.start_raw,
                duration_raw: note.duration_raw,
                pitch: note.pitch,
                channel: note.channel,
                velocity: note.velocity,
            })
            .collect(),
    }
}

pub(in crate::schema) fn midi_v10_into_snapshot(clip: MidiClipDtoV10) -> MidiClipSnapshot {
    MidiClipSnapshot {
        content_view: None,
        active: true,
        playback_offset_raw: 0,
        one_shot_boundary: hex_project::MidiOneShotBoundary::SourceEnd,
        pattern_mode: false,
        generator: None,
        pattern_lengths: Vec::new(),
        volume: hex_project::MidiClipVolume::default(),
        name: "clip".into(),
        flavor: hex_project::ClipFlavor::default(),
        id: clip.id,
        start_raw: clip.start_raw,
        length_raw: clip.length_raw,
        source_length_raw: clip.source_length_raw,
        source_start_raw: clip.source_start_raw,
        loop_start_raw: clip.loop_start_raw,
        loop_end_raw: clip.loop_end_raw,
        looping: clip.looping,
        notes: clip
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
    }
}

pub(in crate::schema) fn session_snapshot_to_v12(
    snapshot: SessionSnapshot,
) -> Result<SessionDtoV12, StorageError> {
    Ok(SessionDtoV12 {
        scenes: snapshot
            .scenes
            .into_iter()
            .map(|scene| SceneDtoV11 {
                id: scene.id,
                name: scene.name,
            })
            .collect(),
        cells: snapshot
            .cells
            .into_iter()
            .map(|cell| {
                Ok(SessionCellDtoV12 {
                    track: cell.track,
                    scene: cell.scene,
                    content: match cell.content {
                        SessionCellContentSnapshot::AudioPlacement(_)
                        | SessionCellContentSnapshot::CyclingAudioPlacement(_) => {
                            return Err(StorageError::Invalid(
                                "console audio placement requires the current manifest",
                            ));
                        }
                        SessionCellContentSnapshot::Stop => SessionContentDtoV12::Stop,
                        SessionCellContentSnapshot::Audio(clip) => SessionContentDtoV12::Audio {
                            clip: SessionAudioClipDtoV12 {
                                id: clip.id,
                                name: clip.name,
                                asset: clip.asset,
                                source_start: clip.source_start,
                                source_end: clip.source_end,
                            },
                        },
                        SessionCellContentSnapshot::Midi(clip) => SessionContentDtoV12::Midi {
                            clip: SessionMidiClipDtoV11 {
                                id: clip.id,
                                name: clip.name,
                                source: MidiSourceDtoV11 {
                                    source_length_raw: clip.source.source_length_raw,
                                    source_start_raw: clip.source.source_start_raw,
                                    loop_start_raw: clip.source.loop_start_raw,
                                    loop_end_raw: clip.source.loop_end_raw,
                                    looping: clip.source.looping,
                                    notes: clip
                                        .source
                                        .notes
                                        .into_iter()
                                        .map(|note| MidiNoteDto {
                                            id: note.id,
                                            start_raw: note.start_raw,
                                            duration_raw: note.duration_raw,
                                            pitch: note.pitch,
                                            channel: note.channel,
                                            velocity: note.velocity,
                                        })
                                        .collect(),
                                },
                            },
                        },
                    },
                })
            })
            .collect::<Result<_, StorageError>>()?,
    })
}

pub(in crate::schema) fn session_v12_into_snapshot(session: SessionDtoV12) -> SessionSnapshot {
    SessionSnapshot {
        scenes: session
            .scenes
            .into_iter()
            .map(|scene| SceneSnapshot {
                timeline: None,
                alternative_origin: None,
                id: scene.id,
                name: scene.name,
            })
            .collect(),
        cells: session
            .cells
            .into_iter()
            .map(|cell| SessionCellSnapshot {
                track: cell.track,
                scene: cell.scene,
                content: match cell.content {
                    SessionContentDtoV12::Stop => SessionCellContentSnapshot::Stop,
                    SessionContentDtoV12::Audio { clip } => {
                        SessionCellContentSnapshot::Audio(hex_project::SessionAudioClipSnapshot {
                            loop_range: None,
                            active: true,
                            flavor: hex_project::ClipFlavor::default(),
                            gain: hex_project::ClipGain::UNITY,
                            id: clip.id,
                            name: clip.name,
                            asset: clip.asset,
                            source_start: clip.source_start,
                            source_end: clip.source_end,
                        })
                    }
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
    }
}
