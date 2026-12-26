//! Interactive pointer-driven group move, edge-resize, and copy gestures.

use super::batch::{GroupLimits, GroupNote, nudge_updates};
use crate::midi_drag::{self, HitKind, MidiGrid, TimingOffset};
use hex_project::{BeatTime, ClipId, MidiNoteUpdate, NoteId};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub struct GroupContext {
    pub generation: u64,
    pub revision: u64,
    pub clip: Option<ClipId>,
    pub selection_epoch: u64,
    pub beat_start: i128,
    pub beat_span: u64,
    pub pitch: crate::midi_pitch_viewport::PitchViewport,
    pub grid: MidiGrid,
    pub bounds: [f32; 4],
    pub pending: bool,
}

pub struct GroupStart {
    pub copy: bool,
    pub kind: HitKind,
    pub generation: u64,
    pub revision: u64,
    pub clip: ClipId,
    pub selection_epoch: u64,
    pub originals: Vec<GroupNote>,
    pub pointer: [f32; 2],
    pub bounds: [f32; 4],
    pub beat_start: i128,
    pub beat_span: u64,
    pub pitch: crate::midi_pitch_viewport::PitchViewport,
    pub clip_length: u64,
    pub grid: MidiGrid,
    pub grid_origin: u64,
}

#[derive(Clone)]
pub struct GroupGesture {
    copy: bool,
    kind: HitKind,
    generation: u64,
    revision: u64,
    clip: ClipId,
    selection_epoch: u64,
    originals: Arc<[GroupNote]>,
    limits: GroupLimits,
    pointer_beat: u64,
    pointer_pitch: u8,
    bounds: [f32; 4],
    beat_start: i128,
    beat_span: u64,
    pitch: crate::midi_pitch_viewport::PitchViewport,
    clip_length: u64,
    grid: MidiGrid,
    grid_origin: u64,
    anchor_pos: u64,
    /// The note under the pointer when a move began.
    grabbed: Option<NoteId>,
    /// The last update moved the notes without snapping them.
    free: bool,
    last_pos_raw: i128,
    snapped_to_grid: bool,
    delta: i128,
    pitch_delta: i16,
    source_prefix: u64,
}

impl GroupGesture {
    pub fn rebase_revision(&mut self, revision: u64) {
        self.revision = revision;
    }

    pub fn begin(mut start: GroupStart) -> Option<Self> {
        if (!start.copy && start.originals.len() < 2) || start.beat_span == 0 {
            return None;
        }
        let limits = GroupLimits::for_drag(&start.originals, start.clip_length).ok()?;
        start.originals.sort_unstable_by_key(|note| note.id);
        for pair in start.originals.windows(2) {
            if pair[0].id == pair[1].id {
                return None;
            }
        }
        let pointer_beat = midi_drag::beat_at_point(
            start.pointer[0],
            start.bounds,
            start.beat_start,
            start.beat_span,
        )?;
        let pointer_pitch = midi_drag::pitch_at_point(start.pointer[1], start.bounds, start.pitch)?;
        let kind = if start.copy {
            HitKind::Move
        } else {
            start.kind
        };
        let mut grabbed = None;
        let anchor_pos = match kind {
            HitKind::ResizeTrailing => start
                .originals
                .iter()
                .map(|note| {
                    (
                        note.pitch != pointer_pitch,
                        note.start.saturating_add(note.duration),
                    )
                })
                .min_by_key(|&(other_pitch, end)| (other_pitch, end.abs_diff(pointer_beat)))
                .map_or(pointer_beat, |(_, end)| end),
            HitKind::ResizeLeading => start
                .originals
                .iter()
                .map(|note| (note.pitch != pointer_pitch, note.start))
                .min_by_key(|&(other_pitch, note_start)| {
                    (other_pitch, note_start.abs_diff(pointer_beat))
                })
                .map_or(pointer_beat, |(_, note_start)| note_start),
            HitKind::Move => start
                .originals
                .iter()
                .find(|note| {
                    note.pitch == pointer_pitch
                        && note.start <= pointer_beat
                        && pointer_beat <= note.start.saturating_add(note.duration)
                })
                .map(|note| {
                    grabbed = Some(note.id);
                    note.start
                })
                .unwrap_or_else(|| {
                    start
                        .originals
                        .iter()
                        .map(|note| (note.pitch != pointer_pitch, note.start))
                        .min_by_key(|&(other_pitch, note_start)| {
                            (other_pitch, note_start.abs_diff(pointer_beat))
                        })
                        .map_or(pointer_beat, |(_, note_start)| note_start)
                }),
        };
        let snapped_to_grid = kind == HitKind::Move
            && midi_drag::is_on_grid(anchor_pos, start.grid, start.grid_origin);
        Some(Self {
            copy: start.copy,
            kind,
            generation: start.generation,
            revision: start.revision,
            clip: start.clip,
            selection_epoch: start.selection_epoch,
            originals: Arc::from(start.originals),
            limits,
            pointer_beat,
            pointer_pitch,
            bounds: start.bounds,
            beat_start: start.beat_start,
            beat_span: start.beat_span,
            pitch: start.pitch,
            clip_length: start.clip_length,
            grid: start.grid,
            grid_origin: start.grid_origin,
            anchor_pos,
            grabbed,
            free: false,
            last_pos_raw: i128::from(anchor_pos),
            snapped_to_grid,
            delta: 0,
            pitch_delta: 0,
            source_prefix: 0,
        })
    }

