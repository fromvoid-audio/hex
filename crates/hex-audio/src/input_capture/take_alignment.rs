//! Linear whole-take matching against retained output timing on control.
//!
//! Candidates require separate clock provenance, physical-latency and
//! synchronization evidence. The audible matcher uses declared graph delay;
//! the legacy raw matcher deliberately leaves it unadjusted.
use super::timeline_overlap::frame_offset;
use super::{
    ClockOverlapError, InputTake, InputTakeEnd, OutputWindow, SharedClock, timeline_overlap,
};
use crate::sample_recording::{End, OutputClockIndex, OutputClockIndexError};
use std::{fmt, ops::Range};

/// The last nonempty pass of a complete recording on the rendered timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CandidatePlacement {
    pub timeline_start: u64,
    /// Earlier frames kept behind the clip's left trim.
    pub source_offset: u64,
    /// Total frames in the full take, including earlier passes.
    pub frames: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeAlignmentError {
    InputNotStopped,
    OutputNotStopped,
    OutputEvidence(OutputClockIndexError),
    InvalidRate,
    RateMismatch,
    InvalidInput,
    InputClockGap,
    AmbiguousOutput,
    MissingCoverage,
    TimelineDiscontinuity,
    MissingGraphLatency,
    GraphLatencyChanged,
    UnboundOutput,
    Clock(ClockOverlapError),
    Overflow,
}
impl fmt::Display for TakeAlignmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputNotStopped => f.write_str("input take did not stop normally"),
            Self::OutputNotStopped => f.write_str("output timing did not stop normally"),
            Self::OutputEvidence(error) => write!(f, "output timing is incomplete: {error}"),
            Self::InvalidRate => f.write_str("invalid recording sample rate"),
            Self::RateMismatch => f.write_str("input and output sample rates differ"),
            Self::InvalidInput => f.write_str("input timing does not describe the full take"),
            Self::InputClockGap => f.write_str("input clock is discontinuous"),
            Self::AmbiguousOutput => f.write_str("output packet clocks overlap or are invalid"),
            Self::MissingCoverage => f.write_str("output timeline does not cover the full take"),
            Self::TimelineDiscontinuity => f.write_str("rendered timeline is discontinuous"),
            Self::MissingGraphLatency => f.write_str("output graph latency is unavailable"),
            Self::GraphLatencyChanged => f.write_str("output graph latency changed"),
            Self::UnboundOutput => f.write_str("output timing has no applied source binding"),
            Self::Clock(error) => write!(f, "clock overlap failed: {error}"),
            Self::Overflow => f.write_str("take alignment arithmetic overflowed"),
        }
    }
}
impl std::error::Error for TakeAlignmentError {}
impl From<ClockOverlapError> for TakeAlignmentError {
    fn from(error: ClockOverlapError) -> Self {
        Self::Clock(error)
    }
}

/// Match the entire normally stopped input take to a normally stopped output
/// index in linear time. The caller explicitly asserts a common clock origin.
/// Reject missing/overlapping clocks and any noncontiguous timeline mapping.
/// This does not prove the assertion, source identity, subframe drift, graph
/// latency, physical latency or permission to publish a project edit.
pub fn align_complete_take(
    shared: SharedClock,
    take: &InputTake,
    output: &OutputClockIndex,
) -> Result<CandidatePlacement, TakeAlignmentError> {
    align_take(shared, take, output, 0, None)
}

/// Match input against delivered content after the applied graph's Main delay.
/// Requires contiguous, source-bound output history throughout the take; a
/// seek, loop, gap, unknown latency or latency change refuses the candidate.
/// The caller must still establish a shared clock and physical latency.
pub fn align_audible_take(
    shared: SharedClock,
    take: &InputTake,
    output: &OutputClockIndex,
) -> Result<CandidatePlacement, TakeAlignmentError> {
    align_audible_take_in_loop(shared, take, output, None)
}

fn wraps(region: Option<&Range<u64>>, end: u64, start: u64) -> bool {
    region.is_some_and(|r| r.start < r.end && r.end == end && r.start == start)
}

