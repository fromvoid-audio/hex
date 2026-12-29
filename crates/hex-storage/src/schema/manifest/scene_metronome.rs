//! Schema 188 embeds the print so Save As and recovery need no external media.
//! All earlier schemas migrate in memory with no captured metronome.
use super::{devices::TempoPointDto, dto::read_tempo_points, invalid};
use crate::StorageError;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hex_project::{BeatTime, MetronomePrint, SceneMetronome, TempoMap, TempoPoint};
use hex_project::{MetronomePattern, MetronomeSettings, MetronomeSound};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MetronomeSettingsDto {
    sound: Sound,
    volume_percent: u16,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Sound {
    Wood,
    Click,
    KickHat,
    Custom,
    LowHigh,
    Pattern {
        bars: u8,
        steps: u8,
        low: u16,
        high: u16,
    },
}

impl MetronomeSettingsDto {
    // At unity volume, a selected print already carries the entire choice
    // in schema 188. Keep older files byte-compatible when nothing changes.
    pub(super) fn from_model(settings: MetronomeSettings) -> Option<Self> {
        if settings.volume_percent() == 100
            && matches!(
                settings.sound,
                MetronomeSound::Wood | MetronomeSound::Custom
            )
        {
            return None;
        }
        let sound = match settings.sound {
            MetronomeSound::Wood => Sound::Wood,
            MetronomeSound::Click => Sound::Click,
            MetronomeSound::KickHat => Sound::KickHat,
            MetronomeSound::LowHigh => Sound::LowHigh,
            MetronomeSound::Custom => Sound::Custom,
            MetronomeSound::Pattern(pattern) => Sound::Pattern {
                bars: pattern.bars(),
                steps: pattern.steps(),
                low: pattern.low,
                high: pattern.high,
            },
        };
        Some(Self {
            sound,
            volume_percent: settings.volume_percent(),
        })
    }

    pub(super) fn restore(
        saved: Option<Self>,
        scene: Option<&SceneMetronome>,
    ) -> Result<MetronomeSettings, StorageError> {
        let Some(saved) = saved else {
            return Ok(if scene.is_some_and(SceneMetronome::selected) {
                MetronomeSettings::new(MetronomeSound::Custom, 100)
            } else {
                MetronomeSettings::default()
            });
        };
        if saved.volume_percent > MetronomeSettings::MAX_VOLUME {
            return Err(StorageError::Invalid("invalid metronome level"));
        }
        let sound = match saved.sound {
            Sound::Wood => MetronomeSound::Wood,
            Sound::Click => MetronomeSound::Click,
            Sound::KickHat => MetronomeSound::KickHat,
            Sound::LowHigh => MetronomeSound::LowHigh,
            Sound::Custom => MetronomeSound::Custom,
            Sound::Pattern {
                bars,
                steps,
                low,
                high,
            } => {
                if !(1..=MetronomePattern::MAX_BARS).contains(&bars)
                    || !(1..=MetronomePattern::MAX_STEPS).contains(&steps)
                {
                    return Err(StorageError::Invalid("invalid metronome pattern length"));
                }
                MetronomeSound::Pattern(MetronomePattern::new(bars, steps, low, high))
            }
        };
        Ok(MetronomeSettings::new(sound, saved.volume_percent))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SceneMetronomeDto<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    selected: bool,
    sample_rate: u32,
    start_raw: u64,
    end_raw: u64,
    #[serde(deserialize_with = "read_tempo_points")]
    tempo_points: Vec<TempoPointDto>,
    #[serde(borrow)]
    stereo_f32_le: Cow<'a, str>,
}

impl<'a> SceneMetronomeDto<'a> {
    pub(super) fn from_model(scene: &'a SceneMetronome) -> Result<Self, StorageError> {
        let print = scene.print();
        let map = print.tempo_map();
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(print.frames().len() * 8)
            .map_err(|_| StorageError::Invalid("cannot allocate metronome encoding buffer"))?;
        for sample in print.frames().iter().flatten() {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        Ok(Self {
            name: Cow::Borrowed(scene.name()),
            selected: scene.selected(),
            sample_rate: map.sample_rate(),
            start_raw: print.start().raw(),
            end_raw: print.end().raw(),
            tempo_points: map.points().iter().map(TempoPointDto::from).collect(),
            stereo_f32_le: Cow::Owned(STANDARD.encode(bytes)),
        })
    }

    pub(super) fn into_model(self) -> Result<SceneMetronome, StorageError> {
        let map = TempoMap::new(
            self.sample_rate,
            self.tempo_points
                .into_iter()
                .map(TempoPoint::try_from)
                .collect::<Result<Vec<_>, _>>()?,
        )
        .map_err(invalid)?;
        let start = BeatTime::from_raw(self.start_raw);
        let end = BeatTime::from_raw(self.end_raw);
        let count = MetronomePrint::frame_count(&map, start, end).map_err(invalid)?;
        let len = count * 8;
        let malformed =
            || StorageError::Invalid("invalid scene metronome audio · open a recovery copy");
        if self.stereo_f32_le.len() != len.div_ceil(3) * 4 {
            return Err(malformed());
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| StorageError::Invalid("cannot allocate metronome decoding buffer"))?;
        bytes.resize(len, 0);
        if STANDARD.decode_slice(self.stereo_f32_le.as_bytes(), &mut bytes) != Ok(len) {
            return Err(malformed());
        }
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(count)
            .map_err(|_| StorageError::Invalid("cannot allocate metronome audio"))?;
        for &[a, b, c, d, e, f, g, h] in bytes.as_chunks::<8>().0 {
            frames.push([
                f32::from_le_bytes([a, b, c, d]),
                f32::from_le_bytes([e, f, g, h]),
            ]);
        }
        let print = MetronomePrint::new(frames, map, start, end).map_err(invalid)?;
        SceneMetronome::new(&self.name, print.into(), self.selected).map_err(invalid)
    }
}
