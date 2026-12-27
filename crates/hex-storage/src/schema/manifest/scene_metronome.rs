//! Schema 188 embeds the print so Save As and recovery need no external media.
//! All earlier schemas migrate in memory with no captured metronome.
use super::{devices::TempoPointDto, dto::read_tempo_points, invalid};
use crate::StorageError;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hex_project::{BeatTime, MetronomePrint, SceneMetronome, TempoMap, TempoPoint};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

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