    pub fn is_current(&self, context: GroupContext) -> bool {
        self.generation == context.generation
            && self.revision == context.revision
            && context.clip == Some(self.clip)
            && self.selection_epoch == context.selection_epoch
            && self.beat_start == context.beat_start
            && self.beat_span == context.beat_span
            && self.pitch == context.pitch
            && self.grid == context.grid
            && self.bounds == context.bounds
            && !context.pending
    }

    pub fn update(&mut self, point: [f32; 2], invert_snap: bool) -> bool {
        let Some(pointer_beat) =
            midi_drag::signed_beat_at_point(point[0], self.bounds, self.beat_start, self.beat_span)
        else {
            return false;
        };
        let Some(pointer_pitch) = midi_drag::pitch_at_point(point[1], self.bounds, self.pitch)
        else {
            return false;
        };
        let raw_delta = pointer_beat - i128::from(self.pointer_beat);
        let raw_pos = i128::from(self.anchor_pos) + raw_delta;
        let grid = midi_drag::advance_grid_latch(
            &mut self.last_pos_raw,
            &mut self.snapped_to_grid,
            raw_pos,
            self.grid,
            self.grid_origin,
            invert_snap,
        );
        self.free = grid == MidiGrid::Off;
        let desired_delta = if raw_delta == 0 && !self.snapped_to_grid {
            0
        } else {
            let snapped_pos = midi_drag::snap_signed_aligned(raw_pos, grid, self.grid_origin);
            snapped_pos - i128::from(self.anchor_pos)
        };
        let (desired_delta, source_prefix) =
            if matches!(self.kind, HitKind::Move | HitKind::ResizeLeading) {
                let first = self.limits.min_start;
                let requested = i128::from(first) + desired_delta;
                let requested = if self.kind == HitKind::ResizeLeading {
                    requested.max(self.beat_start.min(0))
                } else {
                    requested
                };
                let Some((start, prefix)) = crate::midi_viewport_grid::source_prefix(
                    requested,
                    u64::MAX - self.clip_length,
                    self.beat_start,
                    self.beat_span,
                    self.grid.step_raw().unwrap_or(BeatTime::ONE.raw()),
                ) else {
                    return false;
                };
                (start - i128::from(first), prefix)
            } else {
                (desired_delta, 0)
            };
        let (delta, pitch_delta) = if self.kind == HitKind::Move {
            self.limits.movement(
                desired_delta + i128::from(source_prefix),
                i16::from(pointer_pitch) - i16::from(self.pointer_pitch),
            )
        } else {
            let Ok(delta) = self.limits.resize_delta(
                self.kind,
                desired_delta,
                grid.minimum_gate(),
                source_prefix,
            ) else {
                return false;
            };
            (delta, 0)
        };
        if self.delta == delta
            && self.pitch_delta == pitch_delta
            && self.source_prefix == source_prefix
        {
            return false;
        }
        self.delta = delta;
        self.pitch_delta = pitch_delta;
        self.source_prefix = source_prefix;
        true
    }

    pub fn is_noop(&self) -> bool {
        self.source_prefix == 0 && self.delta == 0 && self.pitch_delta == 0
    }

    pub fn pitch_delta(&self) -> i16 {
        self.pitch_delta
    }

