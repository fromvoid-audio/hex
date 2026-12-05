//! Bounded live physical-input monitor feed (`InputMonitor`, `InputMonitorEnd`)
//! and monitor-only control handle (`MonitorCapture`).
use super::*;

/// Separately bounded live PCM feed from an input capture. It contains at most
/// 32 packets of 256 frames. A full queue permanently latches an overrun;
/// the consumer must stop using this feed rather than play discontinuous PCM.
/// An empty queue means no packet is currently available. A requested stop or
/// input fault refuses further packets; a concurrent read may already be in flight.
///
/// The endpoint may be read from an output callback, but its owner must retain
/// and destroy it on control only after that callback has quiesced. In
/// particular, dropping this endpoint on an audio callback is forbidden.
pub struct InputMonitor {
    pub(super) input: Consumer<Block<cpal::StreamInstant>>,
    pub(super) overrun: Arc<AtomicBool>,
    pub(super) shared: Arc<Shared>,
    pub(super) id: InputDeviceId,
    pub(super) config: InputConfig,
    pub(super) stop_input_on_drop: bool,
}

/// A monitor feed cannot provide more continuous input. This is not evidence
/// that the native input callback has quiesced; only `InputPhase::Finished` is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputMonitorEnd {
    Overrun,
    StopRequested,
    InputFailure(InputEnd),
}
impl fmt::Display for InputMonitorEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Overrun => f.write_str("audio input monitor queue overran"),
            Self::StopRequested => f.write_str("audio input monitoring stop requested"),
            Self::InputFailure(reason) => {
                let detail = match reason {
                    InputEnd::Stopped => "stopped",
                    InputEnd::Backpressure => "recording queue full",
                    InputEnd::InvalidBuffer => "invalid input buffer",
                    InputEnd::ClockChanged => "input clock changed",
                    InputEnd::DeviceFailed => "input device failed",
                    InputEnd::OpenFailed => "input device could not open",
                    InputEnd::WorkerFailed => "input worker failed",
                };
                write!(f, "audio input monitoring failed · {detail}")
            }
        }
    }
}
impl std::error::Error for InputMonitorEnd {}

impl InputMonitor {
    pub(super) fn channel(
        id: InputDeviceId,
        config: InputConfig,
        shared: &Arc<Shared>,
        stop_input_on_drop: bool,
    ) -> (MonitorWriter<cpal::StreamInstant>, Self) {
        let (output, input) = RingBuffer::new(PACKETS);
        let overrun = Arc::new(AtomicBool::new(false));
        let writer = MonitorWriter {
            output,
            overrun: Arc::clone(&overrun),
        };
        let monitor = Self {
            input,
            overrun,
            shared: Arc::clone(shared),
            id,
            config,
            stop_input_on_drop,
        };
        (writer, monitor)
    }

    /// The requested input and configuration; opening may still fail on the worker.
    pub fn source(&self) -> (&InputDeviceId, InputConfig) {
        (&self.id, self.config)
    }

    pub(super) fn status(&self) -> Result<(), InputMonitorEnd> {
        if self.overrun.load(Acquire) {
            return Err(InputMonitorEnd::Overrun);
        }
        let fault = self.shared.fault.load(Acquire);
        if fault != NO_FAULT {
            return Err(InputMonitorEnd::InputFailure(end(fault.saturating_add(1))));
        }
        if self.shared.stop.load(Acquire) {
            return Err(InputMonitorEnd::StopRequested);
        }
        Ok(())
    }

    /// Read at most one fixed-size packet without allocation or waiting.
    /// Once an overrun is observed, later reads always refuse it. A read that
    /// races the overrun can complete at its final check before the overrun.
    pub fn try_read(&mut self) -> Result<Option<InputPacket>, InputMonitorEnd> {
        self.status()?;
        let next = self.input.pop().ok();
        self.status()?;
        Ok(next.map(packet))
    }
}

impl Drop for InputMonitor {
    fn drop(&mut self) {
        if self.stop_input_on_drop {
            // The input worker observes this even if the device supplies no
            // further callbacks. This feed is destroyed on control.
            self.shared.stop.store(true, Release);
            self.shared.notify_control();
        }
    }
}

/// The control-side owner of a physical input opened solely for monitoring.
/// Dropping it requests asynchronous shutdown. The same exclusive lease used
/// for takes stays with the worker until the native callbacks have returned.
pub struct MonitorCapture {
    pub(super) worker: CaptureWorker,
}
impl MonitorCapture {
    /// Open the exact input on the existing worker. The requested feed
    /// begins only after a start request. No take queue or file is created.
    /// Dropping either endpoint requests shutdown. Keep the control handle
    /// through `Finished` when handing the input lease to a recording take.
    pub fn open_on_control(
        id: InputDeviceId,
        config: InputConfig,
    ) -> Result<(Self, InputMonitor), InputCaptureError> {
        let lease = Lease::acquire(config)?;
        let shared = Shared::opening();
        let (writer, monitor) = InputMonitor::channel(id.clone(), config, &shared, true);
        let worker =
            CaptureWorker::spawn(id, config, lease, shared, WriterOutput::Monitoring(writer))?;
        Ok((Self { worker }, monitor))
    }

    /// `Finished` confirms the device lease has been released. Feed overrun
    /// is reported by the associated `InputMonitor`.
    pub fn phase(&self) -> InputPhase {
        match self.worker.shared.phase() {
            InputPhase::Finished(_) if !self.worker.handle.is_finished() => InputPhase::Stopping,
            phase => phase,
        }
    }

    /// Queue one start for a ready monitor. Poll the phase for device acceptance.
    pub fn start_on_control(&self) -> bool {
        self.worker.start()
    }

    pub fn stop_on_control(&self) {
        self.worker.stop();
    }

    /// One original open or start error from the input worker.
    pub fn take_open_error_on_control(&mut self) -> Option<String> {
        self.worker.error.try_recv().ok()
    }
}
