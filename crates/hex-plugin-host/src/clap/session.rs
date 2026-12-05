//! Persistent isolated CLAP component lifecycle and transactional block-exchange
//! controller (`#2526`, `#2527`, `#2528`, `#2529`, `#2531`).
use super::{
    CLAP_MAX_BLOCK_FRAMES, CLAP_MAX_OUTPUT_EVENTS, ClapBlockOutput, ClapBusLayout, ClapDrainLedger,
    ClapLatencyMetadata, ClapLifecyclePhase, ClapOutputEvent, ClapPcmBlock, ClapSessionError,
    ClapThreadRole,
};

/// Persistent isolated CLAP component lifecycle & transactional block-exchange controller
/// (`#2526`, `#2527`, `#2528`, `#2529`, `#2531`).
#[derive(Clone, Debug)]
pub struct ClapComponentSession {
    phase: ClapLifecyclePhase,
    sample_rate: u32,
    max_block_frames: usize,
    layout: Option<ClapBusLayout>,
    layout_valid: bool,
    restart_pending: bool,
    latency: ClapLatencyMetadata,
    drain_ledger: ClapDrainLedger,
    next_sequence: u64,
    next_frame: u64,
}

impl ClapComponentSession {
    pub fn create(thread: ClapThreadRole) -> Result<Self, ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        Ok(Self {
            phase: ClapLifecyclePhase::Created,
            sample_rate: 0,
            max_block_frames: 0,
            layout: None,
            layout_valid: false,
            restart_pending: false,
            latency: ClapLatencyMetadata::default(),
            drain_ledger: ClapDrainLedger::new(0),
            next_sequence: 1,
            next_frame: 0,
        })
    }

    pub const fn phase(&self) -> ClapLifecyclePhase {
        self.phase
    }

    pub const fn latency(&self) -> ClapLatencyMetadata {
        self.latency
    }

    pub const fn remaining_tail_frames(&self) -> u32 {
        self.drain_ledger.remaining_tail_frames()
    }

    pub const fn next_frame(&self) -> u64 {
        self.next_frame
    }

    /// Negotiate bus layout, sample rate, max block size, and fixed latency/tail
    /// on the main thread while inactive.
    pub fn configure(
        &mut self,
        thread: ClapThreadRole,
        sample_rate: u32,
        max_block_frames: usize,
        layout: ClapBusLayout,
        latency: ClapLatencyMetadata,
    ) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if !matches!(
            self.phase,
            ClapLifecyclePhase::Created
                | ClapLifecyclePhase::Configured
                | ClapLifecyclePhase::Deactivated
        ) {
            return Err(ClapSessionError::WrongPhase {
                expected: "Created | Configured | Deactivated",
                actual: self.phase,
            });
        }
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(ClapSessionError::InvalidSampleRate);
        }
        if max_block_frames == 0 || max_block_frames > CLAP_MAX_BLOCK_FRAMES {
            return Err(ClapSessionError::InvalidBlockFrames);
        }
        layout.validate()?;
        let latency = latency.validate()?;
        self.sample_rate = sample_rate;
        self.max_block_frames = max_block_frames;
        self.layout = Some(layout);
        self.layout_valid = true;
        self.restart_pending = false;
        self.latency = latency;
        self.drain_ledger = ClapDrainLedger::new(latency.max_tail_frames);
        self.phase = ClapLifecyclePhase::Configured;
        Ok(())
    }

    /// Capability rescan or plugin restart request invalidates the admitted layout
    /// rather than silently hot-switching it.
    pub fn notify_capability_change(
        &mut self,
        thread: ClapThreadRole,
    ) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        self.layout_valid = false;
        self.restart_pending = true;
        Ok(())
    }

    /// Active latency changes are explicitly refused rather than mutating delay history in-place.
    pub fn notify_latency_changed(
        &mut self,
        thread: ClapThreadRole,
        new_plugin_samples: u32,
    ) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if matches!(
            self.phase,
            ClapLifecyclePhase::Activated | ClapLifecyclePhase::Processing
        ) {
            self.restart_pending = true;
            return Err(ClapSessionError::LatencyDriftWhileActive);
        }
        let mut next = self.latency;
        next.plugin_processing_samples = new_plugin_samples;
        self.latency = next.validate()?;
        Ok(())
    }

    pub fn activate(&mut self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if self.phase != ClapLifecyclePhase::Configured {
            return Err(ClapSessionError::WrongPhase {
                expected: "Configured",
                actual: self.phase,
            });
        }
        if !self.layout_valid || self.restart_pending {
            return Err(ClapSessionError::LayoutInvalidated);
        }
        self.phase = ClapLifecyclePhase::Activated;
        Ok(())
    }

    pub fn start_processing(&mut self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::AudioThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::AudioThread,
                actual: thread,
            });
        }
        if self.phase != ClapLifecyclePhase::Activated {
            return Err(ClapSessionError::WrongPhase {
                expected: "Activated",
                actual: self.phase,
            });
        }
        if self.restart_pending || !self.layout_valid {
            return Err(ClapSessionError::RestartRequired);
        }
        self.phase = ClapLifecyclePhase::Processing;
        Ok(())
    }

    /// Main-thread parameter flush is legal only while active and NOT processing.
    pub fn flush_parameters(&self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if self.phase == ClapLifecyclePhase::Processing {
            return Err(ClapSessionError::FlushOverlapsProcessing);
        }
        if self.phase != ClapLifecyclePhase::Activated {
            return Err(ClapSessionError::WrongPhase {
                expected: "Activated",
                actual: self.phase,
            });
        }
        Ok(())
    }

    /// Execute one bounded owned PCM/event block transaction. Any validation,
    /// clock/sequence fence, or processor error rolls back the entire transaction
    /// without advancing `next_sequence`, `next_frame`, or the drain ledger.
    pub fn process_block<F>(
        &mut self,
        thread: ClapThreadRole,
        sequence: u64,
        start_frame: u64,
        block: &ClapPcmBlock,
        processor: F,
    ) -> Result<ClapBlockOutput, ClapSessionError>
    where
        F: FnOnce(
            &ClapPcmBlock,
            &mut [f32],
            &mut [f32],
            &mut Vec<ClapOutputEvent>,
        ) -> Result<(), ClapSessionError>,
    {
        if thread != ClapThreadRole::AudioThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::AudioThread,
                actual: thread,
            });
        }
        if self.phase != ClapLifecyclePhase::Processing {
            return Err(ClapSessionError::WrongPhase {
                expected: "Processing",
                actual: self.phase,
            });
        }
        if self.restart_pending || !self.layout_valid {
            return Err(ClapSessionError::RestartRequired);
        }
        if sequence != self.next_sequence {
            return Err(ClapSessionError::SequenceReplay);
        }
        if start_frame != self.next_frame {
            return Err(ClapSessionError::ClockMismatch);
        }
        let note_input_ports = self.layout.as_ref().map_or(0, |l| l.note_inputs.len());
        let frames = block.validate(self.max_block_frames, note_input_ports)?;

        let mut speculative_ledger = self.drain_ledger;
        speculative_ledger.record_block(block.drain, frames as u32)?;

        let mut out_left = vec![0.0f32; frames];
        let mut out_right = vec![0.0f32; frames];
        let mut out_events = Vec::new();
        processor(block, &mut out_left, &mut out_right, &mut out_events)?;

        if out_left.iter().chain(&out_right).any(|s| !s.is_finite()) {
            return Err(ClapSessionError::NonFinitePcm);
        }
        if out_events.len() > CLAP_MAX_OUTPUT_EVENTS {
            return Err(ClapSessionError::CapacityExceeded);
        }
        let mut prior_out = None;
        for event in &out_events {
            let offset = match *event {
                ClapOutputEvent::ParamAck {
                    sample_offset,
                    value,
                    ..
                } => {
                    if !value.is_finite() {
                        return Err(ClapSessionError::InvalidEventValue);
                    }
                    sample_offset
                }
                ClapOutputEvent::NoteOut { sample_offset, .. } => sample_offset,
            };
            if (offset as usize) >= frames {
                return Err(ClapSessionError::EventOffsetOutOfBounds);
            }
            if prior_out.is_some_and(|prev| prev > offset) {
                return Err(ClapSessionError::NonMonotonicEventOffset);
            }
            prior_out = Some(offset);
        }

        // Whole-transaction commit only after every output check succeeds.
        self.drain_ledger = speculative_ledger;
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or(ClapSessionError::CapacityExceeded)?;
        self.next_frame = self
            .next_frame
            .checked_add(frames as u64)
            .ok_or(ClapSessionError::ClockMismatch)?;
        Ok(ClapBlockOutput {
            left: out_left,
            right: out_right,
            events: out_events,
        })
    }

    pub fn stop_processing(&mut self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::AudioThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::AudioThread,
                actual: thread,
            });
        }
        if self.phase != ClapLifecyclePhase::Processing {
            return Err(ClapSessionError::WrongPhase {
                expected: "Processing",
                actual: self.phase,
            });
        }
        self.phase = ClapLifecyclePhase::Activated;
        Ok(())
    }

    pub fn deactivate(&mut self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if self.phase != ClapLifecyclePhase::Activated {
            return Err(ClapSessionError::WrongPhase {
                expected: "Activated",
                actual: self.phase,
            });
        }
        self.drain_ledger.reset();
        self.phase = ClapLifecyclePhase::Deactivated;
        Ok(())
    }

    pub fn destroy(&mut self, thread: ClapThreadRole) -> Result<(), ClapSessionError> {
        if thread != ClapThreadRole::MainThread {
            return Err(ClapSessionError::WrongThread {
                expected: ClapThreadRole::MainThread,
                actual: thread,
            });
        }
        if matches!(
            self.phase,
            ClapLifecyclePhase::Activated | ClapLifecyclePhase::Processing
        ) {
            return Err(ClapSessionError::WrongPhase {
                expected: "Created | Configured | Deactivated",
                actual: self.phase,
            });
        }
        self.layout = None;
        self.layout_valid = false;
        self.phase = ClapLifecyclePhase::Destroyed;
        Ok(())
    }
}
