//! Successive cells on one input share its ordered events or PCM. The
//! producer keeps recording through the cut. Only the last cell can loop.
//! The editor retains each acknowledgement until its own edit is secure.
use super::*;
use std::sync::atomic::Ordering::AcqRel;

const SLOTS: usize = hex_engine::session_playback::MAX_RECORDED_TRACKS - 1;

pub(super) fn serial() -> Result<u64, Invalid> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_update(Relaxed, Relaxed, |id| id.checked_add(1))
        .map_err(|_| Invalid("recording identity exhausted"))
}

#[derive(Default)]
struct Slot {
    // Zero is vacant. Control releases a fresh serial after writing the
    // request. The callback claims that exact serial or loses to Cancel.
    request: AtomicU64,
    scene: AtomicU64,
    serial: AtomicU64,
    grid: AtomicU8,
    frame: AtomicU64,
    beat: AtomicU64,
}

impl Slot {
    fn on_grid(&self) -> bool {
        Some(self.grid.load(Relaxed)) != grid_code(LaunchQuantization::Immediate)
    }
}

#[derive(Default)]
pub(super) struct Sequence {
    count: AtomicU8,
    slots: [Slot; SLOTS],
}

impl Sequence {
    fn len(&self) -> usize {
        usize::from(self.count.load(Acquire))
    }
    fn last(&self) -> Option<&Slot> {
        self.slots.get(self.len().checked_sub(1)?)
    }
    pub(super) fn pending(&self) -> bool {
        self.slots
            .get(self.len())
            .is_some_and(|s| s.request.load(Acquire) != 0)
    }
}

/// A control-side receipt for a single reserved destination. A confirmed
/// cut survives retirement of the input and the temporary loop.
pub struct ConsoleCut {
    take: Arc<Take>,
    index: usize,
    cell: RecordedCell,
}

impl ConsoleCut {
    pub fn cell(&self) -> RecordedCell {
        self.cell
    }

    pub fn confirmed(&self) -> Option<(u64, u64)> {
        let slot = self.take.sequence.slots.get(self.index)?;
        (self.index < self.take.sequence.len() && slot.serial.load(Relaxed) == self.cell.serial)
            .then(|| (slot.frame.load(Relaxed), slot.beat.load(Relaxed)))
    }

    /// The preceding audio cell's exclusive end in the original file and
    /// its period in raw beats. Only two grid edges define a musical period.
    /// Read the immutable confirmed slots, even after a later cut or Stop.
    pub fn previous_audio_window(&self) -> Option<(u64, Option<u64>)> {
        if self.take.midi {
            return None;
        }
        let (end, beat) = self.confirmed()?;
        let (first, first_beat) = self.take.punch()?;
        let slots = &self.take.sequence.slots;
        let (start_beat, on_grid) = match self.index.checked_sub(1) {
            None => (first_beat, self.take.input_on_grid()),
            Some(index) => {
                let previous = slots.get(index)?;
                (previous.beat.load(Relaxed), previous.on_grid())
            }
        };
        let period = if on_grid && slots.get(self.index)?.on_grid() {
            Some(beat.checked_sub(start_beat).filter(|n| *n > 0)?)
        } else {
            None
        };
        Some((end.checked_sub(first)?, period))
    }

    /// Check confirmation after observing a false pending state.
    pub fn pending(&self) -> bool {
        let Some(slot) = self.take.sequence.slots.get(self.index) else {
            return false;
        };
        let state = slot.request.load(Acquire);
        if state == UNSET {
            return self.index >= self.take.sequence.len()
                && slot.serial.load(Relaxed) == self.cell.serial;
        }
        state == self.cell.serial
            && !self.take.cancelled.load(Acquire)
            && !self.take.sealed.load(Acquire)
    }

    /// False means the callback won the race or the request was withdrawn.
    pub fn cancel(&self) -> bool {
        self.take.sequence.slots.get(self.index).is_some_and(|s| {
            s.request
                .compare_exchange(self.cell.serial, 0, AcqRel, Acquire)
                .is_ok()
        })
    }
}

impl Take {
    pub(super) fn current_cell(&self) -> RecordedCell {
        self.sequence.last().map_or(self.cell, |s| RecordedCell {
            track: self.cell.track,
            scene: s.scene.load(Relaxed),
            serial: s.serial.load(Relaxed),
        })
    }

    pub(super) fn current_punch(&self) -> Option<(u64, u64)> {
        self.sequence
            .last()
            .map(|s| (s.frame.load(Relaxed), s.beat.load(Relaxed)))
            .or_else(|| self.punch())
    }