/// Validate the entire output clock, but move the clip trim only at a seam
/// actually covered by the latency-aligned input.
pub(super) fn align_audible_take_in_loop(
    shared: SharedClock,
    take: &InputTake,
    output: &OutputClockIndex,
    region: Option<&Range<u64>>,
) -> Result<CandidatePlacement, TakeAlignmentError> {
    if output.source_binding().is_none() {
        return Err(TakeAlignmentError::UnboundOutput);
    }
    let mut delay = None;
    let mut previous: Option<(crate::sample_recording::OutputClock, u32, u64)> = None;
    for i in 0..output.len() {
        let packet = output
            .packet(i)
            .ok_or(TakeAlignmentError::AmbiguousOutput)?;
        let actual = packet
            .clock
            .graph_latency_frames
            .ok_or(TakeAlignmentError::MissingGraphLatency)?;
        if delay.is_some_and(|expected| expected != actual) {
            return Err(TakeAlignmentError::GraphLatencyChanged);
        }
        delay = Some(actual);
        let mut position = 0_u64;
        let mut timeline_end = previous.map(|(_, _, end)| end);
        for span in packet.timing.iter() {
            if span.take_start != position
                || timeline_end.is_some_and(|end| {
                    end != span.timeline_start && !wraps(region, end, span.timeline_start)
                })
            {
                return Err(TakeAlignmentError::TimelineDiscontinuity);
            }
            position = span.take_end;
            timeline_end = Some(
                span.timeline_start
                    .checked_add(span.take_end - span.take_start)
                    .ok_or(TakeAlignmentError::Overflow)?,
            );
        }
        if position != u64::from(packet.frames) {
            return Err(TakeAlignmentError::MissingCoverage);
        }
        if let Some((clock, frames, _)) = previous {
            let distance = frame_offset(
                output.sample_rate(),
                packet.clock.playback,
                u64::from(packet.clock.offset_frames),
                clock.playback,
                u64::from(clock.offset_frames),
            )?;
            if distance != i128::from(frames) {
                return Err(TakeAlignmentError::AmbiguousOutput);
            }
        }
        previous = Some((
            packet.clock,
            packet.frames,
            timeline_end.ok_or(TakeAlignmentError::MissingCoverage)?,
        ));
    }
    align_take(
        shared,
        take,
        output,
        delay.ok_or(TakeAlignmentError::MissingCoverage)?,
        region,
    )
}

/// Accept only a normally stopped take whose frames are continuous on the
/// input clock from its first to its last.
pub(super) fn validate_input(take: &InputTake) -> Result<(), TakeAlignmentError> {
    input_stopped(take)?;
    if !hex_lattice_contract::is_supported_device_sample_rate(take.sample_rate) {
        return Err(TakeAlignmentError::InvalidRate);
    }
    input_continuous(take)
}

fn input_stopped(take: &InputTake) -> Result<(), TakeAlignmentError> {
    if !matches!(take.end, InputTakeEnd::Stopped) || take.frames == 0 || take.open_error.is_some() {
        return Err(TakeAlignmentError::InputNotStopped);
    }
    Ok(())
}

fn input_continuous(take: &InputTake) -> Result<(), TakeAlignmentError> {
    let rate = take.sample_rate;
    if take.timing.is_empty() || take.timing.len() > super::input_timings::MAX_TIMING {
        return Err(TakeAlignmentError::InvalidInput);
    }
    let mut expected_take = 0_u64;
    let mut previous_input: Option<super::InputTiming> = None;
    for input in take.timing.iter() {
        if input.frames == 0
            || input.take_start != expected_take
            || input
                .offset_frames
                .checked_add(input.frames)
                .is_none_or(|end| end > super::MAX_CALLBACK_FRAMES as u32)
        {
            return Err(TakeAlignmentError::InvalidInput);
        }
        expected_take = expected_take
            .checked_add(u64::from(input.frames))
            .ok_or(TakeAlignmentError::Overflow)?;
        if let Some(previous) = previous_input {
            let distance = frame_offset(
                rate,
                input.captured_at,
                u64::from(input.offset_frames),
                previous.captured_at,
                u64::from(previous.offset_frames),
            )?;
            if distance != i128::from(previous.frames) {
                return Err(TakeAlignmentError::InputClockGap);
            }
        }
        previous_input = Some(input);
    }
    if expected_take != take.frames {
        return Err(TakeAlignmentError::InvalidInput);
    }
    Ok(())
}

