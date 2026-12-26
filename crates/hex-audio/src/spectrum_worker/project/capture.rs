//! Callback-side project packet staging and UI-side published spectrum reader.

use super::super::{CaptureOutcome, MAX_CAPTURE_FRAMES};
use super::{MAX_PROJECT_CONTRIBUTION_FRAMES, ProjectSelection, PublishedProjectSpectrum};
use hex_engine::{Frame, ProjectSignal};
use rtrb::{Consumer, Producer};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

pub(super) struct ProjectPacket {
    pub(super) selection: ProjectSelection,
    pub(super) sequence: u64,
    pub(super) revision: u64,
    pub(super) captured_at: Instant,
    pub(super) frames: usize,
    pub(super) samples: Box<[Frame]>,
    pub(super) pre_main: Box<[Frame]>,
    pub(super) pre_main_valid: bool,
    pub(super) main_latency_frames: u32,
    pub(super) route_delays: [u32; super::MAX_PROJECT_TRACKS],
    pub(super) reference: Box<[Frame]>,
    pub(super) reference_valid: bool,
}

impl ProjectPacket {
    pub(super) fn data_bytes(&self) -> Option<usize> {
        let Self {
            selection: _,
            sequence: _,
            revision: _,
            captured_at: _,
            frames: _,
            samples,
            pre_main,
            pre_main_valid: _,
            main_latency_frames: _,
            route_delays: _,
            reference,
            reference_valid: _,
        } = self;
        std::mem::size_of_val(self)
            .checked_add(std::mem::size_of_val(samples.as_ref()))?
            .checked_add(std::mem::size_of_val(pre_main.as_ref()))?
            .checked_add(std::mem::size_of_val(reference.as_ref()))
    }
}

