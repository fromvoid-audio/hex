use super::*;

pub(super) fn read_pattern_mode<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    if !bool::deserialize(d)? {
        return Err(serde::de::Error::custom("omit piano roll mode"));
    }
    Ok(true)
}

pub(super) fn read_pattern_lengths<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<(u8, u16)>, D::Error> {
    let lengths = bounded(d, 128)?;
    if lengths.is_empty() {
        return Err(serde::de::Error::custom("omit empty midi pattern lengths"));
    }
    Ok(lengths)
}

// ---------------------------------------------------------------------------
// MIDI clips, notes, volume curves
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum OneShotBoundaryDto {
    SourceEnd,
    LoopEnd,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MidiVolumePointDto {
    beat_raw: u64,
    incoming: f64,
    value: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MidiVolumeDto {
    clip_gain_millidb: i32,
    #[serde(deserialize_with = "read_midi_volume_points")]
    points: Vec<MidiVolumePointDto>,
}

fn read_midi_volume_points<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<MidiVolumePointDto>, D::Error> {
    bounded(d, MAX_MIDI_VOLUME_POINTS_PER_CLIP)
}

impl From<&MidiClipVolume> for MidiVolumeDto {
    fn from(v: &MidiClipVolume) -> Self {
        Self {
            clip_gain_millidb: v.clip_gain().millidb(),
            points: v
                .points()
                .iter()
                .map(|p| MidiVolumePointDto {
                    beat_raw: p.beat.raw(),
                    incoming: p.incoming.linear(),
                    value: p.value.linear(),
                })
                .collect(),
        }
    }
}

impl MidiVolumeDto {
    pub(super) fn into_model(
        self,
        source_length: BeatTime,
    ) -> Result<MidiClipVolume, StorageError> {
        let clip_gain = ClipGain::new(self.clip_gain_millidb).map_err(invalid)?;
        let points = self
            .points
            .into_iter()
            .map(|p| {
                Ok(MidiClipVolumePoint {
                    beat: BeatTime::from_raw(p.beat_raw),
                    incoming: MidiClipGain::new(p.incoming).map_err(invalid)?,
                    value: MidiClipGain::new(p.value).map_err(invalid)?,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let volume = MidiClipVolume::new(points, source_length).map_err(invalid)?;
        Ok(volume.with_clip_gain(clip_gain))
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteExpressionDto {
    #[serde(default)]
    pitch_offset_cents: i16,
    #[serde(default)]
    timbre: u8,
    #[serde(default)]
    pressure: u8,
}

impl NoteExpressionDto {
    fn is_default(&self) -> bool {
        self.pitch_offset_cents == 0 && self.timbre == 0 && self.pressure == 0
    }
}

impl From<hex_project::NoteExpression> for NoteExpressionDto {
    fn from(expr: hex_project::NoteExpression) -> Self {
        Self {
            pitch_offset_cents: expr.pitch_offset_cents,
            timbre: expr.timbre,
            pressure: expr.pressure,
        }
    }
}

impl From<NoteExpressionDto> for hex_project::NoteExpression {
    fn from(dto: NoteExpressionDto) -> Self {
        Self {
            pitch_offset_cents: dto.pitch_offset_cents,
            timbre: dto.timbre,
            pressure: dto.pressure,
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteExpressionPointDto {
    offset_raw: u64,
    pitch_offset_cents: i16,
    timbre: u8,
    pressure: u8,
}

impl From<&hex_project::NoteExpressionPoint> for NoteExpressionPointDto {
    fn from(p: &hex_project::NoteExpressionPoint) -> Self {
        Self {
            offset_raw: p.offset.raw(),
            pitch_offset_cents: p.pitch_offset_cents,
            timbre: p.timbre,
            pressure: p.pressure,
        }
    }
}

impl From<NoteExpressionPointDto> for hex_project::NoteExpressionPoint {
    fn from(p: NoteExpressionPointDto) -> Self {
        Self {
            offset: BeatTime::from_raw(p.offset_raw),
            pitch_offset_cents: p.pitch_offset_cents,
            timbre: p.timbre,
            pressure: p.pressure,
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum MidiLaneKindDto {
    ControlChange { cc: u8 },
    PitchBend,
}

impl From<hex_project::MidiLaneKind> for MidiLaneKindDto {
    fn from(kind: hex_project::MidiLaneKind) -> Self {
        match kind {
            hex_project::MidiLaneKind::ControlChange(cc) => Self::ControlChange { cc },
            hex_project::MidiLaneKind::PitchBend => Self::PitchBend,
        }
    }
}

impl From<MidiLaneKindDto> for hex_project::MidiLaneKind {
    fn from(dto: MidiLaneKindDto) -> Self {
        match dto {
            MidiLaneKindDto::ControlChange { cc } => Self::ControlChange(cc),
            MidiLaneKindDto::PitchBend => Self::PitchBend,
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MidiLanePointDto {
    beat_raw: u64,
    channel: u8,
    value: i16,
}

impl From<&hex_project::MidiLanePoint> for MidiLanePointDto {
    fn from(p: &hex_project::MidiLanePoint) -> Self {
        Self {
            beat_raw: p.beat.raw(),
            channel: p.channel,
            value: p.value,
        }
    }
}

impl From<MidiLanePointDto> for hex_project::MidiLanePoint {
    fn from(p: MidiLanePointDto) -> Self {
        Self {
            beat: BeatTime::from_raw(p.beat_raw),
            channel: p.channel,
            value: p.value,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MidiExpressionLaneDto {
    kind: MidiLaneKindDto,
    #[serde(deserialize_with = "read_expression_points")]
    points: Vec<MidiLanePointDto>,
}

impl From<&hex_project::MidiExpressionLane> for MidiExpressionLaneDto {
    fn from(lane: &hex_project::MidiExpressionLane) -> Self {
        Self {
            kind: lane.kind.into(),
            points: lane.points.iter().map(MidiLanePointDto::from).collect(),
        }
    }
}

impl From<MidiExpressionLaneDto> for hex_project::MidiExpressionLane {
    fn from(dto: MidiExpressionLaneDto) -> Self {
        Self {
            kind: dto.kind.into(),
            points: dto
                .points
                .into_iter()
                .map(hex_project::MidiLanePoint::from)
                .collect(),
        }
    }
}

fn read_note_expression_points<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<NoteExpressionPointDto>, D::Error> {
    bounded(d, hex_project::MAX_NOTE_EXPRESSION_POINTS)
}

fn read_expression_points<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<MidiLanePointDto>, D::Error> {
    bounded(d, hex_project::MAX_MIDI_EXPRESSION_POINTS)
}

pub(super) fn read_expression_lanes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<MidiExpressionLaneDto>, D::Error> {
    bounded(d, hex_project::MAX_MIDI_CC_LANES)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct MidiNoteDto {
    id: u64,
    active: bool,
    start_raw: u64,
    duration_raw: u64,
    pitch: u8,
    channel: u8,
    velocity: u8,
    #[serde(default, skip_serializing_if = "NoteExpressionDto::is_default")]
    expression: NoteExpressionDto,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "read_note_expression_points"
    )]
    expression_points: Vec<NoteExpressionPointDto>,
}

pub(super) fn read_notes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<MidiNoteDto>, D::Error> {
    bounded(d, midi_note_capacity())
}

impl From<&MidiNote> for MidiNoteDto {
    fn from(n: &MidiNote) -> Self {
        Self {
            id: n.id().value(),
            active: n.active(),
            start_raw: n.start().raw(),
            duration_raw: n.duration().raw(),
            pitch: n.pitch(),
            channel: n.channel(),
            velocity: n.velocity(),
            expression: n.expression().into(),
            expression_points: n
                .expression_points()
                .iter()
                .map(NoteExpressionPointDto::from)
                .collect(),
        }
    }
}

impl From<&MidiNoteSnapshot> for MidiNoteDto {
    fn from(n: &MidiNoteSnapshot) -> Self {
        Self {
            id: n.id,
            active: n.active,
            start_raw: n.start_raw,
            duration_raw: n.duration_raw,
            pitch: n.pitch,
            channel: n.channel,
            velocity: n.velocity,
            expression: n.expression.into(),
            expression_points: n
                .expression_points
                .iter()
                .map(NoteExpressionPointDto::from)
                .collect(),
        }
    }
}

impl From<MidiNoteDto> for MidiNoteSnapshot {
    fn from(n: MidiNoteDto) -> Self {
        Self {
            id: n.id,
            active: n.active,
            start_raw: n.start_raw,
            duration_raw: n.duration_raw,
            pitch: n.pitch,
            channel: n.channel,
            velocity: n.velocity,
            expression: n.expression.into(),
            expression_points: n
                .expression_points
                .into_iter()
                .map(hex_project::NoteExpressionPoint::from)
                .collect(),
        }
    }
}

#[derive(Serialize)]
pub(in super::super) struct MidiClipDtoSer<'a> {
    content_view: Option<ContentWindowDto>,
    active: bool,
    playback_offset_raw: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pattern_mode: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    generator: Option<super::generator::GeneratorDto>,
    #[serde(skip_serializing_if = "<[(u8, u16)]>::is_empty")]
    pattern_lengths: &'a [(u8, u16)],
    one_shot_boundary: OneShotBoundaryDto,
    volume: MidiVolumeDto,
    name: &'a str,
    flavor: ClipFlavorDto,
    id: u64,
    start_raw: u64,
    length_raw: u64,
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
pub(in super::super) struct MidiClipDtoDe {
    #[serde(deserialize_with = "required_option")]
    content_view: Option<ContentWindowDto>,
    active: bool,
    playback_offset_raw: u64,
    #[serde(default, deserialize_with = "super::midi::read_pattern_mode")]
    pattern_mode: bool,
    #[serde(default, deserialize_with = "super::generator::read")]
    generator: Option<super::generator::GeneratorDto>,
    #[serde(default, deserialize_with = "super::midi::read_pattern_lengths")]
    pattern_lengths: Vec<(u8, u16)>,
    one_shot_boundary: OneShotBoundaryDto,
    volume: MidiVolumeDto,
    name: String,
    flavor: ClipFlavorDto,
    id: u64,
    start_raw: u64,
    length_raw: u64,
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

impl<'a> MidiClipDtoSer<'a> {
    pub(in super::super) fn from_model(clip: &'a MidiClip, aliased: bool) -> Self {
        let source = clip.source();
        Self {
            content_view: clip.content_view().map(ContentWindowDto::from),
            active: clip.active(),
            playback_offset_raw: clip.playback_offset().raw(),
            pattern_mode: source.pattern_mode(),
            generator: source.generator().map(Into::into),
            pattern_lengths: source.pattern_lengths(),
            one_shot_boundary: match source.one_shot_boundary() {
                MidiOneShotBoundary::SourceEnd => OneShotBoundaryDto::SourceEnd,
                MidiOneShotBoundary::LoopEnd => OneShotBoundaryDto::LoopEnd,
            },
            volume: clip.volume().into(),
            name: clip.name(),
            flavor: clip.flavor().into(),
            id: clip.id().value(),
            start_raw: clip.start().raw(),
            length_raw: clip.length().raw(),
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

impl MidiClipDtoDe {
    pub(in super::super) fn into_snapshot(self) -> Result<MidiClipSnapshot, StorageError> {
        let source_length = BeatTime::from_raw(self.source_length_raw);
        Ok(MidiClipSnapshot {
            content_view: self.content_view.map(ContentWindow::try_from).transpose()?,
            active: self.active,
            playback_offset_raw: self.playback_offset_raw,
            pattern_mode: self.pattern_mode,
            generator: self.generator.map(Into::into),
            pattern_lengths: self.pattern_lengths,
            one_shot_boundary: match self.one_shot_boundary {
                OneShotBoundaryDto::SourceEnd => MidiOneShotBoundary::SourceEnd,
                OneShotBoundaryDto::LoopEnd => MidiOneShotBoundary::LoopEnd,
            },
            volume: self.volume.into_model(source_length)?,
            name: self.name,
            flavor: self.flavor.into(),
            id: self.id,
            start_raw: self.start_raw,
            length_raw: self.length_raw,
            source_length_raw: self.source_length_raw,
            source_start_raw: self.source_start_raw,
            loop_start_raw: self.loop_start_raw,
            loop_end_raw: self.loop_end_raw,
            looping: self.looping,
            notes: self.notes.into_iter().map(MidiNoteSnapshot::from).collect(),
            expression_lanes: self
                .expression_lanes
                .into_iter()
                .map(hex_project::MidiExpressionLane::from)
                .collect(),
        })
    }
}
