//! Track, Return track, gain automation, and audio asset manifest DTOs.
use super::*;

// ---------------------------------------------------------------------------
// Tracks & Return Tracks
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum TrackKindDto {
    Ordinary,
    Group,
    DrumPad { receive_note: u8, play_note: u8 },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupMuteDto {
    start: u64,
    end: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GainInterpDto {
    Step,
    Linear,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GainPointDto {
    #[serde(deserialize_with = "required_option")]
    incoming_gain: Option<f32>,
    beat_raw: u64,
    gain: f32,
    outgoing: GainInterpDto,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GainTouchContextDto {
    recording_epoch: u64,
    project_generation: u64,
    canonical_revision: u64,
    audio_revision: u64,
    transport_epoch: u64,
    gesture_epoch: u64,
    gesture_serial: u64,
    sample_rate: u32,
    loop_pass: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GainTouchStepDto {
    beat_raw: u64,
    gain: f32,
    origin_beat_raw: u64,
    source_sequence: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GainTouchSpanDto {
    source_start_raw: u64,
    start_raw: u64,
    end_raw: u64,
    context: GainTouchContextDto,
    #[serde(deserialize_with = "read_gain_touch_steps")]
    steps: Vec<GainTouchStepDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SendDto {
    return_track: u64,
    gain: f32,
}

fn read_group_mutes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<GroupMuteDto>, D::Error> {
    bounded(d, MAX_GROUP_OUTPUT_MUTE_RANGES)
}

fn read_tags<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    bounded(d, MAX_TRACK_TAGS)
}

fn read_gain_points<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<GainPointDto>, D::Error> {
    bounded(d, MAX_GAIN_POINTS_PER_TRACK)
}

fn read_gain_touch_spans<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<GainTouchSpanDto>, D::Error> {
    bounded(d, MAX_GAIN_TOUCH_SPANS_PER_TRACK)
}

fn read_gain_touch_steps<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<GainTouchStepDto>, D::Error> {
    bounded(d, MAX_GAIN_TOUCH_STEPS_PER_SPAN)
}

fn read_track_devices<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<DeviceDe<'de>>, D::Error> {
    bounded(d, MAX_DEVICES_PER_TRACK)
}

fn read_sends<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<SendDto>, D::Error> {
    bounded(d, MAX_RETURN_SENDS_PER_TRACK)
}

fn read_audio_clips<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<AudioClipDtoDe>, D::Error> {
    bounded(d, MAX_CLIPS)
}

fn read_midi_clips<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<MidiClipDtoDe>, D::Error> {
    bounded(d, MAX_CLIPS)
}

#[derive(Serialize)]
pub(in super::super) struct TrackSer<'a> {
    id: u64,
    name: &'a str,
    automatic_name: bool,
    retained_source_path: bool,
    kind: TrackKindDto,
    parent_group: Option<u64>,
    color: &'static str,
    tags: Vec<&'a str>,
    group_output_mutes: Vec<GroupMuteDto>,
    gain: f32,
    balance: f32,
    muted: bool,
    soloed: bool,
    gain_envelope: Vec<GainPointDto>,
    gain_touch_spans: Vec<GainTouchSpanDto>,
    gain_touch_epoch: u64,
    devices: Vec<DeviceSer>,
    instrument_device_id: Option<u64>,
    instrument_position: Option<usize>,
    audio_clips: Vec<AudioClipDtoSer<'a>>,
    midi_clips: Vec<MidiClipDtoSer<'a>>,
    sends: Vec<SendDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct TrackDe<'a> {
    id: u64,
    #[serde(borrow)]
    name: Cow<'a, str>,
    automatic_name: bool,
    retained_source_path: bool,
    kind: TrackKindDto,
    #[serde(deserialize_with = "required_option")]
    parent_group: Option<u64>,
    #[serde(borrow)]
    color: Cow<'a, str>,
    #[serde(deserialize_with = "read_tags")]
    tags: Vec<String>,
    #[serde(deserialize_with = "read_group_mutes")]
    group_output_mutes: Vec<GroupMuteDto>,
    gain: f32,
    balance: f32,
    muted: bool,
    soloed: bool,
    #[serde(deserialize_with = "read_gain_points")]
    gain_envelope: Vec<GainPointDto>,
    #[serde(deserialize_with = "read_gain_touch_spans")]
    gain_touch_spans: Vec<GainTouchSpanDto>,
    gain_touch_epoch: u64,
    #[serde(borrow, deserialize_with = "read_track_devices")]
    devices: Vec<DeviceDe<'a>>,
    #[serde(deserialize_with = "required_option")]
    instrument_device_id: Option<u64>,
    #[serde(deserialize_with = "required_option")]
    instrument_position: Option<usize>,
    #[serde(deserialize_with = "read_audio_clips")]
    audio_clips: Vec<AudioClipDtoDe>,
    #[serde(deserialize_with = "read_midi_clips")]
    midi_clips: Vec<MidiClipDtoDe>,
    #[serde(deserialize_with = "read_sends")]
    sends: Vec<SendDto>,
}

impl<'a> TrackSer<'a> {
    pub(in super::super) fn from_model(
        project: &'a Project,
        track: &'a Track,
    ) -> Result<Self, StorageError> {
        let lane = track.gain_lane();
        Ok(Self {
            id: track.id().value(),
            name: track.name(),
            automatic_name: track.name_is_automatic(),
            retained_source_path: track.retained_source_path(),
            kind: match track.kind() {
                TrackKind::Ordinary => TrackKindDto::Ordinary,
                TrackKind::Group => TrackKindDto::Group,
                TrackKind::DrumPad {
                    receive_note,
                    play_note,
                } => TrackKindDto::DrumPad {
                    receive_note,
                    play_note,
                },
            },
            parent_group: track.parent_group().map(TrackId::value),
            color: track.color().key(),
            tags: track.tags().iter().map(|t| t.as_str()).collect(),
            group_output_mutes: track
                .group_output_mutes()
                .iter()
                .map(|r| GroupMuteDto {
                    start: r.start(),
                    end: r.end(),
                })
                .collect(),
            gain: track.gain(),
            balance: track.balance(),
            muted: track.muted(),
            soloed: track.soloed(),
            gain_envelope: lane
                .base()
                .iter()
                .map(|p| GainPointDto {
                    incoming_gain: p.incoming_gain,
                    beat_raw: p.beat.raw(),
                    gain: p.gain,
                    outgoing: match p.outgoing {
                        GainInterpolation::Step => GainInterpDto::Step,
                        GainInterpolation::Linear => GainInterpDto::Linear,
                    },
                })
                .collect(),
            gain_touch_spans: lane
                .spans()
                .iter()
                .map(|s| GainTouchSpanDto {
                    source_start_raw: s.source_start.raw(),
                    start_raw: s.start.raw(),
                    end_raw: s.end.raw(),
                    context: GainTouchContextDto {
                        recording_epoch: s.context.recording_epoch,
                        project_generation: s.context.project_generation,
                        canonical_revision: s.context.canonical_revision,
                        audio_revision: s.context.audio_revision,
                        transport_epoch: s.context.transport_epoch,
                        gesture_epoch: s.context.gesture_epoch,
                        gesture_serial: s.context.gesture_serial,
                        sample_rate: s.context.sample_rate,
                        loop_pass: s.context.loop_pass,
                    },
                    steps: s
                        .steps
                        .iter()
                        .map(|step| GainTouchStepDto {
                            beat_raw: step.beat.raw(),
                            gain: step.gain,
                            origin_beat_raw: step.origin_beat.raw(),
                            source_sequence: step.source_sequence,
                        })
                        .collect(),
                })
                .collect(),
            gain_touch_epoch: lane.recording_epoch(),
            devices: track
                .devices()
                .iter()
                .map(DeviceSer::from_model)
                .collect::<Result<Vec<_>, _>>()?,
            instrument_device_id: track.instrument().map(|d| d.id().value()),
            instrument_position: track.instrument_position(),
            audio_clips: track
                .clips()
                .iter()
                .map(AudioClipDtoSer::from_model)
                .collect::<Result<Vec<_>, _>>()?,
            midi_clips: track
                .midi_clips()
                .iter()
                .map(|clip| {
                    let aliased = project.clip_alias(clip.id()).is_some();
                    MidiClipDtoSer::from_model(clip, aliased)
                })
                .collect(),
            sends: track
                .sends()
                .iter()
                .map(|s| SendDto {
                    return_track: s.return_track().value(),
                    gain: s.gain(),
                })
                .collect(),
        })
    }
}

impl TrackDe<'_> {
    pub(in super::super) fn into_snapshot(
        self,
        source_instruments: &BTreeMap<u64, DeviceSnapshot>,
    ) -> Result<(TrackSnapshot, bool, bool), StorageError> {
        let instrument = match self.instrument_device_id {
            Some(id) => {
                let source = source_instruments.get(&id).ok_or(StorageError::Invalid(
                    "track instrument has no retained source",
                ))?;
                Some(DeviceSnapshot {
                    modulation: DeviceModulation::default(),
                    parent: source.parent,
                    automation: Vec::new(),
                    comparison: source.comparison.clone(),
                    id: source.id,
                    bypassed: source.bypassed,
                    state: source.state.clone(),
                })
            }
            None => None,
        };
        let group_output_mutes = self
            .group_output_mutes
            .into_iter()
            .map(|r| GroupOutputMuteRange::new(r.start, r.end).map_err(invalid))
            .collect::<Result<Vec<_>, _>>()?;
        let gain_envelope = self
            .gain_envelope
            .into_iter()
            .map(|p| GainPoint {
                incoming_gain: p.incoming_gain,
                beat: BeatTime::from_raw(p.beat_raw),
                gain: p.gain,
                outgoing: match p.outgoing {
                    GainInterpDto::Step => GainInterpolation::Step,
                    GainInterpDto::Linear => GainInterpolation::Linear,
                },
            })
            .collect();
        let gain_touch_spans = self
            .gain_touch_spans
            .into_iter()
            .map(|s| GainTouchSpan {
                source_start: BeatTime::from_raw(s.source_start_raw),
                start: BeatTime::from_raw(s.start_raw),
                end: BeatTime::from_raw(s.end_raw),
                context: GainTouchContext {
                    recording_epoch: s.context.recording_epoch,
                    project_generation: s.context.project_generation,
                    canonical_revision: s.context.canonical_revision,
                    audio_revision: s.context.audio_revision,
                    transport_epoch: s.context.transport_epoch,
                    gesture_epoch: s.context.gesture_epoch,
                    gesture_serial: s.context.gesture_serial,
                    sample_rate: s.context.sample_rate,
                    loop_pass: s.context.loop_pass,
                },
                steps: s
                    .steps
                    .into_iter()
                    .map(|step| GainTouchStep {
                        beat: BeatTime::from_raw(step.beat_raw),
                        gain: step.gain,
                        origin_beat: BeatTime::from_raw(step.origin_beat_raw),
                        source_sequence: step.source_sequence,
                    })
                    .collect(),
            })
            .collect();
        let snapshot = TrackSnapshot {
            group_output_mutes,
            tags: self.tags,
            kind: match self.kind {
                TrackKindDto::Ordinary => TrackKind::Ordinary,
                TrackKindDto::Group => TrackKind::Group,
                TrackKindDto::DrumPad {
                    receive_note,
                    play_note,
                } => TrackKind::DrumPad {
                    receive_note,
                    play_note,
                },
            },
            parent_group: self.parent_group,
            color: ElementColor::from_key(self.color.as_ref()).map_err(invalid)?,
            gain_envelope,
            gain_touch_spans,
            gain_touch_epoch: self.gain_touch_epoch,
            id: self.id,
            name: self.name.into_owned(),
            gain: self.gain,
            balance: self.balance,
            muted: self.muted,
            soloed: self.soloed,
            devices: self
                .devices
                .into_iter()
                .map(DeviceDe::into_snapshot)
                .collect::<Result<Vec<_>, _>>()?,
            instrument,
            instrument_position: self.instrument_position,
            content: TrackContentSnapshot::Hybrid {
                audio_clips: self
                    .audio_clips
                    .into_iter()
                    .map(AudioClipDtoDe::into_snapshot)
                    .collect::<Result<Vec<_>, _>>()?,
                midi_clips: self
                    .midi_clips
                    .into_iter()
                    .map(MidiClipDtoDe::into_snapshot)
                    .collect::<Result<Vec<_>, _>>()?,
            },
            sends: self
                .sends
                .into_iter()
                .map(|s| SendLevelSnapshot {
                    return_track: s.return_track,
                    gain: s.gain,
                })
                .collect(),
        };
        Ok((snapshot, self.automatic_name, self.retained_source_path))
    }
}

#[derive(Serialize)]
pub(in super::super) struct ReturnTrackSer<'a> {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pre_fader: bool,
    id: u64,
    name: &'a str,
    gain: f32,
    muted: bool,
    devices: Vec<DeviceSer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct ReturnTrackDe<'a> {
    #[serde(default, deserialize_with = "read_pre_fader")]
    pub(in super::super) pre_fader: bool,
    id: u64,
    #[serde(borrow)]
    name: Cow<'a, str>,
    gain: f32,
    muted: bool,
    #[serde(borrow, deserialize_with = "read_track_devices")]
    devices: Vec<DeviceDe<'a>>,
}

// The only valid explicit marker is true. Omission is the historical post tap.
fn read_pre_fader<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    if bool::deserialize(d)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom("invalid pre-fader marker"))
    }
}

