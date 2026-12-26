//! Unit tests for piano-roll grid snapping, hit testing, and drag gestures.
use super::{
    HitKind, MidiGrid, NotePreview, begin, default_gate_raw, effective_grid, hit_kind, is_noop,
    note_end_grid, snap_raw, update, update_with_modifier,
};
use hex_project::{BeatTime, Command, Created, Editor, Project};

const BOUNDS: [f32; 4] = [100.0, 200.0, 400.0, 240.0];
const CLIP_LENGTH: u64 = 4 * BeatTime::ONE.raw();

fn gesture(kind: HitKind) -> super::NoteGesture {
    gesture_for(
        NotePreview {
            start: BeatTime::ONE.raw(),
            duration: BeatTime::ONE.raw() / 2,
            pitch: 60,
        },
        kind,
        [250.0, 335.0],
    )
}

fn gesture_for(original: NotePreview, kind: HitKind, pointer: [f32; 2]) -> super::NoteGesture {
    gesture_for_clip(original, kind, pointer, CLIP_LENGTH)
}

fn gesture_for_grid(
    original: NotePreview,
    kind: HitKind,
    pointer: [f32; 2],
    grid: MidiGrid,
) -> super::NoteGesture {
    let (clip, note) = ids();
    begin(super::GestureStart {
        generation: 3,
        revision: 9,
        clip,
        note,
        active: true,
        original,
        channel: 2,
        velocity: 91,
        kind,
        pointer,
        bounds: BOUNDS,
        beat_start: 0,
        beat_span: 4 * BeatTime::ONE.raw(),
        clip_length: CLIP_LENGTH,
        pitch: crate::midi_pitch_viewport::PitchViewport::from_rows(48, 24).unwrap(),
        grid,
        grid_origin: 0,
    })
    .expect("valid note gesture")
}

fn gesture_for_clip(
    original: NotePreview,
    kind: HitKind,
    pointer: [f32; 2],
    clip_length: u64,
) -> super::NoteGesture {
    let (clip, note) = ids();
    begin(super::GestureStart {
        generation: 3,
        revision: 9,
        clip,
        note,
        active: true,
        original,
        channel: 2,
        velocity: 91,
        kind,
        pointer,
        bounds: BOUNDS,
        beat_start: 0,
        beat_span: 4 * BeatTime::ONE.raw(),
        clip_length,
        pitch: crate::midi_pitch_viewport::PitchViewport::from_rows(48, 24).unwrap(),
        grid: MidiGrid::Sixteenth,
        grid_origin: 0,
    })
    .expect("valid note gesture")
}

fn gesture_for_span(
    original: NotePreview,
    kind: HitKind,
    pointer: [f32; 2],
    beat_span: u64,
) -> super::NoteGesture {
    let (clip, note) = ids();
    begin(super::GestureStart {
        generation: 3,
        revision: 9,
        clip,
        note,
        active: true,
        original,
        channel: 2,
        velocity: 91,
        kind,
        pointer,
        bounds: BOUNDS,
        beat_start: 0,
        beat_span,
        clip_length: CLIP_LENGTH,
        pitch: crate::midi_pitch_viewport::PitchViewport::from_rows(48, 24).unwrap(),
        grid: MidiGrid::Sixteenth,
        grid_origin: 0,
    })
    .expect("valid note gesture")
}

fn ids() -> (hex_project::ClipId, hex_project::NoteId) {
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 4).expect("editor");
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "instrument".into(),
        }))
        .expect("track")
    else {
        panic!("track result")
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).expect("clip length"),
        }))
        .expect("clip")
    else {
        panic!("clip result")
    };
    let Created::Note(note) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ONE,
            duration: BeatTime::from_ratio(1, 2).expect("note length"),
            pitch: 60,
            channel: 2,
            velocity: 91,
        }))
        .expect("note")
    else {
        panic!("note result")
    };
    (clip, note)
}

#[test]
fn move_preserves_grab_offset_and_changes_onset_and_pitch_in_grid_steps() {
    let mut drag = gesture(HitKind::Move);
    assert!(update(&mut drag, 350.0, 295.0));
    assert_eq!(drag.preview.start, BeatTime::ONE.raw() * 2);
    assert_eq!(drag.preview.duration, BeatTime::ONE.raw() / 2);
    assert_eq!(drag.preview.pitch, 64);
    assert!(!is_noop(&drag));
    assert_eq!((drag.channel, drag.velocity), (2, 91));
}

#[test]
fn move_beat_mapping_tracks_the_current_zoom_span() {
    let original = NotePreview {
        start: BeatTime::ONE.raw(),
        duration: BeatTime::ONE.raw() / 2,
        pitch: 60,
    };
    let mut drag = gesture_for_span(
        original,
        HitKind::Move,
        [200.0, 335.0],
        2 * BeatTime::ONE.raw(),
    );
    assert!(update(&mut drag, 300.0, 335.0));
    assert_eq!(drag.preview.start, original.start + BeatTime::ONE.raw() / 2);
    assert_eq!(drag.preview.duration, original.duration);
}

