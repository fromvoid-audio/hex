//! Routing feed/sidechain/output, section, locator, tuning, provenance, loop, tempo, and meter DTOs.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct ReturnFeedDto {
    id: u64,
    source: u64,
    destination: u64,
    gain: f32,
}

impl From<&ReturnFeed> for ReturnFeedDto {
    fn from(f: &ReturnFeed) -> Self {
        Self {
            id: f.id().value(),
            source: f.source().value(),
            destination: f.destination().value(),
            gain: f.gain(),
        }
    }
}

impl From<ReturnFeedDto> for ReturnFeedSnapshot {
    fn from(f: ReturnFeedDto) -> Self {
        Self {
            id: f.id,
            source: f.source,
            destination: f.destination,
            gain: f.gain,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RoutingOwnerDto {
    Track { id: u64 },
    Return { id: u64 },
    Main,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct AudioFeedDto {
    id: u64,
    source: RoutingOwnerDto,
    destination: u64,
    gain: f32,
}

impl From<&AudioFeed> for AudioFeedDto {
    fn from(f: &AudioFeed) -> Self {
        Self {
            id: f.id().value(),
            source: match f.source() {
                RoutingOwner::Track(id) => RoutingOwnerDto::Track { id: id.value() },
                RoutingOwner::Return(id) => RoutingOwnerDto::Return { id: id.value() },
                RoutingOwner::Main => RoutingOwnerDto::Main,
            },
            destination: f.destination().value(),
            gain: f.gain(),
        }
    }
}

impl From<AudioFeedDto> for AudioFeedSnapshot {
    fn from(f: AudioFeedDto) -> Self {
        Self {
            id: f.id,
            source: match f.source {
                RoutingOwnerDto::Track { id } => RoutingOwner::track_from_raw(id),
                RoutingOwnerDto::Return { id } => RoutingOwner::return_from_raw(id),
                RoutingOwnerDto::Main => RoutingOwner::Main,
            },
            destination: f.destination,
            gain: f.gain,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct MidiRouteDto {
    id: u64,
    source: u64,
    destination: u64,
}

impl From<&MidiRoute> for MidiRouteDto {
    fn from(r: &MidiRoute) -> Self {
        Self {
            id: r.id().value(),
            source: r.source().value(),
            destination: r.destination().value(),
        }
    }
}

impl From<MidiRouteDto> for MidiRouteSnapshot {
    fn from(r: MidiRouteDto) -> Self {
        Self {
            id: r.id,
            source: r.source,
            destination: r.destination,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct SidechainDto {
    device: u64,
    source: u64,
}

impl From<&SidechainRoute> for SidechainDto {
    fn from(r: &SidechainRoute) -> Self {
        Self {
            device: r.device.value(),
            source: r.source.value(),
        }
    }
}

impl From<SidechainDto> for SidechainRouteSnapshot {
    fn from(r: SidechainDto) -> Self {
        Self {
            device: r.device,
            source: r.source,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DeviceOutputRouteDto {
    device: u64,
    bus_index: u16,
    destination: RoutingOwnerDto,
}

impl From<&DeviceOutputRoute> for DeviceOutputRouteDto {
    fn from(r: &DeviceOutputRoute) -> Self {
        Self {
            device: r.device.value(),
            bus_index: r.bus_index,
            destination: match r.destination {
                DeviceOutputDestination::Track(id) => RoutingOwnerDto::Track { id: id.value() },
                DeviceOutputDestination::Return(id) => RoutingOwnerDto::Return { id: id.value() },
                DeviceOutputDestination::Main => RoutingOwnerDto::Main,
            },
        }
    }
}

impl From<DeviceOutputRouteDto> for DeviceOutputRouteSnapshot {
    fn from(r: DeviceOutputRouteDto) -> Self {
        Self {
            device: r.device,
            bus_index: r.bus_index,
            destination: match r.destination {
                RoutingOwnerDto::Track { id } => RoutingOwner::track_from_raw(id),
                RoutingOwnerDto::Return { id } => RoutingOwner::return_from_raw(id),
                RoutingOwnerDto::Main => RoutingOwner::Main,
            },
        }
    }
}

#[derive(Serialize)]
pub(in super::super) struct SectionSer<'a> {
    id: u64,
    name: &'a str,
    color: &'static str,
    start_raw: u64,
    end_raw: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    linked_scene_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct SectionDe<'a> {
    id: u64,
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(borrow)]
    color: Cow<'a, str>,
    start_raw: u64,
    end_raw: u64,
    #[serde(default)]
    pub(in super::super) linked_scene_id: Option<u64>,
}

impl<'a> From<&'a ArrangementSection> for SectionSer<'a> {
    fn from(s: &'a ArrangementSection) -> Self {
        Self {
            id: s.id().value(),
            name: s.name(),
            color: s.color().key(),
            start_raw: s.start().raw(),
            end_raw: s.end().raw(),
            linked_scene_id: s.linked_scene().map(hex_project::SceneId::value),
        }
    }
}

impl SectionDe<'_> {
    pub(in super::super) fn into_snapshot(
        self,
    ) -> Result<ArrangementSectionSnapshot, StorageError> {
        Ok(ArrangementSectionSnapshot {
            id: self.id,
            name: self.name.into_owned(),
            color: ElementColor::from_key(self.color.as_ref()).map_err(invalid)?,
            start: BeatTime::from_raw(self.start_raw),
            end: BeatTime::from_raw(self.end_raw),
            linked_scene: self.linked_scene_id,
        })
    }
}

#[derive(Serialize)]
pub(in super::super) struct LocatorSer<'a> {
    id: u64,
    frame: u64,
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<ReviewDto<'a>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewDto<'a> {
    #[serde(borrow)]
    text: Cow<'a, str>,
    resolved: bool,
}
fn present_review<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<ReviewDto<'de>>, D::Error> {
    ReviewDto::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct LocatorDe<'a> {
    #[serde(default, borrow, deserialize_with = "present_review")]
    review: Option<ReviewDto<'a>>,
    id: u64,
    frame: u64,
    #[serde(borrow, deserialize_with = "required_option")]
    name: Option<Cow<'a, str>>,
}

impl<'a> From<&'a ArrangementLocator> for LocatorSer<'a> {
    fn from(l: &'a ArrangementLocator) -> Self {
        Self {
            id: l.id().value(),
            frame: l.frame(),
            name: l.name(),
            review: l.review().map(|r| ReviewDto {
                text: Cow::Borrowed(&r.text),
                resolved: r.resolved,
            }),
        }
    }
}

impl From<LocatorDe<'_>> for ArrangementLocatorSnapshot {
    fn from(l: LocatorDe<'_>) -> Self {
        Self {
            id: l.id,
            frame: l.frame,
            name: l.name.map(Cow::into_owned),
            review: l.review.map(|r| hex_project::LocatorReview {
                text: r.text.into_owned(),
                resolved: r.resolved,
            }),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct TuningDto {
    enabled: bool,
    scale: ScaleDto,
    audition: AuditionDto,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScaleDto {
    count: usize,
    #[serde(deserialize_with = "read_cents")]
    cents: Vec<f32>,
    root_key: u8,
    root_hz: f64,
    root_degree: usize,
    period_cents: f32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditionDto {
    waveform: WaveformDto,
    level: f32,
    attack_ms: f32,
    release_ms: f32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WaveformDto {
    Triangle,
    Square,
    Saw,
}

fn read_cents<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<f32>, D::Error> {
    let values = bounded(d, 48)?;
    if values.len() != 48 {
        return Err(serde::de::Error::custom("tuning requires 48 degree values"));
    }
    Ok(values)
}

impl From<ProjectTuning> for TuningDto {
    fn from(tuning: ProjectTuning) -> Self {
        let scale = tuning.scale();
        let audition = tuning.audition();
        Self {
            enabled: tuning.enabled(),
            scale: ScaleDto {
                count: scale.count(),
                cents: scale.cents().to_vec(),
                root_key: scale.root_key(),
                root_hz: scale.root_hz(),
                root_degree: scale.root_degree(),
                period_cents: scale.period_cents(),
            },
            audition: AuditionDto {
                waveform: match audition.waveform() {
                    Waveform::Triangle => WaveformDto::Triangle,
                    Waveform::Square => WaveformDto::Square,
                    Waveform::Saw => WaveformDto::Saw,
                },
                level: audition.level(),
                attack_ms: audition.attack_ms(),
                release_ms: audition.release_ms(),
            },
        }
    }
}

impl TuningDto {
    pub(in super::super) fn into_model(self) -> Result<ProjectTuning, StorageError> {
        let cents: [f32; 48] = self
            .scale
            .cents
            .try_into()
            .map_err(|_| StorageError::Invalid("tuning requires 48 degree values"))?;
        let scale = Scale::new(
            self.scale.count,
            cents,
            self.scale.root_key,
            self.scale.root_hz,
            self.scale.root_degree,
            self.scale.period_cents,
        )
        .map_err(|e| StorageError::Invalid(e.0))?;
        let audition = Audition::new(
            match self.audition.waveform {
                WaveformDto::Triangle => Waveform::Triangle,
                WaveformDto::Square => Waveform::Square,
                WaveformDto::Saw => Waveform::Saw,
            },
            self.audition.level,
            self.audition.attack_ms,
            self.audition.release_ms,
        )
        .map_err(|e| StorageError::Invalid(e.0))?;
        ProjectTuning::new(self.enabled, scale, audition).map_err(|e| StorageError::Invalid(e.0))
    }
}

#[derive(Serialize)]
pub(in super::super) struct ProvenanceSer<'a> {
    kind: &'a str,
    version: u32,
    adapter_version: u32,
    original_bytes: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct ProvenanceDe<'a> {
    #[serde(borrow)]
    kind: Cow<'a, str>,
    version: u32,
    adapter_version: u32,
    #[serde(borrow)]
    original_bytes: Cow<'a, str>,
}

impl<'a> From<&'a ImportProvenance> for ProvenanceSer<'a> {
    fn from(p: &'a ImportProvenance) -> Self {
        Self {
            kind: p.kind(),
            version: p.version(),
            adapter_version: p.adapter_version(),
            original_bytes: STANDARD.encode(p.original_bytes()),
        }
    }
}

impl ProvenanceDe<'_> {
    pub(in super::super) fn into_model(self) -> Result<ImportProvenance, StorageError> {
        if self.original_bytes.len() > MAX_IMPORT_DOCUMENT_BYTES.div_ceil(3) * 4 {
            return Err(StorageError::Invalid("import provenance exceeds limit"));
        }
        let bytes = STANDARD
            .decode(self.original_bytes.as_bytes())
            .map_err(|_| StorageError::Invalid("invalid base64 import provenance"))?;
        ImportProvenance::new(
            self.kind.as_ref(),
            self.version,
            self.adapter_version,
            bytes,
        )
        .map_err(invalid)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in super::super) enum SampleRateModeDto {
    Fixed,
    FollowInterface,
}

impl From<SampleRateMode> for SampleRateModeDto {
    fn from(mode: SampleRateMode) -> Self {
        match mode {
            SampleRateMode::Fixed => Self::Fixed,
            SampleRateMode::FollowInterface => Self::FollowInterface,
        }
    }
}

impl From<SampleRateModeDto> for SampleRateMode {
    fn from(mode: SampleRateModeDto) -> Self {
        match mode {
            SampleRateModeDto::Fixed => Self::Fixed,
            SampleRateModeDto::FollowInterface => Self::FollowInterface,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct LoopRegionDto {
    start: u64,
    end: u64,
    enabled: bool,
}

impl From<LoopRegion> for LoopRegionDto {
    fn from(r: LoopRegion) -> Self {
        Self {
            start: r.start(),
            end: r.end(),
            enabled: r.enabled(),
        }
    }
}

impl TryFrom<LoopRegionDto> for LoopRegion {
    type Error = StorageError;
    fn try_from(r: LoopRegionDto) -> Result<Self, StorageError> {
        LoopRegion::new(r.start, r.end, r.enabled).map_err(invalid)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct TempoPointDto {
    beat_raw: u64,
    micro_bpm: u32,
}

impl From<&TempoPoint> for TempoPointDto {
    fn from(p: &TempoPoint) -> Self {
        Self {
            beat_raw: p.beat().raw(),
            micro_bpm: p.tempo().micro_bpm(),
        }
    }
}

impl TryFrom<TempoPointDto> for TempoPoint {
    type Error = StorageError;
    fn try_from(p: TempoPointDto) -> Result<Self, StorageError> {
        let tempo = Tempo::new(p.micro_bpm).map_err(invalid)?;
        Ok(TempoPoint::new(BeatTime::from_raw(p.beat_raw), tempo))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct MeterPointDto {
    beat_raw: u64,
    numerator: u8,
    denominator: u8,
}

impl From<&MeterPoint> for MeterPointDto {
    fn from(p: &MeterPoint) -> Self {
        Self {
            beat_raw: p.beat().raw(),
            numerator: p.meter().numerator(),
            denominator: p.meter().denominator(),
        }
    }
}

impl TryFrom<MeterPointDto> for MeterPoint {
    type Error = StorageError;
    fn try_from(p: MeterPointDto) -> Result<Self, StorageError> {
        let meter = Meter::new(p.numerator, p.denominator).map_err(invalid)?;
        Ok(MeterPoint::new(BeatTime::from_raw(p.beat_raw), meter))
    }
}

pub(in super::super) fn read_return_feeds<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<ReturnFeedDto>, D::Error> {
    bounded(d, MAX_RETURN_FEEDS)
}

pub(in super::super) fn read_audio_feeds<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<AudioFeedDto>, D::Error> {
    bounded(d, MAX_AUDIO_FEEDS)
}

pub(in super::super) fn read_midi_routes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<MidiRouteDto>, D::Error> {
    bounded(d, MAX_MIDI_ROUTES)
}

pub(in super::super) fn read_sidechains<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<SidechainDto>, D::Error> {
    bounded(d, MAX_SIDECHAIN_ROUTES)
}

pub(in super::super) fn read_device_output_routes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<DeviceOutputRouteDto>, D::Error> {
    bounded(d, MAX_DEVICE_OUTPUT_ROUTES)
}

pub(in super::super) fn read_sections<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<SectionDe<'de>>, D::Error> {
    bounded(d, MAX_ARRANGEMENT_SECTIONS)
}

pub(in super::super) fn read_locators<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<LocatorDe<'de>>, D::Error> {
    bounded(d, MAX_ARRANGEMENT_LOCATORS)
}

pub(in super::super) fn read_main_devices<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<DeviceDe<'de>>, D::Error> {
    bounded(d, MAX_DEVICES)
}