impl<'a> ReturnTrackSer<'a> {
    pub(in super::super) fn from_model(track: &'a ReturnTrack) -> Result<Self, StorageError> {
        Ok(Self {
            pre_fader: track.pre_fader(),
            id: track.id().value(),
            name: track.name(),
            gain: track.gain(),
            muted: track.muted(),
            devices: track
                .devices()
                .iter()
                .map(DeviceSer::from_model)
                .collect::<Result<Vec<_>, _>>()?,
        })
    }
}

impl ReturnTrackDe<'_> {
    pub(in super::super) fn into_snapshot(self) -> Result<ReturnTrackSnapshot, StorageError> {
        Ok(ReturnTrackSnapshot {
            pre_fader: self.pre_fader,
            id: self.id,
            name: self.name.into_owned(),
            gain: self.gain,
            muted: self.muted,
            devices: self
                .devices
                .into_iter()
                .map(DeviceDe::into_snapshot)
                .collect::<Result<Vec<_>, _>>()?,
        })
    }
}

// ---------------------------------------------------------------------------
// Assets, Routing, Sections, Locators, Tuning, Provenance, Timebase
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalSourceDto {
    law_version: u32,
    content_digest: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceFingerprintDto {
    byte_len: u64,
    sha256: [u8; 32],
}

impl SourceFingerprintDto {
    fn into_model(self) -> Result<hex_project::AssetFingerprint, StorageError> {
        hex_project::AssetFingerprint::new(self.byte_len, self.sha256).map_err(invalid)
    }
}

fn read_source_fingerprint<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<SourceFingerprintDto>, D::Error> {
    SourceFingerprintDto::deserialize(deserializer).map(Some)
}

#[derive(Serialize)]
pub(in super::super) struct AssetSer<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    source_fingerprint: Option<SourceFingerprintDto>,
    original_source: Option<OriginalSourceDto>,
    id: u64,
    path: &'a str,
    source_sample_rate: u32,
    source_frames: u64,
    playback_frames: u64,
    conversion_version: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct AssetDe<'a> {
    #[serde(default, deserialize_with = "read_source_fingerprint")]
    source_fingerprint: Option<SourceFingerprintDto>,
    #[serde(deserialize_with = "required_option")]
    original_source: Option<OriginalSourceDto>,
    id: u64,
    #[serde(borrow)]
    path: Cow<'a, str>,
    source_sample_rate: u32,
    source_frames: u64,
    playback_frames: u64,
    conversion_version: u32,
}