fn align_take(
    shared: SharedClock,
    take: &InputTake,
    output: &OutputClockIndex,
    graph_delay: u32,
    region: Option<&Range<u64>>,
) -> Result<CandidatePlacement, TakeAlignmentError> {
    input_stopped(take)?;
    match output
        .completion()
        .map_err(TakeAlignmentError::OutputEvidence)?
    {
        Some(End::Stopped) => {}
        _ => return Err(TakeAlignmentError::OutputNotStopped),
    }
    let rate = take.sample_rate;
    if !hex_lattice_contract::is_supported_device_sample_rate(rate)
        || !hex_lattice_contract::is_supported_device_sample_rate(output.sample_rate())
    {
        return Err(TakeAlignmentError::InvalidRate);
    }
    if rate != output.sample_rate() {
        return Err(TakeAlignmentError::RateMismatch);
    }
    input_continuous(take)?;

    // Reject overlapping packet clock ranges even when the rendered span in
    // one packet is missing: otherwise another packet could hide that gap.
    let mut previous_output: Option<(crate::sample_recording::OutputClock, u32)> = None;
    for i in 0..output.len() {
        let packet = output
            .packet(i)
            .ok_or(TakeAlignmentError::AmbiguousOutput)?;
        if let Some((previous, frames)) = previous_output {
            let distance = frame_offset(
                rate,
                packet.clock.playback,
                u64::from(packet.clock.offset_frames),
                previous.playback,
                u64::from(previous.offset_frames),
            )?;
            if distance < i128::from(frames) {
                return Err(TakeAlignmentError::AmbiguousOutput);
            }
        }
        previous_output = Some((packet.clock, packet.frames));
    }
    let mut windows = Windows {
        index: output,
        packet: 0,
        span: 0,
        graph_delay,
    };
    let mut window = windows.next()?;
    let mut timeline_start = None;
    let mut source_offset = 0;
    let mut expected_timeline = 0_u64;
    for mut input in take.timing.iter() {
        while input.frames != 0 {
            let current = window.ok_or(TakeAlignmentError::MissingCoverage)?;
            let output_offset =
                u64::from(current.clock.offset_frames) + u64::from(current.packet_start);
            let distance = frame_offset(
                rate,
                input.captured_at,
                u64::from(input.offset_frames),
                current.clock.playback,
                output_offset,
            )?;
            let window_frames = i128::from(current.packet_end - current.packet_start);
            if distance >= window_frames {
                window = windows.next()?;
                continue;
            }
            let overlap = timeline_overlap(shared, rate, output.sample_rate(), input, current)?
                .ok_or(TakeAlignmentError::MissingCoverage)?;
            if overlap.take_start != input.take_start {
                return Err(TakeAlignmentError::MissingCoverage);
            }
            if timeline_start.is_none() || wraps(region, expected_timeline, overlap.timeline_start)
            {
                timeline_start = Some(overlap.timeline_start);
                source_offset = overlap.take_start;
                expected_timeline = overlap.timeline_start;
            } else if overlap.timeline_start != expected_timeline {
                return Err(TakeAlignmentError::TimelineDiscontinuity);
            }
            expected_timeline = expected_timeline
                .checked_add(u64::from(overlap.frames))
                .ok_or(TakeAlignmentError::Overflow)?;
            input.take_start = input
                .take_start
                .checked_add(u64::from(overlap.frames))
                .ok_or(TakeAlignmentError::Overflow)?;
            input.offset_frames = input
                .offset_frames
                .checked_add(overlap.frames)
                .ok_or(TakeAlignmentError::Overflow)?;
            input.frames -= overlap.frames;
            if distance + i128::from(overlap.frames) >= window_frames {
                window = windows.next()?;
            }
        }
    }
    Ok(CandidatePlacement {
        timeline_start: timeline_start.ok_or(TakeAlignmentError::MissingCoverage)?,
        source_offset,
        frames: take.frames,
    })
}

