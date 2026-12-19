use super::*;

// ---------------------------------------------------------------------------
// Shared clip enums & complete ClipFade
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in super::super) enum ClipFlavorDto {
    Muted,
    Accent,
    Rgb([u8; 3]),
}

impl From<ClipFlavor> for ClipFlavorDto {
    fn from(f: ClipFlavor) -> Self {
        match f {
            ClipFlavor::Muted => Self::Muted,
            ClipFlavor::Accent => Self::Accent,
            ClipFlavor::Rgb(rgb) => Self::Rgb(rgb),
        }
    }
}

impl From<ClipFlavorDto> for ClipFlavor {
    fn from(f: ClipFlavorDto) -> Self {
        match f {
            ClipFlavorDto::Muted => Self::Muted,
            ClipFlavorDto::Accent => Self::Accent,
            ClipFlavorDto::Rgb(rgb) => Self::Rgb(rgb),
        }
    }
}

fn is_default_floors(floors: &[u16; 2]) -> bool {
    *floors == [0, 0]
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct FadeDto {
    span: u64,
    offset: u64,
    fade_in: u64,
    fade_out: u64,
    in_start: u64,
    out_end: u64,
    bends: [i16; 2],
    positions: [u16; 2],
    smooth: [bool; 2],
    #[serde(default, skip_serializing_if = "is_default_floors")]
    floors: [u16; 2],
}

impl From<ClipFade> for FadeDto {
    fn from(f: ClipFade) -> Self {
        Self {
            span: f.span(),
            offset: f.offset(),
            fade_in: f.fade_in(),
            fade_out: f.fade_out(),
            in_start: f.in_start(),
            out_end: f.out_end_offset(),
            bends: [f.in_curve(), f.out_curve()],
            positions: [f.in_position(), f.out_position()],
            smooth: f.curve_laws().map(|law| law == FadeCurveLaw::SmoothStep),
            floors: f.endpoint_floors(),
        }
    }
}

impl TryFrom<FadeDto> for ClipFade {
    type Error = StorageError;
    fn try_from(f: FadeDto) -> Result<Self, StorageError> {
        let base = ClipFade::new(f.span, f.offset, f.fade_in, f.fade_out).map_err(invalid)?;
        let shaped = base
            .with_shape(f.in_start, f.out_end, f.bends[0], f.bends[1])
            .and_then(|fade| fade.with_curve_positions(f.positions[0], f.positions[1]))
            .and_then(|fade| fade.with_endpoint_floors(f.floors[0], f.floors[1]))
            .map_err(invalid)?;
        Ok(shaped.with_curve_laws(f.smooth.map(|smooth| {
            if smooth {
                FadeCurveLaw::SmoothStep
            } else {
                FadeCurveLaw::Linear
            }
        })))
    }
}

// ---------------------------------------------------------------------------
// Tempo / Projection helpers
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MiniTempoPoint {
    beat_raw: u64,
    micro_bpm: u32,
}

fn read_tempo_points<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<MiniTempoPoint>, D::Error> {
    bounded(d, MAX_TEMPO_POINTS)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TempoMapDto {
    sample_rate: u32,
    #[serde(deserialize_with = "read_tempo_points")]
    points: Vec<MiniTempoPoint>,
}

impl TempoMapDto {
    pub(super) fn from_model(tempo: &TempoMap) -> Self {
        Self {
            sample_rate: tempo.sample_rate(),
            points: tempo
                .points()
                .iter()
                .map(|p| MiniTempoPoint {
                    beat_raw: p.beat().raw(),
                    micro_bpm: p.tempo().micro_bpm(),
                })
                .collect(),
        }
    }

    pub(super) fn into_model(self) -> Result<TempoMap, StorageError> {
        let points = self
            .points
            .into_iter()
            .map(|p| {
                Tempo::new(p.micro_bpm)
                    .map(|tempo| TempoPoint::new(BeatTime::from_raw(p.beat_raw), tempo))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        TempoMap::new(self.sample_rate, points).map_err(invalid)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FadeProjectionDto {
    tempo: TempoMapDto,
    origin_beat_raw: String,
    local_start_raw: u64,
}

impl From<&AudioFadeProjection> for FadeProjectionDto {
    fn from(p: &AudioFadeProjection) -> Self {
        Self {
            tempo: TempoMapDto::from_model(&p.tempo),
            origin_beat_raw: p.origin_beat_raw.to_string(),
            local_start_raw: p.local_start_raw,
        }
    }
}

impl TryFrom<FadeProjectionDto> for AudioFadeProjection {
    type Error = StorageError;
    fn try_from(p: FadeProjectionDto) -> Result<Self, StorageError> {
        let origin = p
            .origin_beat_raw
            .parse::<i128>()
            .map_err(|_| StorageError::Invalid("invalid audio fade projection origin"))?;
        if !(-2 * i128::from(u64::MAX)..=i128::from(u64::MAX)).contains(&origin) {
            return Err(StorageError::Invalid(
                "audio fade projection origin exceeds bounded range",
            ));
        }
        Ok(Self {
            tempo: p.tempo.into_model()?,
            origin_beat_raw: origin,
            local_start_raw: p.local_start_raw,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProcessingProjectionDto {
    tempo: TempoMapDto,
    origin_beat_raw: String,
}

impl From<&AudioProcessingProjection> for ProcessingProjectionDto {
    fn from(p: &AudioProcessingProjection) -> Self {
        Self {
            tempo: TempoMapDto::from_model(&p.tempo),
            origin_beat_raw: p.origin_beat_raw.to_string(),
        }
    }
}

impl TryFrom<ProcessingProjectionDto> for AudioProcessingProjection {
    type Error = StorageError;
    fn try_from(p: ProcessingProjectionDto) -> Result<Self, StorageError> {
        let origin = p
            .origin_beat_raw
            .parse::<i128>()
            .map_err(|_| StorageError::Invalid("invalid audio processing projection origin"))?;
        if !(-2 * i128::from(u64::MAX)..=i128::from(u64::MAX)).contains(&origin) {
            return Err(StorageError::Invalid(
                "audio processing projection origin exceeds bounded range",
            ));
        }
        Ok(Self {
            tempo: Arc::new(p.tempo.into_model()?),
            origin_beat_raw: origin,
        })
    }
}

// ---------------------------------------------------------------------------
// Audio Clip, Edit, Domain, Content, Events, Retained Roots
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ClockDto {
    Frames { length: u64 },
    Beats { length_raw: u64 },
}

impl From<AudioDomainClock> for ClockDto {
    fn from(c: AudioDomainClock) -> Self {
        match c {
            AudioDomainClock::Frames(length) => Self::Frames { length },
            AudioDomainClock::Beats(length) => Self::Beats {
                length_raw: length.raw(),
            },
        }
    }
}

impl From<ClockDto> for AudioDomainClock {
    fn from(c: ClockDto) -> Self {
        match c {
            ClockDto::Frames { length } => Self::Frames(length),
            ClockDto::Beats { length_raw } => Self::Beats(BeatTime::from_raw(length_raw)),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FadeClockDto {
    LegacyRoot,
    Outer,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum TimingDto {
    Frames,
    Musical {
        start_raw: u64,
    },
    Frozen {
        reference_start_raw: String,
        tempo: TempoMapDto,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ViewModeDto {
    Once,
    Repeat,
    OnceWithLead { ticks: u64 },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlacementDto {
    mode: ViewModeDto,
    outer_length: ClockDto,
    cycle_phase: u64,
}

impl From<AudioViewPlacement> for PlacementDto {
    fn from(p: AudioViewPlacement) -> Self {
        Self {
            mode: match p.mode {
                AudioViewMode::Once => ViewModeDto::Once,
                AudioViewMode::Repeat => ViewModeDto::Repeat,
                AudioViewMode::OnceWithLead(ticks) => ViewModeDto::OnceWithLead { ticks },
            },
            outer_length: p.outer_length.into(),
            cycle_phase: p.cycle_phase,
        }
    }
}

impl From<PlacementDto> for AudioViewPlacement {
    fn from(p: PlacementDto) -> Self {
        Self {
            mode: match p.mode {
                ViewModeDto::Once => AudioViewMode::Once,
                ViewModeDto::Repeat => AudioViewMode::Repeat,
                ViewModeDto::OnceWithLead { ticks } => AudioViewMode::OnceWithLead(ticks),
            },
            outer_length: p.outer_length.into(),
            cycle_phase: p.cycle_phase,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct ContentWindowDto {
    start: u64,
    end: u64,
    reversed: bool,
}

impl From<ContentWindow> for ContentWindowDto {
    fn from(w: ContentWindow) -> Self {
        Self {
            start: w.start,
            end: w.end,
            reversed: w.reversed,
        }
    }
}

impl TryFrom<ContentWindowDto> for ContentWindow {
    type Error = StorageError;
    fn try_from(w: ContentWindowDto) -> Result<Self, StorageError> {
        ContentWindow::new(w.start, w.end, w.reversed).map_err(invalid)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AudioContentViewDto {
    restore_plain: bool,
    base_view_start: u64,
    base_view_end: u64,
    #[serde(deserialize_with = "required_option")]
    base_placement: Option<PlacementDto>,
    base_start_delta: String,
    window: ContentWindowDto,
    read_resampler: u8,
}

impl From<&AudioContentView> for AudioContentViewDto {
    fn from(v: &AudioContentView) -> Self {
        Self {
            restore_plain: v.restore_plain,
            base_view_start: v.base_view_start,
            base_view_end: v.base_view_end,
            base_placement: v.base_placement.map(PlacementDto::from),
            base_start_delta: v.base_start_delta.to_string(),
            window: v.window.into(),
            read_resampler: warp_resampler_tag(v.read_resampler),
        }
    }
}

impl TryFrom<AudioContentViewDto> for AudioContentView {
    type Error = StorageError;
    fn try_from(v: AudioContentViewDto) -> Result<Self, StorageError> {
        let base_start_delta = v
            .base_start_delta
            .parse::<i128>()
            .map_err(|_| StorageError::Invalid("invalid directed audio view start delta"))?;
        Ok(Self {
            restore_plain: v.restore_plain,
            base_view_start: v.base_view_start,
            base_view_end: v.base_view_end,
            base_placement: v.base_placement.map(AudioViewPlacement::from),
            base_start_delta,
            window: v.window.try_into()?,
            read_resampler: warp_resampler_from_tag(v.read_resampler)?,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceGainPointDto {
    pub(super) frame: u64,
    pub(super) gain_q16: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WarpMarkerDto {
    pub(super) source_frame: u64,
    pub(super) beat_raw: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BeatsTailDto {
    Off,
    Forward,
    Alternating,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum WarpModeDto {
    RePitch,
    Beats {
        #[serde(deserialize_with = "required_option")]
        division_raw: Option<u64>,
        tail: BeatsTailDto,
        decay: u8,
    },
    Tones {
        grain_ms: u16,
    },
    Texture {
        grain_ms: u16,
        fluctuation: u8,
        seed: u64,
    },
    Complex,
    ComplexPro {
        formants: u8,
        envelope: u16,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WarpSettingsDto {
    mode: WarpModeDto,
    #[serde(deserialize_with = "read_warp_markers")]
    markers: Vec<WarpMarkerDto>,
}

pub(super) fn read_warp_markers<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<WarpMarkerDto>, D::Error> {
    bounded(d, MAX_AUDIO_POINTS)
}

pub(super) fn read_source_gain<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<SourceGainPointDto>, D::Error> {
    bounded(d, MAX_AUDIO_POINTS)
}

impl From<&WarpSettings> for WarpSettingsDto {
    fn from(w: &WarpSettings) -> Self {
        Self {
            mode: match w.mode {
                WarpMode::RePitch => WarpModeDto::RePitch,
                WarpMode::Beats {
                    preserve,
                    tail,
                    decay,
                } => WarpModeDto::Beats {
                    division_raw: match preserve {
                        BeatsPreserve::Transients => None,
                        BeatsPreserve::Division(beat) => Some(beat.raw()),
                    },
                    tail: match tail {
                        BeatsTail::Off => BeatsTailDto::Off,
                        BeatsTail::Forward => BeatsTailDto::Forward,
                        BeatsTail::Alternating => BeatsTailDto::Alternating,
                    },
                    decay,
                },
                WarpMode::Tones { grain_ms } => WarpModeDto::Tones { grain_ms },
                WarpMode::Texture {
                    grain_ms,
                    fluctuation,
                    seed,
                } => WarpModeDto::Texture {
                    grain_ms,
                    fluctuation,
                    seed,
                },
                WarpMode::Complex => WarpModeDto::Complex,
                WarpMode::ComplexPro { formants, envelope } => {
                    WarpModeDto::ComplexPro { formants, envelope }
                }
            },
            markers: w
                .markers
                .iter()
                .map(|m| WarpMarkerDto {
                    source_frame: m.source_frame,
                    beat_raw: m.beat.raw(),
                })
                .collect(),
        }
    }
}

impl From<WarpSettingsDto> for WarpSettings {
    fn from(w: WarpSettingsDto) -> Self {
        Self {
            mode: match w.mode {
                WarpModeDto::RePitch => WarpMode::RePitch,
                WarpModeDto::Beats {
                    division_raw,
                    tail,
                    decay,
                } => WarpMode::Beats {
                    preserve: division_raw.map_or(BeatsPreserve::Transients, |raw| {
                        BeatsPreserve::Division(BeatTime::from_raw(raw))
                    }),
                    tail: match tail {
                        BeatsTailDto::Off => BeatsTail::Off,
                        BeatsTailDto::Forward => BeatsTail::Forward,
                        BeatsTailDto::Alternating => BeatsTail::Alternating,
                    },
                    decay,
                },
                WarpModeDto::Tones { grain_ms } => WarpMode::Tones { grain_ms },
                WarpModeDto::Texture {
                    grain_ms,
                    fluctuation,
                    seed,
                } => WarpMode::Texture {
                    grain_ms,
                    fluctuation,
                    seed,
                },
                WarpModeDto::Complex => WarpMode::Complex,
                WarpModeDto::ComplexPro { formants, envelope } => {
                    WarpMode::ComplexPro { formants, envelope }
                }
            },
            markers: w
                .markers
                .into_iter()
                .map(|m| WarpMarker {
                    source_frame: m.source_frame,
                    beat: BeatTime::from_raw(m.beat_raw),
                })
                .collect(),
        }
    }
}
