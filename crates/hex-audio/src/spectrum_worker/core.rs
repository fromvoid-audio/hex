//! Off-callback worker loop and per-target rolling FFT + ballistics state machine.

use super::{
    ACTIVE_POLL_HOLD, ACTIVE_POLL_INTERVAL, ANALYSIS_INTERVAL, CaptureBatch, IDLE_POLL_INTERVAL,
    MAX_BATCHES_PER_POLL, MAX_CAPTURE_FRAMES, MAX_IDLE_POLL_INTERVAL, PublishedSpectra,
    PublishedSpectrum, SpectrumStamp, SpectrumTargetId, SpectrumWorkerError, StopSignal, project,
};
use crate::spectrum::{SpectrumBallistics, SpectrumKernel, SpectrumWindow};
use rtrb::Consumer;
use std::{
    sync::{Arc, mpsc::SyncSender},
    time::{Duration, Instant},
};

pub(super) fn worker_loop(
    mut consumer: Consumer<CaptureBatch>,
    mut input_consumer: Consumer<[[f32; 2]; MAX_CAPTURE_FRAMES]>,
    result_sender: SyncSender<PublishedSpectra>,
    stop: Arc<StopSignal>,
    mut cores: Box<[SpectrumCore]>,
    mut project: Option<project::ProjectWorker>,
) {
    let mut last_activity: Option<Instant> = None;
    let mut idle_poll = IDLE_POLL_INTERVAL;
    while !stop.is_stopped() {
        let mut drained = 0;
        while drained < MAX_BATCHES_PER_POLL {
            let Ok(batch) = consumer.pop() else {
                break;
            };
            let input_samples = if batch.paired {
                input_consumer.pop().ok()
            } else {
                None
            };
            if let Some(core) = cores.get_mut(usize::from(batch.slot)) {
                core.ingest_with_input(batch, input_samples);
            }
            drained += 1;
        }
        let now = Instant::now();
        for core in &mut cores {
            if let Some(result) = core.analyze_pair_if_due(now) {
                let _ = result_sender.try_send(result);
            }
        }
        if let Some(project) = project.as_mut() {
            drained += project.poll(now);
        }
        if drained > 0 {
            last_activity = Some(now);
            idle_poll = IDLE_POLL_INTERVAL;
        } else if !stop.is_active() && !cores.iter().any(|core| core.dirty_since_analysis) {
            idle_poll = IDLE_POLL_INTERVAL;
            stop.wait_while_inactive();
        } else {
            let sleep_for = if last_activity
                .is_some_and(|at| now.saturating_duration_since(at) < ACTIVE_POLL_HOLD)
            {
                ACTIVE_POLL_INTERVAL
            } else {
                let current = idle_poll;
                idle_poll = (idle_poll * 2).min(MAX_IDLE_POLL_INTERVAL);
                current
            };
            stop.wait_timeout(sleep_for);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StreamContext {
    target: SpectrumTargetId,
    generation: u64,
    sample_rate_hz: u32,
    paired: bool,
}

pub(super) struct SpectrumCore {
    pub(super) context: Option<StreamContext>,
    pub(super) kernel: Option<SpectrumKernel>,
    pub(super) kernel_rate: Option<u32>,
    pub(super) output_window: SpectrumWindow,
    pub(super) input_window: SpectrumWindow,
    pub(super) last_sequence: Option<u64>,
    pub(super) latest_stamp: Option<SpectrumStamp>,
    pub(super) captured_at: Option<Instant>,
    pub(super) last_analysis_at: Option<Instant>,
    pub(super) output_ballistics: SpectrumBallistics,
    pub(super) input_ballistics: SpectrumBallistics,
    pub(super) envelope_at: Option<Instant>,
    pub(super) dirty_since_analysis: bool,
}

impl SpectrumCore {
    fn new(
        kernel: SpectrumKernel,
        output_window: SpectrumWindow,
        input_window: SpectrumWindow,
    ) -> Self {
        Self {
            context: None,
            kernel_rate: Some(kernel.sample_rate_hz()),
            kernel: Some(kernel),
            output_window,
            input_window,
            last_sequence: None,
            latest_stamp: None,
            captured_at: None,
            last_analysis_at: None,
            output_ballistics: SpectrumBallistics::default(),
            input_ballistics: SpectrumBallistics::default(),
            envelope_at: None,
            dirty_since_analysis: false,
        }
    }

    /// Fallible control-side construction of one core and its fixed windows.
    pub(super) fn for_rate(sample_rate_hz: u32) -> Result<Self, SpectrumWorkerError> {
        let invalid = |_| SpectrumWorkerError::InvalidSampleRate(sample_rate_hz);
        Ok(Self::new(
            SpectrumKernel::new(sample_rate_hz).map_err(invalid)?,
            SpectrumWindow::new(sample_rate_hz).map_err(invalid)?,
            SpectrumWindow::new(sample_rate_hz).map_err(invalid)?,
        ))
    }

    #[cfg(test)]
    pub(super) fn ingest(&mut self, batch: CaptureBatch) -> IngestOutcome {
        self.ingest_with_input(batch, None)
    }

    pub(super) fn ingest_with_input(
        &mut self,
        batch: CaptureBatch,
        input_samples: Option<[[f32; 2]; MAX_CAPTURE_FRAMES]>,
    ) -> IngestOutcome {
        let frame_count = usize::from(batch.frame_count);
        let missing_input = batch.paired && input_samples.is_none();
        if frame_count == 0
            || frame_count > MAX_CAPTURE_FRAMES
            || missing_input
            || batch.samples[..frame_count]
                .iter()
                .flatten()
                .any(|sample| !sample.is_finite())
            || input_samples.is_some_and(|input| {
                input[..frame_count]
                    .iter()
                    .flatten()
                    .any(|sample| !sample.is_finite())
            })
        {
            self.clear_window();
            self.last_sequence = Some(batch.sequence);
            return IngestOutcome::Rejected;
        }

        let next_context = StreamContext {
            target: batch.stamp.target,
            generation: batch.stamp.generation,
            sample_rate_hz: batch.stamp.sample_rate_hz,
            paired: batch.paired,
        };
        let context_changed = self.context.is_some_and(|context| context != next_context);
        let sequence_gap = self
            .last_sequence
            .and_then(|sequence| sequence.checked_add(1))
            .is_some_and(|expected| expected != batch.sequence);
        let needs_kernel = self.kernel_rate != Some(batch.stamp.sample_rate_hz);

        if context_changed || sequence_gap {
            self.clear_window();
        }
        if needs_kernel {
            self.clear_window();
            // Rate changes are rare control events; windows keep their storage.
            let rate = batch.stamp.sample_rate_hz;
            self.kernel = SpectrumKernel::new(rate).ok().filter(|_| {
                self.output_window.reconfigure(rate).is_ok()
                    && self.input_window.reconfigure(rate).is_ok()
            });
            self.kernel_rate = self.kernel.as_ref().map(|_| rate);
        }
        if self.kernel.is_none() {
            self.context = None;
            self.last_sequence = Some(batch.sequence);
            return IngestOutcome::Rejected;
        }

        self.context = Some(next_context);
        self.last_sequence = Some(batch.sequence);
        self.latest_stamp = Some(batch.stamp);
        self.captured_at = Some(batch.captured_start);
        // Finiteness was checked above, so neither push can refuse.
        let _ = self.output_window.push(&batch.samples[..frame_count]);
        if let Some(input_samples) = input_samples.filter(|_| batch.paired) {
            let _ = self.input_window.push(&input_samples[..frame_count]);
        }
        self.dirty_since_analysis = true;

        if sequence_gap || context_changed {
            IngestOutcome::Reset
        } else {
            IngestOutcome::Accepted
        }
    }

    #[cfg(test)]
    pub(super) fn analyze_if_due(&mut self, now: Instant) -> Option<PublishedSpectrum> {
        self.analyze_pair_if_due(now).map(|pair| pair.output)
    }

    pub(super) fn analyze_pair_if_due(&mut self, now: Instant) -> Option<PublishedSpectra> {
        if !self.output_window.is_ready()
            || !self.dirty_since_analysis
            || self
                .last_analysis_at
                .is_some_and(|last| now.saturating_duration_since(last) < ANALYSIS_INTERVAL)
        {
            return None;
        }
        let kernel = self.kernel.as_mut()?;
        let mut frame = kernel.analyze(&self.output_window).ok()?;
        let mut input = if self.context?.paired {
            Some(kernel.analyze(&self.input_window).ok()?)
        } else {
            None
        };
        // Ballistics advance by actual elapsed analysis time, so the display
        // is independent of worker cadence. Captures still own freshness.
        let elapsed = self.envelope_at.map_or(Duration::ZERO, |previous| {
            now.saturating_duration_since(previous)
        });
        self.output_ballistics.apply(&mut frame, elapsed);
        if let Some(input) = input.as_mut() {
            self.input_ballistics.apply(input, elapsed);
        }
        self.envelope_at = Some(now);
        let processed_at = Instant::now();
        let result = PublishedSpectrum {
            stamp: self.latest_stamp?,
            frame,
            captured_at: self.captured_at?,
            processed_at,
        };
        self.last_analysis_at = Some(now);
        self.dirty_since_analysis = false;
        Some(PublishedSpectra {
            output: result,
            input,
        })
    }

    fn clear_window(&mut self) {
        self.output_window.clear();
        self.input_window.clear();
        self.latest_stamp = None;
        self.captured_at = None;
        self.output_ballistics.reset();
        self.input_ballistics.reset();
        self.envelope_at = None;
        self.dirty_since_analysis = false;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IngestOutcome {
    Accepted,
    Reset,
    Rejected,
}
