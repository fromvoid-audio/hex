//! Pure, bounded continuous MIDI drawing resolution.
//!
//! Hex's off-grid quarter-beat lattice and lowest-ID baseline overlap choice
//! are explicit stroke policies.
mod index;
mod traversal;

#[cfg(test)]
mod tests;

use self::{
    index::{Interval, build_interval_index},
    traversal::validate_point,
};
use crate::midi_drag::{MidiGrid, creation_start_aligned, last_grid_at_or_before};
use hex_project::{ClipId, Command, MidiNoteInsert, NoteId, midi_note_capacity};
use std::{collections::HashMap, sync::Arc};

// Bound work in one pointer gesture independently of the project size.
const MAX_STROKE_CELLS: usize = 65_536;
const MAX_BASELINE_PROBES: usize = MAX_STROKE_CELLS * 16;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl CanvasBounds {
    pub fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrokeContext {
    pub generation: u64,
    pub revision: u64,
    pub clip: ClipId,
    pub clip_length: u64,
    pub minimum_gate: u64,
    pub grid: MidiGrid,
    pub effective_grid: MidiGrid,
    pub grid_origin: u64,
    pub snap_modifier: bool,
    pub pitch_modifier: bool,
    pub view_start: i128,
    pub view_span: u64,
    pub pitch: crate::midi_pitch_viewport::PitchViewport,
    pub bounds: CanvasBounds,
    pub pitch_locked: bool,
    pub draw_mode: bool,
}

impl StrokeContext {
    /// Authoring may reveal time beyond the source. This bounds pointer-derived
    /// previews only; canonical growth occurs once, through the typed edit.
    pub fn authoring_length(self) -> Option<u64> {
        self.view_start
            .checked_add(i128::from(self.view_span))
            .and_then(|end| u64::try_from(end.max(i128::from(self.clip_length))).ok())
    }

    /// Grid-aligned working origin for unsigned note coordinates. Only commit
    /// the translation if the completed gesture actually inserts before zero.
    pub fn authoring_prefix(self) -> Option<u64> {
        if self.view_start >= 0 {
            return Some(0);
        }
        let (_, prefix) = crate::midi_viewport_grid::source_prefix(
            self.view_start,
            u64::MAX - self.authoring_length()?,
            self.view_start,
            self.view_span,
            self.grid
                .step_raw()
                .unwrap_or(hex_project::BeatTime::ONE.raw()),
        )?;
        Some(prefix)
    }

    fn is_valid(self) -> bool {
        self.minimum_gate > 0
            && self.view_span > 0
            && self.clip_length > 0
            && self.view_span <= crate::midi_scene::zoom_limit(self.clip_length)
            && self.view_start == crate::midi_scene::clamp_start(self.view_start, self.view_span)
            && self
                .view_start
                .checked_add(i128::from(self.view_span))
                .is_some()
            && self.bounds.is_valid()
            && self.draw_mode
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StrokePoint {
    /// Pointer time including the working origin from StrokeContext::authoring_prefix.
    pub beat_raw: u64,
    pub pitch: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BaselineNote {
    pub id: NoteId,
    pub start: u64,
    pub duration: u64,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrokeError {
    InvalidContext,
    InvalidPoint,
    InvalidBaseline,
    TooManyNotes,
    TooManyCells,
    TooMuchBaselineWork,
    Allocation,
}

#[derive(Default)]
pub struct StrokePreview {
    pub source_prefix: u64,
    pub removed: Vec<NoteId>,
    pub inserted: Vec<MidiNoteInsert>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Cell {
    time: i64,
    pitch: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Remove(NoteId),
    Insert(MidiNoteInsert),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Brush {
    Draw,
    FillSteps,
    EraseSteps,
}

pub struct MidiStroke {
    brush: Brush,
    context: StrokeContext,
    authoring_length: u64,
    source_prefix: u64,
    intervals: Vec<Interval>,
    prefix_max_end: Vec<u64>,
    pitch_ranges: [(usize, usize); 128],
    anchor: u64,
    step: u64,
    down_pitch: u8,
    last_cell: Cell,
    active: HashMap<Cell, Action>,
    baseline_cache: HashMap<Cell, Option<NoteId>>,
    down_hit: Option<NoteId>,
    initial_cell: Cell,
    preview: Arc<StrokePreview>,
    preview_version: u64,
    traversed: usize,
    baseline_probes: usize,
    last_inserted: Option<(u8, u8)>,
    auditioned_live: bool,
    cancelled: bool,
}

impl MidiStroke {
    pub fn begin(
        context: StrokeContext,
        clip_length: u64,
        baseline: Arc<[BaselineNote]>,
        down: StrokePoint,
    ) -> Result<Self, StrokeError> {
        Self::begin_with_hit(context, clip_length, baseline, down, None)
    }

    pub fn begin_with_hit(
        context: StrokeContext,
        clip_length: u64,
        baseline: Arc<[BaselineNote]>,
        down: StrokePoint,
        down_hit: Option<NoteId>,
    ) -> Result<Self, StrokeError> {
        Self::start(context, clip_length, baseline, down, down_hit, Brush::Draw)
    }

    /// The first step sets the operation for the entire row gesture. A note
    /// that sustains into a later step can only be erased from its onset.
    pub fn begin_steps(
        context: StrokeContext,
        baseline: Arc<[BaselineNote]>,
        down: StrokePoint,
    ) -> Result<Self, StrokeError> {
        if !context.pitch_locked || context.effective_grid.step_raw().is_none() {
            return Err(StrokeError::InvalidContext);
        }
        Self::start(
            context,
            context.clip_length,
            baseline,
            down,
            None,
            Brush::FillSteps,
        )
    }

    fn start(
        context: StrokeContext,
        clip_length: u64,
        baseline: Arc<[BaselineNote]>,
        down: StrokePoint,
        down_hit: Option<NoteId>,
        brush: Brush,
    ) -> Result<Self, StrokeError> {
        if !context.is_valid() || clip_length == 0 || context.clip_length != clip_length {
            return Err(StrokeError::InvalidContext);
        }
        let prefix = context
            .authoring_prefix()
            .ok_or(StrokeError::InvalidContext)?;
        let clip_length = context
            .authoring_length()
            .and_then(|length| length.checked_add(prefix))
            .ok_or(StrokeError::InvalidContext)?;
        validate_point(down, clip_length)?;
        if baseline.len() > midi_note_capacity() {
            return Err(StrokeError::TooManyNotes);
        }

        let step = context
            .effective_grid
            .step_raw()
            .unwrap_or_else(|| context.effective_grid.movement_step());
        if step == 0 {
            return Err(StrokeError::InvalidContext);
        }
        let anchor = match context.effective_grid.step_raw() {
            Some(step) => {
                let last_grid =
                    last_grid_at_or_before(clip_length - 1, step, context.grid_origin).unwrap_or(0);
                creation_start_aligned(down.beat_raw, context.effective_grid, context.grid_origin)
                    .min(last_grid)
            }
            None => down.beat_raw,
        };
        let initial_cell = Cell {
            time: 0,
            pitch: down.pitch,
        };
        let index = build_interval_index(&baseline, context.clip_length, prefix)?;
        let mut stroke = Self {
            brush,
            context,
            authoring_length: clip_length,
            source_prefix: prefix,
            intervals: index.intervals,
            prefix_max_end: index.prefix_max_end,
            pitch_ranges: index.pitch_ranges,
            anchor,
            step,
            down_pitch: down.pitch,
            last_cell: initial_cell,
            active: HashMap::new(),
            baseline_cache: HashMap::new(),
            down_hit,
            initial_cell,
            preview: Arc::new(StrokePreview::default()),
            preview_version: 0,
            traversed: 1,
            baseline_probes: 0,
            last_inserted: None,
            auditioned_live: false,
            cancelled: false,
        };
        if let Some(id) = down_hit
            && !stroke.baseline_note_has_pitch(id, initial_cell.pitch)
        {
            return Err(StrokeError::InvalidBaseline);
        }
        stroke
            .baseline_cache
            .try_reserve(1)
            .map_err(|_| StrokeError::Allocation)?;
        // The original down hit is authoritative. An empty grid down inserts
        // even if its snapped cell overlaps an authored short note.
        if brush == Brush::Draw {
            stroke.baseline_cache.insert(initial_cell, down_hit);
        } else if stroke.step_start(initial_cell, anchor).is_some() {
            stroke.brush = Brush::EraseSteps;
        }
        stroke.add_cell(initial_cell)?;
        stroke.refresh_preview()?;
        Ok(stroke)
    }

    pub fn update(
        &mut self,
        context: StrokeContext,
        pending: bool,
        point: StrokePoint,
    ) -> Result<bool, StrokeError> {
        if self.cancelled {
            return Ok(false);
        }
        if !self.context_matches(context, pending) {
            self.cancelled = true;
            return Err(StrokeError::InvalidContext);
        }
        if let Err(error) = validate_point(point, self.authoring_length) {
            self.cancelled = true;
            return Err(error);
        }

        let previous_version = self.preview_version;
        let result = self.point_cell(point).and_then(|next| {
            if self.context.pitch_locked {
                self.update_locked(next.time)?;
            } else {
                self.update_melodic(next)?;
            }
            self.last_cell = next;
            Ok(())
        });
        if let Err(error) = result {
            self.cancel();
            return Err(error);
        }
        if self.preview_version != previous_version {
            if let Err(error) = self.refresh_preview() {
                self.cancel();
                return Err(error);
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Immutable frame and down anchor retained across preview/traversal updates.
    pub fn admission(&self) -> (StrokeContext, u64, u8) {
        (self.context, self.anchor, self.down_pitch)
    }

    pub fn shared_preview(&self) -> Arc<StrokePreview> {
        Arc::clone(&self.preview)
    }

    pub fn minimum_gate_for(&self, generation: u64, revision: u64) -> Option<u64> {
        (self.context.generation == generation && self.context.revision == revision)
            .then_some(self.context.minimum_gate)
    }

    pub fn modifiers_match(&self, snap: bool, pitch: bool) -> bool {
        self.context.snap_modifier == snap && self.context.pitch_modifier == pitch
    }

    pub fn take_last_inserted(&mut self) -> Option<(u8, u8)> {
        self.last_inserted.take()
    }

    pub fn mark_auditioned_live(&mut self) {
        self.auditioned_live = true;
    }

    pub fn was_auditioned_live(&self) -> bool {
        self.auditioned_live
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.active.clear();
        self.preview = Arc::new(StrokePreview::default());
    }

    pub fn finish(
        &mut self,
        context: StrokeContext,
        pending: bool,
    ) -> Result<Option<Command>, StrokeError> {
        if self.cancelled || !self.context_matches(context, pending) {
            self.cancelled = true;
            self.active.clear();
            return Ok(None);
        }
        let output = self.build_command();
        self.cancelled = true;
        self.active.clear();
        self.preview = Arc::new(StrokePreview::default());
        output
    }

    fn build_command(&mut self) -> Result<Option<Command>, StrokeError> {
        let mut ordered = Vec::new();
        if ordered.try_reserve_exact(self.active.len()).is_err() {
            return Err(StrokeError::Allocation);
        }
        ordered.extend(self.active.iter().map(|(cell, action)| (*cell, *action)));
        ordered.sort_unstable_by_key(|(cell, _)| (cell.time, cell.pitch));

        let mut remove = Vec::new();
        let mut insert = Vec::new();
        if remove.try_reserve_exact(ordered.len()).is_err()
            || insert.try_reserve_exact(ordered.len()).is_err()
        {
            return Err(StrokeError::Allocation);
        }
        for (_, action) in ordered {
            match action {
                Action::Remove(id) => remove.push(id),
                Action::Insert(note) => insert.push(note),
            }
        }
        remove.sort_unstable();
        remove.dedup();
        if remove.len() > midi_note_capacity() || insert.len() > midi_note_capacity() {
            return Err(StrokeError::TooManyNotes);
        }
        if remove.is_empty() && insert.is_empty() {
            return Ok(None);
        }
        let prefix = self.source_prefix;
        if insert.iter().any(|note| note.start.raw() < prefix) {
            return Ok(Some(Command::from(
                hex_project::MidiCommand::EditMidiNotesWithSourcePrefix {
                    clip: self.context.clip,
                    prefix: hex_project::BeatTime::from_raw(prefix),
                    remove,
                    insert,
                },
            )));
        }
        if prefix > 0 {
            for note in &mut insert {
                note.start = hex_project::BeatTime::from_raw(note.start.raw() - prefix);
            }
        }
        let grows = insert.iter().any(|note| {
            note.start.raw().saturating_add(note.duration.raw()) > self.context.clip_length
        });
        Ok(Some(if grows {
            Command::from(hex_project::MidiCommand::EditMidiNotesWithSourceExtent {
                clip: self.context.clip,
                remove,
                insert,
            })
        } else {
            Command::from(hex_project::MidiCommand::EditMidiNotes {
                clip: self.context.clip,
                remove,
                insert,
            })
        }))
    }

    fn context_matches(&self, context: StrokeContext, pending: bool) -> bool {
        !pending && context.is_valid() && context == self.context
    }

    fn mark_preview_changed(&mut self) -> Result<(), StrokeError> {
        self.preview_version = self
            .preview_version
            .checked_add(1)
            .ok_or(StrokeError::TooManyCells)?;
        Ok(())
    }

    fn refresh_preview(&mut self) -> Result<(), StrokeError> {
        let mut preview = StrokePreview {
            source_prefix: self.source_prefix,
            ..StrokePreview::default()
        };
        preview
            .removed
            .try_reserve_exact(self.active.len())
            .map_err(|_| StrokeError::Allocation)?;
        preview
            .inserted
            .try_reserve_exact(self.active.len())
            .map_err(|_| StrokeError::Allocation)?;
        for action in self.active.values() {
            match action {
                Action::Remove(id) => preview.removed.push(*id),
                Action::Insert(note) => preview.inserted.push(*note),
            }
        }
        preview.removed.sort_unstable();
        preview.removed.dedup();
        preview
            .inserted
            .sort_unstable_by_key(|note| (note.start.raw(), note.pitch));
        self.preview = Arc::new(preview);
        Ok(())
    }

    fn cancel_with<T>(&mut self, error: StrokeError) -> Result<T, StrokeError> {
        self.cancel();
        Err(error)
    }
}