#[test]
fn every_grid_step_applies_to_move_and_both_resize_edges() {
    let original = NotePreview {
        start: BeatTime::ONE.raw(),
        duration: BeatTime::ONE.raw() * 2,
        pitch: 60,
    };
    for (grid, pointer_start, pointer_end, expected_delta) in [
        (MidiGrid::Quarter, 200.0, 300.0, BeatTime::ONE.raw()),
        (MidiGrid::Eighth, 200.0, 250.0, BeatTime::ONE.raw() / 2),
        (MidiGrid::Sixteenth, 200.0, 225.0, BeatTime::ONE.raw() / 4),
        (
            MidiGrid::ThirtySecond,
            200.0,
            212.5,
            BeatTime::ONE.raw() / 8,
        ),
        (MidiGrid::Off, 200.0, 225.0, BeatTime::ONE.raw() / 4),
    ] {
        let mut moving = gesture_for_grid(original, HitKind::Move, [pointer_start, 335.0], grid);
        update(&mut moving, pointer_end, 335.0);
        assert_eq!(moving.preview.start, original.start + expected_delta);
        assert_eq!(moving.preview.duration, original.duration);

        let mut leading = gesture_for_grid(
            original,
            HitKind::ResizeLeading,
            [pointer_start, 335.0],
            grid,
        );
        update(&mut leading, pointer_end, 335.0);
        assert_eq!(leading.preview.start, original.start + expected_delta);
        assert_eq!(leading.preview.duration, original.duration - expected_delta);

        let mut trailing = gesture_for_grid(
            original,
            HitKind::ResizeTrailing,
            [pointer_start, 335.0],
            grid,
        );
        update(&mut trailing, pointer_end, 335.0);
        assert_eq!(trailing.preview.start, original.start);
        assert_eq!(
            trailing.preview.duration,
            original.duration + expected_delta
        );
    }
}

#[test]
fn off_grid_gesture_preserves_authored_values_on_noop_and_keeps_gate_positive() {
    let original = NotePreview {
        start: BeatTime::ONE.raw() / 3,
        duration: BeatTime::ONE.raw() / 257,
        pitch: 60,
    };
    let mut no_op = gesture_for_grid(original, HitKind::Move, [133.33334, 335.0], MidiGrid::Off);
    assert!(!update(&mut no_op, 133.33334, 335.0));
    assert_eq!(no_op.preview, original);
    assert!(is_noop(&no_op));

    let mut trailing = gesture_for_grid(
        original,
        HitKind::ResizeTrailing,
        [133.33334, 335.0],
        MidiGrid::Off,
    );
    update(&mut trailing, 100.0, 335.0);
    assert!(trailing.preview.duration > 0);
    assert!(trailing.preview.start + trailing.preview.duration <= CLIP_LENGTH);
}

#[test]
fn both_note_edges_resize_with_a_quarter_beat_minimum() {
    // An on-grid trailing edge snaps by default.
    let mut trailing = gesture(HitKind::ResizeTrailing);
    update(&mut trailing, 300.0, 335.0);
    assert_eq!(trailing.preview.start, BeatTime::ONE.raw());
    assert_eq!(trailing.preview.duration, BeatTime::ONE.raw());

    let mut leading = gesture(HitKind::ResizeLeading);
    update(&mut leading, 200.0, 335.0);
    assert_eq!(leading.preview.start, BeatTime::ONE.raw() / 2);
    assert_eq!(leading.preview.duration, BeatTime::ONE.raw());

    update(&mut trailing, 150.0, 335.0);
    assert_eq!(trailing.preview.duration, BeatTime::ONE.raw() / 4);
    update(&mut leading, 350.0, 335.0);
    assert_eq!(leading.preview.start, BeatTime::ONE.raw() * 5 / 4);
    assert_eq!(leading.preview.duration, BeatTime::ONE.raw() / 4);
}

#[test]
fn move_preserves_gate_and_rebases_negative_time_with_pitch_limits() {
    let mut drag = gesture(HitKind::Move);
    assert!(is_noop(&drag));
    assert!(!update(&mut drag, 250.0, 335.0));
    update(&mut drag, 500.0, 200.0);
    assert_eq!(drag.preview.duration, drag.original.duration);
    assert_eq!(drag.preview.pitch, 73);
    update(&mut drag, -10_000.0, 10_000.0);
    assert_eq!(drag.source_prefix, 4 * BeatTime::ONE.raw());
    assert_eq!(
        i128::from(drag.preview.start) - i128::from(drag.source_prefix),
        -i128::from(BeatTime::ONE.raw() / 2)
    );
    assert_eq!(drag.preview.pitch, 2);
    update(&mut drag, 250.0, -10_000.0);
    assert_eq!(
        drag.source_prefix, 0,
        "reversal clears the held origin shift"
    );
    assert_eq!(drag.preview.pitch, 127);
}

#[test]
fn move_retains_gate_length_beyond_source_and_at_numeric_end() {
    let mut drag = gesture_for_span(
        NotePreview {
            start: 1,
            duration: 1,
            pitch: 60,
        },
        HitKind::Move,
        [BOUNDS[0], 335.0],
        u64::MAX,
    );
    drag.grid = MidiGrid::Off;
    assert!(update(&mut drag, BOUNDS[0] + BOUNDS[2], 335.0));
    assert_eq!(drag.preview.start, u64::MAX - 1);
    assert_eq!(drag.preview.duration, 1);
    assert_eq!(
        drag.preview.start.checked_add(drag.preview.duration),
        Some(u64::MAX)
    );
    assert!(drag.preview.start > drag.clip_length);
    assert!(update(&mut drag, BOUNDS[0], 335.0));
    assert_eq!(drag.preview, drag.original);
}

