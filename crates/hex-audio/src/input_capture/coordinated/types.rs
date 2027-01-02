//! Types, failure diagnostics, preroll ordering, and alignment validation for
//! coordinated input capture and confirmed output timing.

use crate::input_capture::{
    Block, ClockOverlapError, FRAMES, InputEnd, InputTake, MAX_CALLBACK_FRAMES, SharedClock,
    TakeAlignmentError,
    take_alignment::{align_audible_take_in_loop, validate_input},
};
use crate::sample_recording::{End, OutputClockIndex, OutputClockIndexError};
use std::{
    fmt, io,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) struct Timeouts {
    pub(super) prepare: Duration,
    pub(super) stop: Duration,
}

#[derive(Default)]
pub(super) struct PrerollOrder {
    sequence: u64,
    previous: Option<(cpal::StreamInstant, u32, u32)>,
}

impl PrerollOrder {
    pub(super) fn starting_at(sequence: u64) -> Self {
        Self {
            sequence,
            previous: None,
        }
    }

    pub(super) fn accept(&mut self, block: &Block<cpal::StreamInstant>) -> bool {
        let count = block.frames;
        let valid = count > 0
            && count <= FRAMES
            && block
                .offset_frames
                .checked_add(count as u32)
                .is_some_and(|end| end <= MAX_CALLBACK_FRAMES as u32)
            && block.sequence == self.sequence
            && block.pcm[..count]
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
            && match self.previous {
                None => block.offset_frames == 0,
                Some((stamp, _, _)) if block.offset_frames == 0 => block.stamp >= stamp,
                Some((stamp, offset, frames)) => {
                    block.stamp == stamp && offset.checked_add(frames) == Some(block.offset_frames)
                }
            };
        let Some(next) = self.sequence.checked_add(1) else {
            return false;
        };
        if !valid {
            return false;
        }
        self.sequence = next;
        self.previous = Some((block.stamp, block.offset_frames, count as u32));
        true
    }
}

/// An explicit non-success reason. The result always retains the requested
/// take path; a writer still being retired may finish that file later.
#[derive(Debug)]
pub enum CoordinatedFailure {
    CancelledBeforeInput,
    OutputNotReady,
    OutputLatencyUnavailable,
    OutputLatencyChanged,
    OutputPrepareTimeout,
    MonitorPrepareTimeout,
    OutputStopped(End),
    OutputIndex(OutputClockIndexError),
    InputBeforeStart {
        reason: InputEnd,
        detail: Option<String>,
    },
    InputPrepareTimeout,
    InvalidPreroll,
    ConsoleClockUnavailable,
    ConsoleDrift,
    ConsoleWindow,
    ConsoleInput(TakeAlignmentError),
    PrerollClock(ClockOverlapError),
    InputWorkerStart(io::Error),
    InputWorkerExited,
    InputWrite(io::Error),
    InputInterrupted,
    InputStopTimeout,
    OutputStopTimeout,
}

impl fmt::Display for CoordinatedFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CancelledBeforeInput => f.write_str("recording was stopped before input began"),
            Self::ConsoleDrift => f.write_str(
                "input and output differ by more than one frame · use a shared device clock",
            ),
            Self::ConsoleWindow => {
                f.write_str("input does not cover the confirmed recording window")
            }
            Self::ConsoleInput(reason) => write!(f, "recorded input timing failed · {reason}"),
            Self::ConsoleClockUnavailable => {
                f.write_str("grid recording requires a shared input and output clock")
            }
            Self::OutputNotReady => f.write_str("output timing recorder is unavailable"),
            Self::OutputLatencyUnavailable => f.write_str("output graph latency is unavailable"),
            Self::OutputLatencyChanged => {
                f.write_str("output graph latency changed during recording")
            }
            Self::OutputPrepareTimeout => f.write_str("playback timing did not become available"),
            Self::MonitorPrepareTimeout => {
                f.write_str("input monitor did not become ready in time")
            }
            Self::OutputStopped(end) => f.write_str(match end {
                End::Stopped => "output timing stopped before input finished",
                End::OutputFailed => "audio output failed during recording",
                End::SourceChanged => "audio output source changed during recording",
                End::Backpressure => "output timing queue overflowed",
                End::InvalidBlock => "audio output produced an invalid block",
                End::UnsupportedOutput => "audio output cannot provide recording timing",
                End::StorageFailed => "output recording storage failed",
                End::TransportChanged => "audio transport changed during recording",
            }),
            Self::OutputIndex(error) => write!(f, "output timing failed: {error}"),
            Self::InputBeforeStart { reason, detail } => {
                if let Some(detail) = detail {
                    write!(f, "audio input failed before recording: {detail}")
                } else {
                    write!(
                        f,
                        "audio input failed before recording: {}",
                        match reason {
                            InputEnd::Stopped => "stopped",
                            InputEnd::Backpressure => "queue overflow",
                            InputEnd::InvalidBuffer => "invalid audio buffer",
                            InputEnd::ClockChanged => "clock changed",
                            InputEnd::DeviceFailed => "device unavailable",
                            InputEnd::OpenFailed => "device could not open",
                            InputEnd::WorkerFailed => "input worker failed",
                        }
                    )
                }
            }
            Self::InputPrepareTimeout => {
                f.write_str("audio input did not reach output timing in time")
            }
            Self::InvalidPreroll => {
                f.write_str("audio input preparation contained invalid packets")
            }
            Self::PrerollClock(error) => write!(f, "audio input preparation clock failed: {error}"),
            Self::InputWorkerStart(error) => write!(f, "input writer could not start: {error}"),
            Self::InputWorkerExited => f.write_str("input writer exited without a result"),
            Self::InputWrite(error) => write!(f, "input take could not be written: {error}"),
            Self::InputInterrupted => f.write_str("input recording was interrupted"),
            Self::InputStopTimeout => f.write_str("input recording did not stop in time"),
            Self::OutputStopTimeout => f.write_str("output timing did not stop in time"),
        }
    }
}

