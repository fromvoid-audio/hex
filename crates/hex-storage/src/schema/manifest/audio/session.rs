use super::*;

// ---------------------------------------------------------------------------
// Session grid
// ---------------------------------------------------------------------------

fn read_present_u64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    u64::deserialize(d).map(Some)
}

#[derive(Serialize)]
struct SceneSer<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    timeline: Option<TimelineSer<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    alternative_origin: Option<u64>,
    id: u64,
    name: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SceneDe {
    #[serde(default, deserialize_with = "read_timeline")]
    timeline: Option<TimelineDe>,
    #[serde(default, deserialize_with = "read_present_u64")]
    alternative_origin: Option<u64>,
    id: u64,
    name: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionAudioLoopDto {
    start: u64,
    end: u64,
    // Missing in older manifests. Explicit null and zero have no meaning.
    #[serde(
        default,
        deserialize_with = "read_present_u64",
        skip_serializing_if = "Option::is_none"
    )]
    period_raw: Option<u64>,
}

impl SessionAudioLoopDto {
    fn into_loop(self) -> Result<SessionAudioLoop, StorageError> {
        let cycle = SessionAudioLoop::new(self.start, self.end).map_err(invalid)?;
        match self.period_raw {
            None => Ok(cycle),
            Some(raw) => cycle.with_period(BeatTime::from_raw(raw)).map_err(invalid),
        }
    }
}

#[derive(Serialize)]
struct SessionAudioSer<'a> {
    active: bool,
    flavor: ClipFlavorDto,
    id: u64,
    name: &'a str,
    asset: u64,
    source_start: u64,
    source_end: u64,
    loop_range: Option<SessionAudioLoopDto>,
    gain_millidb: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionAudioDe {
    active: bool,
    flavor: ClipFlavorDto,
    id: u64,
    name: String,
    asset: u64,
    source_start: u64,
    source_end: u64,
    #[serde(deserialize_with = "required_option")]
    loop_range: Option<SessionAudioLoopDto>,
    gain_millidb: i32,
}

#[derive(Serialize)]
struct MidiSourceSer<'a> {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pattern_mode: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    generator: Option<super::generator::GeneratorDto>,
    #[serde(skip_serializing_if = "<[(u8, u16)]>::is_empty")]
    pattern_lengths: &'a [(u8, u16)],
    one_shot_boundary: OneShotBoundaryDto,
    source_length_raw: u64,
    source_start_raw: u64,
    loop_start_raw: u64,
    loop_end_raw: u64,
    looping: bool,
    notes: super::SliceSeq<'a, MidiNote, MidiNoteDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    expression_lanes: Vec<MidiExpressionLaneDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MidiSourceDe {
    #[serde(default, deserialize_with = "super::midi::read_pattern_mode")]
    pattern_mode: bool,
    #[serde(default, deserialize_with = "super::generator::read")]
    generator: Option<super::generator::GeneratorDto>,
    #[serde(default, deserialize_with = "super::midi::read_pattern_lengths")]
    pattern_lengths: Vec<(u8, u16)>,
    one_shot_boundary: OneShotBoundaryDto,
    source_length_raw: u64,
    source_start_raw: u64,
    loop_start_raw: u64,
    loop_end_raw: u64,
    looping: bool,
    #[serde(deserialize_with = "read_notes")]
    notes: Vec<MidiNoteDto>,
    #[serde(default, deserialize_with = "read_expression_lanes")]
    expression_lanes: Vec<MidiExpressionLaneDto>,
}