    pub fn preview_audition_bank<const N: usize>(&self) -> Option<([(u8, u8); N], usize)> {
        let len = self.originals.len();
        if len == 0 || len > N {
            return None;
        }
        let mut notes = [(0, 0); N];
        for (slot, note) in notes.iter_mut().zip(self.originals.iter()) {
            let pitch = u8::try_from(i16::from(note.pitch) + self.pitch_delta).ok()?;
            if pitch > 127 {
                return None;
            }
            *slot = (pitch, note.velocity);
        }
        Some((notes, len))
    }

    /// Copy toggles only a move gesture; a captured resize keeps its edge.
    pub fn set_copy(&mut self, copy: bool) -> bool {
        if self.kind != HitKind::Move || self.copy == copy {
            return false;
        }
        self.copy = copy;
        true
    }

    /// Promote the existing single-note move without resampling its pointer
    /// anchor. Both paths then share copy payloads and overwrite previews.
    pub fn from_note_copy(
        note: midi_drag::NoteGesture,
        selection_epoch: u64,
    ) -> Result<Option<Self>, &'static str> {
        let midi_drag::GestureKind::Move {
            pointer_beat_raw,
            pointer_pitch,
            last_start_raw,
            snapped_to_grid,
        } = note.kind
        else {
            return Ok(None);
        };
        let mut originals = Vec::new();
        originals
            .try_reserve_exact(1)
            .map_err(|_| "could not reserve midi copy preview")?;
        originals.push(GroupNote {
            id: note.note,
            active: note.active,
            start: note.original.start,
            duration: note.original.duration,
            pitch: note.original.pitch,
            channel: note.channel,
            velocity: note.velocity,
        });
        Ok(Some(Self {
            copy: true,
            kind: HitKind::Move,
            generation: note.generation,
            revision: note.revision,
            clip: note.clip,
            selection_epoch,
            limits: GroupLimits::for_drag(&originals, note.clip_length)?,
            originals: Arc::from(originals),
            pointer_beat: pointer_beat_raw,
            pointer_pitch,
            bounds: note.bounds,
            beat_start: note.beat_start,
            beat_span: note.beat_span,
            pitch: note.pitch,
            clip_length: note.clip_length,
            grid: note.grid,
            grid_origin: note.grid_origin,
            anchor_pos: note.original.start,
            grabbed: Some(note.note),
            free: note.free,
            last_pos_raw: last_start_raw,
            snapped_to_grid,
            delta: i128::from(note.preview.start) - i128::from(note.original.start),
            pitch_delta: i16::from(note.preview.pitch) - i16::from(note.original.pitch),
            source_prefix: note.source_prefix,
        }))
    }

    pub fn is_copy(&self) -> bool {
        self.copy
    }

    pub fn copied_notes(&self) -> Result<Vec<hex_project::MidiNoteInsert>, &'static str> {
        if !self.copy || self.is_noop() {
            return Err("midi copy is a no-op");
        }
        let mut result = Vec::new();
        result
            .try_reserve_exact(self.originals.len())
            .map_err(|_| "could not reserve midi copies")?;
        for original in self.originals.iter() {
            let note = self
                .preview(original.id)
                .ok_or("midi copy target changed")?;
            result.push(hex_project::MidiNoteInsert {
                active: original.active,
                start: BeatTime::from_raw(note.start),
                duration: BeatTime::from_raw(note.duration),
                pitch: note.pitch,
                channel: note.channel,
                velocity: note.velocity,
            });
        }
        Ok(result)
    }

    /// Immutable admission context; borrowed input identity does not own notes.
    pub fn captured_context(&self) -> GroupContext {
        GroupContext {
            generation: self.generation,
            revision: self.revision,
            clip: Some(self.clip),
            selection_epoch: self.selection_epoch,
            beat_start: self.beat_start,
            beat_span: self.beat_span,
            pitch: self.pitch,
            grid: self.grid,
            bounds: self.bounds,
            pending: false,
        }
    }

    pub fn kind(&self) -> HitKind {
        self.kind
    }

    pub fn shared_originals(&self) -> Arc<[GroupNote]> {
        Arc::clone(&self.originals)
    }

    pub fn bounds(&self) -> [f32; 4] {
        self.bounds
    }

    pub fn source_prefix(&self) -> u64 {
        self.source_prefix
    }

    pub fn source_length(&self) -> u64 {
        self.clip_length
    }

    /// The grabbed note and its distance from the grid while the notes move in
    /// time without snapping.
    pub fn timing_offset(&self) -> Option<(GroupNote, TimingOffset)> {
        if !self.free || self.kind != HitKind::Move {
            return None;
        }
        let note = self.preview(self.grabbed?)?;
        let start = i128::from(note.start) - i128::from(self.source_prefix);
        if start == i128::from(self.anchor_pos) {
            return None;
        }
        TimingOffset::measure(start, self.grid, self.grid_origin).map(|offset| (note, offset))
    }

    pub fn preview(&self, id: NoteId) -> Option<GroupNote> {
        let index = self
            .originals
            .binary_search_by_key(&id, |note| note.id)
            .ok()?;
        let mut note = *self.originals.get(index)?;
        match self.kind {
            HitKind::Move => {
                note.start = (i128::from(note.start) + self.delta) as u64;
                note.pitch = (i16::from(note.pitch) + self.pitch_delta) as u8;
            }
            HitKind::ResizeLeading => {
                note.start =
                    (i128::from(note.start) + i128::from(self.source_prefix) + self.delta) as u64;
                note.duration = (i128::from(note.duration) - self.delta) as u64;
            }
            HitKind::ResizeTrailing => {
                note.duration = (i128::from(note.duration) + self.delta) as u64
            }
        }
        Some(note)
    }

    pub fn updates(&self) -> Result<Vec<MidiNoteUpdate>, &'static str> {
        if self.kind != HitKind::Move || self.source_prefix > 0 {
            if self.is_noop() {
                return Err("group midi edit is a no-op");
            }
            let mut updates = Vec::new();
            updates
                .try_reserve_exact(self.originals.len())
                .map_err(|_| "could not reserve group resize")?;
            for original in self.originals.iter() {
                let note = self
                    .preview(original.id)
                    .ok_or("group resize note changed")?;
                updates.push(MidiNoteUpdate {
                    note: note.id,
                    start: BeatTime::from_raw(note.start),
                    duration: BeatTime::from_raw(note.duration),
                    pitch: note.pitch,
                    channel: note.channel,
                    velocity: note.velocity,
                });
            }
            return Ok(updates);
        }
        nudge_updates(&self.originals, u64::MAX, self.delta, self.pitch_delta)?
            .ok_or("group midi edit is a no-op")
    }
}

