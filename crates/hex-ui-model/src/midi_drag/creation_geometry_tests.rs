//! Unit tests for play-start-aligned note creation geometry.
use super::*;
use hex_project::BeatTime;
#[test]
fn creation_uses_containing_grid_cell_and_bounded_positive_pixel_gate() {
    let beat = BeatTime::ONE.raw();
    assert_eq!(creation_start(beat * 7 / 4, MidiGrid::Quarter), beat);
    assert_eq!(creation_start(beat - 1, MidiGrid::Quarter), 0);
    assert_eq!(creation_start(beat, MidiGrid::Quarter), beat);
    assert_eq!(
        creation_start(u64::MAX, MidiGrid::Quarter),
        u64::MAX / beat * beat
    );
    assert_eq!(creation_start(beat + 73, MidiGrid::Off), beat + 73);
    assert_eq!(
        creation_gate(beat, MidiGrid::Off, 4 * beat, 400.0, 1),
        Some((beat as f64 / 100.0).ceil() as u64)
    );
    assert_eq!(creation_gate(beat, MidiGrid::Off, 4, 400.0, 20), Some(20));
    assert_eq!(
        creation_gate(beat, MidiGrid::Sixteenth, 4 * beat, 400.0, 1),
        Some(beat / 4)
    );
    assert_eq!(creation_gate(1, MidiGrid::Off, 4, 400.0, 2), None);
    for width in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert_eq!(creation_gate(beat, MidiGrid::Off, beat, width, 1), None);
    }
    assert_eq!(
        creation_gate(u64::MAX, MidiGrid::Off, u64::MAX, f32::MIN_POSITIVE, 1),
        Some(u64::MAX)
    );
    assert_eq!(
        default_gate_raw(beat, MidiGrid::Off),
        beat / 4,
        "step editing keeps its independent default"
    );
}

#[test]
fn play_start_origin_aligns_snapping_and_creation_without_u64_overflow() {
    let beat = BeatTime::ONE.raw();
    let step = beat / 4;
    let origin = beat / 3;
    assert_eq!(
        snap_raw_aligned(origin, MidiGrid::Sixteenth, origin),
        origin
    );
    assert_eq!(
        snap_raw_aligned(origin + step / 2 - 1, MidiGrid::Sixteenth, origin),
        origin
    );
    assert_eq!(
        snap_raw_aligned(origin + step / 2, MidiGrid::Sixteenth, origin),
        origin + step
    );
    assert_eq!(
        creation_start_aligned(origin + 1, MidiGrid::Sixteenth, origin),
        origin
    );
    assert_eq!(
        creation_start_aligned(origin - 1, MidiGrid::Sixteenth, origin),
        origin - step
    );
    // Before the first positive grid line (origin - step = beat/12), creation clamps to 0.
    assert_eq!(
        creation_start_aligned(beat / 12 - 1, MidiGrid::Sixteenth, origin),
        0
    );
    assert_eq!(first_grid_at_or_after(0, step, origin), Some(origin - step));
    assert_eq!(
        last_grid_at_or_before(u64::MAX, step, origin).map(|v| (v - origin) % step),
        Some(0)
    );
    assert_eq!(first_grid_at_or_after(0, 0, origin), None);
    assert_eq!(last_grid_at_or_before(u64::MAX, 0, origin), None);
}
