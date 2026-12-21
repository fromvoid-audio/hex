//! Reuse dry musical peaks across control-side recompiles. Keep at most one
//! arrangement's bin budget and never pin source PCM or variable-size schedules.
use super::{Clip, PeakSummary, RepeatSchedule};
use std::{
    collections::VecDeque,
    sync::{Arc, Weak},
};

const MAX_BINS: usize = 262_144;

#[derive(PartialEq, Eq)]
struct Read {
    active: bool,
    length: u64,
    offset: usize,
    source_length: usize,
    looping: bool,
    phase: u64,
    view: Option<crate::clip::FrameView>,
    repeat: Option<(u64, crate::MusicalRepeat)>,
}

struct Entry {
    pcm: Weak<crate::AudioData>,
    read: Read,
    summary: PeakSummary,
}

#[derive(Default)]
pub(super) struct DryPeaks {
    entries: VecDeque<Entry>,
    bins: usize,
}

impl DryPeaks {
    // Match Clip::read_at(..., false) after resident_phase has excluded
    // reversed, sparse and streamed sources. Only constant musical repeats
    // depend on absolute placement here.
    fn read(clip: &Clip, phase: u64) -> Option<Read> {
        let metadata = clip.metadata.as_deref();
        let repeat = match metadata.and_then(|m| m.musical_repeat.as_ref()) {
            None => None,
            Some(RepeatSchedule::Constant(clock)) => Some((clip.start, *clock)),
            Some(_) => return None,
        };
        Some(Read {
            active: clip.active,
            length: clip.end - clip.start,
            offset: clip.source_offset,
            source_length: clip.source_length,
            looping: clip.looping,
            phase,
            view: metadata.and_then(|m| m.frame_view),
            repeat,
        })
    }

    pub(super) fn get(&self, clip: &Clip, phase: u64, bins: usize) -> Option<PeakSummary> {
        let pcm = Arc::as_ptr(clip.audio.as_ref()?.shared_data());
        let read = Self::read(clip, phase)?;
        let entry =
            self.entries.iter().rev().find(|e| {
                e.pcm.as_ptr() == pcm && e.summary.peaks.len() == bins && e.read == read
            })?;
        copy_summary(&entry.summary)
    }

    pub(super) fn insert(&mut self, clip: &Clip, phase: u64, summary: &PeakSummary, limit: usize) {
        let bins = summary.peaks.len();
        if limit == 0 || bins == 0 || bins > MAX_BINS {
            return;
        }
        let Some(read) = Self::read(clip, phase) else {
            return;
        };
        let Some(audio) = &clip.audio else {
            return;
        };
        let Some(summary) = copy_summary(summary) else {
            return;
        };
        while self.entries.len() >= limit || self.bins + bins > MAX_BINS {
            let Some(old) = self.entries.pop_front() else {
                return;
            };
            self.bins -= old.summary.peaks.len();
        }
        if self.entries.try_reserve(1).is_ok() {
            self.entries.push_back(Entry {
                pcm: audio.downgrade_data(),
                read,
                summary,
            });
            self.bins += bins;
        }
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
