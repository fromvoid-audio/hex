//! Verify a quantized take against delivered performance frames on the
//! coordinator worker. The writer has already clipped to the punch. Never
//! shift the media again, add the software monitor prime, or use Arrangement
//! positions as a clock. A mismatch retains the WAV and forbids publication.
use super::CoordinatedFailure as Failure;
use crate::{
    input_capture::{InputTake, take_alignment::validate_input, timeline_overlap::frame_offset},
    sample_recording::{OutputClockIndex, OutputClockOrigin, console::Take},
};

/// Map the prefetched input onto the first output packet exactly once.
/// The coordinator has checked that the two stamps share a time origin.
pub(in crate::input_capture) fn first_performance(
    rate: u32,
    captured: cpal::StreamInstant,
    offset: u32,
    clock: crate::sample_recording::OutputClock,
    origin: u64,
) -> Result<u64, Failure> {
    let latency = clock
        .graph_latency_frames
        .ok_or(Failure::OutputLatencyUnavailable)?;
    let delta = frame_offset(
        rate,
        captured,
        u64::from(offset),
        clock.playback,
        u64::from(clock.offset_frames) + u64::from(latency),
    )
    .map_err(Failure::PrerollClock)?;
    u64::try_from(i128::from(origin) + delta).map_err(|_| Failure::InvalidPreroll)
}

pub(super) fn verify(
    origin: OutputClockOrigin,
    recording: &Take,
    take: &InputTake,
    output: &OutputClockIndex,
) -> Result<(), Failure> {
    validate_input(take).map_err(Failure::ConsoleInput)?;
    if take.sample_rate != output.sample_rate() || recording.length() != Some(take.frames) {
        return Err(Failure::ConsoleWindow);
    }
    let start = recording
        .punch()
        .zip(recording.input_origin())
        .and_then(|((frame, _), first)| frame.checked_sub(first))
        .ok_or(Failure::ConsoleWindow)?;
    let latency = output
        .packet(0)
        .and_then(|p| p.clock.graph_latency_frames)
        .ok_or(Failure::OutputLatencyUnavailable)?;
    let audible = start
        .checked_add(u64::from(latency))
        .ok_or(Failure::ConsoleWindow)?;
    let end = audible
        .checked_add(take.frames)
        .ok_or(Failure::ConsoleWindow)?;
    let mut at = 0u64;
    let mut input = take.timing.iter().peekable();
    let mut previous = None;
    for n in 0..output.len() {
        let packet = output.packet(n).ok_or(Failure::ConsoleWindow)?;
        let clock = packet.clock;
        if !origin.shares_clock(clock.origin) {
            return Err(Failure::ConsoleClockUnavailable);
        }
        if clock.graph_latency_frames != Some(latency) {
            return Err(Failure::OutputLatencyChanged);
        }
        if let Some((stamp, offset)) = previous
            && frame_offset(
                take.sample_rate,
                clock.playback,
                u64::from(clock.offset_frames),
                stamp,
                offset,
            )
            .map_err(Failure::PrerollClock)?
                != 0
        {
            return Err(Failure::ConsoleWindow);
        }
        previous = Some((
            clock.playback,
            u64::from(clock.offset_frames) + u64::from(packet.frames),
        ));
        let next = at + u64::from(packet.frames);
        // Spans in an indexed packet are ordered, disjoint and bounded by its
        // frame count. A transport wrap changes timeline_start only.
        let mut covered = 0;
        for span in packet.timing.iter() {
            if span.take_start != covered {
                break;
            }
            covered = span.take_end;
        }
        if at + covered < next.min(start + take.frames) {
            return Err(Failure::ConsoleWindow);
        }
        // Compare both callback streams at every split. Comparing adjacent
        // input stamps alone misses slow drift. Comparing either to a nominal
        // wall clock would incorrectly reject two devices drifting together.
        let mut cursor = at.max(audible);
        while cursor < next.min(end) {
            let block = input.peek().ok_or(Failure::ConsoleWindow)?;
            let offset = cursor - audible - block.take_start;
            let difference = frame_offset(
                take.sample_rate,
                block.captured_at,
                u64::from(block.offset_frames) + offset,
                clock.playback,
                u64::from(clock.offset_frames) + cursor - at,
            )
            .map_err(Failure::PrerollClock)?;
            if difference.abs() > 1 {
                return Err(Failure::ConsoleDrift);
            }
            let input_end = audible + block.take_start + u64::from(block.frames);
            cursor = next.min(input_end);
            if cursor == input_end {
                input.next();
            }
        }
        if next >= end {
            return Ok(());
        }
        at = next;
    }
    Err(Failure::ConsoleWindow)
}
