//! A private, beat-indexed stereo print. Only the monitor output reads it.
use crate::{Audio, Frame, Invalid};
use hex_project::{BeatTime, MetronomePrint, TempoMap};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct MetronomeLoop {
    print: Arc<MetronomePrint>,
    length: std::num::NonZeroU64,
    segments: Arc<[Segment]>,
    trim: f32,
}

#[derive(Debug)]
struct Segment {
    beat: u64,
    frame: usize,
    frames_per_tick: f64,
}

impl MetronomeLoop {
    /// Up to 32 MiB of stereo samples per capture, before any rendering starts.
    pub const MAX_FRAMES: usize = MetronomePrint::MAX_FRAMES;

    pub fn new(
        audio: Audio,
        map: &TempoMap,
        start: BeatTime,
        end: BeatTime,
    ) -> Result<Self, Invalid> {
        if audio.sample_rate() != map.sample_rate()
            || audio.frames().len() != MetronomePrint::frame_count(map, start, end)?
        {
            return Err(Invalid("metronome audio does not match the scene"));
        }
        let frames = match audio.try_unwrap_frames() {
            Ok((_, frames)) => frames,
            Err(shared) => shared.frames().to_vec(),
        };
        Self::from_print(Arc::new(MetronomePrint::new(
            frames,
            map.clone(),
            start,
            end,
        )?))
    }

    pub fn print(&self) -> &Arc<MetronomePrint> {
        &self.print
    }

    /// Build the playback index once on control from the saved capture clock.
    pub fn from_print(print: Arc<MetronomePrint>) -> Result<Self, Invalid> {
        let map = print.tempo_map();
        let start = print.start();
        let end = print.end();
        let length = std::num::NonZeroU64::new(end.raw() - start.raw())
            .ok_or(Invalid("empty metronome scene"))?;
        let origin = map.beat_to_frame(start)?;
        let peak = print.peak();
        // Map each recorded tempo span to source frames once on control.
        // Never consult the source document or its tempo map during playback.
        let mut segments = Vec::new();
        let mut beat = start;
        let mut frame = 0;
        for next in map
            .points()
            .iter()
            .map(|point| point.beat())
            .filter(|&b| b > start && b < end)
            .chain(std::iter::once(end))
        {
            let at = (map.beat_to_frame(next)? - origin) as usize;
            segments.push(Segment {
                beat: beat.raw() - start.raw(),
                frame,
                frames_per_tick: (at - frame) as f64 / (next.raw() - beat.raw()) as f64,
            });
            beat = next;
            frame = at;
        }
        Ok(Self {
            print,
            length,
            segments: segments.into(),
            trim: (0.16 / peak).min(1.0),
        })
    }

    /// The absolute audible arrangement beat determines phase, even after a
    /// seek or a loop wrap. A tempo change varies playback speed and pitch.
    pub fn sample(&self, beat_q32: u64) -> Frame {
        let beat = beat_q32 % self.length;
        let index = self.segments.partition_point(|s| s.beat <= beat);
        let segment = &self.segments[index - 1]; // Always starts at beat zero.
        let phase = (beat - segment.beat) as f64 * segment.frames_per_tick;
        let frames = self.print.frames();
        let at = (segment.frame + phase as usize).min(frames.len() - 1);
        let a = frames[at];
        let b = frames.get(at + 1).unwrap_or(&frames[0]);
        let weight = phase.fract() as f32;
        std::array::from_fn(|i| (a[i] * (1. - weight) + b[i] * weight) * self.trim)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{Tempo, TempoPoint};

    fn beat(n: u64) -> BeatTime {
        BeatTime::from_raw(n << 32)
    }

    #[test]
    fn scene_metronome_tracks_musical_phase_across_tempo_markers_and_wraps() {
        let map = TempoMap::new(
            8_000,
            vec![
                TempoPoint::new(beat(0), Tempo::new(120_000_000).unwrap()),
                TempoPoint::new(beat(2), Tempo::new(60_000_000).unwrap()),
            ],
        )
        .unwrap();
        let mut frames = vec![[0.; 2]; 12_000];
        frames[0] = [1., -0.5];
        frames[4_000] = [0., 1.];
        frames[8_000] = [0.5, 0.];
        let scene =
            MetronomeLoop::new(Audio::new(8000, frames).unwrap(), &map, beat(1), beat(3)).unwrap();
        assert_eq!(scene.sample(0), [0.16, -0.08]);
        assert_eq!(scene.sample(beat(1).raw()), [0., 0.16]);
        assert_eq!(scene.sample(3 << 31), [0.08, 0.]);
        assert_eq!(scene.sample(beat(10).raw()), scene.sample(0));
        assert!((scene.sample((1u64 << 32) / 8000)[0] - 0.08).abs() < 1e-6);
    }

    #[test]
    fn scene_metronome_rejects_empty_silent_or_mismatched_captures() {
        let map = TempoMap::constant(8000, Tempo::new(120_000_000).unwrap()).unwrap();
        let sound = Audio::new(8000, vec![[0.1; 2]; 4000]).unwrap();
        assert!(MetronomeLoop::new(sound.clone(), &map, beat(1), beat(1)).is_err());
        assert!(MetronomeLoop::new(sound.clone(), &map, beat(0), beat(2)).is_err());
        assert_eq!(
            MetronomeLoop::new(sound, &map, beat(0), beat(1))
                .unwrap()
                .sample(0),
            [0.1; 2]
        );
        let silence = Audio::new(8000, vec![[0.; 2]; 4000]).unwrap();
        assert!(MetronomeLoop::new(silence, &map, beat(0), beat(1)).is_err());
    }
}
