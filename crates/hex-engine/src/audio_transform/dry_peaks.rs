//! Reuse dry musical peaks across control-side recompiles. Retained bins and
//! repeat schedules are bounded, and source PCM is never pinned.
use super::{Clip, PeakSummary, RepeatSchedule};
use std::{
    collections::VecDeque,
    sync::{Arc, Weak},
};

/// Bin budget the compiler divides among one arrangement's clips.
const ARRANGEMENT_BINS: usize = 262_144;
/// Every recompile reads all clips in the same order. Room for two complete
/// passes keeps an edited clip from evicting an unchanged one before its read,
/// which would otherwise cascade into a rescan of the whole arrangement.
const MAX_BINS: usize = 2 * ARRANGEMENT_BINS;
/// Variable-size repeat programs retained as keys. A typical program is well
/// under 1 KiB.
const MAX_SCHEDULE_BYTES: usize = 4 * 1024 * 1024;

#[derive(PartialEq, Eq)]
struct Read {
    active: bool,
    length: u64,
    offset: usize,
    source_length: usize,
    looping: bool,
    phase: u64,
    view: Option<crate::clip::FrameView>,
    repeat: Option<RepeatRead>,
}

#[derive(PartialEq, Eq)]
struct RepeatRead {
    /// Absolute placement, for the one schedule whose reads depend on it.
    start: Option<u64>,
    schedule: RepeatSchedule,
}

impl RepeatRead {
    fn new(clip: &Clip, schedule: &RepeatSchedule) -> Self {
        Self {
            start: matches!(schedule, RepeatSchedule::Constant(_)).then_some(clip.start),
            schedule: schedule.clone(),
        }
    }
}

struct Entry {
    pcm: Weak<crate::AudioData>,
    read: Read,
    summary: PeakSummary,
    schedule_bytes: usize,
}

/// Least recently used entries are first.
#[derive(Default)]
pub(super) struct DryPeaks {
    entries: VecDeque<Entry>,
    bins: usize,
    schedule_bytes: usize,
}

impl DryPeaks {
    // Match Clip::read_at(..., false) after resident_phase has excluded
    // reversed, sparse and streamed sources.
    fn read(clip: &Clip, phase: u64) -> Read {
        let metadata = clip.metadata.as_deref();
        Read {
            active: clip.active,
            length: clip.end - clip.start,
            offset: clip.source_offset,
            source_length: clip.source_length,
            looping: clip.looping,
            phase,
            view: metadata.and_then(|m| m.frame_view),
            repeat: metadata
                .and_then(|m| m.musical_repeat.as_ref())
                .map(|schedule| RepeatRead::new(clip, schedule)),
        }
    }

    pub(super) fn get(&mut self, clip: &Clip, phase: u64, bins: usize) -> Option<PeakSummary> {
        let pcm = Arc::as_ptr(clip.audio.as_ref()?.shared_data());
        let read = Self::read(clip, phase);
        let index = self.entries.iter().position(|e| {
            e.pcm.as_ptr() == pcm && e.summary.peaks.len() == bins && e.read == read
        })?;
        let entry = self.entries.remove(index)?;
        let summary = copy_summary(&entry.summary);
        self.entries.push_back(entry);
        summary
    }

    pub(super) fn insert(&mut self, clip: &Clip, phase: u64, summary: &PeakSummary, limit: usize) {
        let bins = summary.peaks.len();
        let read = Self::read(clip, phase);
        let schedule_bytes = read
            .repeat
            .as_ref()
            .map_or(0, |repeat| repeat.schedule.retained_bytes());
        if limit == 0 || bins == 0 || bins > MAX_BINS || schedule_bytes > MAX_SCHEDULE_BYTES {
            return;
        }
        let Some(audio) = &clip.audio else {
            return;
        };
        let Some(summary) = copy_summary(summary) else {
            return;
        };
        while self.entries.len() >= limit
            || self.bins + bins > MAX_BINS
            || self.schedule_bytes + schedule_bytes > MAX_SCHEDULE_BYTES
        {
            let Some(old) = self.entries.pop_front() else {
                return;
            };
            self.bins -= old.summary.peaks.len();
            self.schedule_bytes -= old.schedule_bytes;
        }
        if self.entries.try_reserve(1).is_ok() {
            self.entries.push_back(Entry {
                pcm: audio.downgrade_data(),
                read,
                summary,
                schedule_bytes,
            });
            self.bins += bins;
            self.schedule_bytes += schedule_bytes;
        }
    }

    #[cfg(test)]
    pub(super) fn storage(&self) -> (usize, usize, usize) {
        (self.entries.len(), self.bins, self.schedule_bytes)
    }
}

fn copy_summary(summary: &PeakSummary) -> Option<PeakSummary> {
    let mut peaks = Vec::new();
    let mut mean_squares = Vec::new();
    peaks.try_reserve_exact(summary.peaks.len()).ok()?;
    mean_squares
        .try_reserve_exact(summary.mean_squares.len())
        .ok()?;
    peaks.extend_from_slice(&summary.peaks);
    mean_squares.extend_from_slice(&summary.mean_squares);
    Some(PeakSummary {
        peaks,
        mean_squares,
        identical_channels: summary.identical_channels,
    })
}