#[test]
fn invalid_geometry_and_nonfinite_points_are_rejected() {
    let (clip, note) = ids();
    assert!(
        begin(super::GestureStart {
            generation: 1,
            revision: 1,
            clip,
            note,
            active: true,
            original: NotePreview {
                start: 0,
                duration: BeatTime::ONE.raw(),
                pitch: 60,
            },
            channel: 0,
            velocity: 100,
            kind: HitKind::Move,
            pointer: [f32::NAN, 10.0],
            bounds: BOUNDS,
            beat_start: 0,
            beat_span: 4 * BeatTime::ONE.raw(),
            clip_length: CLIP_LENGTH,
            pitch: crate::midi_pitch_viewport::PitchViewport::from_rows(48, 24).unwrap(),
            grid: MidiGrid::Sixteenth,
            grid_origin: 0,
        })
        .is_none()
    );
    let mut drag = gesture(HitKind::Move);
    assert!(!update(&mut drag, f32::INFINITY, 300.0));
    assert_eq!(drag.preview, drag.original);
}

#[test]
fn note_hit_zones_assign_both_edges_and_body() {
    assert_eq!(
        hit_kind(100.0, 100.0, 50.0, true, true),
        HitKind::ResizeLeading
    );
    assert_eq!(hit_kind(125.0, 100.0, 50.0, true, true), HitKind::Move);
    assert_eq!(
        hit_kind(150.0, 100.0, 50.0, true, true),
        HitKind::ResizeTrailing
    );
    assert_eq!(hit_kind(100.0, 100.0, 200.0, false, true), HitKind::Move);
    assert_eq!(hit_kind(150.0, 100.0, 200.0, true, false), HitKind::Move);
    assert_eq!(hit_kind(293.0, 100.0, 200.0, true, true), HitKind::Move);
    assert_eq!(
        hit_kind(298.0, 100.0, 200.0, true, true),
        HitKind::ResizeTrailing
    );
}

#[test]
fn tiny_note_hit_halo_remains_a_move_target_without_fake_edge_resize() {
    assert_eq!(hit_kind(9.0, 8.0, 4.0, true, true), HitKind::Move);
    assert_eq!(hit_kind(8.0, 8.0, 12.0, false, true), HitKind::Move);
    assert_eq!(
        hit_kind(11.0, 8.0, 12.0, true, true),
        HitKind::ResizeLeading
    );
    assert_eq!(
        hit_kind(17.0, 8.0, 12.0, true, true),
        HitKind::ResizeTrailing
    );
}

#[test]
fn off_grid_notes_move_smoothly_until_hitting_a_grid_line_then_align_directly_to_grid() {
    let beat = BeatTime::ONE.raw();
    let original = NotePreview {
        start: beat / 4 + beat / 100, // 0.26 beats (off 1/16 grid)
        duration: beat / 32,
        pitch: 60,
    };
    let at = |x| super::beat_at_point(x, BOUNDS, 0, 4 * beat).unwrap();

    // Off-grid move: smooth inside (0.25, 0.50), then snaps directly onto 0.50 (no +0.01 offset).
    let mut moving = gesture_for(original, HitKind::Move, [126.0, 335.0]);
    assert!(update(&mut moving, 127.0, 335.0));
    assert_eq!(
        moving.preview.start,
        original.start + (at(127.0) - at(126.0))
    );
    assert!(update(&mut moving, 151.0, 335.0));
    assert_eq!(
        moving.preview.start,
        beat / 2,
        "snapped move must align directly to the grid without keeping the off-grid offset"
    );
    // Moving back inside (0.25, 0.50) stays snapped to 0.25 without Command.
    assert!(update(&mut moving, 126.0, 335.0));
    assert_eq!(moving.preview.start, beat / 4);
    assert!(update_with_modifier(&mut moving, 126.0, 335.0, true));
    assert_eq!(moving.preview, original);
    assert!(is_noop(&moving));

    // Off-grid leading edge: smooth inside (0.25, 0.50), then snaps directly onto 0.25.
    let mut leading = gesture_for(original, HitKind::ResizeLeading, [126.0, 335.0]);
    assert!(update(&mut leading, 125.5, 335.0));
    assert!(leading.preview.start < original.start);
    assert!(leading.preview.start > beat / 4);
    assert!(update(&mut leading, 124.0, 335.0));
    assert_eq!(
        leading.preview.start,
        beat / 4,
        "snapped leading resize must align directly to the grid without keeping the off-grid offset"
    );
    assert!(update_with_modifier(&mut leading, 126.0, 335.0, true));
    assert_eq!(leading.preview, original);
    assert!(is_noop(&leading));

    // Off-grid trailing edge: smooth inside (0.25, 0.50), then snaps directly onto 0.50.
    let mut trailing = gesture_for(original, HitKind::ResizeTrailing, [126.0, 335.0]);
    assert!(update(&mut trailing, 127.0, 335.0));
    assert!(trailing.preview.duration > original.duration);
    assert!(update(&mut trailing, 151.0, 335.0));
    assert_eq!(trailing.preview.start + trailing.preview.duration, beat / 2);
    assert!(update_with_modifier(&mut trailing, 126.0, 335.0, true));
    assert_eq!(trailing.preview, original);
    assert!(is_noop(&trailing));
}