#[cfg(test)]
mod tests {
    use super::{GroupContext, GroupGesture, GroupStart, HitKind};
    use crate::midi_drag::MidiGrid;
    use crate::midi_group_drag::resolve_common_delta;
    use crate::midi_group_drag::test_support::{BOUNDS, CLIP, Fixture, fixture};
    use hex_project::BeatTime;

    fn gesture(grid: MidiGrid, fixture: Fixture, pointer: [f32; 2]) -> GroupGesture {
        gesture_with_pitch(grid, fixture, pointer, 48)
    }

    fn gesture_with_pitch(
        grid: MidiGrid,
        fixture: Fixture,
        pointer: [f32; 2],
        pitch_low: u8,
    ) -> GroupGesture {
        gesture_of_kind(grid, fixture, pointer, pitch_low, HitKind::Move)
    }

    fn gesture_of_kind(
        grid: MidiGrid,
        fixture: Fixture,
        pointer: [f32; 2],
        pitch_low: u8,
        kind: HitKind,
    ) -> GroupGesture {
        GroupGesture::begin(GroupStart {
            copy: false,
            kind,
            generation: 3,
            revision: 7,
            clip: fixture.clip,
            selection_epoch: 4,
            originals: fixture.notes,
            pointer,
            bounds: BOUNDS,
            beat_start: 0,
            beat_span: CLIP,
            pitch: crate::midi_pitch_viewport::PitchViewport::from_rows(pitch_low, 24).unwrap(),
            clip_length: CLIP,
            grid,
            grid_origin: 0,
        })
        .expect("group gesture")
    }

