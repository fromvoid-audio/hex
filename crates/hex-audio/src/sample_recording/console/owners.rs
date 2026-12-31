//! Ownership of sealed takes while a new destination is preparing. An
//! incoming reservation is separate from the previous source until punch.
//! Only control destroys a take or its event buffers.
use super::*;
use hex_engine::session_playback::{MAX_RECORDED_TRACKS, RecordedTrackSource};

pub(super) const PREVIOUS: usize = MAX_RECORDED_TRACKS - 1;
pub(super) const RETURNS: usize = MAX_RECORDED_TRACKS;

impl Sender {
    pub(super) fn live(&self) -> impl Iterator<Item = &Take> {
        self.active
            .iter()
            .chain(&self.sealed)
            .flat_map(|s| s.lanes())
            .filter(|t| !t.cancelled.load(Acquire))
    }

    /// One queue entry owns the complete allocation until its last lane
    /// retires. Do not spend a stopped sibling's storage a second time.
    pub(super) fn free_slots(&self) -> usize {
        let held: usize = self
            .active
            .iter()
            .chain(&self.sealed)
            .filter(|s| !s.released())
            .map(|s| 1 + s.additional.len())
            .sum();
        MAX_RECORDED_TRACKS.saturating_sub(held)
    }

    pub(in crate::sample_recording) fn reclaim(&mut self) {
        for _ in 0..RETURNS {
            if self.retired.pop().is_err() {
                break;
            }
        }
        self.sealed.retain(|t| !t.released());
        if self.active.as_ref().is_some_and(|t| t.released()) {
            self.active = None;
        }
    }

    pub(super) fn admit(&mut self, next: &Take) -> Result<(), Invalid> {
        self.reclaim();
        if self.incoming.is_full() || self.incoming.is_abandoned() {
            return Err(Invalid("previous clip recording is still pending"));
        }
        for take in self.live() {
            if !take.sealed.load(Acquire) {
                return Err(Invalid("finish the current clip recording first"));
            }
            if next.lanes().any(|n| take.owns(n.cell.track, n.cell.scene)) {
                return Err(Invalid("this clip is still saving"));
            }
            if take.midi && next.midi && take.current_track() != next.cell.track {
                return Err(Invalid(
                    "wait for the previous instrument clip to finish saving",
                ));
            }
        }
        if next.additional.len() >= self.free_slots() {
            return Err(Invalid(
                "all clip recording slots are in use · wait for a save or stop a clip",
            ));
        }
        Ok(())
    }
}

pub(crate) struct Loops<'a> {
    tracks: [&'a dyn RecordedTrackSource; MAX_RECORDED_TRACKS],
    count: usize,
}

impl Loops<'_> {
    pub(crate) fn tracks(&self) -> &[&dyn RecordedTrackSource] {
        &self.tracks[..self.count]
    }
}

impl Receiver {
    fn live(&self) -> impl Iterator<Item = &Source> {
        self.sealed
            .iter()
            .flatten()
            .chain(&self.active)
            .flat_map(Source::lanes)
            .filter(|s| !s.take.cancelled.load(Acquire))
    }

    pub(super) fn takes(&self) -> impl Iterator<Item = &Take> {
        self.live().map(|s| s.take.as_ref())
    }

    pub(super) fn loops(&self) -> Option<Loops<'_>> {
        let mut live = self.live();
        let first = live.next()?;
        let mut loops = Loops {
            tracks: [first; MAX_RECORDED_TRACKS],
            count: 1,
        };
        for source in live {
            // The previous loop supplies the prefix of a same-track punch.
            // Its own stop frame cuts that prefix inside the render span.
            if !loops
                .tracks()
                .iter()
                .any(|t| t.track() == source.take.current_track())
            {
                loops.tracks[loops.count] = source;
                loops.count += 1;
            }
        }
        Some(loops)
    }

    fn retire(slot: &mut Option<Source>, returned: &mut Producer<Source>) {
        if slot.as_ref().is_some_and(|s| s.take.released())
            && let Some(source) = slot.take()
            && let Err(PushError::Full(source)) = returned.push(source)
        {
            *slot = Some(source);
        }
    }

    pub(super) fn poll(&mut self) {
        for slot in &mut self.sealed {
            Self::retire(slot, &mut self.retired);
        }
        Self::retire(&mut self.active, &mut self.retired);
        if self.incoming.is_empty() {
            return;
        }
        if self.active.is_some() {
            let Some(slot) = self.sealed.iter_mut().find(|s| s.is_none()) else {
                return;
            };
            *slot = self.active.take();
        }
        self.active = self.incoming.pop().ok();
    }

    pub(super) fn replace_at(&self, track: u64, frame: u64) {
        for old in self.sealed.iter().flatten().flat_map(|s| s.take.lanes()) {
            if old.current_track() == track && !old.cancelled.load(Acquire) {
                // Acknowledged punch is irreversible, like immediate Stop.
                old.stop_at.fetch_min(frame, Release);
                old.immediate_stop.store(true, Release);
            }
        }
    }
}
