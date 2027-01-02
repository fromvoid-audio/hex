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
    track: AtomicU64,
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
        self.cell_at(self.sequence.len())
    }

    fn cell_at(&self, count: usize) -> RecordedCell {
        count
            .checked_sub(1)
            .and_then(|i| self.sequence.slots.get(i))
            .map_or(self.cell, |s| RecordedCell {
                track: s.track.load(Relaxed),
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

    pub(super) fn current_track(&self) -> u64 {
        self.sequence
            .last()
            .map_or(self.cell.track, |s| s.track.load(Relaxed))
    }

    pub(super) fn owns(&self, track: u64, scene: u64) -> bool {
        (track, scene) == (self.cell.track, self.cell.scene)
            || self
                .sequence
                .slots
                .iter()
                .take(self.sequence.len())
                .any(|s| s.track.load(Relaxed) == track && s.scene.load(Relaxed) == scene)
    }

    /// The callback can project the grid while control withdraws and
    /// reuses a slot. No route changes until we claim the original serial.
    pub(crate) fn successor(&self) -> Option<Successor<'_>> {
        let index = self.sequence.len();
        let slot = self.sequence.slots.get(index)?;
        let id = slot.request.load(Acquire);
        if id == 0 || id == UNSET {
            return None;
        }
        let grid = slot
            .grid
            .load(Relaxed)
            .checked_sub(1)
            .and_then(|i| LaunchQuantization::GLOBAL_CHOICES.get(usize::from(i)))
            .copied()?;
        Some(Successor {
            take: self,
            slot,
            id,
            index,
            grid,
        })
    }

    #[cfg(test)]
    pub(crate) fn advance_console(
        &self,
        frame: u64,
        frames: usize,
        midi_id: Option<u64>,
        project: impl FnOnce(LaunchQuantization) -> Option<(u64, u64)>,
        reserved: impl Fn(u64) -> bool,
    ) {
        if let Some(next) = self.successor() {
            let at = project(next.grid);
            next.advance(
                frame,
                frames,
                midi_id,
                at,
                reserved(self.current_track()),
                |track, _| reserved(track),
            );
        }
    }
}

pub(crate) struct Successor<'a> {
    take: &'a Take,
    slot: &'a Slot,
    id: u64,
    index: usize,
    pub(crate) grid: LaunchQuantization,
}

impl Successor<'_> {
    pub(crate) fn source_track(&self) -> u64 {
        self.take.current_track()
    }

    /// On a different track, reserve its dry route after the serial
    /// claim and before publication. A racing explicit launch wins.
    /// Return the exact replacement edge for a previous temporary loop.
    pub(crate) fn advance(
        self,
        frame: u64,
        frames: usize,
        midi_id: Option<u64>,
        projection: Option<(u64, u64)>,
        source_ready: bool,
        transfer: impl FnOnce(u64, LaunchQuantization) -> bool,
    ) -> Option<(u64, u64)> {
        let Self {
            take,
            slot,
            id,
            index,
            grid,
        } = self;
        let decline = || {
            let _ = slot.request.compare_exchange(id, 0, AcqRel, Acquire);
            None
        };
        let Some((at, beat)) = projection else {
            return decline();
        };
        if !source_ready
            || take.cancelled.load(Acquire)
            || take.grid.load(Acquire) != 0
            || take.boundary().is_some()
            || take.stopping()
            || take.midi && midi_id.and_then(|id| take.midi_punch(id)).is_none()
        {
            return decline();
        }
        if at <= take.loop_start() || at < frame || at - frame >= frames as u64 {
            return None;
        }
        if !take.midi
            && at.saturating_sub(take.start.load(Acquire)) >= (take.samples.len() - FRAMES) as u64
        {
            return decline();
        }
        slot.request
            .compare_exchange(id, UNSET, AcqRel, Acquire)
            .ok()?;
        let track = slot.track.load(Relaxed);
        let changing = track != take.current_track();
        if changing && !transfer(track, grid) {
            slot.request.store(0, Release);
            return None;
        }
        slot.frame.store(at, Relaxed);
        slot.beat.store(beat, Relaxed);
        take.sequence.count.store((index + 1) as u8, Release);
        changing.then_some((track, at))
    }
}

/// Headroom in the loop bank and the current sequence. Available space
/// does not override admission checks for occupied or incompatible routes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConsoleCapacity {
    pub free_loops: usize,
    pub current: Option<RecordedCell>,
    pub confirmed_cells: usize,
    pub queued: bool,
    /// Independent cell changes are unavailable during a scene take.
    pub multi_track: bool,
    pub free_cells: usize,
    pub remaining_audio_frames: Option<u64>,
    pub writer: Option<ConsoleWriterStatus>,
}

impl Control {
    pub(crate) fn console_capacity(&self, frame: u64) -> ConsoleCapacity {
        let mut capacity = ConsoleCapacity {
            free_loops: self.console.free_slots(),
            current: None,
            confirmed_cells: 0,
            queued: false,
            multi_track: false,
            free_cells: SLOTS + 1,
            remaining_audio_frames: None,
            writer: None,
        };
        let Some(take) = self
            .console
            .active
            .as_ref()
            .filter(|t| !t.cancelled.load(Acquire))
        else {
            return capacity;
        };
        // One acquire fixes the foreground identity and the extent of the
        // immutable prefix even if a switch is confirmed while we read it.
        let count = take.sequence.len();
        capacity.current = Some(take.cell_at(count));
        let start = take.start.load(Acquire);
        capacity.confirmed_cells = count + usize::from(start != UNSET);
        capacity.queued = start == UNSET
            || take
                .sequence
                .slots
                .get(count)
                .is_some_and(|s| s.request.load(Acquire) != 0);
        capacity.free_cells = SLOTS + 1 - capacity.confirmed_cells - usize::from(capacity.queued);
        capacity.multi_track = !take.additional.is_empty();
        if capacity.multi_track {
            capacity.free_cells = 0;
        }
        if let Some(take) = take.audio_lane() {
            let elapsed = frame.saturating_sub(start);
            capacity.remaining_audio_frames = Some(if take.sealed.load(Acquire) {
                0
            } else {
                take.reserved_audio_frames()
                    .saturating_sub(FRAMES as u64)
                    .saturating_sub(elapsed)
            });
            capacity.writer = Some(take.writer.snapshot(take));
        }
        capacity
    }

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
        self.queue_destination(from, from.track, scene, grid)
    }

    pub(crate) fn queue_destination(
        &mut self,
        from: RecordedCell,
        track: u64,
        scene: u64,
        grid: LaunchQuantization,
    ) -> Result<ConsoleCut, Invalid> {
        let take = self
            .console
            .active
            .as_ref()
            .filter(|t| {
                !t.cancelled.load(Acquire)
                    && t.additional.is_empty()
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
        if track == 0 || scene == 0 || self.console.live().any(|t| t.owns(track, scene)) {
            return Err(Invalid("choose an empty scene on this track"));
        }
        let code = grid_code(grid).ok_or(Invalid("unsupported launch grid"))?;
        let cell = RecordedCell {
            serial: serial()?,
            track,
            scene,
        };
        slot.track.store(track, Relaxed);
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