#[test]
fn shrinking_sub_grid_notes_does_not_expand_them() {
    let original = NotePreview {
        start: BeatTime::ONE.raw(),
        duration: BeatTime::ONE.raw() / 32,
        pitch: 60,
    };
    for (kind, x) in [
        (HitKind::ResizeLeading, 151.0),
        (HitKind::ResizeTrailing, 101.0),
    ] {
        let mut resize = gesture_for(original, kind, [126.0, 335.0]);
        update(&mut resize, x, 335.0);
        assert_eq!(
            resize.preview, original,
            "a coarse-grid shrink may clamp, never grow"
        );
    }
}

#[test]
fn only_explicitly_selected_tiny_edges_offer_resize_and_hidden_edges_stay_hidden() {
    use super::selected_hit_kind;
    for (x, expected) in [
        (8.25, HitKind::ResizeLeading),
        (10.0, HitKind::Move),
        (11.75, HitKind::ResizeTrailing),
    ] {
        assert_eq!(selected_hit_kind(x, 8.0, 4.0, true, true, true), expected);
        assert_eq!(
            selected_hit_kind(x, 8.0, 4.0, true, true, false),
            HitKind::Move
        );
    }
    assert_eq!(
        selected_hit_kind(8.25, 8.0, 4.0, false, true, true),
        HitKind::Move
    );
    assert_eq!(
        selected_hit_kind(11.75, 8.0, 4.0, true, false, true),
        HitKind::Move
    );
    assert_eq!(
        selected_hit_kind(f32::NAN, 8.0, 4.0, true, true, true),
        HitKind::Move
    );
}

#[test]
fn trailing_resize_extends_past_source_length_up_to_numeric_end() {
    let original = NotePreview {
        start: BeatTime::ONE.raw() / 4,
        duration: BeatTime::ONE.raw() / 32,
        pitch: 60,
    };
    let mut trailing = gesture_for(original, HitKind::ResizeTrailing, [126.0, 335.0]);
    update(&mut trailing, 151.0, 335.0);
    assert_eq!(trailing.preview.start, original.start);
    assert_eq!(
        trailing.preview.start + trailing.preview.duration,
        BeatTime::ONE.raw() / 2
    );

    let short_clip_length = BeatTime::ONE.raw() / 8;
    let tiny_note = NotePreview {
        start: 0,
        duration: BeatTime::ONE.raw() / 64,
        pitch: 60,
    };
    let mut short_clip = gesture_for_clip(
        tiny_note,
        HitKind::ResizeTrailing,
        [100.0, 335.0],
        short_clip_length,
    );
    update(&mut short_clip, 150.0, 335.0);
    assert_eq!(short_clip.preview.duration, BeatTime::ONE.raw() / 2);
    assert!(short_clip.preview.duration > short_clip_length);

    let mut wide = gesture_for_span(
        NotePreview {
            start: 1,
            duration: 1,
            pitch: 60,
        },
        HitKind::ResizeTrailing,
        [BOUNDS[0], 335.0],
        u64::MAX,
    );
    wide.grid = MidiGrid::Off;
    assert!(update(&mut wide, BOUNDS[0] + BOUNDS[2], 335.0));
    assert_eq!(wide.preview.start, 1);
    assert_eq!(wide.preview.duration, u64::MAX - 1);
    assert_eq!(
        wide.preview.start.checked_add(wide.preview.duration),
        Some(u64::MAX)
    );
    assert!(wide.preview.duration > wide.clip_length);
    assert!(update(&mut wide, BOUNDS[0], 335.0));
    assert_eq!(wide.preview, wide.original);
}

#[test]
fn leading_resize_rebases_negative_time_only_when_viewport_reveals_pre_origin_space() {
    let beat = BeatTime::ONE.raw();
    let original = NotePreview {
        start: beat,
        duration: beat / 2,
        pitch: 60,
    };
    let mut at_zero = gesture_for_grid(
        original,
        HitKind::ResizeLeading,
        [250.0, 335.0],
        MidiGrid::Off,
    );
    assert!(update(&mut at_zero, BOUNDS[0], 335.0));
    assert_eq!(at_zero.source_prefix, 0);
    assert_eq!(at_zero.preview.start, 0);
    assert_eq!(at_zero.preview.duration, original.start + original.duration);

    let (clip, note) = ids();
    let mut negative = begin(super::GestureStart {
        generation: 3,
        revision: 9,
        clip,
        note,
        active: true,
        original,
        channel: 2,
        velocity: 91,
        kind: HitKind::ResizeLeading,
        pointer: [300.0, 335.0],
        bounds: BOUNDS,
        beat_start: -i128::from(beat),
        beat_span: 4 * beat,
        clip_length: CLIP_LENGTH,
        pitch: crate::midi_pitch_viewport::PitchViewport::from_rows(48, 24).unwrap(),
        grid: MidiGrid::Sixteenth,
        grid_origin: 0,
    })
    .expect("valid negative-viewport leading resize");
    assert!(update(&mut negative, 150.0, 335.0));
    assert_eq!(negative.source_prefix, 4 * beat);
    assert_eq!(
        i128::from(negative.preview.start) - i128::from(negative.source_prefix),
        -i128::from(beat / 2)
    );
    assert_eq!(
        negative.preview.start + negative.preview.duration,
        original.start + original.duration + negative.source_prefix
    );
    assert!(update(&mut negative, 300.0, 335.0));
    assert_eq!(negative.source_prefix, 0);
    assert_eq!(negative.preview, original);
}

