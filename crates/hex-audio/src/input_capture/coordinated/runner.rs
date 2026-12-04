//! Nonblocking control job handle and phased off-callback worker for
//! coordinating input capture writing with confirmed output timing.

use super::types::{CoordinatedFailure, CoordinatedOutcome, PrerollOrder, Timeouts};
use crate::input_capture::{
    InputCapture, InputEnd, InputPhase, InputStop, InputTake, InputTakeEnd, timeline_overlap,
    write_input_take,
};
use crate::sample_recording::{End, OutputClockIndex, Reader};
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

/// Control-side job handle. Stop and Drop only request asynchronous stop; they
/// never join a worker or wait for either native callback.
pub struct CoordinatedJob {
    input_stop: InputStop,
    result: Receiver<CoordinatedOutcome>,
    path: PathBuf,
    ready: Arc<AtomicU8>,
    start_permitted: Arc<AtomicBool>,
}

impl CoordinatedJob {
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// True once capture is active and the WAV header exists. On CoreAudio,
    /// preparation has also retained a packet covered by output history.
    pub fn input_capturing_on_control(&self) -> bool {
        self.ready.load(Acquire) & 1 != 0
    }
    /// Permit a gated job to start input after its monitor is acknowledged.
    /// A concurrent stop may still win; this never waits for either worker.
    pub fn permit_input_start_on_control(&self) {
        self.start_permitted.store(true, Release);
    }
    pub fn stop_on_control(&self) {
        self.ready.fetch_or(2, AcqRel);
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

/// Start one coordinator with an unstarted input and a newly reserved output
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
        write_input_take,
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
        write_input_take,
    )
}