impl<'a> MidiSourceSer<'a> {
    fn from_model(source: &'a MidiSource, aliased: bool) -> Self {
        Self {
            pattern_mode: source.pattern_mode(),
            generator: source.generator().map(Into::into),
            pattern_lengths: source.pattern_lengths(),
            one_shot_boundary: match source.one_shot_boundary() {
                MidiOneShotBoundary::SourceEnd => OneShotBoundaryDto::SourceEnd,
                MidiOneShotBoundary::LoopEnd => OneShotBoundaryDto::LoopEnd,
            },
            source_length_raw: source.source_length().raw(),
            source_start_raw: source.source_start().raw(),
            loop_start_raw: source.loop_start().raw(),
            loop_end_raw: source.loop_end().raw(),
            looping: source.looping(),
            notes: super::SliceSeq(
                if aliased { &[] } else { source.notes() },
                MidiNoteDto::from,
            ),
            expression_lanes: if aliased {
                Vec::new()
            } else {
                source
                    .expression_lanes()
                    .iter()
                    .map(MidiExpressionLaneDto::from)
                    .collect()
            },
        }
    }
}

#[derive(Serialize)]
struct SessionMidiSer<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    content_view: Option<ContentWindowDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    return_length_raw: Option<u64>,
    active: bool,
    playback_offset_raw: u64,
    volume: MidiVolumeDto,
    flavor: ClipFlavorDto,
    id: u64,
    name: &'a str,
    source: MidiSourceSer<'a>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionMidiDe {
    content_view: Option<ContentWindowDto>,
    return_length_raw: Option<u64>,
    active: bool,
    playback_offset_raw: u64,
    volume: MidiVolumeDto,
    flavor: ClipFlavorDto,
    id: u64,
    name: String,
    source: MidiSourceDe,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SessionCellContentSer<'a> {
    Midi(SessionMidiSer<'a>),
    Audio(SessionAudioSer<'a>),
    AudioPlacement(Box<AudioClipDtoSer<'a>>),
    CyclingAudioPlacement(Box<AudioClipDtoSer<'a>>),
    Stop,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum SessionCellContentDe {
    Midi(SessionMidiDe),
    Audio(SessionAudioDe),
    AudioPlacement(Box<AudioClipDtoDe>),
    CyclingAudioPlacement(Box<AudioClipDtoDe>),
    Stop,
}

#[derive(Serialize)]
struct SessionCellSer<'a> {
    track: u64,
    scene: u64,
    content: SessionCellContentSer<'a>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionCellDe {
    track: u64,
    scene: u64,
    content: SessionCellContentDe,
}

#[derive(Serialize)]
pub(in super::super) struct SessionSer<'a> {
    scenes: Vec<SceneSer<'a>>,
    cells: Vec<SessionCellSer<'a>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct SessionDe {
    #[serde(deserialize_with = "read_scenes")]
    scenes: Vec<SceneDe>,
    #[serde(deserialize_with = "read_cells")]
    cells: Vec<SessionCellDe>,
}

fn read_scenes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<SceneDe>, D::Error> {
    bounded(d, MAX_SCENES)
}

fn read_cells<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<SessionCellDe>, D::Error> {
    bounded(d, MAX_SESSION_CELLS)
}

impl<'a> SessionSer<'a> {
    pub(in super::super) fn from_model(project: &'a Project) -> Result<Self, StorageError> {
        Ok(Self {
            scenes: project
                .scenes()
                .iter()
                .map(|s| {
                    Ok(SceneSer {
                        timeline: s.timeline().map(TimelineSer::from_model).transpose()?,
                        alternative_origin: s
                            .alternative_origin()
                            .map(hex_project::SectionId::value),
                        id: s.id().value(),
                        name: s.name(),
                    })
                })
                .collect::<Result<_, StorageError>>()?,
            cells: project
                .session_cells()
                .iter()
                .map(|cell| {
                    Ok(SessionCellSer {
                        track: cell.track().value(),
                        scene: cell.scene().value(),
                        content: match cell.content() {
                            SessionCellContent::Stop => SessionCellContentSer::Stop,
                            SessionCellContent::Midi(clip) => {
                                let aliased = project.clip_alias(clip.id()).is_some();
                                SessionCellContentSer::Midi(SessionMidiSer {
                                    content_view: clip.content_view().map(ContentWindowDto::from),
                                    return_length_raw: clip
                                        .return_length()
                                        .map(|value| value.raw()),
                                    active: clip.active(),
                                    playback_offset_raw: clip.playback_offset().raw(),
                                    volume: clip.volume().into(),
                                    flavor: clip.flavor().into(),
                                    id: clip.id().value(),
                                    name: clip.name(),
                                    source: MidiSourceSer::from_model(clip.source(), aliased),
                                })
                            }
                            SessionCellContent::Audio(clip) => {
                                if let Some(body) = clip.placement() {
                                    let clip_body = Box::new(AudioClipDtoSer::from_model(body)?);
                                    if clip.launch_repeats() {
                                        SessionCellContentSer::CyclingAudioPlacement(clip_body)
                                    } else {
                                        SessionCellContentSer::AudioPlacement(clip_body)
                                    }
                                } else {
                                    SessionCellContentSer::Audio(SessionAudioSer {
                                        active: clip.active(),
                                        flavor: clip.flavor().into(),
                                        id: clip.id().value(),
                                        name: clip.name(),
                                        asset: clip.asset().value(),
                                        source_start: clip.source_start(),
                                        source_end: clip.source_end(),
                                        loop_range: clip.loop_range().map(|l| {
                                            SessionAudioLoopDto {
                                                start: l.start(),
                                                end: l.end(),
                                                period_raw: l.period().map(BeatTime::raw),
                                            }
                                        }),
                                        gain_millidb: clip.gain().millidb(),
                                    })
                                }
                            }
                        },
                    })
                })
                .collect::<Result<_, StorageError>>()?,
        })
    }
}

impl SessionDe {
    pub(in super::super) fn into_snapshot(self) -> Result<SessionSnapshot, StorageError> {
        let scenes = self
            .scenes
            .into_iter()
            .map(|s| {
                Ok(SceneSnapshot {
                    timeline: s.timeline.map(TimelineDe::into_snapshot).transpose()?,
                    alternative_origin: s.alternative_origin,
                    id: s.id,
                    name: s.name,
                })
            })
            .collect::<Result<_, StorageError>>()?;
        let cells = self
            .cells
            .into_iter()
            .map(|cell| {
                let content = match cell.content {
                    SessionCellContentDe::Stop => SessionCellContentSnapshot::Stop,
                    SessionCellContentDe::Midi(clip) => {
                        let source_length = BeatTime::from_raw(clip.source.source_length_raw);
                        SessionCellContentSnapshot::Midi(SessionMidiClipSnapshot {
                            content_view: clip
                                .content_view
                                .map(ContentWindow::try_from)
                                .transpose()?,
                            return_length_raw: clip.return_length_raw,
                            active: clip.active,
                            playback_offset_raw: clip.playback_offset_raw,
                            volume: clip.volume.into_model(source_length)?,
                            flavor: clip.flavor.into(),
                            id: clip.id,
                            name: clip.name,
                            source: MidiSourceSnapshot {
                                pattern_mode: clip.source.pattern_mode,
                                generator: clip.source.generator.map(Into::into),
                                pattern_lengths: clip.source.pattern_lengths,
                                one_shot_boundary: match clip.source.one_shot_boundary {
                                    OneShotBoundaryDto::SourceEnd => MidiOneShotBoundary::SourceEnd,
                                    OneShotBoundaryDto::LoopEnd => MidiOneShotBoundary::LoopEnd,
                                },
                                source_length_raw: clip.source.source_length_raw,
                                source_start_raw: clip.source.source_start_raw,
                                loop_start_raw: clip.source.loop_start_raw,
                                loop_end_raw: clip.source.loop_end_raw,
                                looping: clip.source.looping,
                                notes: clip
                                    .source
                                    .notes
                                    .into_iter()
                                    .map(MidiNoteSnapshot::from)
                                    .collect(),
                                expression_lanes: clip
                                    .source
                                    .expression_lanes
                                    .into_iter()
                                    .map(hex_project::MidiExpressionLane::from)
                                    .collect(),
                            },
                        })
                    }
                    SessionCellContentDe::CyclingAudioPlacement(clip) => {
                        SessionCellContentSnapshot::CyclingAudioPlacement(Box::new(
                            clip.into_snapshot()?,
                        ))
                    }
                    SessionCellContentDe::AudioPlacement(clip) => {
                        SessionCellContentSnapshot::AudioPlacement(Box::new(clip.into_snapshot()?))
                    }
                    SessionCellContentDe::Audio(clip) => {
                        SessionCellContentSnapshot::Audio(SessionAudioClipSnapshot {
                            active: clip.active,
                            flavor: clip.flavor.into(),
                            id: clip.id,
                            name: clip.name,
                            asset: clip.asset,
                            source_start: clip.source_start,
                            source_end: clip.source_end,
                            loop_range: clip
                                .loop_range
                                .map(SessionAudioLoopDto::into_loop)
                                .transpose()?,
                            gain: ClipGain::new(clip.gain_millidb).map_err(invalid)?,
                        })
                    }
                };
                Ok(SessionCellSnapshot {
                    track: cell.track,
                    scene: cell.scene,
                    content,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        Ok(SessionSnapshot { scenes, cells })
    }
}

#[derive(Serialize)]
struct TimelineSer<'a> {
    length_raw: u64,
    frames: u64,
    color: &'static str,
    lanes: Vec<LaneSer<'a>>,
}
#[derive(Serialize)]
struct LaneSer<'a> {
    track: u64,
    audio: Vec<AudioClipDtoSer<'a>>,
    midi: Vec<MidiClipDtoSer<'a>>,
}
impl<'a> TimelineSer<'a> {
    fn from_model(t: &'a hex_project::SceneTimeline) -> Result<Self, StorageError> {
        let lanes = t
            .lanes()
            .map(|(track, lane)| {
                Ok(LaneSer {
                    track: track.value(),
                    audio: lane
                        .audio_clips()
                        .iter()
                        .map(AudioClipDtoSer::from_model)
                        .collect::<Result<_, _>>()?,
                    midi: lane
                        .midi_clips()
                        .iter()
                        .map(|c| MidiClipDtoSer::from_model(c, false))
                        .collect(),
                })
            })
            .collect::<Result<_, StorageError>>()?;
        Ok(Self {
            length_raw: t.length().raw(),
            frames: t.frames(),
            color: t.color().key(),
            lanes,
        })
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineDe {
    length_raw: u64,
    frames: u64,
    color: String,
    #[serde(deserialize_with = "read_lanes")]
    lanes: Vec<LaneDe>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaneDe {
    track: u64,
    #[serde(deserialize_with = "read_audio")]
    audio: Vec<AudioClipDtoDe>,
    #[serde(deserialize_with = "read_midi")]
    midi: Vec<MidiClipDtoDe>,
}
fn read_timeline<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<TimelineDe>, D::Error> {
    TimelineDe::deserialize(d).map(Some)
}
fn read_lanes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<LaneDe>, D::Error> {
    bounded(d, hex_project::MAX_TRACKS)
}
fn read_audio<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<AudioClipDtoDe>, D::Error> {
    bounded(d, MAX_CLIPS)
}
fn read_midi<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<MidiClipDtoDe>, D::Error> {
    bounded(d, MAX_CLIPS)
}
impl TimelineDe {
    fn into_snapshot(self) -> Result<hex_project::SceneTimelineSnapshot, StorageError> {
        let lanes = self
            .lanes
            .into_iter()
            .map(|l| {
                Ok((
                    l.track,
                    hex_project::TrackContentSnapshot::Hybrid {
                        audio_clips: l
                            .audio
                            .into_iter()
                            .map(AudioClipDtoDe::into_snapshot)
                            .collect::<Result<_, _>>()?,
                        midi_clips: l
                            .midi
                            .into_iter()
                            .map(MidiClipDtoDe::into_snapshot)
                            .collect::<Result<_, _>>()?,
                    },
                ))
            })
            .collect::<Result<_, StorageError>>()?;
        Ok(hex_project::SceneTimelineSnapshot {
            length_raw: self.length_raw,
            frames: self.frames,
            color: hex_project::ElementColor::from_key(&self.color).map_err(invalid)?,
            lanes,
        })
    }
}
