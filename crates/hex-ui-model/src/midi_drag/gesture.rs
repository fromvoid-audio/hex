//! Immutable note drag/resize gesture state and pointer update transitions.
use super::geometry::{
    HitKind, beat_at_point, pitch_at_point, point_is_inside, signed_beat_at_point,
};
use super::grid::{
    MidiGrid, effective_grid, hit_grid_line, is_on_grid, note_end_grid, quantize_delta,
    snap_signed_aligned,
};
use hex_project::{BeatTime, ClipId, NoteId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GestureKind {
    Move {
        pointer_beat_raw: u64,
        pointer_pitch: u8,
    },
    ResizeLeading {
        pointer_beat_raw: u64,
        note_end: u64,
    },
    ResizeTrailing {
        pointer_beat_raw: u64,
        last_end_raw: i128,
        snapped_to_grid: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotePreview {
    pub start: u64,
    pub duration: u64,
    pub pitch: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct NoteGesture {
    pub generation: u64,
    pub revision: u64,
    pub clip: ClipId,
    pub note: NoteId,
    pub active: bool,
    pub original: NotePreview,
    pub channel: u8,
    pub velocity: u8,
    pub preview: NotePreview,
    /// Positive storage translation; displayed source start is preview.start - prefix.
    /// Only the canonical source-prefix command may publish this coordinate change.
    pub source_prefix: u64,
    pub kind: GestureKind,
    pub bounds: [f32; 4],
    pub beat_start: i128,
    pub beat_span: u64,
    pub clip_length: u64,
    pub pitch: crate::midi_pitch_viewport::PitchViewport,
    pub grid: MidiGrid,
    pub grid_origin: u64,
}

pub struct GestureStart {
    pub generation: u64,
    pub revision: u64,
    pub clip: ClipId,
    pub note: NoteId,
    pub active: bool,
    pub original: NotePreview,
    pub channel: u8,
    pub velocity: u8,
    pub kind: HitKind,
    pub pointer: [f32; 2],
    pub bounds: [f32; 4],
    pub beat_start: i128,
    pub beat_span: u64,
    pub clip_length: u64,
    pub pitch: crate::midi_pitch_viewport::PitchViewport,
    pub grid: MidiGrid,
    pub grid_origin: u64,
}

#[derive(Clone, Copy)]
pub struct GestureContext {
    pub generation: u64,
    pub revision: u64,
    pub selected_clip: Option<ClipId>,
    pub selected_note: Option<NoteId>,
    pub pending: bool,
    pub beat_start: i128,
    pub beat_span: u64,
    pub pitch: crate::midi_pitch_viewport::PitchViewport,
    pub grid: MidiGrid,
    pub bounds: [f32; 4],
}

pub fn is_current(gesture: &NoteGesture, context: GestureContext) -> bool {
    gesture.generation == context.generation
        && gesture.revision == context.revision
        && context.selected_clip == Some(gesture.clip)
        && context.selected_note == Some(gesture.note)
        && !context.pending
        && gesture.beat_start == context.beat_start
        && gesture.beat_span == context.beat_span
        && gesture.pitch == context.pitch
        && gesture.grid == context.grid
        && gesture.bounds == context.bounds
}

pub fn begin(start: GestureStart) -> Option<NoteGesture> {
    let pointer_beat_raw = beat_at_point(
        start.pointer[0],
        start.bounds,
        start.beat_start,
        start.beat_span,
    )?;
    let pointer_pitch = pitch_at_point(start.pointer[1], start.bounds, start.pitch)?;
    let note_end = start.original.start.checked_add(start.original.duration)?;
    if start.original.duration == 0 || note_end > start.clip_length {
        return None;
    }
    let kind = match start.kind {
        HitKind::Move => GestureKind::Move {
            pointer_beat_raw,
            pointer_pitch,
        },
        HitKind::ResizeLeading => GestureKind::ResizeLeading {
            pointer_beat_raw,
            note_end,
        },
        HitKind::ResizeTrailing => GestureKind::ResizeTrailing {
            pointer_beat_raw,
            last_end_raw: i128::from(note_end),
            snapped_to_grid: is_on_grid(note_end, start.grid, start.grid_origin),
        },
    };
    Some(NoteGesture {
        generation: start.generation,
        revision: start.revision,
        clip: start.clip,
        note: start.note,
        active: start.active,
        original: start.original,
        channel: start.channel,
        velocity: start.velocity,
        preview: start.original,
        source_prefix: 0,
        kind,
        bounds: start.bounds,
        beat_start: start.beat_start,
        beat_span: start.beat_span,
        clip_length: start.clip_length,
        pitch: start.pitch,
        grid: start.grid,
        grid_origin: start.grid_origin,
    })
}

pub fn update(gesture: &mut NoteGesture, pointer_x: f32, pointer_y: f32) -> bool {
    update_with_modifier(gesture, pointer_x, pointer_y, false)
}

pub fn update_with_modifier(
    gesture: &mut NoteGesture,
    pointer_x: f32,
    pointer_y: f32,
    invert_snap: bool,
) -> bool {
    let Some(pointer_beat_raw) = signed_beat_at_point(
        pointer_x,
        gesture.bounds,
        gesture.beat_start,
        gesture.beat_span,
    ) else {
        return false;
    };
    let Some(pointer_pitch) = pitch_at_point(pointer_y, gesture.bounds, gesture.pitch) else {
        return false;
    };
    let effective_grid = effective_grid(gesture.grid, invert_snap);
    let delta_from = |anchor| quantize_delta(pointer_beat_raw - i128::from(anchor), effective_grid);
    let mut source_prefix = 0;
    let candidate = match &mut gesture.kind {
        GestureKind::Move {
            pointer_beat_raw: down_beat,
            pointer_pitch: down_pitch,
        } if delta_from(*down_beat) == 0 && pointer_pitch == *down_pitch => gesture.original,
        GestureKind::Move {
            pointer_beat_raw: down_beat,
            pointer_pitch: down_pitch,
        } => {
            let delta = delta_from(*down_beat);
            // Movement can retain material beyond the current source. The
            // canonical extent-growing update owns storage growth on commit.
            let max_start = u64::MAX - gesture.original.duration;
            let requested = (i128::from(gesture.original.start) + delta).min(i128::from(max_start));
            let Some((signed_start, prefix)) = crate::midi_viewport_grid::source_prefix(
                requested,
                u64::MAX - gesture.clip_length,
                gesture.beat_start,
                gesture.beat_span,
                gesture.grid.step_raw().unwrap_or(BeatTime::ONE.raw()),
            ) else {
                return false;
            };
            source_prefix = prefix;
            let start = (signed_start + i128::from(source_prefix)) as u64;
            let pitch = (i16::from(gesture.original.pitch) + i16::from(pointer_pitch)
                - i16::from(*down_pitch))
            .clamp(0, 127) as u8;
            NotePreview {
                start,
                duration: gesture.original.duration,
                pitch,
            }
        }
        GestureKind::ResizeLeading {
            pointer_beat_raw: down_beat,
            ..
        } if delta_from(*down_beat) == 0 => gesture.original,
        GestureKind::ResizeLeading {
            pointer_beat_raw: down_beat,
            note_end,
        } => {
            let delta = delta_from(*down_beat);
            let min_gate = effective_grid.minimum_gate().min(gesture.original.duration);
            let max_start = note_end.saturating_sub(min_gate);
            // Leading resize can extend into negative time when the viewport
            // reveals pre-origin space, matching Move's source-prefix contract.
            let min_start = gesture.beat_start.min(0);
            let requested = (i128::from(gesture.original.start) + delta)
                .clamp(min_start, i128::from(max_start));
            let Some((signed_start, prefix)) = crate::midi_viewport_grid::source_prefix(
                requested,
                u64::MAX - gesture.clip_length,
                gesture.beat_start,
                gesture.beat_span,
                gesture.grid.step_raw().unwrap_or(BeatTime::ONE.raw()),
            ) else {
                return false;
            };
            source_prefix = prefix;
            let start = (signed_start + i128::from(source_prefix)) as u64;
            let rebased_end = note_end.saturating_add(source_prefix);
            NotePreview {
                start,
                duration: rebased_end.saturating_sub(start),
                pitch: gesture.original.pitch,
            }
        }
        GestureKind::ResizeTrailing {
            pointer_beat_raw: down_beat,
            last_end_raw,
            snapped_to_grid,
        } => {
            let raw_delta = pointer_beat_raw - i128::from(*down_beat);
            let original_end = gesture
                .original
                .start
                .saturating_add(gesture.original.duration);
            let raw_end = i128::from(original_end) + raw_delta;
            if let Some(step) = gesture.grid.step_raw()
                && !*snapped_to_grid
                && hit_grid_line(*last_end_raw, raw_end, step, gesture.grid_origin)
            {
                *snapped_to_grid = true;
            }
            *last_end_raw = raw_end;
            if raw_delta == 0 && !*snapped_to_grid {
                gesture.original
            } else {
                let end_grid = note_end_grid(gesture.grid, invert_snap, *snapped_to_grid);
                let snapped_end = snap_signed_aligned(raw_end, end_grid, gesture.grid_origin);
                if snapped_end == i128::from(original_end) {
                    gesture.original
                } else {
                    let min_gate = end_grid.minimum_gate().min(gesture.original.duration);
                    let min_end = gesture.original.start.saturating_add(min_gate);
                    // Trailing resize can extend beyond the current source. The
                    // canonical extent-growing update owns storage growth on commit.
                    let end = snapped_end.clamp(i128::from(min_end), i128::from(u64::MAX)) as u64;
                    NotePreview {
                        start: gesture.original.start,
                        duration: end.saturating_sub(gesture.original.start),
                        pitch: gesture.original.pitch,
                    }
                }
            }
        }
    };
    let changed = gesture.preview != candidate || gesture.source_prefix != source_prefix;
    gesture.preview = candidate;
    gesture.source_prefix = source_prefix;
    changed
}

pub fn is_noop(gesture: &NoteGesture) -> bool {
    gesture.source_prefix == 0 && gesture.preview == gesture.original
}

pub fn release_is_inside(gesture: &NoteGesture, x: f32, y: f32) -> bool {
    point_is_inside(gesture.bounds, x, y)
}