pub(super) fn spawn_with_writer(
    input: InputCapture,
    output: Reader,
    path: PathBuf,
    prepare_timeout: Duration,
    stop_timeout: Duration,
    writer: impl FnOnce(InputCapture, &Path) -> io::Result<InputTake> + Send + 'static,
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
    writer: impl FnOnce(InputCapture, &Path) -> io::Result<InputTake> + Send + 'static,
    initially_permitted: bool,
) -> io::Result<CoordinatedJob> {
    if !matches!(
        InputCapture::phase(&input),
        InputPhase::Opening | InputPhase::Ready
    ) {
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
    let ready = Arc::new(AtomicU8::new(0));
    let worker_ready = Arc::clone(&ready);
    let start_permitted = Arc::new(AtomicBool::new(initially_permitted));
    let worker_permitted = Arc::clone(&start_permitted);
    let worker_path = path.clone();
    let (sender, result) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("hex-input-take-coordinator".into())
        .spawn(move || {
            let outcome = coordinate(
                input,
                output,
                worker_path,
                worker_ready,
                worker_permitted,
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
        ready,
        start_permitted,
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
    ready: &AtomicU8,
    start_permitted: &AtomicBool,
    prepare_start: Instant,
    prepare_timeout: Duration,
) -> Result<(), CoordinatedFailure> {
    let mut checked = 0;
    let mut timing_frames = 0_u64;
    let mut graph_latency = None;
    loop {
        if ready.load(Acquire) & 2 != 0 {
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
        if output_ready && start_permitted.load(Acquire) {
            return Ok(());
        }
        if prepare_start.elapsed() >= prepare_timeout {
            output.stop();
            return Err(if output_ready {
                CoordinatedFailure::MonitorPrepareTimeout
            } else {
                CoordinatedFailure::OutputPrepareTimeout
            });
        }
        thread::sleep(POLL);
    }
}

fn drain_same_clock_preroll(
    input: &mut InputCapture,
    output: &mut Reader,
    index: &mut OutputClockIndex,
    ready: &AtomicU8,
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
    let mut order = PrerollOrder::default();
    loop {
        if ready.load(Acquire) & 2 != 0 {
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
            Ok(Some(block)) => {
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
                if distance >= 0 {
                    input.prefetched = Some(block);
                    return Ok(());
                }
                let Some(total) = input.preroll_frames.checked_add(count as u64) else {
                    output.stop();
                    return Err(CoordinatedFailure::InvalidPreroll);
                };
                input.preroll_frames = total;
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
        if prepare_start.elapsed() >= prepare_timeout {
            output.stop();
            return Err(CoordinatedFailure::InputPrepareTimeout);
        }
        thread::sleep(POLL);
    }
}

fn wait_writer_exit(
    input_result: &Receiver<io::Result<InputTake>>,
    writer_handle: thread::JoinHandle<()>,
    stop_timeout: Duration,
    reason: CoordinatedFailure,
) -> CoordinatedFailure {
    let abort_start = Instant::now();
    loop {
        match input_result.try_recv() {
            Ok(_) | Err(TryRecvError::Disconnected) => {
                let _ = writer_handle.join();
                return reason;
            }
            Err(TryRecvError::Empty) => {}
        }
        if abort_start.elapsed() >= stop_timeout {
            return CoordinatedFailure::InputStopTimeout;
        }
        thread::sleep(POLL);
    }
}

struct InputWriterControl<'a> {
    path: &'a Path,
    ready: &'a Arc<AtomicU8>,
    stop: &'a InputStop,
    stop_timeout: Duration,
}

fn run_input_writer(
    mut input: InputCapture,
    output: &mut Reader,
    index: &mut OutputClockIndex,
    control: InputWriterControl<'_>,
    writer: impl FnOnce(InputCapture, &Path) -> io::Result<InputTake> + Send + 'static,
) -> Result<InputTake, CoordinatedFailure> {
    let InputWriterControl {
        path,
        ready,
        stop,
        stop_timeout,
    } = control;
    input.recording_ready = Some(Arc::clone(ready));
    let (send_input, input_result) = mpsc::sync_channel(1);
    let writer_path = path.to_path_buf();
    let writer_handle = match thread::Builder::new()
        .name("hex-input-take-writer".into())
        .spawn(move || {
            let result = writer(input, &writer_path);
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
        if ready.load(Acquire) & 2 != 0 {
            let at = stop_requested.get_or_insert_with(Instant::now);
            if at.elapsed() >= stop_timeout {
                output.stop();
                return Err(CoordinatedFailure::InputStopTimeout);
            }
        }
        thread::sleep(POLL);
    }
}

fn finish_output_stop(
    mut output: Reader,
    mut index: OutputClockIndex,
    path: PathBuf,
    take: InputTake,
    stop_timeout: Duration,
) -> CoordinatedOutcome {
    output.stop();
    let stop_start = Instant::now();
    loop {
        match index.poll(&mut output) {
            Err(error) => return failure(path, Some(take), CoordinatedFailure::OutputIndex(error)),
            Ok(Some(End::Stopped)) => {
                if matches!(take.end, InputTakeEnd::Stopped) {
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
        if stop_start.elapsed() >= stop_timeout {
            return failure(path, Some(take), CoordinatedFailure::OutputStopTimeout);
        }
        thread::sleep(POLL);
    }
}

fn coordinate(
    mut input: InputCapture,
    mut output: Reader,
    path: PathBuf,
    ready: Arc<AtomicU8>,
    start_permitted: Arc<AtomicBool>,
    timeouts: Timeouts,
    writer: impl FnOnce(InputCapture, &Path) -> io::Result<InputTake> + Send + 'static,
) -> CoordinatedOutcome {
    let stop = input.stop_handle_on_control();
    let mut index = OutputClockIndex::new(&output);
    if !output.ready() {
        return failure(path, None, CoordinatedFailure::OutputNotReady);
    }
    let prepare_start = Instant::now();
    if let Err(reason) = prepare_output_history(
        &mut input,
        &mut output,
        &mut index,
        &ready,
        &start_permitted,
        prepare_start,
        timeouts.prepare,
    ) {
        return failure(path, None, reason);
    }
    if ready.load(Acquire) & 2 != 0 {
        output.stop();
        return failure(path, None, CoordinatedFailure::CancelledBeforeInput);
    }
    // CoreAudio reports input capture behind its callback and output playback
    // ahead. Prepare and drain input until a complete packet starts within the
    // retained output history. These are pre-recording frames: the UI is not
    // told recording has begun until the WAV header is written below.
    #[cfg(target_os = "macos")]
    let same_clock = input.source().0.cpal_id().0 == cpal::HostId::CoreAudio
        && index.packet(0).is_some_and(|packet| {
            packet.clock.origin == crate::sample_recording::OutputClockOrigin::CoreAudioHostTime
        });
    #[cfg(not(target_os = "macos"))]
    let same_clock = false;
    if same_clock
        && let Err(reason) = drain_same_clock_preroll(
            &mut input,
            &mut output,
            &mut index,
            &ready,
            prepare_start,
            timeouts.prepare,
        )
    {
        return failure(path, None, reason);
    }
    if ready.load(Acquire) & 2 != 0 {
        output.stop();
        return failure(path, None, CoordinatedFailure::CancelledBeforeInput);
    }
    let take = match run_input_writer(
        input,
        &mut output,
        &mut index,
        InputWriterControl {
            path: &path,
            ready: &ready,
            stop: &stop,
            stop_timeout: timeouts.stop,
        },
        writer,
    ) {
        Ok(take) => take,
        Err(reason) => return failure(path, None, reason),
    };
    finish_output_stop(output, index, path, take, timeouts.stop)
}
