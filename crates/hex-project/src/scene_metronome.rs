//! A scene metronome is a frozen stereo recording on its own beat clock.
//! It owns no track, scene, media path or live processor in the project.
use crate::{BeatTime, Invalid, TempoMap};
use std::sync::Arc;

#[derive(PartialEq)]
pub struct MetronomePrint {
    frames: Vec<[f32; 2]>,
    map: TempoMap,
    start: BeatTime,
    end: BeatTime,
    peak: f32,
}

impl std::fmt::Debug for MetronomePrint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetronomePrint")
            .field("frames", &self.frames.len())
            .field("rate", &self.map.sample_rate())
            .field("start", &self.start)
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}

impl MetronomePrint {
    /// Up to 32 MiB of stereo samples. Check the duration before rendering or decoding.
    pub const MAX_FRAMES: usize = 4_194_304;

    pub fn frame_count(map: &TempoMap, start: BeatTime, end: BeatTime) -> Result<usize, Invalid> {
        let frames = map
            .beat_to_frame(end)?
            .checked_sub(map.beat_to_frame(start)?)
            .filter(|&n| (1..=Self::MAX_FRAMES as u64).contains(&n))
            .ok_or(Invalid("empty or oversized metronome scene"))?;
        Ok(frames as usize)
    }

    pub fn new(
        frames: Vec<[f32; 2]>,
        map: TempoMap,
        start: BeatTime,
        end: BeatTime,
    ) -> Result<Self, Invalid> {
        if Self::frame_count(&map, start, end)? != frames.len() {
            return Err(Invalid("metronome audio does not match the scene"));
        }
        let mut peak = 0_f32;
        for sample in frames.iter().flatten() {
            if !sample.is_finite() {
                return Err(Invalid("metronome audio contains a nonfinite sample"));
            }
            peak = peak.max(sample.abs());
        }
        if peak < 1e-7 {
            return Err(Invalid("scene is silent · check the clips and main output"));
        }
        Ok(Self {
            frames,
            map,
            start,
            end,
            peak,
        })
    }

    pub fn frames(&self) -> &[[f32; 2]] {
        &self.frames
    }
    pub fn tempo_map(&self) -> &TempoMap {
        &self.map
    }
    pub fn start(&self) -> BeatTime {
        self.start
    }
    pub fn end(&self) -> BeatTime {
        self.end
    }
    pub fn peak(&self) -> f32 {
        self.peak
    }
}

/// The capture stays available when a built-in metronome sound is chosen.
#[derive(Clone, Debug)]
pub struct SceneMetronome {
    name: Arc<str>,
    print: Arc<MetronomePrint>,
    selected: bool,
}

impl PartialEq for SceneMetronome {
    fn eq(&self, other: &Self) -> bool {
        self.selected == other.selected
            && self.name == other.name
            && (Arc::ptr_eq(&self.print, &other.print) || self.print == other.print)
    }
}

impl SceneMetronome {
    pub fn new(name: &str, print: Arc<MetronomePrint>, selected: bool) -> Result<Self, Invalid> {
        crate::edit::name_valid(name)?;
        Ok(Self {
            name: Arc::from(name),
            print,
            selected,
        })
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn print(&self) -> &Arc<MetronomePrint> {
        &self.print
    }
    pub fn selected(&self) -> bool {
        self.selected
    }
    pub fn with_selected(&self, selected: bool) -> Self {
        Self {
            selected,
            ..self.clone()
        }
    }
}
