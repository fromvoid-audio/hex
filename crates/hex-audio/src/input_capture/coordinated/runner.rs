//! Nonblocking control job handle and phased off-callback worker for
//! coordinating input capture writing with confirmed output timing.

use super::console_clock;
use super::preview::Preview;
use super::types::{CoordinatedFailure, CoordinatedOutcome, PrerollOrder, Timeouts};
use crate::input_capture::{
    InputCapture, InputEnd, InputPhase, InputStop, InputTake, InputTakeEnd,
    take::{PreviewSender, write_input_take_with_preview},
    timeline_overlap,
};
use crate::sample_recording::{
    End, LiveWaveform, OutputClockIndex, OutputClockOrigin, Reader, TakeWaveform,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU8,
            Ordering::{AcqRel, Acquire, Release},
        },
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

pub(super) const POLL: Duration = Duration::from_millis(1);
const PREPARE_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct CoordinatorSignals {
    preview: LiveWaveform,
    ready: Arc<AtomicU8>,
    start_permitted: Arc<AtomicBool>,
    wake: Arc<crate::WakeSignal>,
}

/// Control-side job handle. Stop and Drop only request asynchronous stop; they
/// never join a worker or wait for either native callback.
pub struct CoordinatedJob {
    input_stop: InputStop,
    result: Receiver<CoordinatedOutcome>,
    path: PathBuf,
    signals: CoordinatorSignals,
}

impl CoordinatedJob {
    /// Console peaks follow the written take. Arrangement peaks follow
    /// confirmed, latency-aligned playback.
    pub fn waveform(&self) -> Option<Arc<TakeWaveform>> {
        self.signals.preview.snapshot()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    /// True once capture is active and the WAV header exists. On CoreAudio,
    /// preparation has also retained a packet covered by output history.
    pub fn input_capturing_on_control(&self) -> bool {
        self.signals.ready.load(Acquire) & 1 != 0
    }
    /// Permit a gated job to start input after its monitor is acknowledged.
    /// A concurrent stop may still win; this never waits for either worker.
    pub fn permit_input_start_on_control(&self) {
        self.signals.start_permitted.store(true, Release);
        self.signals.wake.notify();
    }
    pub fn stop_on_control(&self) {
        self.signals.ready.fetch_or(2, AcqRel);
        self.signals.wake.notify();
        self.input_stop.stop_on_control();
    }
    /// `Disconnected` means there is no unread result, either because the
    /// coordinator exited without one or because it was already received.
    pub fn try_result_on_control(&mut self) -> Result<Option<CoordinatedOutcome>, TryRecvError> {
        match self.result.try_recv() {
            Ok(result) => Ok(Some(result)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl Drop for CoordinatedJob {
    fn drop(&mut self) {
        self.stop_on_control();
    }
}

/// Start one coordinator with an unstarted or internally primed input and a bound output
/// reader bound to the exact applied output source. Output must actually deliver
/// enough timed history for the applied graph delay before input writing starts.
/// The requested file must not exist; no project or clock authority is inferred.
pub fn spawn_coordinated_take(
    input: InputCapture,
    output: Reader,
    path: PathBuf,
) -> io::Result<CoordinatedJob> {
    spawn_with_timeouts(input, output, path, PREPARE_TIMEOUT, STOP_TIMEOUT)
}

/// Spawn a job that drains and validates output timing but cannot start input
/// until the caller has installed and observed its monitor, then grants the
/// nonblocking permit. Stop and the normal preparation deadline remain active.
pub fn spawn_coordinated_take_gated(
    input: InputCapture,
    output: Reader,
    path: PathBuf,
) -> io::Result<CoordinatedJob> {
    spawn_with_writer_start(
        input,
        output,
        path,
        PREPARE_TIMEOUT,
        STOP_TIMEOUT,
        write_input_take_with_preview,
        false,
    )
}

pub(super) fn spawn_with_timeouts(
    input: InputCapture,
    output: Reader,
    path: PathBuf,
    prepare_timeout: Duration,
    stop_timeout: Duration,
) -> io::Result<CoordinatedJob> {
    spawn_with_writer(
        input,
        output,
        path,
        prepare_timeout,
        stop_timeout,
        write_input_take_with_preview,
    )
}

pub(super) fn spawn_with_writer(
    input: InputCapture,
    output: Reader,
    path: PathBuf,
    prepare_timeout: Duration,
    stop_timeout: Duration,
    writer: impl FnOnce(InputCapture, &Path, Option<PreviewSender>) -> io::Result<InputTake>
    + Send
    + 'static,
) -> io::Result<CoordinatedJob> {
    spawn_with_writer_start(
        input,
        output,
        path,
        prepare_timeout,
        stop_timeout,
        writer,
        true,
    )
}

pub(super) fn spawn_with_writer_start(
    input: InputCapture,
    output: Reader,
    path: PathBuf,
    prepare_timeout: Duration,
    stop_timeout: Duration,
    writer: impl FnOnce(InputCapture, &Path, Option<PreviewSender>) -> io::Result<InputTake>
    + Send
    + 'static,
    initially_permitted: bool,
) -> io::Result<CoordinatedJob> {
    let phase = input.phase();
    let primed = phase == InputPhase::Capturing && input.prefetched.is_some();
    if !primed && !matches!(phase, InputPhase::Opening | InputPhase::Ready) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "input capture has already started or stopped",
        ));
    }
    if input.source().1.sample_rate != output.sample_rate() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "input and output sample rates differ",
        ));
    }
    if output.source_binding().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "output recording must be bound to an applied audio source",
        ));
    }
    let input_stop = input.stop_handle_on_control();
    let signals = CoordinatorSignals {
        preview: LiveWaveform::default(),
        ready: Arc::new(AtomicU8::new(0)),
        start_permitted: Arc::new(AtomicBool::new(initially_permitted)),
        wake: Arc::new(crate::WakeSignal::new()),
    };
    let worker_signals = signals.clone();
    let worker_path = path.clone();
    let (sender, result) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("hex-input-take-coordinator".into())
        .spawn(move || {
            let outcome = coordinate(
                input,
                output,
                worker_path,
                worker_signals,
                Timeouts {
                    prepare: prepare_timeout,
                    stop: stop_timeout,
                },
                writer,
            );
            let _ = sender.try_send(outcome);
        })?;
    Ok(CoordinatedJob {
        input_stop,
        result,
        path,
        signals,
    })
}

