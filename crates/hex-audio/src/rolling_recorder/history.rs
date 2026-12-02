//! Collector-side rolling PCM history and kept WAV snapshots.
use super::{
    FRAMES, MAX_ROLLING_SAMPLE_RATE, MIN_ROLLING_SAMPLE_RATE, ROLLING_WINDOW_SECONDS, Reader,
    RollingSource,
};
use crate::sample_recording::{Take, TimingSpan};
use hex_engine::{Frame, Invalid};
use std::{
    fs::OpenOptions,
    io::{self, BufWriter, Seek, Write},
    path::Path,
    sync::Arc,
};

/// Immutable chronological snapshot taken from [`RollingHistory`].
#[derive(Clone, Debug, PartialEq)]
pub struct RollingSnapshot {
    pub source: RollingSource,
    pub project_generation: u64,
    pub sample_rate: u32,
    pub frames: Vec<Frame>,
    pub dropped_blocks: u64,
}

impl RollingSnapshot {
    pub fn duration_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames.len() as f64 / f64::from(self.sample_rate)
        }
    }

    /// Write this kept snapshot as a 32-bit float stereo WAV inside
    /// a newly created `directory`, compatible with [`crate::sample_recording::Take`].
    /// On I/O failure the new directory remains available for recovery.
    pub fn write_wav(&self, directory: &Path) -> io::Result<Take> {
        use crate::sample_recording::takes::write_header;
        if self.frames.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "rolling audio buffer is empty",
            ));
        }
        if !(MIN_ROLLING_SAMPLE_RATE..=MAX_ROLLING_SAMPLE_RATE).contains(&self.sample_rate)
            || self.frames.len() as u64
                > u64::from(self.sample_rate) * u64::from(ROLLING_WINDOW_SECONDS)
            || !self.frames.as_flattened().iter().all(|s| s.is_finite())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid rolling audio snapshot",
            ));
        }
        std::fs::create_dir(directory)?;
        let file_name = match self.source {
            RollingSource::Main => "rolling-main.wav".to_owned(),
            RollingSource::Track(id) => format!("rolling-track-{id}.wav"),
        };
        let path = directory.join(file_name);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let mut file = BufWriter::with_capacity(64 * 1024, file);
        write_header(&mut file, self.sample_rate, 0)?;
        let mut encoded = [0_u8; FRAMES * 8];
        for chunk in self.frames.chunks(FRAMES) {
            for (bytes, frame) in encoded.chunks_exact_mut(8).zip(chunk) {
                bytes[..4].copy_from_slice(&frame[0].to_le_bytes());
                bytes[4..].copy_from_slice(&frame[1].to_le_bytes());
            }
            file.write_all(&encoded[..chunk.len() * 8])?;
        }
        // Rewind flushes the complete PCM before advertising its length.
        file.rewind()?;
        write_header(&mut file, self.sample_rate, self.frames.len() as u64)?;
        file.flush()?;
        file.get_ref().sync_all()?;
        let timing: Arc<[TimingSpan]> = Arc::from([]);
        Ok(Take {
            source: self.source.as_sample_source(),
            path,
            frames: self.frames.len() as u64,
            sample_rate: self.sample_rate,
            timing,
        })
    }
}

/// Control-owned bounded RAM circular buffer retaining up to `window_seconds`
/// (default [`ROLLING_WINDOW_SECONDS`] = 60 s) of stereo f32 audio in RAM.
pub struct RollingHistory {
    ring: Vec<Frame>,
    capacity: usize,
    // Equals ring.len() while filling, then points at the oldest frame.
    write_pos: usize,
    source: RollingSource,
    project_generation: u64,
    epoch: u64,
    sample_rate: u32,
    dropped_baseline: u64,
    dropped_latest: u64,
}

impl RollingHistory {
    /// Allocate a pre-sized circular RAM buffer for `window_seconds` at `sample_rate`.
    pub fn new(sample_rate: u32, window_seconds: u32) -> Result<Self, Invalid> {
        if !(MIN_ROLLING_SAMPLE_RATE..=MAX_ROLLING_SAMPLE_RATE).contains(&sample_rate) {
            return Err(Invalid("rolling audio sample rate is unsupported"));
        }
        if window_seconds == 0 || window_seconds > ROLLING_WINDOW_SECONDS {
            return Err(Invalid(
                "rolling audio window must be between 1 and 60 seconds",
            ));
        }
        let capacity = usize::try_from(u64::from(sample_rate) * u64::from(window_seconds))
            .map_err(|_| Invalid("rolling audio capacity overflow"))?;
        let mut ring = Vec::new();
        ring.try_reserve_exact(capacity)
            .map_err(|_| Invalid("could not reserve rolling audio RAM buffer"))?;
        Ok(Self {
            ring,
            capacity,
            write_pos: 0,
            source: RollingSource::Main,
            project_generation: 0,
            epoch: 0,
            sample_rate,
            dropped_baseline: 0,
            dropped_latest: 0,
        })
    }

