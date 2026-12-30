//! Aligned stereo lanes borrowed by one effect stage. A window follows
//! modulation chunks and bypass splits without copying samples or rebasing IDs.
use super::{Error, ModulationSourceId, StereoFrame};
use std::ops::Range;

#[derive(Clone, Copy, Default)]
pub struct ModulationInputs<'a> {
    tracks: &'a [(ModulationSourceId, &'a [StereoFrame])],
    start: usize,
    len: usize,
}

impl<'a> ModulationInputs<'a> {
    /// Bind one finite, equal-length signal per source in strictly increasing ID order.
    pub fn new(tracks: &'a [(ModulationSourceId, &'a [StereoFrame])]) -> Result<Self, Error> {
        let len = tracks.first().map_or(0, |(_, track)| track.len());
        if tracks.len() > crate::MAX_MODULATION_SOURCES
            || tracks.windows(2).any(|p| p[0].0 >= p[1].0)
            || tracks.iter().any(|(_, track)| {
                track.len() != len || track.iter().flatten().any(|v| !v.is_finite())
            })
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            tracks,
            start: 0,
            len,
        })
    }

    pub fn window(self, range: Range<usize>) -> Result<Self, Error> {
        if self.tracks.is_empty() {
            return Ok(self);
        }
        if range.end > self.len || range.start > range.end {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            tracks: self.tracks,
            start: self.start + range.start,
            len: range.len(),
        })
    }

    pub(crate) fn is_empty(self) -> bool {
        self.tracks.is_empty()
    }

    pub(crate) fn matches_frames(self, frames: usize) -> bool {
        self.tracks.is_empty() || self.len == frames
    }

    pub(super) fn get(self, source: ModulationSourceId) -> Option<&'a [StereoFrame]> {
        let index = self
            .tracks
            .binary_search_by_key(&source, |&(id, _)| id)
            .ok()?;
        Some(&self.tracks[index].1[self.start..self.start + self.len])
    }
}

#[derive(Clone, Copy)]
pub(crate) struct AudioInput<'a> {
    pub local: &'a [StereoFrame],
    pub routed: ModulationInputs<'a>,
}