fn failure(
    path: PathBuf,
    input: Option<InputTake>,
    reason: CoordinatedFailure,
) -> CoordinatedOutcome {
    CoordinatedOutcome::Failed {
        path,
        input,
        reason,
    }
}

fn prepare_output_history(
    input: &mut InputCapture,
    output: &mut Reader,
    index: &mut OutputClockIndex,
    signals: &CoordinatorSignals,
    prepare_start: Instant,
    prepare_timeout: Duration,
) -> Result<(), CoordinatedFailure> {
    let mut checked = 0;
    let mut timing_frames = 0_u64;
    let mut graph_latency = None;
    loop {
        let seen = signals.wake.snapshot();
        if signals.ready.load(Acquire) & 2 != 0 {
            output.stop();
            return Err(CoordinatedFailure::CancelledBeforeInput);
        }
        if let InputPhase::Finished(reason) = input.phase() {
            output.stop();
            return Err(CoordinatedFailure::InputBeforeStart {
                reason,
                detail: input.take_open_error_on_control(),
            });
        }
        if input.failure() == Some(InputEnd::WorkerFailed) {
            output.stop();
            return Err(CoordinatedFailure::InputBeforeStart {
                reason: InputEnd::WorkerFailed,
                detail: input.take_open_error_on_control(),
            });
        }
        match index.poll(output) {
            Err(error) => return Err(CoordinatedFailure::OutputIndex(error)),
            Ok(Some(end)) => return Err(CoordinatedFailure::OutputStopped(end)),
            Ok(None) => {}
        }
        if index.is_empty() && output.interface_count.is_some() {
            input.keep_count_in_history();
        }
        while checked < index.len() {
            let Some(packet) = index.packet(checked) else {
                output.stop();
                return Err(CoordinatedFailure::OutputNotReady);
            };
            let Some(latency) = packet.clock.graph_latency_frames else {
                output.stop();
                return Err(CoordinatedFailure::OutputLatencyUnavailable);
            };
            if graph_latency.is_some_and(|previous| previous != latency) {
                output.stop();
                return Err(CoordinatedFailure::OutputLatencyChanged);
            }
            graph_latency = Some(latency);
            if packet
                .timing
                .first()
                .is_some_and(|span| span.take_start == 0)
                && packet
                    .timing
                    .last()
                    .is_some_and(|span| span.take_end == u64::from(packet.frames))
            {
                timing_frames = timing_frames.saturating_add(u64::from(packet.frames));
            } else {
                timing_frames = 0;
            }
            checked += 1;
        }
        let output_ready = graph_latency.is_some_and(|latency| timing_frames > u64::from(latency));
        if output_ready && signals.start_permitted.load(Acquire) {
            return Ok(());
        }
        let Some(remaining) = prepare_timeout.checked_sub(prepare_start.elapsed()) else {
            output.stop();
            return Err(if output_ready {
                CoordinatedFailure::MonitorPrepareTimeout
            } else {
                CoordinatedFailure::OutputPrepareTimeout
            });
        };
        if remaining.is_zero() {
            output.stop();
            return Err(if output_ready {
                CoordinatedFailure::MonitorPrepareTimeout
            } else {
                CoordinatedFailure::OutputPrepareTimeout
            });
        }
        signals.wake.wait_since(seen, remaining.min(POLL));
    }
}