    pub(super) fn loop_start(&self) -> u64 {
        self.sequence
            .last()
            .map_or_else(|| self.start.load(Acquire), |s| s.frame.load(Relaxed))
    }

    pub(super) fn loop_on_grid(&self) -> bool {
        self.sequence
            .last()
            .map_or_else(|| self.input_on_grid(), Slot::on_grid)
    }

    pub(super) fn owns(&self, track: u64, scene: u64) -> bool {
        track == self.cell.track
            && (scene == self.cell.scene
                || self
                    .sequence
                    .slots
                    .iter()
                    .take(self.sequence.len())
                    .any(|s| s.scene.load(Relaxed) == scene))
    }

    /// Project only from the actual render span. A route change takes
    /// precedence, and a missed precondition leaves the first take intact.
    pub(crate) fn advance_console(
        &self,
        frame: u64,
        frames: usize,
        midi_id: Option<u64>,
        project: impl FnOnce(LaunchQuantization) -> Option<(u64, u64)>,
        reserved: impl FnOnce(u64) -> bool,
    ) {
        let index = self.sequence.len();
        let Some(slot) = self.sequence.slots.get(index) else {
            return;
        };
        let id = slot.request.load(Acquire);
        if id == 0 || id == UNSET {
            return;
        }
        let decline = || {
            let _ = slot.request.compare_exchange(id, 0, AcqRel, Acquire);
        };
        let Some(grid) = slot
            .grid
            .load(Relaxed)
            .checked_sub(1)
            .and_then(|i| LaunchQuantization::GLOBAL_CHOICES.get(usize::from(i)))
            .copied()
        else {
            return decline();
        };
        let Some((at, beat)) = project(grid) else {
            return decline();
        };
        if self.cancelled.load(Acquire)
            || self.grid.load(Acquire) != 0
            || self.boundary().is_some()
            || self.stopping()
            || self.midi && midi_id.and_then(|id| self.midi_punch(id)).is_none()
            || !reserved(self.cell.track)
        {
            return decline();
        }
        if at <= self.loop_start() || at < frame || at - frame >= frames as u64 {
            return;
        }
        if !self.midi
            && at.saturating_sub(self.start.load(Acquire)) >= (self.samples.len() - FRAMES) as u64
        {
            return decline();
        }
        // Cancellation can recycle this slot, but never this serial. The
        // count releases only complete entries and never moves backwards.
        if slot
            .request
            .compare_exchange(id, UNSET, AcqRel, Acquire)
            .is_ok()
        {
            slot.frame.store(at, Relaxed);
            slot.beat.store(beat, Relaxed);
            self.sequence.count.store((index + 1) as u8, Release);
        }
    }
}

impl Control {
    pub(crate) fn console_cell(&self) -> Option<RecordedCell> {
        let take = self.console.active.as_ref()?;
        (!take.cancelled.load(Acquire)).then(|| take.current_cell())
    }

    pub(crate) fn queue_next_cell(
        &mut self,
        from: RecordedCell,
        scene: u64,
        grid: LaunchQuantization,
    ) -> Result<ConsoleCut, Invalid> {
        let take = self
            .console
            .active
            .as_ref()
            .filter(|t| {
                !t.cancelled.load(Acquire)
                    && t.punch().is_some()
                    && t.grid.load(Acquire) == 0
                    && !t.stopping()
                    && !t.sealed.load(Acquire)
            })
            .ok_or(Invalid("the original clip is no longer recording"))?;
        let sequence = &take.sequence;
        let index = sequence.len();
        let slot = sequence
            .slots
            .get(index)
            .ok_or(Invalid("finish these 16 clips before recording another"))?;
        if slot.request.load(Acquire) != 0 {
            return Err(Invalid("a new clip is already queued"));
        }
        // Match the predecessor only after observing a free slot at
        // this count. An older queued cut could be published during admission.
        if take.current_cell() != from {
            return Err(Invalid("the recording destination has changed"));
        }
        if scene == 0 || self.console.live().any(|t| t.owns(from.track, scene)) {
            return Err(Invalid("choose an empty scene on this track"));
        }
        let code = grid_code(grid).ok_or(Invalid("unsupported launch grid"))?;
        let cell = RecordedCell {
            serial: serial()?,
            track: from.track,
            scene,
        };
        slot.scene.store(scene, Relaxed);
        slot.grid.store(code, Relaxed);
        slot.serial.store(cell.serial, Relaxed);
        slot.request.store(cell.serial, Release);
        Ok(ConsoleCut {
            take: Arc::clone(take),
            index,
            cell,
        })
    }
}