struct Windows<'a> {
    index: &'a OutputClockIndex,
    packet: usize,
    span: usize,
    graph_delay: u32,
}
impl Windows<'_> {
    fn next(&mut self) -> Result<Option<OutputWindow>, TakeAlignmentError> {
        while let Some(packet) = self.index.packet(self.packet) {
            if let Some(span) = packet.timing.get(self.span) {
                self.span += 1;
                let mut clock = packet.clock;
                clock.offset_frames = clock
                    .offset_frames
                    .checked_add(self.graph_delay)
                    .ok_or(TakeAlignmentError::Overflow)?;
                return Ok(Some(OutputWindow::from_recorded(
                    clock,
                    packet.frames as usize,
                    *span,
                )?));
            }
            self.packet += 1;
            self.span = 0;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        input_capture::InputTiming,
        sample_recording::{OutputClock, TimingSpan},
    };
    use cpal::StreamInstant;
    use std::path::PathBuf;

    const RATE: u32 = 50_000;
    fn input(timing: Vec<InputTiming>, frames: u64) -> InputTake {
        InputTake {
            path: PathBuf::new(),
            input_device: format!("{}:alignment-test", cpal::default_host().id())
                .parse()
                .unwrap(),
            input_config: super::super::InputConfig {
                sample_rate: RATE,
                channels: 1,
            },
            sample_rate: RATE,
            frames,
            preroll_frames: 0,
            timing: timing.into(),
            end: InputTakeEnd::Stopped,
            open_error: None,
        }
    }
    fn segment(start: u64, frames: u32, nanos: u32, offset: u32) -> InputTiming {
        InputTiming {
            take_start: start,
            frames,
            captured_at: StreamInstant::new(10, nanos),
            offset_frames: offset,
        }
    }
    fn span(start: u64, end: u64, timeline: u64) -> TimingSpan {
        let project = hex_project::Project::new(RATE).unwrap();
        let map = hex_engine::PreparedTempoMap::prepare(project.tempo_map().clone(), RATE).unwrap();
        TimingSpan {
            take_start: start,
            take_end: end,
            timeline_start: timeline,
            tempo: map.capture_tempo(0).unwrap().0,
        }
    }
    fn output() -> OutputClockIndex {
        let (mut control, _callback) = crate::sample_recording::channel(RATE);
        let reader = control.start(1, &[], true).unwrap();
        OutputClockIndex::new(&reader)
    }
    fn push(
        index: &mut OutputClockIndex,
        nanos: u32,
        offset: u32,
        frames: usize,
        timing: &[TimingSpan],
    ) {
        index
            .test_push(
                frames,
                timing,
                OutputClock {
                    playback: StreamInstant::new(10, nanos),
                    offset_frames: offset,
                    graph_latency_frames: Some(0),
                    origin: crate::sample_recording::OutputClockOrigin::Unknown,
                },
            )
            .unwrap();
    }
    fn completed(mut index: OutputClockIndex) -> OutputClockIndex {
        index.test_finish(End::Stopped);
        index
    }

    #[test]
    fn audible_loop_uses_the_last_pass_inside_the_input_window() {
        let source = crate::prepared::AppliedAudioSource {
            context: hex_engine::AudioSourceContext {
                project_generation: 1,
                editor_revision: 2,
            },
            audio_revision: 3,
            output_identity: 4,
        };
        let (mut control, _callback) = crate::sample_recording::channel(RATE);
        let reader = control.start_bound(source).unwrap();
        let mut index = OutputClockIndex::new(&reader);
        let mut clock = OutputClock {
            playback: StreamInstant::new(10, 0),
            offset_frames: 0,
            graph_latency_frames: Some(288),
            origin: crate::sample_recording::OutputClockOrigin::for_backend(
                cpal::default_host().id().name(),
            ),
        };
        // One wrap inside a packet and a second one at the packet boundary.
        index
            .test_push(96, &[span(0, 32, 1_032), span(32, 96, 1_000)], clock)
            .unwrap();
        clock.offset_frames = 96;
        index.test_push(64, &[span(0, 64, 1_000)], clock).unwrap();
        let complete = completed(index);
        let take = input(vec![segment(0, 100, 0, 304)], 100);
        let align = |take: &InputTake, region: Range<u64>| {
            align_audible_take_in_loop(SharedClock, take, &complete, Some(&region))
        };
        let placement = align(&take, 1_000..1_064).unwrap();
        assert_eq!(
            (
                placement.timeline_start,
                placement.source_offset,
                placement.frames
            ),
            (1_000, 80, 100)
        );
        // A seam that follows the captured input must not reset its trim.
        let first = input(vec![segment(0, 16, 0, 304)], 16);
        let placement = align(&first, 1_000..1_064).unwrap();
        assert_eq!(
            (placement.timeline_start, placement.source_offset),
            (1_048, 0)
        );
        for wrong in [999..1_064, 1_000..1_065] {
            assert_eq!(
                align(&take, wrong),
                Err(TakeAlignmentError::TimelineDiscontinuity)
            );
        }
        assert_eq!(
            align_audible_take(SharedClock, &take, &complete),
            Err(TakeAlignmentError::TimelineDiscontinuity)
        );
        #[cfg(any(target_os = "macos", windows))]
        {
            let outcome = crate::input_capture::CoordinatedOutcome::Completed {
                path: take.path.clone(),
                input: take,
                output: complete,
            };
            let aligned = outcome
                .arrangement_take_with_loop(source, Some(1_000..1_064))
                .unwrap();
            assert_eq!(
                (
                    aligned.timeline_start,
                    aligned.source_offset,
                    aligned.frames
                ),
                (1_000, 80, 100)
            );
        }
    }

    #[test]
    fn audible_alignment_accounts_for_graph_delay_and_refuses_discontinuities() {
        let source = crate::prepared::AppliedAudioSource {
            context: hex_engine::AudioSourceContext {
                project_generation: 1,
                editor_revision: 2,
            },
            audio_revision: 3,
            output_identity: 4,
        };
        let (mut control, _callback) = crate::sample_recording::channel(RATE);
        let reader = control.start_bound(source).unwrap();
        let mut index = OutputClockIndex::new(&reader);
        let mut clock = OutputClock {
            playback: StreamInstant::new(10, 0),
            offset_frames: 0,
            graph_latency_frames: Some(288),
            origin: crate::sample_recording::OutputClockOrigin::Unknown,
        };
        index.test_push(64, &[span(0, 64, 4_800)], clock).unwrap();
        let take = input(vec![segment(0, 32, 0, 288)], 32);
        let complete = completed(index);
        assert_eq!(
            align_audible_take(SharedClock, &take, &complete),
            Ok(CandidatePlacement {
                timeline_start: 4_800,
                source_offset: 0,
                frames: 32
            })
        );
        assert_eq!(
            align_audible_take(
                SharedClock,
                &input(vec![segment(0, 32, 0, 287)], 32),
                &complete
            ),
            Err(TakeAlignmentError::MissingCoverage)
        );

        let (mut control, _callback) = crate::sample_recording::channel(RATE);
        let reader = control.start_bound(source).unwrap();
        let mut discontinuous = OutputClockIndex::new(&reader);
        discontinuous
            .test_push(64, &[span(0, 64, 4_800)], clock)
            .unwrap();
        clock.offset_frames = 64;
        discontinuous
            .test_push(64, &[span(0, 64, 2_000)], clock)
            .unwrap();
        assert_eq!(
            align_audible_take(SharedClock, &take, &completed(discontinuous)),
            Err(TakeAlignmentError::TimelineDiscontinuity)
        );

        let (mut control, _callback) = crate::sample_recording::channel(RATE);
        let reader = control.start_bound(source).unwrap();
        let mut changed = OutputClockIndex::new(&reader);
        clock.offset_frames = 0;
        changed.test_push(64, &[span(0, 64, 4_800)], clock).unwrap();
        clock.offset_frames = 64;
        clock.graph_latency_frames = Some(0);
        changed.test_push(64, &[span(0, 64, 4_864)], clock).unwrap();
        assert_eq!(
            align_audible_take(SharedClock, &take, &completed(changed)),
            Err(TakeAlignmentError::GraphLatencyChanged)
        );

        let (mut control, _callback) = crate::sample_recording::channel(RATE);
        let reader = control.start_bound(source).unwrap();
        let mut zero = OutputClockIndex::new(&reader);
        clock.offset_frames = 0;
        clock.graph_latency_frames = Some(0);
        zero.test_push(64, &[span(0, 64, 4_800)], clock).unwrap();
        let zero_take = input(vec![segment(0, 32, 0, 0)], 32);
        assert_eq!(
            align_audible_take(SharedClock, &zero_take, &completed(zero)),
            Ok(CandidatePlacement {
                timeline_start: 4_800,
                source_offset: 0,
                frames: 32
            })
        );

        let (mut control, _callback) = crate::sample_recording::channel(RATE);
        let reader = control.start_bound(source).unwrap();
        let mut unknown = OutputClockIndex::new(&reader);
        clock.graph_latency_frames = None;
        unknown.test_push(64, &[span(0, 64, 4_800)], clock).unwrap();
        assert_eq!(
            align_audible_take(SharedClock, &zero_take, &completed(unknown)),
            Err(TakeAlignmentError::MissingGraphLatency)
        );
    }

    #[test]
    fn matches_split_packets_and_input_spans_as_one_contiguous_take() {
        let mut index = output();
        push(&mut index, 0, 0, 64, &[span(0, 32, 200), span(32, 64, 232)]);
        push(&mut index, 0, 64, 64, &[span(0, 64, 264)]);
        let take = input(vec![segment(0, 80, 0, 0), segment(80, 48, 0, 80)], 128);
        assert_eq!(
            align_complete_take(SharedClock, &take, &completed(index)),
            Ok(CandidatePlacement {
                timeline_start: 200,
                source_offset: 0,
                frames: 128
            })
        );
    }

    #[test]
    fn half_frame_rounding_is_preserved_across_the_complete_take() {
        let mut index = output();
        push(&mut index, 0, 0, 64, &[span(0, 64, 200)]);
        let take = input(vec![segment(0, 63, 10_000, 0)], 63);
        assert_eq!(
            align_complete_take(SharedClock, &take, &completed(index)),
            Ok(CandidatePlacement {
                timeline_start: 201,
                source_offset: 0,
                frames: 63
            })
        );
    }

    #[test]
    fn refuses_missing_ambiguous_and_discontinuous_output() {
        let take = input(vec![segment(0, 64, 0, 0)], 64);
        let mut gap = output();
        push(&mut gap, 0, 0, 64, &[span(0, 20, 0), span(21, 64, 21)]);
        assert_eq!(
            align_complete_take(SharedClock, &take, &completed(gap)),
            Err(TakeAlignmentError::MissingCoverage)
        );
        let mut jumped = output();
        push(&mut jumped, 0, 0, 64, &[span(0, 32, 0), span(32, 64, 100)]);
        assert_eq!(
            align_complete_take(SharedClock, &take, &completed(jumped)),
            Err(TakeAlignmentError::TimelineDiscontinuity)
        );
        let mut ambiguous = output();
        push(&mut ambiguous, 0, 0, 64, &[span(0, 64, 0)]);
        push(&mut ambiguous, 20_000, 0, 64, &[span(0, 64, 64)]);
        assert_eq!(
            align_complete_take(SharedClock, &take, &completed(ambiguous)),
            Err(TakeAlignmentError::AmbiguousOutput)
        );
    }

    #[test]
    fn refuses_input_discontinuities_rates_and_incomplete_terminals() {
        let mut index = output();
        push(&mut index, 0, 0, 64, &[span(0, 64, 0)]);
        let mut take = input(vec![segment(0, 32, 0, 0), segment(32, 32, 0, 33)], 64);
        assert_eq!(
            align_complete_take(SharedClock, &take, &completed(index)),
            Err(TakeAlignmentError::InputClockGap)
        );
        take.timing.last_mut().unwrap().take_start = 33;
        let mut index = output();
        push(&mut index, 0, 0, 64, &[span(0, 64, 0)]);
        let index = completed(index);
        assert_eq!(
            align_complete_take(SharedClock, &take, &index),
            Err(TakeAlignmentError::InvalidInput)
        );
        take.timing.last_mut().unwrap().take_start = 32;
        take.sample_rate = 48_000;
        assert_eq!(
            align_complete_take(SharedClock, &take, &index),
            Err(TakeAlignmentError::RateMismatch)
        );
        take.sample_rate = RATE;
        take.end = InputTakeEnd::Capture(super::super::InputEnd::DeviceFailed);
        assert_eq!(
            align_complete_take(SharedClock, &take, &index),
            Err(TakeAlignmentError::InputNotStopped)
        );
        take.end = InputTakeEnd::Stopped;
        take.open_error = Some("device unavailable".into());
        assert_eq!(
            align_complete_take(SharedClock, &take, &index),
            Err(TakeAlignmentError::InputNotStopped)
        );
        take.open_error = None;
        let mut interrupted = output();
        interrupted.test_finish(End::OutputFailed);
        assert_eq!(
            align_complete_take(SharedClock, &take, &interrupted),
            Err(TakeAlignmentError::OutputNotStopped)
        );
    }

    #[test]
    fn continuous_interface_clocks_cover_a_ninety_minute_take() {
        const RATE: u32 = 48_000;
        const COUNT: u64 = 90 * 60 * RATE as u64 / 64;
        let (mut control, _callback) = crate::sample_recording::channel(RATE);
        let reader = control.start(1, &[], true).unwrap();
        let mut output = OutputClockIndex::new(&reader);
        let mut take = input(Vec::new(), COUNT * 64);
        take.sample_rate = RATE;
        take.input_config.sample_rate = RATE;
        let mut timing = span(0, 64, 0);
        for i in 0..COUNT {
            let at = i * 64;
            // Keep the original sub-frame jitter. Rounding callbacks to a
            // nominal duration would introduce a cumulative alignment error.
            let ns = at * 1_000_000_000 / u64::from(RATE) + i % 17;
            let stamp = StreamInstant::new(10 + ns / 1_000_000_000, (ns % 1_000_000_000) as u32);
            timing.timeline_start = 71 + at;
            output
                .test_push(
                    64,
                    &[timing],
                    OutputClock {
                        playback: stamp,
                        offset_frames: 0,
                        graph_latency_frames: Some(0),
                        origin: crate::sample_recording::OutputClockOrigin::Unknown,
                    },
                )
                .unwrap();
            take.timing
                .push(InputTiming {
                    take_start: at,
                    frames: 64,
                    captured_at: stamp,
                    offset_frames: 0,
                })
                .unwrap();
            assert_eq!(output.packet(i as usize).unwrap().clock.playback, stamp);
            assert_eq!(take.timing.last().unwrap().captured_at, stamp);
        }
        assert!(take.timing.allocated_bytes() < 65 * 1024 * 1024);
        assert_eq!(
            align_complete_take(SharedClock, &take, &completed(output)),
            Ok(CandidatePlacement {
                timeline_start: 71,
                source_offset: 0,
                frames: COUNT * 64
            })
        );
    }

    #[test]
    fn scales_linearly_across_many_small_packets() {
        const COUNT: u32 = 8_000;
        let mut index = output();
        let mut timing = Vec::new();
        let tempo = span(0, 1, 0).tempo;
        for frame in 0..COUNT {
            index
                .test_push(
                    1,
                    &[TimingSpan {
                        take_start: 0,
                        take_end: 1,
                        timeline_start: u64::from(frame),
                        tempo,
                    }],
                    OutputClock {
                        playback: StreamInstant::new(10, 0),
                        offset_frames: frame,
                        graph_latency_frames: Some(0),
                        origin: crate::sample_recording::OutputClockOrigin::Unknown,
                    },
                )
                .unwrap();
            timing.push(segment(u64::from(frame), 1, frame * 20_000, 0));
        }
        assert_eq!(
            align_complete_take(
                SharedClock,
                &input(timing, u64::from(COUNT)),
                &completed(index)
            ),
            Ok(CandidatePlacement {
                timeline_start: 0,
                source_offset: 0,
                frames: u64::from(COUNT)
            })
        );
    }
}