fn drain_same_clock_preroll(
    input: &mut InputCapture,
    output: &mut Reader,
    index: &mut OutputClockIndex,
    signals: &CoordinatorSignals,
    prepare_start: Instant,
    prepare_timeout: Duration,
) -> Result<(), CoordinatedFailure> {
    let Some((clock, output_start)) = (0..index.len()).find_map(|i| {
        let packet = index.packet(i)?;
        let span = packet.timing.first()?;
        Some((packet.clock, span.take_start))
    }) else {
        output.stop();
        return Err(CoordinatedFailure::OutputNotReady);
    };
    let Some(output_offset) = u64::from(clock.offset_frames)
        .checked_add(output_start)
        .and_then(|offset| offset.checked_add(u64::from(clock.graph_latency_frames?)))
    else {
        output.stop();
        return Err(CoordinatedFailure::OutputLatencyUnavailable);
    };
    let mut order = PrerollOrder::starting_at(input.prefetched.as_ref().map_or(0, |p| p.sequence));
    loop {
        let seen = signals.wake.snapshot();
        if signals.ready.load(Acquire) & 2 != 0 {
            output.stop();
            return Err(CoordinatedFailure::CancelledBeforeInput);
        }
        match index.poll(output) {
            Err(error) => return Err(CoordinatedFailure::OutputIndex(error)),
            Ok(Some(end)) => return Err(CoordinatedFailure::OutputStopped(end)),
            Ok(None) => {}
        }
        match input.phase() {
            InputPhase::Ready => {
                input.start_on_control();
            }
            InputPhase::Finished(reason) => {
                output.stop();
                return Err(CoordinatedFailure::InputBeforeStart {
                    reason,
                    detail: input.take_open_error_on_control(),
                });
            }
            _ => {}
        }
        match input.read_block() {
            Ok(Some(mut block)) => {
                let count = block.frames;
                if !order.accept(&block) {
                    output.stop();
                    return Err(CoordinatedFailure::InvalidPreroll);
                }
                let distance = match timeline_overlap::frame_offset(
                    input.source().1.sample_rate,
                    block.stamp,
                    u64::from(block.offset_frames),
                    clock.playback,
                    output_offset,
                ) {
                    Ok(distance) => distance,
                    Err(error) => {
                        output.stop();
                        return Err(CoordinatedFailure::PrerollClock(error));
                    }
                };
                // An input callback can straddle the first audible output
                // frame. Keep its suffix with the original clock and sequence.
                let skip = distance.saturating_neg().clamp(0, count as i128) as usize;
                let Some(total) = input.preroll_frames.checked_add(skip as u64) else {
                    output.stop();
                    return Err(CoordinatedFailure::InvalidPreroll);
                };
                input.preroll_frames = total;
                if skip < count {
                    block.pcm.copy_within(skip..count, 0);
                    block.offset_frames += skip as u32;
                    block.frames -= skip;
                    input.prefetched = Some(block);
                    return Ok(());
                }
            }
            Ok(None) => {}
            Err(reason) => {
                output.stop();
                return Err(CoordinatedFailure::InputBeforeStart {
                    reason,
                    detail: input.take_open_error_on_control(),
                });
            }
        }
        let Some(remaining) = prepare_timeout.checked_sub(prepare_start.elapsed()) else {
            output.stop();
            return Err(CoordinatedFailure::InputPrepareTimeout);
        };
        if remaining.is_zero() {
            output.stop();
            return Err(CoordinatedFailure::InputPrepareTimeout);
        }
        signals.wake.wait_since(seen, remaining.min(POLL));
    }
}