impl<'a> AssetSer<'a> {
    pub(in super::super) fn from_model(asset: &'a Asset) -> Result<Self, StorageError> {
        let path = asset.path().to_str().ok_or(StorageError::Invalid(
            "project path is not utf-8; refusing lossy serialization",
        ))?;
        Ok(Self {
            source_fingerprint: asset
                .source_fingerprint()
                .map(|value| SourceFingerprintDto {
                    byte_len: value.byte_len(),
                    sha256: value.sha256(),
                }),
            original_source: asset.original_source().map(|s| OriginalSourceDto {
                law_version: s.law_version(),
                content_digest: s.content_digest(),
            }),
            id: asset.id().value(),
            path,
            source_sample_rate: asset.source_sample_rate(),
            source_frames: asset.source_frames(),
            playback_frames: asset.playback_frames(),
            conversion_version: asset.conversion_version(),
        })
    }
}

impl AssetDe<'_> {
    pub(in super::super::super) fn has_source_fingerprint(&self) -> bool {
        self.source_fingerprint.is_some()
    }

    pub(in super::super) fn into_snapshot(self) -> Result<AssetSnapshot, StorageError> {
        let original_source = self
            .original_source
            .map(|s| OriginalSourceFacts::new(s.law_version, s.content_digest).map_err(invalid))
            .transpose()?;
        Ok(AssetSnapshot {
            original_source,
            source_fingerprint: self
                .source_fingerprint
                .map(SourceFingerprintDto::into_model)
                .transpose()?,
            id: self.id,
            path: PathBuf::from(self.path.into_owned()),
            source_sample_rate: self.source_sample_rate,
            source_frames: self.source_frames,
            playback_frames: self.playback_frames,
            conversion_version: self.conversion_version,
        })
    }
}