#[test]
fn midi_grid_steps_and_off_mode_are_exact_and_bounded() {
    let beat = BeatTime::ONE.raw();
    assert_eq!(MidiGrid::default(), MidiGrid::Sixteenth);
    assert_eq!(MidiGrid::Quarter.step_raw(), Some(beat));
    assert_eq!(MidiGrid::Eighth.step_raw(), Some(beat / 2));
    assert_eq!(MidiGrid::Sixteenth.step_raw(), Some(beat / 4));
    assert_eq!(MidiGrid::ThirtySecond.step_raw(), Some(beat / 8));
    assert_eq!(MidiGrid::Off.step_raw(), None);
    assert_eq!(MidiGrid::Off.movement_step(), beat / 4);
    assert_eq!(snap_raw(beat / 3, MidiGrid::Sixteenth), beat / 4);
    assert_eq!(snap_raw(beat / 3, MidiGrid::Off), beat / 3);
    assert_eq!(default_gate_raw(beat, MidiGrid::Quarter), beat);
    assert_eq!(default_gate_raw(beat / 8, MidiGrid::Quarter), beat / 8);
    assert_eq!(default_gate_raw(beat, MidiGrid::Off), beat / 4);
    assert_eq!(default_gate_raw(beat / 8, MidiGrid::Off), beat / 8);
    assert_eq!(MidiGrid::Off.next(), MidiGrid::Quarter);
    assert_eq!(MidiGrid::ThirtySecond.next(), MidiGrid::Off);
}

#[test]
fn platform_modifier_inverts_fixed_and_free_grids_without_changing_selection() {
    for grid in [
        MidiGrid::Quarter,
        MidiGrid::Eighth,
        MidiGrid::Sixteenth,
        MidiGrid::ThirtySecond,
    ] {
        assert_eq!(effective_grid(grid, false), grid);
        assert_eq!(effective_grid(grid, true), MidiGrid::Off);
    }
    assert_eq!(effective_grid(MidiGrid::Off, false), MidiGrid::Off);
    assert_eq!(effective_grid(MidiGrid::Off, true), MidiGrid::Sixteenth);
}

#[test]
fn modifier_toggle_keeps_raw_pointer_down_anchor_and_aligns_snapped_move_to_grid() {
    let beat = BeatTime::ONE.raw();
    let original = NotePreview {
        start: beat + beat / 8, // 1.125 beats (off 1/16 grid)
        duration: beat / 2,
        pitch: 60,
    };
    let pointer = [212.5, 335.0]; // clip-local beat 1.125
    let mut fixed = gesture_for_grid(original, HitKind::Move, pointer, MidiGrid::Sixteenth);
    assert!(!update_with_modifier(
        &mut fixed, pointer[0], pointer[1], true
    ));
    assert_eq!(fixed.preview, original);

    // Moving +0.0625 inside (1.0, 1.25) is smooth before hitting a grid line.
    assert!(update_with_modifier(&mut fixed, 218.75, pointer[1], false));
    assert_eq!(fixed.preview.start, beat + beat * 3 / 16);
    // Crossing grid line 1.25 latches snapped directly onto 1.25 (not 1.375).
    assert!(update_with_modifier(&mut fixed, 230.0, pointer[1], false));
    assert_eq!(fixed.preview.start, beat + beat / 4);
    // Returning to 1.1875 stays snapped (1.25), while Command unlocks free motion (1.1875).
    assert!(!update_with_modifier(&mut fixed, 218.75, pointer[1], false));
    assert_eq!(fixed.preview.start, beat + beat / 4);
    assert!(update_with_modifier(&mut fixed, 218.75, pointer[1], true));
    assert_eq!(fixed.preview.start, beat + beat * 3 / 16);
    assert!(update_with_modifier(&mut fixed, 218.75, pointer[1], false));
    assert_eq!(fixed.preview.start, beat + beat / 4);

    // Grid Off: free by default; Command snaps directly onto the 1/16 grid (1.25, not 1.375).
    let mut free = gesture_for_grid(original, HitKind::Move, pointer, MidiGrid::Off);
    assert!(!update_with_modifier(
        &mut free, pointer[0], pointer[1], true
    ));
    assert!(update_with_modifier(&mut free, 218.75, pointer[1], true));
    assert_eq!(free.preview.start, beat + beat / 4);
    assert!(update_with_modifier(&mut free, 218.75, pointer[1], false));
    assert_eq!(free.preview.start, beat + beat * 3 / 16);
}

