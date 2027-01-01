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

/// During a replacement the old source may still own the prefix of this
/// track. Add the new monitor only from its independent punch onwards.
#[derive(Clone, Copy)]
struct Layer<'a> {
    source: &'a Source,
    monitor: Option<(&'a monitor::Lane, &'a Take)>,
}

impl RecordedTrackSource for Layer<'_> {
    fn track(&self) -> u64 {
        self.source.track()
    }
    fn is_instrument(&self) -> bool {
        self.source.is_instrument()
    }
    fn audio_playback_window(&self) -> Option<std::ops::Range<u64>> {
        self.source.audio_playback_window()
    }
    fn overdub_target(&self) -> Option<hex_engine::midi_capture::replay::OverdubTarget> {
        self.source.overdub_target()
    }
    fn midi_loop(&self) -> Option<Scheduled<'_>> {
        self.source.midi_loop()
    }
    fn render(&self, frame: u64, dry: &mut [Frame], timing: &dyn hex_engine::MidiTiming) {
        self.source.render(frame, dry, timing);
        if let Some((lane, take)) = self.monitor {
            lane.mix(take, frame, dry);
        }
    }
}

pub(crate) struct Loops<'a> {
    layers: [Layer<'a>; MAX_RECORDED_TRACKS],
    count: usize,
}

pub(crate) struct Tracks<'a> {
    tracks: [&'a dyn RecordedTrackSource; MAX_RECORDED_TRACKS],
    count: usize,
}

impl<'a> std::ops::Deref for Tracks<'a> {
    type Target = [&'a dyn RecordedTrackSource];
    fn deref(&self) -> &Self::Target {
        &self.tracks[..self.count]
    }
}

impl Loops<'_> {
    pub(crate) fn tracks(&self) -> Tracks<'_> {
        let mut tracks = [&self.layers[0] as &dyn RecordedTrackSource; MAX_RECORDED_TRACKS];
        for (target, layer) in tracks.iter_mut().zip(&self.layers[..self.count]) {
            *target = layer
        }
        Tracks {
            tracks,
            count: self.count,
        }
    }
}

impl Receiver {
    fn live(&self) -> impl Iterator<Item = &Source> {
        self.sealed
            .iter()
            .flatten()
            .chain(&self.active)
            .flat_map(|b| b.source.lanes())
            .filter(|s| !s.take.cancelled.load(Acquire))
    }

    pub(super) fn takes(&self) -> impl Iterator<Item = &Take> {
        self.live().map(|s| s.take.as_ref())
    }

    pub(super) fn loops(&self) -> Option<Loops<'_>> {
        let mut live = self.live();
        let first = live.next()?;
        let mut loops = Loops {
            layers: [Layer {
                source: first,
                monitor: None,
            }; MAX_RECORDED_TRACKS],
            count: 1,
        };
        for source in live {
            // The previous loop supplies the prefix of a same-track punch.
            // Its own stop frame cuts that prefix inside the render span.
            if !loops.layers[..loops.count]
                .iter()
                .any(|t| t.track() == source.take.current_track())
            {
                loops.layers[loops.count].source = source;
                loops.count += 1;
            }
        }
        if let Some(active) = &self.active {
            for lane in &active.monitors {
                if let Some(layer) = loops.layers[..loops.count]
                    .iter_mut()
                    .find(|l| l.track() == lane.track)
                    && let Some(take) = active
                        .source
                        .take
                        .lanes()
                        .find(|t| t.scene_track() == lane.track)
                {
                    layer.monitor = Some((lane, take));
                }
            }
        }
        Some(loops)
    }

    fn retire(slot: &mut Option<Bundle>, returned: &mut Producer<Bundle>) {
        if slot.as_ref().is_some_and(|s| s.source.take.released())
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
        for old in self
            .sealed
            .iter()
            .flatten()
            .flat_map(|s| s.source.take.lanes())
        {
            if old.current_track() == track && !old.cancelled.load(Acquire) {
                // Acknowledged punch is irreversible, like immediate Stop.
                old.stop_at.fetch_min(frame, Release);
                old.immediate_stop.store(true, Release);
            }
        }
    }
}