impl std::error::Error for CoordinatedFailure {}

/// The recorded objects and their outcome. A failed outcome may retain an
/// input prefix, but can never be mistaken for a completed recording.
pub enum CoordinatedOutcome {
    Completed {
        path: PathBuf,
        input: InputTake,
        output: OutputClockIndex,
    },
    Failed {
        path: PathBuf,
        input: Option<InputTake>,
        reason: CoordinatedFailure,
    },
}

/// A retained take and its candidate frame for a source-bound session request.
/// Device-buffer timestamps are estimated by CPAL; physical latency remains
/// uncalibrated and requires native listening qualification.
pub struct AlignedAudioTake<'a> {
    pub path: &'a Path,
    pub timeline_start: u64,
    /// First audible frame of the last recorded pass in the original WAV.
    pub source_offset: u64,
    pub frames: u64,
    /// Frames captured during preparation before the recording-ready signal.
    pub preroll_frames: u64,
}

#[derive(Debug)]
pub enum ArrangementTakeError {
    Interrupted,
    SourceChanged,
    InconsistentInput,
    UnsupportedClock,
    Alignment(TakeAlignmentError),
}

impl fmt::Display for ArrangementTakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interrupted => f.write_str("audio take did not complete"),
            Self::SourceChanged => f.write_str("audio recording source changed"),
            Self::InconsistentInput => f.write_str("audio take source metadata is inconsistent"),
            Self::UnsupportedClock => {
                f.write_str("audio input and output do not have a verified common clock")
            }
            Self::Alignment(error) => write!(f, "audio take alignment failed: {error}"),
        }
    }
}

impl std::error::Error for ArrangementTakeError {}

impl CoordinatedOutcome {
    /// Check this exact completed take against the expected callback-applied
    /// source and a common native timestamp domain. This
    /// neither mutates the project nor proves physical device latency.
    pub fn arrangement_take(
        &self,
        expected_source: crate::prepared::AppliedAudioSource,
    ) -> Result<AlignedAudioTake<'_>, ArrangementTakeError> {
        self.arrangement_take_with_loop(expected_source, None)
    }

    /// Keep a full input take while exposing only the last pass of the
    /// active Arrangement loop. All other clock discontinuities remain errors.
    pub fn arrangement_take_with_loop(
        &self,
        expected_source: crate::prepared::AppliedAudioSource,
        region: Option<std::ops::Range<u64>>,
    ) -> Result<AlignedAudioTake<'_>, ArrangementTakeError> {
        let (path, input, output) = self.completed(expected_source)?;
        let origin = crate::sample_recording::OutputClockOrigin::for_backend(
            input.input_device.cpal_id().host().name(),
        );
        if (0..output.len()).any(|i| {
            output
                .packet(i)
                .is_none_or(|packet| !origin.shares_clock(packet.clock.origin))
        }) {
            return Err(ArrangementTakeError::UnsupportedClock);
        }
        let placement = align_audible_take_in_loop(SharedClock, input, output, region.as_ref())
            .map_err(ArrangementTakeError::Alignment)?;
        Ok(AlignedAudioTake {
            path,
            timeline_start: placement.timeline_start,
            source_offset: placement.source_offset,
            frames: placement.frames,
            preroll_frames: input.preroll_frames,
        })
    }

    /// The coordinator validates grid-bound takes against the confirmed
    /// performance window before completion. Free recordings keep their
    /// own continuous frames. Neither path adds a second Arrangement trim.
    pub fn console_take(
        &self,
        expected_source: crate::prepared::AppliedAudioSource,
    ) -> Result<&Path, ArrangementTakeError> {
        let (path, input, _) = self.completed(expected_source)?;
        validate_input(input).map_err(ArrangementTakeError::Alignment)?;
        Ok(path)
    }

    fn completed(
        &self,
        expected_source: crate::prepared::AppliedAudioSource,
    ) -> Result<(&Path, &InputTake, &OutputClockIndex), ArrangementTakeError> {
        let Self::Completed {
            path,
            input,
            output,
        } = self
        else {
            return Err(ArrangementTakeError::Interrupted);
        };
        if output.source_binding() != Some(expected_source) {
            return Err(ArrangementTakeError::SourceChanged);
        }
        if *path != input.path
            || input.sample_rate != input.input_config.sample_rate
            || !(1..=2).contains(&input.input_config.channels)
        {
            return Err(ArrangementTakeError::InconsistentInput);
        }
        Ok((path, input, output))
    }
}