#[test]
fn modifier_toggle_keeps_opposite_edge_and_bounds_for_both_resizes() {
    let original = NotePreview {
        start: BeatTime::ONE.raw(),
        duration: BeatTime::ONE.raw() / 2,
        pitch: 60,
    };
    let start = BeatTime::ONE.raw();
    let end = start + original.duration;
    let pointer = [212.5, 335.0];
    let movement = BeatTime::ONE.raw() / 4;

    let mut leading = gesture_for_grid(original, HitKind::ResizeLeading, pointer, MidiGrid::Off);
    assert!(update_with_modifier(&mut leading, 237.5, pointer[1], true));
    assert_eq!(leading.preview.start, start + movement);
    assert_eq!(leading.preview.start + leading.preview.duration, end);
    assert!(update_with_modifier(
        &mut leading,
        206.25,
        pointer[1],
        false
    ));
    assert_eq!(leading.preview.start, start - BeatTime::ONE.raw() / 16);
    assert_eq!(leading.preview.start + leading.preview.duration, end);
    assert!(leading.preview.duration > 0);

    let mut trailing = gesture_for_grid(original, HitKind::ResizeTrailing, pointer, MidiGrid::Off);
    assert!(update_with_modifier(&mut trailing, 237.5, pointer[1], true));
    assert_eq!(trailing.preview.start, start);
    assert_eq!(
        trailing.preview.start + trailing.preview.duration,
        end + movement
    );
    assert!(update_with_modifier(
        &mut trailing,
        206.25,
        pointer[1],
        false
    ));
    assert_eq!(trailing.preview.start, start);
    assert_eq!(
        trailing.preview.start + trailing.preview.duration,
        end - BeatTime::ONE.raw() / 16
    );
    assert!(trailing.preview.duration > 0);
}