fn wait_writer_exit(
    input_result: &Receiver<io::Result<InputTake>>,
    writer_handle: thread::JoinHandle<()>,
    stop_timeout: Duration,
    reason: CoordinatedFailure,
) -> CoordinatedFailure {
    match input_result.recv_timeout(stop_timeout) {
        Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => {
            let _ = writer_handle.join();
            reason
        }
        Err(mpsc::RecvTimeoutError::Timeout) => CoordinatedFailure::InputStopTimeout,
    }
}

struct InputWriterControl<'a> {
    preview: &'a LiveWaveform,
    origin: Option<OutputClockOrigin>,
    path: &'a Path,
    ready: &'a Arc<AtomicU8>,
    stop: &'a InputStop,
    wake: &'a Arc<crate::WakeSignal>,
    stop_timeout: Duration,
}

// Find the exact timeline position of the first retained input sample.
// Never extrapolate across an unobserved callback or a transport loop.
fn interface_anchor(input: &InputCapture, index: &OutputClockIndex) -> Option<u64> {
    let block = input.prefetched.as_ref()?;
    (0..index.len()).find_map(|i| {
        let packet = index.packet(i)?;
        let clock = packet.clock;
        let output = u64::from(clock.offset_frames) + u64::from(clock.graph_latency_frames?);
        let at = u64::try_from(
            timeline_overlap::frame_offset(
                input.source().1.sample_rate,
                block.stamp,
                u64::from(block.offset_frames),
                clock.playback,
                output,
            )
            .ok()?,
        )
        .ok()?;
        packet.timing.iter().find_map(|span| {
            let relative = at.checked_sub(span.take_start)?;
            (at < span.take_end).then(|| span.timeline_start.checked_add(relative))?
        })
    })
}

