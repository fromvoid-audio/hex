//! Lock-free callback-facing spectrum capture producer and fixed-size batch packet.

use super::{
    CaptureOutcome, MAX_CAPTURE_FRAMES, MAX_CAPTURE_SAMPLE_RATE_HZ, MIN_CAPTURE_SAMPLE_RATE_HZ,
    NativeSpectrumReceipt, SpectrumStamp, project,
};
use crate::spectrum_target::MAX_SPECTRUM_TARGETS;
use rtrb::Producer;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) struct CaptureBatch {
    pub(super) slot: u8,
    pub(super) stamp: SpectrumStamp,
    pub(super) sequence: u64,
    pub(super) captured_start: Instant,
    pub(super) frame_count: u16,
    pub(super) samples: [[f32; 2]; MAX_CAPTURE_FRAMES],
    pub(super) paired: bool,
}

/// Capture-side producer. Construct it on control, then move it into the
/// callback owner. It must be returned to control after callback quiescence.
pub struct SpectrumCapture {
    pub(super) producer: Producer<CaptureBatch>,
    pub(super) input_producer: Producer<[[f32; 2]; MAX_CAPTURE_FRAMES]>,
    pub(super) next_sequences: [u64; MAX_SPECTRUM_TARGETS],
    pub(super) exhausted: bool,
    pub(super) native: Option<NativeSpectrumReceipt>,
    pub(crate) project: Option<project::ProjectCapture>,
}

impl SpectrumCapture {
    /// Submit one output batch without allocating, blocking, waking, or logging.
    ///
    /// An invalid or full submission still consumes its sequence number, so
    /// the next accepted batch makes the discontinuity visible to the worker.
    /// Sequence numbers never wrap; after exhaustion, create a new capture
    /// producer with a new generation.
    pub fn submit(&mut self, stamp: SpectrumStamp, frames: &[[f32; 2]]) -> CaptureOutcome {
        self.submit_at(stamp, frames, Instant::now())
    }

    /// Submit output with a caller-supplied capture time. The CPAL adapter uses
    /// callback entry time for every chunk from one invocation, avoiding a
    /// predicted timestamp that may lie ahead of fast offline rendering.
    pub fn submit_at(
        &mut self,
        stamp: SpectrumStamp,
        frames: &[[f32; 2]],
        captured_start: Instant,
    ) -> CaptureOutcome {
        self.submit_signals_at(0, stamp, None, frames, captured_start)
    }

    /// Submit aligned actual node input and output in one bounded packet.
    pub fn submit_pair(
        &mut self,
        stamp: SpectrumStamp,
        input: &[[f32; 2]],
        output: &[[f32; 2]],
    ) -> CaptureOutcome {
        self.submit_pair_at(stamp, input, output, Instant::now())
    }

    /// Paired counterpart with the caller's conservative callback timestamp.
    pub fn submit_pair_at(
        &mut self,
        stamp: SpectrumStamp,
        input: &[[f32; 2]],
        output: &[[f32; 2]],
        captured_start: Instant,
    ) -> CaptureOutcome {
        self.submit_signals_at(0, stamp, Some(input), output, captured_start)
    }

    /// Fixed membership slot from the callback's admitted target set. Each slot
    /// has its own sequence, so interleaved EQs cannot reset each other's FFT.
    pub(crate) fn submit_pair_for_slot_at(
        &mut self,
        slot: usize,
        stamp: SpectrumStamp,
        input: &[[f32; 2]],
        output: &[[f32; 2]],
        captured_start: Instant,
    ) -> CaptureOutcome {
        self.submit_signals_at(slot, stamp, Some(input), output, captured_start)
    }

    fn submit_signals_at(
        &mut self,
        slot: usize,
        stamp: SpectrumStamp,
        input: Option<&[[f32; 2]]>,
        frames: &[[f32; 2]],
        captured_start: Instant,
    ) -> CaptureOutcome {
        let sequence = match self.advance(slot) {
            Ok(sequence) => sequence,
            Err(outcome) => return outcome,
        };

        if self
            .native
            .is_some_and(|receipt| receipt.identity.sample_rate != stamp.sample_rate_hz)
            || frames.is_empty()
            || frames.len() > MAX_CAPTURE_FRAMES
            || !(MIN_CAPTURE_SAMPLE_RATE_HZ..=MAX_CAPTURE_SAMPLE_RATE_HZ)
                .contains(&stamp.sample_rate_hz)
            || frames.iter().flatten().any(|sample| !sample.is_finite())
            || input.is_some_and(|input| {
                input.len() != frames.len()
                    || input.iter().flatten().any(|sample| !sample.is_finite())
            })
        {
            return CaptureOutcome::InvalidBatch { sequence };
        }

        if self.producer.slots() == 0 || (input.is_some() && self.input_producer.slots() == 0) {
            return CaptureOutcome::QueueFull { sequence };
        }
        let mut samples = [[0.0; 2]; MAX_CAPTURE_FRAMES];
        samples[..frames.len()].copy_from_slice(frames);
        if let Some(input) = input {
            let mut input_samples = [[0.0; 2]; MAX_CAPTURE_FRAMES];
            input_samples[..input.len()].copy_from_slice(input);
            if self.input_producer.push(input_samples).is_err() {
                return CaptureOutcome::QueueFull { sequence };
            }
        }
        let batch = CaptureBatch {
            slot: slot as u8,
            stamp,
            sequence,
            captured_start,
            frame_count: frames.len() as u16,
            samples,
            paired: input.is_some(),
        };
        match self.producer.push(batch) {
            Ok(()) => CaptureOutcome::Queued { sequence },
            Err(_) => CaptureOutcome::QueueFull { sequence },
        }
    }

    /// Record an unavailable, failed or rolled-back render attempt so the next
    /// accepted capture resets the worker's rolling window at the gap.
    pub fn skip(&mut self) -> CaptureOutcome {
        self.skip_slot(0)
    }

    pub(crate) fn skip_slot(&mut self, slot: usize) -> CaptureOutcome {
        match self.advance(slot) {
            Ok(sequence) => CaptureOutcome::Skipped { sequence },
            Err(outcome) => outcome,
        }
    }

    fn advance(&mut self, slot: usize) -> Result<u64, CaptureOutcome> {
        if self.exhausted {
            return Err(CaptureOutcome::SequenceExhausted);
        }
        let Some(next) = self.next_sequences.get_mut(slot) else {
            return Err(CaptureOutcome::InvalidBatch { sequence: 0 });
        };
        let sequence = *next;
        let Some(successor) = sequence.checked_add(1) else {
            self.exhausted = true;
            return Err(CaptureOutcome::SequenceExhausted);
        };
        *next = successor;
        Ok(sequence)
    }
}
