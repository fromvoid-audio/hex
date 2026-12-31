//! A recorded loop is anchored in beats, but its source window is in samples.
//! Project each pair of edges from the original launch. Within a pass use a
//! constant read rate and periodic four-point interpolation, so a one-sample
//! rounding change never inserts silence, duplicates a boundary or loses phase.
use crate::{Frame, Invalid, MidiTiming};
use hex_project::BeatTime;
use std::ops::Range;

const INVALID: Invalid = Invalid("console audio cycle cannot be projected");

/// One half-open performance interval. Reuse it until the next edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioCycle {
    first: u64,
    after: u64,
    source: u64,
    length: u64,
}

impl AudioCycle {
    /// Resolve a recorded source whose launch came from a route snapshot.
    /// Recover the exact grid beat when it projects to this sample. An
    /// off-grid launch keeps its unrounded clock position.
    pub fn from_frames(
        clock: &dyn MidiTiming,
        launch: u64,
        period_raw: u64,
        source: Range<u64>,
        frame: u64,
    ) -> Result<Self, Invalid> {
        let beat = clock.frame_to_beat(launch).map_err(|_| INVALID)?;
        let unit = u128::from(BeatTime::ONE.raw());
        let index = (u128::from(beat.raw()) * 96 + unit / 2) / unit;
        let line = BeatTime::from_ratio(index as u64, 96).map_err(|_| INVALID)?;
        let anchor = if clock.beat_to_frame(line) == Ok(launch) {
            line
        } else {
            beat
        };
        Self::at(clock, anchor, BeatTime::from_raw(period_raw), source, frame)
    }

    /// Resolve directly, even many hours after launch. The inverse clock
    /// returns the first tick of the following frame. Taking its predecessor
    /// includes all ticks that round to this sample, including a downbeat.
    pub fn at(
        clock: &dyn MidiTiming,
        launch: BeatTime,
        period: BeatTime,
        source: Range<u64>,
        frame: u64,
    ) -> Result<Self, Invalid> {
        let length = source
            .end
            .checked_sub(source.start)
            .filter(|n| *n > 0)
            .ok_or(INVALID)?;
        let ticks = period.raw();
        if ticks == 0
            || u128::from(ticks) * u128::from(clock.sample_rate()) * 60_000_000
                < u128::from(clock.max_micro_bpm()) * u128::from(BeatTime::ONE.raw())
        {
            return Err(INVALID);
        }
        let edge = clock
            .beat_lower_bound_for_frame(frame.checked_add(1).ok_or(INVALID)?)
            .map_err(|_| INVALID)?;
        let last = u64::try_from(edge.checked_sub(1).ok_or(INVALID)?).map_err(|_| INVALID)?;
        let since = last.checked_sub(launch.raw()).ok_or(INVALID)?;
        let raw = last - since % ticks;
        let project = |at| {
            clock
                .beat_to_frame(BeatTime::from_raw(at))
                .map_err(|_| INVALID)
        };
        let first = project(raw)?;
        let after = project(raw.checked_add(ticks).ok_or(INVALID)?)?;
        if !(first..after).contains(&frame) {
            return Err(INVALID);
        }
        Ok(Self {
            first,
            after,
            source: source.start,
            length,
        })
    }

    pub fn start(self) -> u64 {
        self.first
    }
    pub fn end(self) -> u64 {
        self.after
    }
    fn duration(self) -> u64 {
        self.after - self.first
    }

    fn phase(self, frame: u64) -> Option<(u64, f64)> {
        if !(self.first..self.after).contains(&frame) {
            return None;
        }
        let elapsed = frame - self.first;
        let duration = self.duration();
        if self.length == duration || self.length == 1 {
            return Some((elapsed.min(self.length - 1), 0.0));
        }
        let numerator = u128::from(elapsed) * u128::from(self.length);
        let whole = (numerator / u128::from(duration)) as u64;
        let part = (numerator % u128::from(duration)) as u64;
        Some((whole, part as f64 / duration as f64))
    }

    /// The displayed source position rounds toward the preceding sample.
    pub fn source_frame(self, frame: u64) -> Option<u64> {
        Some(self.source + self.phase(frame)?.0)
    }

    /// Read only the original window, including through the cyclic seam.
    /// Exact integer positions are bit-identical and require one source read.
    pub fn read(self, frame: u64, mut sample: impl FnMut(u64) -> Option<Frame>) -> Option<Frame> {
        let (i, t) = self.phase(frame)?;
        let b = sample(self.source + i)?;
        if t == 0.0 {
            return Some(b);
        }
        let next = |i: u64| if i + 1 == self.length { 0 } else { i + 1 };
        let prev = if i == 0 { self.length - 1 } else { i - 1 };
        let a = sample(self.source + prev)?;
        let c = sample(self.source + next(i))?;
        let d = sample(self.source + next(next(i)))?;
        Some(std::array::from_fn(|ch| {
            let [a, b, c, d] = [a[ch], b[ch], c[ch], d[ch]].map(f64::from);
            let slope = c - a;
            let curvature = 2.0 * a - 5.0 * b + 4.0 * c - d;
            let cubic = 3.0 * (b - c) + d - a;
            let value = b + 0.5 * t * (slope + t * (curvature + t * cubic));
            value.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
        }))
    }

    /// Bounded page coverage for the part of a request inside this cycle.
    /// Include interpolation neighbours on both sides, wrapping at most once.
    pub fn source_ranges(self, request: Range<u64>) -> [Option<Range<u64>>; 2] {
        let at = request.start.max(self.first);
        let end = request.end.min(self.after);
        if at >= end {
            return [None, None];
        }
        let (Some((first, _)), Some((last, _))) = (self.phase(at), self.phase(end - 1)) else {
            return [None, None];
        };
        if self.length == self.duration() {
            return [Some(self.source + first..self.source + last + 1), None];
        }
        let n = (last - first).saturating_add(4);
        let after = self.source + self.length;
        if n >= self.length {
            return [Some(self.source..after), None];
        }
        let start = if first == 0 {
            self.length - 1
        } else {
            first - 1
        };
        let suffix = n.min(self.length - start);
        [
            Some(self.source + start..self.source + start + suffix),
            (suffix < n).then(|| self.source..self.source + (n - suffix)),
        ]
    }
}

#[cfg(test)]
mod tests;