fn run_input_writer(
    mut input: InputCapture,
    output: &mut Reader,
    index: &mut OutputClockIndex,
    control: InputWriterControl<'_>,
    writer: impl FnOnce(InputCapture, &Path, Option<PreviewSender>) -> io::Result<InputTake>
    + Send
    + 'static,
) -> Result<InputTake, CoordinatedFailure> {
    struct NotifyOnDrop(Arc<crate::WakeSignal>);
    impl Drop for NotifyOnDrop {
        fn drop(&mut self) {
            self.0.notify();
        }
    }
    let InputWriterControl {
        preview,
        origin,
        path,
        ready,
        stop,
        wake,
        stop_timeout,
    } = control;
    input.recording_ready = Some(Arc::clone(ready));
    // Relate the first retained input to the original output packet.
    // The device callback chooses the actual punch only after the writer
    // has opened and can consume this input.
    let (sender, mut display) = if let Some(take) = &output.console {
        let first_performance = if take.input_on_grid() {
            let Some(((packet, block), first)) = index
                .packet(0)
                .zip(input.prefetched.as_ref())
                .zip(take.input_origin())
                .filter(|_| origin.is_some())
            else {
                output.stop();
                stop.stop_on_control();
                return Err(CoordinatedFailure::ConsoleClockUnavailable);
            };
            Some(console_clock::first_performance(
                input.source().1.sample_rate,
                block.stamp,
                block.offset_frames,
                packet.clock,
                first,
            )?)
        } else {
            None
        };
        (
            Some(PreviewSender::Console {
                first_performance,
                take: Arc::clone(take),
                wave: preview.clone(),
            }),
            None,
        )
    } else {
        let (tx, display) = origin.map(Preview::channel).unzip();
        let destination = output
            .interface_destination
            .map(|id| (id, interface_anchor(&input, index)));
        (
            tx.map(|queue| PreviewSender::Arrangement(queue, destination)),
            display,
        )
    };
    let (send_input, input_result) = mpsc::sync_channel(1);
    let writer_path = path.to_path_buf();
    let writer_wake = Arc::clone(wake);
    let writer_handle = match thread::Builder::new()
        .name("hex-input-take-writer".into())
        .spawn(move || {
            let _notify = NotifyOnDrop(writer_wake);
            let result = writer(input, &writer_path, sender);
            let _ = send_input.try_send(result);
        }) {
        Ok(handle) => handle,
        Err(error) => {
            output.stop();
            return Err(CoordinatedFailure::InputWorkerStart(error));
        }
    };
    let mut stop_requested = None;
    loop {
        let seen = wake.snapshot();
        if ready.load(Acquire) & 2 != 0 && ready.load(Acquire) & 1 == 0 {
            stop.stop_on_control();
            output.stop();
            return Err(wait_writer_exit(
                &input_result,
                writer_handle,
                stop_timeout,
                CoordinatedFailure::CancelledBeforeInput,
            ));
        }
        match index.poll(output) {
            Err(error) => {
                stop.stop_on_control();
                output.stop();
                return Err(wait_writer_exit(
                    &input_result,
                    writer_handle,
                    stop_timeout,
                    CoordinatedFailure::OutputIndex(error),
                ));
            }
            Ok(Some(end)) => {
                stop.stop_on_control();
                return Err(wait_writer_exit(
                    &input_result,
                    writer_handle,
                    stop_timeout,
                    CoordinatedFailure::OutputStopped(end),
                ));
            }
            Ok(None) => {}
        }
        if let Some(display) = &mut display {
            display.drain(index, preview);
        }
        match input_result.try_recv() {
            Ok(Ok(take)) => {
                let _ = writer_handle.join();
                return Ok(take);
            }
            Ok(Err(error)) => {
                let _ = writer_handle.join();
                output.stop();
                return Err(CoordinatedFailure::InputWrite(error));
            }
            Err(TryRecvError::Disconnected) => {
                let _ = writer_handle.join();
                output.stop();
                return Err(CoordinatedFailure::InputWorkerExited);
            }
            Err(TryRecvError::Empty) => {}
        }
        let wait = if ready.load(Acquire) & 2 != 0 {
            let at = stop_requested.get_or_insert_with(Instant::now);
            let Some(remaining) = stop_timeout.checked_sub(at.elapsed()) else {
                output.stop();
                return Err(CoordinatedFailure::InputStopTimeout);
            };
            if remaining.is_zero() {
                output.stop();
                return Err(CoordinatedFailure::InputStopTimeout);
            }
            remaining.min(POLL)
        } else {
            POLL
        };
        wake.wait_since(seen, wait);
    }
}