#[test]
fn trailing_resize_moves_free_between_grid_lines_latches_on_grid_hit_and_unsnaps_with_cmd() {
    let beat = BeatTime::ONE.raw();
    let original = NotePreview {
        start: beat,
        duration: beat / 2,
        pitch: 60,
    };
    let end = original.start + original.duration; // 1.5 beats
    let pointer = [250.0, 335.0]; // clip-local beat 1.5
    let at = |x| super::beat_at_point(x, BOUNDS, 0, 4 * beat).unwrap();
    let free_delta = at(265.0) - at(pointer[0]); // +0.15 beat -> 1.65 beats

    // Off-grid trailing edge (1.5 on Quarter grid): free while inside (1.0, 2.0),
    // latches on hitting/crossing 2.0, stays snapped afterwards, and unsnaps with Cmd.
    let mut quarter = gesture_for_grid(
        original,
        HitKind::ResizeTrailing,
        pointer,
        MidiGrid::Quarter,
    );
    assert!(update_with_modifier(&mut quarter, 265.0, pointer[1], false));
    assert_eq!(
        quarter.preview.start + quarter.preview.duration,
        end + free_delta
    );
    assert!(update_with_modifier(&mut quarter, 305.0, pointer[1], false));
    assert_eq!(quarter.preview.start + quarter.preview.duration, 2 * beat);
    // Moving back into (1.0, 2.0) after latching stays snapped without Cmd.
    assert!(!update_with_modifier(
        &mut quarter,
        265.0,
        pointer[1],
        false
    ));
    assert_eq!(quarter.preview.start + quarter.preview.duration, 2 * beat);
    // Holding Cmd unsnaps again; releasing Cmd re-snaps.
    assert!(update_with_modifier(&mut quarter, 265.0, pointer[1], true));
    assert_eq!(
        quarter.preview.start + quarter.preview.duration,
        end + free_delta
    );
    assert!(update_with_modifier(&mut quarter, 365.0, pointer[1], false));
    assert_eq!(quarter.preview.start + quarter.preview.duration, 3 * beat);
    assert!(update_with_modifier(&mut quarter, 365.0, pointer[1], true));
    assert_eq!(
        quarter.preview.start + quarter.preview.duration,
        end + (at(365.0) - at(pointer[0]))
    );

    // On-grid trailing edge (1.5 on Sixteenth grid): moves smoothly in the first
    // cell (1.5, 1.75), latches snapped on hitting 1.75, stays snapped afterwards,
    // and unlocks free movement while Cmd is held.
    let mut sixteenth = gesture_for_grid(
        original,
        HitKind::ResizeTrailing,
        pointer,
        MidiGrid::Sixteenth,
    );
    assert!(update_with_modifier(
        &mut sixteenth,
        265.0,
        pointer[1],
        false
    ));
    assert_eq!(
        sixteenth.preview.start + sixteenth.preview.duration,
        end + free_delta
    );
    assert!(update_with_modifier(
        &mut sixteenth,
        275.0,
        pointer[1],
        false
    ));
    assert_eq!(
        sixteenth.preview.start + sixteenth.preview.duration,
        beat * 7 / 4
    );
    // Moving back into (1.5, 1.75) after latching stays snapped to 1.75.
    assert!(!update_with_modifier(
        &mut sixteenth,
        265.0,
        pointer[1],
        false
    ));
    assert_eq!(
        sixteenth.preview.start + sixteenth.preview.duration,
        beat * 7 / 4
    );
    // Holding Cmd unlocks free movement again; releasing Cmd re-snaps.
    assert!(update_with_modifier(
        &mut sixteenth,
        265.0,
        pointer[1],
        true
    ));
    assert_eq!(
        sixteenth.preview.start + sixteenth.preview.duration,
        end + free_delta
    );
    assert!(update_with_modifier(
        &mut sixteenth,
        265.0,
        pointer[1],
        false
    ));
    assert_eq!(
        sixteenth.preview.start + sixteenth.preview.duration,
        beat * 7 / 4
    );

    // Grid Off: free by default, Cmd snaps to 1/16.
    let mut off = gesture_for_grid(original, HitKind::ResizeTrailing, pointer, MidiGrid::Off);
    assert!(update_with_modifier(&mut off, 265.0, pointer[1], false));
    assert_eq!(off.preview.start + off.preview.duration, end + free_delta);
    assert!(update_with_modifier(&mut off, 265.0, pointer[1], true));
    assert_eq!(off.preview.start + off.preview.duration, beat * 7 / 4);
    assert_eq!(
        note_end_grid(MidiGrid::Quarter, false, false),
        MidiGrid::Off
    );
    assert_eq!(
        note_end_grid(MidiGrid::Quarter, false, true),
        MidiGrid::Quarter
    );
    assert_eq!(note_end_grid(MidiGrid::Quarter, true, true), MidiGrid::Off);
    assert_eq!(
        note_end_grid(MidiGrid::Off, true, false),
        MidiGrid::Sixteenth
    );

    // Pure grid-hit geometry: stays false inside a cell, true on hit/cross in both directions.
    assert!(!super::hit_grid_line(
        i128::from(beat),
        i128::from(beat + beat / 2),
        beat,
        0
    ));
    assert!(super::hit_grid_line(
        i128::from(beat + beat / 2),
        i128::from(2 * beat),
        beat,
        0
    ));
    assert!(super::hit_grid_line(
        i128::from(beat + beat / 2),
        i128::from(2 * beat + 1),
        beat,
        0
    ));
    assert!(!super::hit_grid_line(
        i128::from(2 * beat),
        i128::from(beat + beat / 2),
        beat,
        0
    ));
    assert!(super::hit_grid_line(
        i128::from(beat + beat / 2),
        i128::from(beat),
        beat,
        0
    ));
    assert!(super::hit_grid_line(
        i128::from(beat + beat / 2),
        i128::from(beat - 1),
        beat,
        0
    ));
    assert!(!super::hit_grid_line(-3, -1, 4, 0));
    assert!(super::hit_grid_line(-3, 0, 4, 0));
    assert!(super::hit_grid_line(-3, -4, 4, 0));

    // Leading resize (on-grid AND off-grid) also moves smoothly in the first
    // section between grid lines, latches snapped on the first grid hit, aligns
    // directly to the grid without keeping off-grid offset, and unsnaps with Cmd.
    let mut leading_on_grid = gesture_for_grid(
        original,
        HitKind::ResizeLeading,
        [200.0, 335.0],
        MidiGrid::Quarter,
    );
    let left_free = at(185.0); // 0.85 beats inside (0.0, 1.0)
    assert!(update_with_modifier(
        &mut leading_on_grid,
        185.0,
        335.0,
        false
    ));
    assert_eq!(leading_on_grid.preview.start, left_free);
    assert_eq!(
        leading_on_grid.preview.start + leading_on_grid.preview.duration,
        end
    );
    // Hitting grid line 0.0 latches snapped to 0.0.
    assert!(update_with_modifier(
        &mut leading_on_grid,
        100.0,
        335.0,
        false
    ));
    assert_eq!(leading_on_grid.preview.start, 0);
    // Moving back to 0.85 stays snapped to 1.0 until Cmd is held.
    assert!(update_with_modifier(
        &mut leading_on_grid,
        185.0,
        335.0,
        false
    ));
    assert_eq!(leading_on_grid.preview.start, beat);
    assert!(update_with_modifier(
        &mut leading_on_grid,
        185.0,
        335.0,
        true
    ));
    assert_eq!(leading_on_grid.preview.start, left_free);

    let off_grid_start = NotePreview {
        start: beat + beat / 4, // 1.25 (off Quarter grid)
        duration: beat * 3 / 4, // ends at 2.0
        pitch: 60,
    };
    let mut leading_off_grid = gesture_for_grid(
        off_grid_start,
        HitKind::ResizeLeading,
        [225.0, 335.0],
        MidiGrid::Quarter,
    );
    assert!(update_with_modifier(
        &mut leading_off_grid,
        215.0,
        335.0,
        false
    ));
    assert_eq!(leading_off_grid.preview.start, at(215.0));
    assert!(update_with_modifier(
        &mut leading_off_grid,
        200.0,
        335.0,
        false
    ));
    assert_eq!(
        leading_off_grid.preview.start, beat,
        "snapping leading edge aligns directly to grid line 1.0 with no offset"
    );
    assert_eq!(
        leading_off_grid.preview.duration, beat,
        "opposite edge stays anchored at 2.0"
    );
}