    #[test]
    fn common_resize_gestures_anchor_every_member_and_extend_past_source_end() {
        let beat = BeatTime::ONE.raw();
        for kind in [HitKind::ResizeLeading, HitKind::ResizeTrailing] {
            for grid in [
                MidiGrid::Quarter,
                MidiGrid::Eighth,
                MidiGrid::Sixteenth,
                MidiGrid::ThirtySecond,
                MidiGrid::Off,
            ] {
                let f = fixture(&[(beat, beat, 60), (2 * beat, beat / 2, 64)]);
                let originals = f.notes.clone();
                let mut drag = gesture_of_kind(grid, f, [200.0, 315.0], 48, kind);
                assert!(drag.update(
                    [
                        if kind == HitKind::ResizeLeading {
                            100.0
                        } else {
                            300.0
                        },
                        335.0
                    ],
                    false
                ));
                for original in &originals {
                    let resized = drag.preview(original.id).unwrap();
                    assert_eq!(
                        (resized.pitch, resized.channel, resized.velocity),
                        (original.pitch, original.channel, original.velocity)
                    );
                    if kind == HitKind::ResizeLeading {
                        assert_eq!(
                            resized.start + resized.duration,
                            original.start + original.duration
                        );
                    } else {
                        assert_eq!(resized.start, original.start);
                    }
                    assert!(resized.duration > 0);
                }
                assert!(drag.updates().is_ok());
                drag.update([200.0, 315.0], false);
                assert!(drag.is_noop());
            }
        }
        // Trailing group resize extends past the captured clip length.
        let wide = fixture(&[(beat, beat, 60), (3 * beat, beat, 64)]);
        let originals = wide.notes.clone();
        let mut drag = gesture_of_kind(
            MidiGrid::Off,
            wide,
            [200.0, 315.0],
            48,
            HitKind::ResizeTrailing,
        );
        assert!(drag.update([400.0, 315.0], false));
        let extended = drag.preview(originals[1].id).unwrap();
        assert_eq!(extended.start, originals[1].start);
        assert_eq!(extended.duration, originals[1].duration + 2 * beat);
        assert!(extended.start + extended.duration > CLIP);
    }