pub(super) fn finish_output_stop(
    origin: OutputClockOrigin,
    mut output: Reader,
    mut index: OutputClockIndex,
    path: PathBuf,
    take: InputTake,
    stop_timeout: Duration,
) -> CoordinatedOutcome {
    output.stop();
    let stop_start = Instant::now();
    loop {
        let seen = output.wake_generation();
        match index.poll(&mut output) {
            Err(error) => return failure(path, Some(take), CoordinatedFailure::OutputIndex(error)),
            Ok(Some(End::Stopped)) => {
                if matches!(take.end, InputTakeEnd::Stopped) {
                    if let Some(recording) = output.console.as_ref().filter(|t| t.input_on_grid())
                        && let Err(reason) = console_clock::verify(origin, recording, &take, &index)
                    {
                        return failure(path, Some(take), reason);
                    }
                    if (output.interface_destination.is_some() || output.console.is_some())
                        && let Err(error) = crate::sample_recording::recovery::clear(&path)
                    {
                        return failure(path, Some(take), CoordinatedFailure::InputWrite(error));
                    }
                    return CoordinatedOutcome::Completed {
                        path,
                        input: take,
                        output: index,
                    };
                }
                return failure(path, Some(take), CoordinatedFailure::InputInterrupted);
            }
            Ok(Some(end)) => {
                return failure(path, Some(take), CoordinatedFailure::OutputStopped(end));
            }
            Ok(None) => {}
        }
        let Some(remaining) = stop_timeout.checked_sub(stop_start.elapsed()) else {
            return failure(path, Some(take), CoordinatedFailure::OutputStopTimeout);
        };
        if remaining.is_zero() {
            return failure(path, Some(take), CoordinatedFailure::OutputStopTimeout);
        }
        output.wait_for_activity(seen, remaining.min(POLL));
    }
}

fn coordinate(
    mut input: InputCapture,
    mut output: Reader,
    path: PathBuf,
    signals: CoordinatorSignals,
    timeouts: Timeouts,
    writer: impl FnOnce(InputCapture, &Path, Option<PreviewSender>) -> io::Result<InputTake>
    + Send
    + 'static,
) -> CoordinatedOutcome {
    let stop = input.stop_handle_on_control();
    let mut index = OutputClockIndex::new(&output);
    let primed = input.prefetched.is_some() && output.clock_admitted();
    if !primed && !output.ready() {
        return failure(path, None, CoordinatedFailure::OutputNotReady);
    }
    let prepare_start = Instant::now();
    let prepare_timeout = timeouts.prepare.saturating_add(Duration::from_secs_f64(
        output.interface_count.unwrap_or(0) as f64 / f64::from(output.sample_rate()),
    ));
    if let Err(reason) = prepare_output_history(
        &mut input,
        &mut output,
        &mut index,
        &signals,
        prepare_start,
        prepare_timeout,
    ) {
        return failure(path, None, reason);
    }
    if signals.ready.load(Acquire) & 2 != 0 {
        output.stop();
        return failure(path, None, CoordinatedFailure::CancelledBeforeInput);
    }
    // Capture can precede playback by both device latencies. Drain only
    // comparable clocks until the retained output history covers the input.
    let origin = OutputClockOrigin::for_backend(input.source().0.cpal_id().host().name());
    let same_clock = index
        .packet(0)
        .is_some_and(|packet| origin.shares_clock(packet.clock.origin));
    if same_clock
        && let Err(reason) = drain_same_clock_preroll(
            &mut input,
            &mut output,
            &mut index,
            &signals,
            prepare_start,
            prepare_timeout,
        )
    {
        return failure(path, None, reason);
    }
    if signals.ready.load(Acquire) & 2 != 0 {
        output.stop();
        return failure(path, None, CoordinatedFailure::CancelledBeforeInput);
    }
    let take = match run_input_writer(
        input,
        &mut output,
        &mut index,
        InputWriterControl {
            preview: &signals.preview,
            origin: same_clock.then_some(origin),
            path: &path,
            ready: &signals.ready,
            stop: &stop,
            wake: &signals.wake,
            stop_timeout: timeouts.stop,
        },
        writer,
    ) {
        Ok(take) => take,
        Err(reason) => return failure(path, None, reason),
    };
    finish_output_stop(origin, output, index, path, take, timeouts.stop)
}
