//! Session note and recorded expression projection.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn project_session_note(
    binding: &MidiTakeBinding,
    clock_anchor: Option<hex_engine::SessionClockAnchor>,
    anchor_perf_beat: BeatTime,
    pass_end_perf_beat: BeatTime,
    anchor_source_beat: BeatTime,
    pass_source_end: BeatTime,
    note: &RecordedMidiNote,
) -> Result<(u64, u64, u64), &'static str> {
    let perf_first = anchored_frame_to_beat(&binding.tempo, clock_anchor, note.start_frame)?;
    let perf_last = anchored_frame_to_beat(
        &binding.tempo,
        clock_anchor,
        note.end_frame.min(binding.end_frame),
    )?;
    let to_source = |perf: BeatTime| -> Result<u64, &'static str> {
        let clamped = perf
            .raw()
            .clamp(anchor_perf_beat.raw(), pass_end_perf_beat.raw());
        let elapsed = clamped - anchor_perf_beat.raw();
        anchor_source_beat
            .raw()
            .checked_add(elapsed)
            .map(|pos| pos.min(pass_source_end.raw()))
            .ok_or("console midi take source position overflow")
    };
    let raw_start = to_source(perf_first)?;
    let raw_end = to_source(perf_last)?;
    let raw_duration = raw_end
        .checked_sub(raw_start)
        .filter(|d| *d > 0)
        .ok_or("recorded console midi note has no positive audible duration")?;
    let (start, end) = if binding.input_grid.is_off() {
        (raw_start, raw_end)
    } else {
        let snapped = binding
            .input_grid
            .snap_beat(&binding.tempo, BeatTime::from_raw(raw_start))
            .map_err(|_| "midi input grid cannot project this note")?;
        let latest = pass_source_end
            .raw()
            .checked_sub(1)
            .ok_or("console midi clip has no valid quantized range")?;
        let q_start = snapped.raw().clamp(anchor_source_beat.raw(), latest);
        let q_end = q_start
            .checked_add(raw_duration)
            .map_or(pass_source_end.raw(), |e| e.min(pass_source_end.raw()));
        if q_end <= q_start {
            return Err("quantized console midi note has no positive duration");
        }
        (q_start, q_end)
    };
    Ok((start, end - start, raw_start))
}