    #[test]
    fn common_delta_preserves_spacing_pitch_intervals_and_note_expression() {
        let beat = BeatTime::ONE.raw();
        let fixture = fixture(&[(beat / 2, beat / 4, 60), (beat + beat / 2, beat / 8, 62)]);
        let first = fixture.notes[0];
        let second = fixture.notes[1];
        let mut drag = gesture(MidiGrid::Off, fixture, [150.0, 315.0]);
        assert!(drag.update([175.0, 305.0], false));
        let moved_first = drag.preview(first.id).unwrap();
        let moved_second = drag.preview(second.id).unwrap();
        assert_eq!(moved_first.start, first.start + beat / 4);
        assert_eq!(moved_second.start, second.start + beat / 4);
        assert_eq!(
            moved_second.start - moved_first.start,
            second.start - first.start
        );
        assert_eq!(moved_first.pitch, 61);
        assert_eq!(moved_second.pitch, 63);
        assert_eq!(moved_first.duration, first.duration);
        assert_eq!(moved_first.channel, first.channel);
        assert_eq!(moved_first.velocity, first.velocity);
        let updates = drag.updates().unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].note, first.id);
        assert_eq!(updates[1].note, second.id);
    }

    #[test]
    fn shared_move_crosses_source_end_preserving_spacing_and_numeric_gate_bounds() {
        let beat = BeatTime::ONE.raw();
        let fixture = fixture(&[(beat / 2, beat / 4, 60), (15 * beat / 4, beat / 4, 62)]);
        let first = fixture.notes[0];
        let edge = fixture.notes[1];
        let mut drag = gesture(MidiGrid::Off, fixture, [150.0, 315.0]);
        assert!(drag.update([250.0, 315.0], false));
        assert_eq!(drag.preview(first.id).unwrap().start, first.start + beat);
        assert_eq!(drag.preview(edge.id).unwrap().start, edge.start + beat);
        let updates = drag.updates().unwrap();
        assert_eq!(
            updates[1].start.raw() + updates[1].duration.raw(),
            CLIP + beat
        );
        let (delta, _) = resolve_common_delta(&drag.originals, u64::MAX, i128::MAX, 0).unwrap();
        assert_eq!(
            i128::from(edge.start + edge.duration) + delta,
            i128::from(u64::MAX)
        );
        assert!(drag.update([-10_000.0, 315.0], false));
        assert_eq!(drag.preview(first.id).unwrap().start, 0);
        assert_eq!(
            drag.preview(edge.id).unwrap().start,
            edge.start - first.start
        );
    }

    #[test]
    fn group_resize_and_move_latch_on_grid_hit_align_to_grid_and_unsnap_with_cmd() {
        let beat = BeatTime::ONE.raw();
        let at = |x| crate::midi_drag::beat_at_point(x, BOUNDS, 0, CLIP).unwrap();
        let free = at(265.0) - at(250.0); // +0.15 beat

        // On-grid trailing anchor (1.5 on 1/16 grid): moves smoothly in (1.5, 1.75),
        // latches snapped on hitting 1.75, stays snapped afterwards, and unsnaps with Cmd.
        let fixture_sixteenth = fixture(&[(beat, beat / 2, 60), (2 * beat, beat / 4, 61)]);
        let first = fixture_sixteenth.notes[0];
        let second = fixture_sixteenth.notes[1];
        let mut drag = gesture_of_kind(
            MidiGrid::Sixteenth,
            fixture_sixteenth,
            [250.0, 315.0],
            48,
            HitKind::ResizeTrailing,
        );
        assert!(drag.update([265.0, 315.0], false));
        assert_eq!(
            drag.preview(first.id).unwrap().duration,
            first.duration + free
        );
        assert_eq!(
            drag.preview(second.id).unwrap().duration,
            second.duration + free
        );
        // Hit 1.75 (x=275) -> latches snapped onto 1.75 (+0.25 beat delta).
        assert!(drag.update([275.0, 315.0], false));
        assert_eq!(
            drag.preview(first.id).unwrap().duration,
            first.duration + beat / 4
        );
        assert_eq!(
            drag.preview(second.id).unwrap().duration,
            second.duration + beat / 4
        );
        assert_eq!(drag.preview(first.id).unwrap().start, first.start);
        // Moving back to x=265 stays snapped at 1.75 until Cmd is held.
        assert!(!drag.update([265.0, 315.0], false));
        assert!(drag.update([265.0, 315.0], true));
        assert_eq!(
            drag.preview(first.id).unwrap().duration,
            first.duration + free
        );
        assert_eq!(
            drag.preview(second.id).unwrap().duration,
            second.duration + free
        );
        assert!(drag.update([265.0, 315.0], false));
        assert_eq!(
            drag.preview(first.id).unwrap().duration,
            first.duration + beat / 4
        );

        // Off-grid trailing anchor (1.5 on Quarter grid): free until hitting 2.0, then stays snapped.
        let fixture_quarter = fixture(&[(beat, beat / 2, 60), (2 * beat, beat / 2, 61)]);
        let q_first = fixture_quarter.notes[0];
        let q_second = fixture_quarter.notes[1];
        let mut q_drag = gesture_of_kind(
            MidiGrid::Quarter,
            fixture_quarter,
            [250.0, 315.0],
            48,
            HitKind::ResizeTrailing,
        );
        assert!(q_drag.update([265.0, 315.0], false));
        assert_eq!(
            q_drag.preview(q_first.id).unwrap().duration,
            q_first.duration + free
        );
        // Cross 2.0 (x=300) -> latches snapped onto 2.0 (+0.5 beat delta).
        assert!(q_drag.update([305.0, 315.0], false));
        assert_eq!(
            q_drag.preview(q_first.id).unwrap().duration,
            q_first.duration + beat / 2
        );
        assert_eq!(
            q_drag.preview(q_second.id).unwrap().duration,
            q_second.duration + beat / 2
        );
        // Dragging back into (1.0, 2.0) stays snapped until Cmd is held.
        assert!(!q_drag.update([265.0, 315.0], false));
        assert!(q_drag.update([265.0, 315.0], true));
        assert_eq!(
            q_drag.preview(q_first.id).unwrap().duration,
            q_first.duration + free
        );

        // Off-grid leading resize (1.25 on Quarter grid): smooth until hitting 1.0,
        // then aligns anchor directly to 1.0 without preserving the 0.25 offset.
        let fixture_leading = fixture(&[(beat + beat / 4, beat / 2, 60), (2 * beat, beat / 2, 61)]);
        let l_first = fixture_leading.notes[0];
        let l_second = fixture_leading.notes[1];
        let mut l_drag = gesture_of_kind(
            MidiGrid::Quarter,
            fixture_leading,
            [225.0, 315.0],
            48,
            HitKind::ResizeLeading,
        );
        assert!(l_drag.update([215.0, 315.0], false));
        assert_eq!(l_drag.preview(l_first.id).unwrap().start, at(215.0));
        assert!(l_drag.update([200.0, 315.0], false));
        assert_eq!(l_drag.preview(l_first.id).unwrap().start, beat);
        assert_eq!(
            l_drag.preview(l_second.id).unwrap().start,
            l_second.start - beat / 4
        );
        // Moving back to x=215 stays snapped at 1.0 until Cmd unlocks free motion.
        assert!(!l_drag.update([215.0, 315.0], false));
        assert!(l_drag.update([215.0, 315.0], true));
        assert_eq!(l_drag.preview(l_first.id).unwrap().start, at(215.0));

        // Off-grid group move (anchor at 1.25 on Quarter grid): smooth inside (1.0, 2.0),
        // then aligns anchor directly onto 2.0 while preserving inter-note spacing.
        let fixture_move = fixture(&[(beat + beat / 4, beat / 2, 60), (2 * beat, beat / 2, 61)]);
        let m_first = fixture_move.notes[0];
        let m_second = fixture_move.notes[1];
        let mut m_drag = gesture(MidiGrid::Quarter, fixture_move, [225.0, 315.0]);
        assert!(m_drag.update([245.0, 315.0], false));
        assert_eq!(m_drag.preview(m_first.id).unwrap().start, at(245.0));
        assert!(m_drag.update([305.0, 315.0], false));
        assert_eq!(m_drag.preview(m_first.id).unwrap().start, 2 * beat);
        assert_eq!(
            m_drag.preview(m_second.id).unwrap().start - m_drag.preview(m_first.id).unwrap().start,
            m_second.start - m_first.start
        );
    }

    #[test]
    fn fixed_free_modifier_and_noop_are_resolved_from_the_original_anchor() {
        let beat = BeatTime::ONE.raw();
        let fixture = fixture(&[(beat, beat / 4, 60), (2 * beat, beat / 4, 61)]);
        let first = fixture.notes[0];
        let mut drag = gesture(MidiGrid::Sixteenth, fixture, [150.0, 315.0]);
        assert!(!drag.update([150.0, 315.0], true));
        assert!(!drag.update([156.25, 315.0], false));
        assert!(drag.update([156.25, 315.0], true));
        assert_eq!(
            drag.preview(first.id).unwrap().start,
            first.start + beat / 16
        );
        assert!(drag.update([156.25, 315.0], false));
        assert!(drag.is_noop());
        assert_eq!(drag.preview(first.id).unwrap().start, first.start);
    }

    #[test]
    fn timing_offset_follows_only_the_grabbed_note_in_free_moves() {
        let beat = BeatTime::ONE.raw();
        let notes = [(beat, beat / 4, 60), (2 * beat + beat / 16, beat / 4, 61)];
        let fixture = fixture(&notes);
        let first = fixture.notes[0];
        let mut drag = gesture(MidiGrid::Sixteenth, fixture, [210.0, 315.0]);
        // A tenth of a sixteenth early, while the other note is 15 percent late.
        assert!(drag.update([207.5, 315.0], true));
        let (note, offset) = drag.timing_offset().unwrap();
        assert_eq!((note.id, offset.line), (first.id, i128::from(beat)));
        assert!(offset.start < offset.line && (offset.fraction - 0.1).abs() < 1e-3);
        drag.update([235.0, 315.0], false);
        assert!(drag.timing_offset().is_none(), "snapped");
        drag.update([210.0, 305.0], true);
        assert_ne!(drag.pitch_delta(), 0);
        assert!(drag.timing_offset().is_none(), "pitch only");
    }

    #[test]
    fn group_pitch_delta_clamps_to_every_member_and_stale_selection_cancels() {
        let beat = BeatTime::ONE.raw();
        let fixture = fixture(&[(beat, beat / 4, 126), (2 * beat, beat / 4, 127)]);
        let mut drag = gesture_with_pitch(MidiGrid::Off, fixture, [150.0, 215.0], 104);
        assert!(!drag.update([150.0, 205.0], false));
        let note_id = drag.shared_originals()[0].id;
        assert_eq!(drag.preview(note_id).unwrap().pitch, 126);
        let mut context = GroupContext {
            generation: 3,
            revision: 7,
            clip: Some(drag.clip),
            selection_epoch: 5,
            beat_start: 0,
            beat_span: CLIP,
            pitch: crate::midi_pitch_viewport::PitchViewport::from_rows(104, 24).unwrap(),
            grid: MidiGrid::Off,
            bounds: BOUNDS,
            pending: false,
        };
        assert!(!drag.is_current(context));
        context.selection_epoch = 4;
        assert!(drag.is_current(context));
    }
}