    pub fn capacity_frames(&self) -> usize {
        self.capacity
    }

    /// Source epoch of the packets currently in history.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn buffered_frames(&self) -> usize {
        self.ring.len()
    }

    pub fn buffered_seconds(&self) -> f64 {
        self.ring.len() as f64 / f64::from(self.sample_rate)
    }

    pub fn source(&self) -> RollingSource {
        self.source
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn clear(&mut self) {
        self.write_pos = 0;
        self.ring.clear();
    }

    /// Drain all available callback packets into the circular RAM buffer and
    /// recycle them back to the callback pool. Resets the circular buffer whenever
    /// source, project generation, capture epoch, or sample rate changes.
    pub fn drain(&mut self, reader: &mut Reader) -> usize {
        let mut drained = 0_usize;
        while let Ok(packet) = reader.full.pop() {
            if self.epoch != packet.epoch
                || self.source != packet.source
                || self.project_generation != packet.generation
                || self.sample_rate != packet.rate
            {
                self.clear();
                self.epoch = packet.epoch;
                self.source = packet.source;
                self.project_generation = packet.generation;
                self.dropped_baseline = packet.dropped_baseline;
            }
            if self.sample_rate == packet.rate {
                self.push_frames(&packet.pcm[..packet.frames]);
                drained += packet.frames;
            }
            let _ = reader.recycle.push(packet);
        }
        self.dropped_latest = reader.dropped_blocks();
        drained
    }

    /// Append confirmed stereo frames directly into the circular RAM buffer.
    pub fn push_frames(&mut self, frames: &[Frame]) {
        if frames.is_empty() || self.capacity == 0 {
            return;
        }
        // If an input slice ever exceeds capacity, keep only the latest `capacity` frames.
        let src = if frames.len() >= self.capacity {
            &frames[frames.len() - self.capacity..]
        } else {
            frames
        };
        let first = (self.capacity - self.write_pos).min(src.len());
        if self.ring.len() < self.capacity {
            self.ring.extend_from_slice(&src[..first]);
        } else {
            self.ring[self.write_pos..self.write_pos + first].copy_from_slice(&src[..first]);
        }
        let rem = src.len() - first;
        if rem > 0 {
            self.ring[..rem].copy_from_slice(&src[first..]);
            self.write_pos = rem;
        } else {
            self.write_pos = (self.write_pos + first) % self.capacity;
        }
    }

    /// Copy the currently retained history (up to `capacity` frames) in exact
    /// chronological order without clearing or interrupting rolling capture.
    pub fn snapshot(&self) -> RollingSnapshot {
        self.copy_snapshot(Vec::with_capacity(self.ring.len()))
    }

    /// Keep the history available for retry if a PCM allocation fails.
    pub fn try_snapshot(&self) -> Result<RollingSnapshot, Invalid> {
        let mut out = Vec::new();
        out.try_reserve_exact(self.ring.len())
            .map_err(|_| Invalid("could not allocate rolling audio snapshot"))?;
        Ok(self.copy_snapshot(out))
    }

    fn copy_snapshot(&self, mut out: Vec<Frame>) -> RollingSnapshot {
        let (head, tail) = self.ring.split_at(self.write_pos);
        out.extend_from_slice(tail);
        out.extend_from_slice(head);
        RollingSnapshot {
            source: self.source,
            project_generation: self.project_generation,
            sample_rate: self.sample_rate,
            frames: out,
            dropped_blocks: self.dropped_latest.saturating_sub(self.dropped_baseline),
        }
    }
}

#[test]
fn first_fill_wrap_and_clear_reuse_reserved_storage() {
    let mut history = RollingHistory::new(8000, 1).unwrap();
    let storage = history.ring.as_ptr();
    assert!(history.ring.is_empty());
    let frames: Vec<_> = (0..8010).map(|i| [i as f32; 2]).collect();
    history.push_frames(&frames[..7998]);
    history.push_frames(&frames[7998..]);
    assert_eq!(history.try_snapshot().unwrap().frames, frames[10..]);
    history.clear();
    history.push_frames(&frames[..7]);
    assert_eq!(history.snapshot().frames, frames[..7]);
    history.push_frames(&frames);
    assert_eq!(history.snapshot().frames, frames[10..]);
    assert_eq!(history.ring.as_ptr(), storage);
}