#[test]
fn release_requires_finite_point_inside_roll_bounds() {
    use super::release_is_inside;

    let drag = gesture(HitKind::Move);
    assert!(release_is_inside(&drag, 100.0, 200.0));
    assert!(release_is_inside(&drag, 499.9, 439.9));
    assert!(!release_is_inside(&drag, 500.0, 300.0));
    assert!(!release_is_inside(&drag, 300.0, 440.0));
    assert!(!release_is_inside(&drag, f32::NAN, 300.0));
}

#[test]
fn stale_revision_generation_selection_owner_and_view_geometry_cancel() {
    use super::{GestureContext, is_current};

    let drag = gesture(HitKind::Move);
    let context = GestureContext {
        generation: drag.generation,
        revision: drag.revision,
        selected_clip: Some(drag.clip),
        selected_note: Some(drag.note),
        pending: false,
        beat_start: drag.beat_start,
        beat_span: drag.beat_span,
        pitch: drag.pitch,
        grid: drag.grid,
        bounds: drag.bounds,
    };
    assert!(is_current(&drag, context));
    assert!(!is_current(
        &drag,
        GestureContext {
            generation: context.generation + 1,
            ..context
        }
    ));
    assert!(!is_current(
        &drag,
        GestureContext {
            revision: context.revision + 1,
            ..context
        }
    ));
    assert!(!is_current(
        &drag,
        GestureContext {
            selected_note: None,
            ..context
        }
    ));
    assert!(!is_current(
        &drag,
        GestureContext {
            selected_clip: None,
            ..context
        }
    ));
    assert!(!is_current(
        &drag,
        GestureContext {
            pending: true,
            ..context
        }
    ));
    assert!(!is_current(
        &drag,
        GestureContext {
            grid: MidiGrid::Off,
            ..context
        }
    ));
    assert!(!is_current(
        &drag,
        GestureContext {
            bounds: [100.0, 200.0, 401.0, 240.0],
            ..context
        }
    ));
}

mod timing {
    use super::*;
    use crate::midi_drag::NoteGesture;

    const STEP: f64 = BeatTime::ONE.raw() as f64 / 4.0;

    fn at(start: f64, kind: HitKind, grid: MidiGrid) -> NoteGesture {
        let original = NotePreview {
            start: (start * STEP) as u64,
            duration: BeatTime::ONE.raw(),
            pitch: 60,
        };
        gesture_for_grid(original, kind, [250.0, 335.0], grid)
    }

    /// Drag by `steps` sixteenths, 25 pixels each, holding the snap modifier.
    fn offset(note: &mut NoteGesture, steps: f32) -> Option<(f64, f32)> {
        update_with_modifier(note, 250.0 + 25.0 * steps, 335.0, true);
        note.timing_offset()
            .map(|o| ((o.start - o.line) as f64 / STEP, o.fraction))
    }

    #[test]
    fn measures_the_nearest_line_on_both_sides() {
        let mut note = at(4.0, HitKind::Move, MidiGrid::Sixteenth);
        for steps in [-0.1_f32, 0.1, 0.25, 0.44] {
            let (signed, fraction) = offset(&mut note, steps).unwrap();
            assert!(
                (signed - f64::from(steps)).abs() < 1e-3,
                "{steps}: {signed}"
            );
            assert!((fraction - steps.abs()).abs() < 1e-3);
        }
        // Past halfway the next line takes over, and on it the guide is gone.
        let (signed, fraction) = offset(&mut note, 0.8).unwrap();
        assert!((signed + 0.2).abs() < 1e-3 && (fraction - 0.2).abs() < 1e-3);
        assert_eq!(offset(&mut note, 1.0), None);
    }

    #[test]
    fn a_coarser_grid_scales_and_no_grid_uses_sixteenths() {
        let mut note = at(4.0, HitKind::Move, MidiGrid::Eighth);
        assert!((offset(&mut note, 0.2).unwrap().1 - 0.1).abs() < 1e-3);
        let mut note = at(4.0, HitKind::Move, MidiGrid::Off);
        update(&mut note, 255.0, 335.0);
        assert!((note.timing_offset().unwrap().fraction - 0.2).abs() < 1e-3);
    }

    #[test]
    fn an_off_grid_note_is_measured_from_its_start() {
        let mut note = at(4.2, HitKind::Move, MidiGrid::Sixteenth);
        assert_eq!(note.timing_offset(), None);
        assert!((offset(&mut note, 0.1).unwrap().1 - 0.3).abs() < 1e-3);
    }

    #[test]
    fn snapped_pitch_only_and_resize_drags_have_no_offset() {
        let mut note = at(4.0, HitKind::Move, MidiGrid::Sixteenth);
        update(&mut note, 262.0, 335.0);
        assert_eq!(note.timing_offset(), None);
        let mut note = at(4.2, HitKind::Move, MidiGrid::Sixteenth);
        update_with_modifier(&mut note, 250.0, 300.0, true);
        assert_ne!(note.preview.pitch, 60);
        assert_eq!(note.timing_offset(), None);
        for kind in [HitKind::ResizeLeading, HitKind::ResizeTrailing] {
            let mut note = at(4.0, kind, MidiGrid::Sixteenth);
            assert_eq!(offset(&mut note, 0.3), None);
        }
    }
}