pub(crate) struct ProjectCapture {
    pub(super) producer: Producer<Box<ProjectPacket>>,
    pub(super) returned: Consumer<Box<ProjectPacket>>,
    pub(super) packet: Option<Box<ProjectPacket>>,
    pub(super) selection: Option<ProjectSelection>,
    pub(super) sequence: u64,
    pub(super) exhausted: bool,
    pub(super) expected: usize,
    pub(super) seen: [bool; MAX_CAPTURE_FRAMES],
    pub(super) valid: bool,
    pub(super) validated_revision: Option<(u64, u64)>,
    pub(super) route_delays: [u32; super::MAX_PROJECT_TRACKS],
    pub(super) contribution_frames_left: usize,
}
impl ProjectCapture {
    pub(crate) fn observing(&self) -> bool {
        self.valid
    }
    pub(crate) fn ring_identity(&self) -> (usize, usize) {
        (
            self.producer.buffer() as *const _ as usize,
            self.returned.buffer() as *const _ as usize,
        )
    }
    #[cfg(test)]
    pub(crate) fn staged(&self, signal: ProjectSignal) -> Option<&[Frame]> {
        if !self.valid {
            return None;
        }
        let packet = self.packet.as_ref()?;
        let layer = match signal {
            ProjectSignal::Master => 0,
            ProjectSignal::Track(id) => packet.selection.tracks().binary_search(&id).ok()? + 1,
            ProjectSignal::Return(_)
            | ProjectSignal::PreMain { .. }
            | ProjectSignal::Unavailable => return None,
        };
        Some(
            &packet.samples[layer * MAX_CAPTURE_FRAMES..layer * MAX_CAPTURE_FRAMES + self.expected],
        )
    }
    pub(crate) fn selection(&self) -> Option<ProjectSelection> {
        self.selection
    }
    pub(crate) fn needs_source_validation(
        &self,
        selection: ProjectSelection,
        revision: u64,
    ) -> bool {
        self.validated_revision != Some((selection.token, revision))
    }
    pub(crate) fn source_validated(
        &mut self,
        selection: ProjectSelection,
        revision: u64,
        delay: impl Fn(u64) -> u32,
    ) {
        // Only look up graph timing when the selection or playback changes.
        for (slot, &id) in self.route_delays.iter_mut().zip(selection.tracks()) {
            *slot = delay(id);
        }
        self.validated_revision = Some((selection.token, revision));
    }
    pub(crate) fn begin(
        &mut self,
        selection: Option<ProjectSelection>,
        frames: usize,
        source_valid: bool,
    ) {
        self.selection = selection.filter(|s| s.active);
        if self.packet.is_none() {
            self.packet = self.returned.pop().ok();
        }
        self.expected = frames;
        self.contribution_frames_left = MAX_PROJECT_CONTRIBUTION_FRAMES;
        self.seen.fill(false);
        self.valid =
            source_valid && frames > 0 && frames <= MAX_CAPTURE_FRAMES && self.selection.is_some();
        if self.valid
            && let (Some(packet), Some(selection)) = (self.packet.as_mut(), self.selection)
        {
            packet.selection = selection;
            packet.frames = frames.min(MAX_CAPTURE_FRAMES);
            // Only the bounded selected prefix is touched. Unselected tracks
            // cannot increase callback work or leak old packet contents.
            packet.samples[..selection.layer_count() * MAX_CAPTURE_FRAMES].fill([0.0; 2]);
            packet.pre_main[..packet.frames].fill([0.0; 2]);
            packet.pre_main_valid = false;
            packet.main_latency_frames = 0;
            let count = selection.tracks().len();
            packet.route_delays[..count].copy_from_slice(&self.route_delays[..count]);
            packet.reference[..packet.frames].fill([0.0; 2]);
            packet.reference_valid = false;
        } else {
            self.valid = false;
        }
    }
    pub(crate) fn observe(&mut self, signal: ProjectSignal, offset: usize, frames: &[Frame]) {
        if !self.valid {
            return;
        }
        let Some(end) = offset
            .checked_add(frames.len())
            .filter(|end| *end <= self.expected)
        else {
            self.valid = false;
            return;
        };
        if let ProjectSignal::PreMain {
            main_latency_frames,
        } = signal
        {
            if let Some(packet) = self.packet.as_mut() {
                packet.pre_main[offset..end].copy_from_slice(frames);
                packet.pre_main_valid = true;
                packet.main_latency_frames = main_latency_frames;
            }
            return;
        }
        let Some(remaining) = self.contribution_frames_left.checked_sub(frames.len()) else {
            self.valid = false;
            return;
        };
        self.contribution_frames_left = remaining;
        let Some(packet) = self.packet.as_mut() else {
            self.valid = false;
            return;
        };
        let layer = match signal {
            ProjectSignal::Track(id) => match packet.selection.tracks().binary_search(&id) {
                Ok(index) => index + 1,
                Err(_) => return,
            },
            ProjectSignal::Master => {
                if self.seen[offset..end].iter().any(|seen| *seen) {
                    self.valid = false;
                    return;
                }
                self.seen[offset..end].fill(true);
                0
            }
            ProjectSignal::Unavailable => {
                self.valid = false;
                return;
            }
            ProjectSignal::Return(_) | ProjectSignal::PreMain { .. } => return,
        };
        let destination = &mut packet.samples
            [layer * MAX_CAPTURE_FRAMES + offset..layer * MAX_CAPTURE_FRAMES + end];
        if layer == 0 {
            destination.copy_from_slice(frames);
        } else {
            for (to, from) in destination.iter_mut().zip(frames) {
                to[0] += from[0];
                to[1] += from[1];
            }
        }
    }
    pub(crate) fn observe_reference(&mut self, offset: usize, frames: &[Frame]) {
        if !self.valid {
            return;
        }
        let Some(end) = offset
            .checked_add(frames.len())
            .filter(|end| *end <= self.expected)
        else {
            return;
        };
        if let Some(packet) = self.packet.as_mut() {
            packet.reference[offset..end].copy_from_slice(frames);
            packet.reference_valid = true;
        }
    }
    pub(crate) fn finish(
        &mut self,
        captured_at: Instant,
        revision: u64,
        valid: bool,
    ) -> Option<CaptureOutcome> {
        self.selection?;
        if self.exhausted {
            return Some(CaptureOutcome::SequenceExhausted);
        }
        let sequence = self.sequence;
        match sequence.checked_add(1) {
            Some(next) => self.sequence = next,
            None => self.exhausted = true,
        }
        if !valid
            || !self.valid
            || !self.seen[..self.expected.min(MAX_CAPTURE_FRAMES)]
                .iter()
                .all(|s| *s)
        {
            self.valid = false;
            return Some(CaptureOutcome::Skipped { sequence });
        }
        self.valid = false;
        let Some(mut packet) = self.packet.take() else {
            return Some(CaptureOutcome::Skipped { sequence });
        };
        packet.sequence = sequence;
        packet.revision = revision;
        packet.captured_at = captured_at;
        match self.producer.push(packet) {
            Ok(()) => Some(CaptureOutcome::Queued { sequence }),
            Err(rtrb::PushError::Full(packet)) => {
                self.packet = Some(packet);
                Some(CaptureOutcome::QueueFull { sequence })
            }
        }
    }
}

/// Off-callback latest-wins handoff slot between `ProjectWorker` and `ProjectReader`.
/// Newer analyzed frames overwrite an unread older frame instead of being dropped.
#[derive(Default)]
pub(super) struct ProjectDisplay {
    pub latest: Option<PublishedProjectSpectrum>,
    pub terrain: super::terrain::TerrainSender,
}
pub(super) type LatestProjectSlot = Arc<Mutex<ProjectDisplay>>;

pub(crate) struct ProjectReader {
    pub(super) results: LatestProjectSlot,
    pub(super) latest: Option<PublishedProjectSpectrum>,
    pub(super) identity: (usize, usize),
}
impl ProjectReader {
    pub(crate) fn terrain_tap(&self, generation: u64) -> super::TerrainTap {
        self.results
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .terrain
            .subscribe(generation)
    }

    pub(crate) fn ring_identity(&self) -> (usize, usize) {
        self.identity
    }
    pub(crate) fn latest_at(
        &mut self,
        now: Instant,
        selection: ProjectSelection,
    ) -> Option<PublishedProjectSpectrum> {
        if let Some(result) = self
            .results
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .latest
            .take()
        {
            self.latest = Some(result);
        }
        if self
            .latest
            .as_ref()
            .is_some_and(|r| r.selection != selection || !r.is_fresh_at(now))
        {
            self.latest = None;
        }
        self.latest.clone()
    }
}
