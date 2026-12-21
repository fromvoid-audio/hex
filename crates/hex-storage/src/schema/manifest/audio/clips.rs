use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MusicalEventSourceDto {
    zero_in_destination: u64,
    length_raw: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AudioEventFadeDto {
    source_start: u64,
    shape: FadeDto,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AudioEventDto {
    active: bool,
    gain_millidb: i32,
    source: u64,
    id: u64,
    start: u64,
    end: u64,
    source_start: u64,
    #[serde(deserialize_with = "required_option")]
    fade: Option<AudioEventFadeDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventWarpSourceDto {
    id: u64,
    #[serde(deserialize_with = "read_warp_markers")]
    markers: Vec<WarpMarkerDto>,
}

#[derive(Serialize)]
struct RetainedRootSer<'a> {
    id: u64,
    clip: AudioClipDtoSer<'a>,
    tempo: TempoMapDto,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetainedRootDe {
    id: u64,
    clip: AudioClipDtoDe,
    tempo: TempoMapDto,
}

#[derive(Serialize)]
struct AudioEventsSer<'a> {
    sources: Vec<RetainedRootSer<'a>>,
    warp_sources: Vec<EventWarpSourceDto>,
    next_id: u64,
    events: Vec<AudioEventDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AudioEventsDe {
    #[serde(deserialize_with = "read_retained_roots")]
    sources: Vec<RetainedRootDe>,
    #[serde(deserialize_with = "read_event_warp_sources")]
    warp_sources: Vec<EventWarpSourceDto>,
    next_id: u64,
    #[serde(deserialize_with = "read_audio_events")]
    events: Vec<AudioEventDto>,
}

fn read_retained_roots<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<RetainedRootDe>, D::Error> {
    bounded(d, hex_project::MAX_AUDIO_SECTIONS)
}

fn read_event_warp_sources<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<EventWarpSourceDto>, D::Error> {
    bounded(d, MAX_AUDIO_EVENTS)
}

fn read_audio_events<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<AudioEventDto>, D::Error> {
    bounded(d, hex_project::MAX_AUDIO_SECTIONS)
}

#[derive(Serialize)]
pub(in super::super) struct AudioContentSer<'a> {
    events: Option<AudioEventsSer<'a>>,
    musical_event_source: Option<MusicalEventSourceDto>,
    source_offset: u64,
    source_length: u64,
    clock: ClockDto,
    pitch_cents: i16,
    sample_micro_bpm: Option<u32>,
    warp: Option<WarpSettingsDto>,
    warp_enabled: bool,
    source_gain: Vec<SourceGainPointDto>,
    warp_resampler: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct AudioContentDe {
    #[serde(deserialize_with = "required_option")]
    events: Option<AudioEventsDe>,
    #[serde(deserialize_with = "required_option")]
    musical_event_source: Option<MusicalEventSourceDto>,
    source_offset: u64,
    source_length: u64,
    clock: ClockDto,
    pitch_cents: i16,
    #[serde(deserialize_with = "required_option")]
    sample_micro_bpm: Option<u32>,
    #[serde(deserialize_with = "required_option")]
    warp: Option<WarpSettingsDto>,
    warp_enabled: bool,
    #[serde(deserialize_with = "read_source_gain")]
    source_gain: Vec<SourceGainPointDto>,
    warp_resampler: u8,
}

impl<'a> AudioContentSer<'a> {
    pub(super) fn from_model(content: &'a AudioClipContent) -> Result<Self, StorageError> {
        let events = content
            .events
            .as_deref()
            .map(|seq| {
                let sources = seq
                    .sources
                    .iter()
                    .map(|root| {
                        Ok(RetainedRootSer {
                            id: root.id,
                            clip: AudioClipDtoSer::from_model(&root.clip)?,
                            tempo: TempoMapDto::from_model(&root.tempo),
                        })
                    })
                    .collect::<Result<Vec<_>, StorageError>>()?;
                let warp_sources = seq
                    .warp_sources
                    .iter()
                    .map(|ws| EventWarpSourceDto {
                        id: ws.id,
                        markers: ws
                            .markers
                            .iter()
                            .map(|m| WarpMarkerDto {
                                source_frame: m.source_frame,
                                beat_raw: m.beat.raw(),
                            })
                            .collect(),
                    })
                    .collect();
                let events = seq
                    .events
                    .iter()
                    .map(|ev| AudioEventDto {
                        active: ev.active,
                        gain_millidb: ev.gain.millidb(),
                        source: ev.source,
                        id: ev.id,
                        start: ev.start,
                        end: ev.end,
                        source_start: ev.source_start,
                        fade: ev.fade.map(|f| AudioEventFadeDto {
                            source_start: f.source_start(),
                            shape: f.shape().into(),
                        }),
                    })
                    .collect();
                Ok::<_, StorageError>(AudioEventsSer {
                    sources,
                    warp_sources,
                    next_id: seq.next_id,
                    events,
                })
            })
            .transpose()?;
        Ok(Self {
            events,
            musical_event_source: content.musical_event_source.map(|m| MusicalEventSourceDto {
                zero_in_destination: m.zero_in_destination,
                length_raw: m.length.raw(),
            }),
            source_offset: content.source_offset,
            source_length: content.source_length,
            clock: content.clock.into(),
            pitch_cents: content.pitch_cents,
            sample_micro_bpm: content.sample_bpm.map(Tempo::micro_bpm),
            warp: content.warp.as_ref().map(WarpSettingsDto::from),
            warp_enabled: content.warp_enabled,
            source_gain: content
                .source_gain
                .iter()
                .map(|p| SourceGainPointDto {
                    frame: p.frame,
                    gain_q16: p.gain_q16,
                })
                .collect(),
            warp_resampler: warp_resampler_tag(content.warp_resampler),
        })
    }
}

impl AudioContentDe {
    pub(super) fn into_model(self, depth: usize) -> Result<AudioClipContent, StorageError> {
        let events = self
            .events
            .map(|seq| {
                let next_depth = depth + 1;
                if !seq.sources.is_empty() && next_depth > MAX_RETAINED_AUDIO_DEPTH {
                    return Err(StorageError::Invalid(
                        "retained audio nesting limit reached",
                    ));
                }
                let sources = seq
                    .sources
                    .into_iter()
                    .map(|root| {
                        let clip = root.clip.into_snapshot_at_depth(next_depth)?;
                        let tempo = Arc::new(root.tempo.into_model()?);
                        RetainedAudioRoot::from_snapshot(root.id, clip, tempo).map_err(invalid)
                    })
                    .collect::<Result<Vec<_>, StorageError>>()?;
                let warp_sources = seq
                    .warp_sources
                    .into_iter()
                    .map(|ws| AudioEventWarpSource {
                        id: ws.id,
                        markers: ws
                            .markers
                            .into_iter()
                            .map(|m| WarpMarker {
                                source_frame: m.source_frame,
                                beat: BeatTime::from_raw(m.beat_raw),
                            })
                            .collect::<Vec<_>>()
                            .into(),
                    })
                    .collect();
                let events = seq
                    .events
                    .into_iter()
                    .map(|ev| {
                        let fade = ev
                            .fade
                            .map(|f| {
                                AudioEventFade::new(f.source_start, f.shape.try_into()?)
                                    .map_err(invalid)
                            })
                            .transpose()?;
                        Ok(AudioEvent {
                            active: ev.active,
                            gain: ClipGain::new(ev.gain_millidb).map_err(invalid)?,
                            source: ev.source,
                            id: ev.id,
                            start: ev.start,
                            end: ev.end,
                            source_start: ev.source_start,
                            fade,
                        })
                    })
                    .collect::<Result<Vec<_>, StorageError>>()?;
                Ok(Arc::new(AudioEvents {
                    sources,
                    warp_sources,
                    next_id: seq.next_id,
                    events,
                }))
            })
            .transpose()?;
        let sample_bpm = self
            .sample_micro_bpm
            .map(|m| Tempo::new(m).map_err(invalid))
            .transpose()?;
        Ok(AudioClipContent {
            events,
            musical_event_source: self.musical_event_source.map(|m| MusicalEventSource {
                zero_in_destination: m.zero_in_destination,
                length: BeatTime::from_raw(m.length_raw),
            }),
            source_offset: self.source_offset,
            source_length: self.source_length,
            clock: self.clock.into(),
            pitch_cents: self.pitch_cents,
            sample_bpm,
            warp: self.warp.map(WarpSettings::from),
            warp_enabled: self.warp_enabled,
            source_gain: self
                .source_gain
                .into_iter()
                .map(|p| SourceGainPoint {
                    frame: p.frame,
                    gain_q16: p.gain_q16,
                })
                .collect(),
            warp_resampler: warp_resampler_from_tag(self.warp_resampler)?,
        })
    }
}

#[derive(Serialize)]
struct AudioDomainSer<'a> {
    content: AudioContentSer<'a>,
    source_phase: u64,
    looping: bool,
    fade: FadeDto,
    fade_clock: FadeClockDto,
    fade_start: u64,
    fade_projection: Option<FadeProjectionDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AudioDomainDe {
    content: AudioContentDe,
    source_phase: u64,
    looping: bool,
    fade: FadeDto,
    fade_clock: FadeClockDto,
    fade_start: u64,
    #[serde(deserialize_with = "required_option")]
    fade_projection: Option<FadeProjectionDto>,
}

#[derive(Serialize)]
pub(super) struct AudioEditSer<'a> {
    repeat_period: Option<u64>,
    content_view: Option<AudioContentViewDto>,
    processing_projection: Option<ProcessingProjectionDto>,
    placement_start_offset: i8,
    placement_end_offset: i8,
    domain: AudioDomainSer<'a>,
    view_start: u64,
    view_end: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    loop_range: Option<[u64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repeat_lead_in: Option<u64>,
    timing: TimingDto,
    placement: Option<PlacementDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AudioEditDe {
    #[serde(deserialize_with = "required_option")]
    repeat_period: Option<u64>,
    #[serde(deserialize_with = "required_option")]
    content_view: Option<AudioContentViewDto>,
    #[serde(deserialize_with = "required_option")]
    processing_projection: Option<ProcessingProjectionDto>,
    placement_start_offset: i8,
    placement_end_offset: i8,
    domain: AudioDomainDe,
    view_start: u64,
    view_end: u64,
    #[serde(default)]
    loop_range: Option<[u64; 2]>,
    #[serde(default)]
    repeat_lead_in: Option<u64>,
    timing: TimingDto,
    #[serde(deserialize_with = "required_option")]
    placement: Option<PlacementDto>,
}

impl<'a> AudioEditSer<'a> {
    fn from_model(edit: &'a AudioClipEdit) -> Result<Self, StorageError> {
        let d = &edit.domain;
        Ok(Self {
            repeat_period: edit.repeat_period,
            content_view: edit.content_view.as_ref().map(AudioContentViewDto::from),
            processing_projection: edit
                .processing_projection
                .as_deref()
                .map(ProcessingProjectionDto::from),
            placement_start_offset: edit.placement_start_offset,
            placement_end_offset: edit.placement_end_offset,
            domain: AudioDomainSer {
                content: AudioContentSer::from_model(&d.content)?,
                source_phase: d.source_phase,
                looping: d.looping,
                fade: d.fade.into(),
                fade_clock: match d.fade_clock {
                    AudioClipFadeClock::LegacyRoot => FadeClockDto::LegacyRoot,
                    AudioClipFadeClock::Outer => FadeClockDto::Outer,
                },
                fade_start: d.fade_start,
                fade_projection: d.fade_projection.as_ref().map(FadeProjectionDto::from),
            },
            view_start: edit.view_start,
            view_end: edit.view_end,
            loop_range: edit.loop_range.map(|(start, end)| [start, end]),
            repeat_lead_in: edit.repeat_lead_in,
            timing: match &edit.timing {
                AudioClipTiming::Frames => TimingDto::Frames,
                AudioClipTiming::Musical(start) => TimingDto::Musical {
                    start_raw: start.raw(),
                },
                AudioClipTiming::Frozen {
                    reference_start_raw,
                    tempo,
                } => TimingDto::Frozen {
                    reference_start_raw: reference_start_raw.to_string(),
                    tempo: TempoMapDto::from_model(tempo),
                },
            },
            placement: edit.placement.map(PlacementDto::from),
        })
    }
}

impl AudioEditDe {
    fn into_model(self, depth: usize) -> Result<AudioClipEdit, StorageError> {
        let timing = match self.timing {
            TimingDto::Frames => AudioClipTiming::Frames,
            TimingDto::Musical { start_raw } => {
                AudioClipTiming::Musical(BeatTime::from_raw(start_raw))
            }
            TimingDto::Frozen {
                reference_start_raw,
                tempo,
            } => {
                let reference = reference_start_raw
                    .parse::<i128>()
                    .map_err(|_| StorageError::Invalid("invalid frozen audio reference start"))?;
                AudioClipTiming::Frozen {
                    reference_start_raw: reference,
                    tempo: Arc::new(tempo.into_model()?),
                }
            }
        };
        let domain = AudioClipDomain {
            content: Arc::new(self.domain.content.into_model(depth)?),
            source_phase: self.domain.source_phase,
            looping: self.domain.looping,
            fade: self.domain.fade.try_into()?,
            fade_clock: match self.domain.fade_clock {
                FadeClockDto::LegacyRoot => AudioClipFadeClock::LegacyRoot,
                FadeClockDto::Outer => AudioClipFadeClock::Outer,
            },
            fade_start: self.domain.fade_start,
            fade_projection: self
                .domain
                .fade_projection
                .map(AudioFadeProjection::try_from)
                .transpose()?,
        };
        Ok(AudioClipEdit {
            repeat_period: self.repeat_period,
            content_view: self
                .content_view
                .map(AudioContentView::try_from)
                .transpose()?,
            processing_projection: self
                .processing_projection
                .map(AudioProcessingProjection::try_from)
                .transpose()?
                .map(Arc::new),
            placement_start_offset: self.placement_start_offset,
            placement_end_offset: self.placement_end_offset,
            domain: Arc::new(domain),
            view_start: self.view_start,
            view_end: self.view_end,
            loop_range: self.loop_range.map(|[start, end]| (start, end)),
            repeat_lead_in: self.repeat_lead_in,
            timing,
            placement: self.placement.map(AudioViewPlacement::from),
        })
    }
}

#[derive(Serialize)]
pub(in super::super) struct AudioClipDtoSer<'a> {
    active: bool,
    name: &'a str,
    flavor: ClipFlavorDto,
    id: u64,
    asset: u64,
    start: u64,
    duration: u64,
    source_offset: u64,
    source_length: u64,
    looping: bool,
    source_phase: u64,
    edit: Option<AudioEditSer<'a>>,
    fade: FadeDto,
    gain_millidb: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct AudioClipDtoDe {
    active: bool,
    name: String,
    flavor: ClipFlavorDto,
    id: u64,
    asset: u64,
    start: u64,
    duration: u64,
    source_offset: u64,
    source_length: u64,
    looping: bool,
    source_phase: u64,
    #[serde(deserialize_with = "required_option")]
    edit: Option<AudioEditDe>,
    fade: FadeDto,
    gain_millidb: i32,
}

impl<'a> AudioClipDtoSer<'a> {
    pub(in super::super) fn from_model(clip: &'a Clip) -> Result<Self, StorageError> {
        Ok(Self {
            active: clip.active(),
            name: clip.name(),
            flavor: clip.flavor().into(),
            id: clip.id().value(),
            asset: clip.asset().value(),
            start: clip.start(),
            duration: clip.duration(),
            source_offset: clip.source_offset(),
            source_length: clip.source_length(),
            looping: clip.looping(),
            source_phase: clip.source_phase(),
            edit: clip
                .audio_edit()
                .map(AudioEditSer::from_model)
                .transpose()?,
            fade: clip.fade().into(),
            gain_millidb: clip.gain().millidb(),
        })
    }
}

impl AudioClipDtoDe {
    pub(in super::super) fn into_snapshot(self) -> Result<ClipSnapshot, StorageError> {
        self.into_snapshot_at_depth(0)
    }

    fn into_snapshot_at_depth(self, depth: usize) -> Result<ClipSnapshot, StorageError> {
        Ok(ClipSnapshot {
            active: self.active,
            name: self.name,
            flavor: self.flavor.into(),
            id: self.id,
            asset: self.asset,
            start: self.start,
            duration: self.duration,
            source_offset: self.source_offset,
            source_length: self.source_length,
            looping: self.looping,
            source_phase: self.source_phase,
            edit: self.edit.map(|e| e.into_model(depth)).transpose()?,
            fade: self.fade.try_into()?,
            gain: ClipGain::new(self.gain_millidb).map_err(invalid)?,
        })
    }
}
