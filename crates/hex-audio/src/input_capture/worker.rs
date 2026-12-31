//! Control-side capture handle (`InputCapture`, `InputStop`), dedicated CPAL
//! input worker thread, and callback-owner custody teardown.
use super::*;

/// A control/worker-side handle, never an audio-callback owner. The queue is
/// finite; consumers must drain promptly. Dropping it requests asynchronous
/// stop and abandons unread packets. The input lease remains held until
/// callback quiescence; an uncertain native owner stays quarantined.
pub struct InputCapture {
    pub(super) worker: CaptureWorker,
    pub(super) id: InputDeviceId,
    pub(super) config: InputConfig,
    pub(super) input: Consumer<Block<cpal::StreamInstant>>,
    pub(super) prefetched: Option<Block<cpal::StreamInstant>>,
    pub(super) preroll_frames: u64,
    // Bit 0 means ready, bit 1 means stopped. One atomic orders stop against
    // the writer's ready transition, so a cancelled preparation cannot start.
    pub(super) recording_ready: Option<Arc<AtomicU8>>,
}

pub(super) struct CaptureWorker {
    pub(super) shared: Arc<Shared>,
    pub(super) handle: JoinHandle<()>,
    pub(super) error: Receiver<String>,
}

/// A control-side stop request for one capture. It remains bound to that
/// capture after the reader moves to a writer worker or the capture finishes.
/// Dropping a clone does not stop recording. Never call it from an audio callback.
#[derive(Clone)]
pub struct InputStop {
    pub(super) shared: Arc<Shared>,
    pub(super) worker: thread::Thread,
}
impl InputStop {
    /// Request asynchronous shutdown independently of packet queue capacity.
    pub fn stop_on_control(&self) {
        request_stop(&self.shared, &self.worker);
    }
}

pub(super) fn request_stop(shared: &Shared, worker: &thread::Thread) {
    shared.stop.store(true, Release);
    shared.notify_control();
    worker.unpark();
}

impl InputCapture {
    /// Begin opening the exact selected source on its dedicated worker.
    /// No PCM is admitted before a start request. CPAL backends can differ
    /// in whether a newly constructed stream starts automatically.
    pub fn open_on_control(
        id: InputDeviceId,
        config: InputConfig,
    ) -> Result<Self, InputCaptureError> {
        let lease = Lease::acquire(config)?;
        Self::open_recording(id, config, lease, Shared::opening(), None)
    }

    /// Open one capture with an independent optional monitor feed. The feed
    /// starts with capture, never consumes take packets, and does not open a
    /// second input stream or alter the writer's stop/backpressure behavior.
    pub fn open_with_monitor_on_control(
        id: InputDeviceId,
        config: InputConfig,
    ) -> Result<(Self, InputMonitor), InputCaptureError> {
        let lease = Lease::acquire(config)?;
        let shared = Shared::opening();
        let (writer, monitor) = InputMonitor::channel(id.clone(), config, &shared, false);
        let capture = Self::open_recording(id, config, lease, shared, Some(writer))?;
        Ok((capture, monitor))
    }

    fn open_recording(
        id: InputDeviceId,
        config: InputConfig,
        lease: Lease,
        shared: Arc<Shared>,
        monitor: Option<MonitorWriter<cpal::StreamInstant>>,
    ) -> Result<Self, InputCaptureError> {
        let (output, input) = recording_queue(config.sample_rate);
        let worker = CaptureWorker::spawn(
            id.clone(),
            config,
            lease,
            shared,
            WriterOutput::Recording { output, monitor },
        )?;
        Ok(Self {
            worker,
            id,
            config,
            input,
            prefetched: None,
            preroll_frames: 0,
            recording_ready: None,
        })
    }

    /// The exact selected source and requested stream configuration.
    /// The worker may still reject it while opening.
    pub fn source(&self) -> (&InputDeviceId, InputConfig) {
        (&self.id, self.config)
    }

    pub fn phase(&self) -> InputPhase {
        match capture_phase(&self.input, &self.worker.shared) {
            InputPhase::Finished(_) if self.prefetched.is_some() => InputPhase::Stopping,
            phase => phase,
        }
    }

    /// Queue a start for a prepared stream. `Capturing` confirms that CPAL
    /// accepted it; a concurrent Stop may cancel an admitted start.
    pub fn start_on_control(&self) -> bool {
        self.worker.start()
    }

    pub fn stop_on_control(&self) {
        self.worker.stop();
    }

    /// Retain an independent stop request before moving this reader to a
    /// writer. Creating or dropping the handle does not start or stop capture.
    pub fn stop_handle_on_control(&self) -> InputStop {
        InputStop {
            shared: Arc::clone(&self.worker.shared),
            worker: self.worker.handle.thread().clone(),
        }
    }

    /// A reported failure while teardown may still be in progress. Only
    /// `Finished` or a read terminal proves callback quiescence.
    pub fn failure(&self) -> Option<InputEnd> {
        self.worker.failure()
    }

    /// One original open error, if the asynchronous open failed.
    pub fn take_open_error_on_control(&mut self) -> Option<String> {
        self.worker.error.try_recv().ok()
    }

    /// Return an accepted packet before reporting the terminal. None means
    /// no packet is ready yet; the producer may still be active.
    pub fn try_read_on_control(&mut self) -> Result<Option<InputPacket>, InputEnd> {
        self.read_block().map(|block| block.map(packet))
    }
    pub(super) fn read_block(&mut self) -> Result<Option<Block<cpal::StreamInstant>>, InputEnd> {
        if let Some(block) = self.prefetched.take() {
            return Ok(Some(block));
        }
        read(&mut self.input, &self.worker.shared)
    }
}

impl CaptureWorker {
    pub(super) fn spawn(
        id: InputDeviceId,
        config: InputConfig,
        lease: Lease,
        shared: Arc<Shared>,
        output: WriterOutput<cpal::StreamInstant>,
    ) -> Result<Self, InputCaptureError> {
        let (error_sender, error) = mpsc::sync_channel(1);
        let worker_state = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("hex-audio-input".into())
            .spawn(move || {
                let lease = lease;
                let mut custody = Custody::default();
                let result = catch_unwind(AssertUnwindSafe(|| {
                    run_worker(&mut custody, &worker_state, id, config, output)
                }));
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(reason)) => {
                        worker_state.fail(OPEN_FAILED);
                        worker_state.notify_control();
                        let _ = error_sender.try_send(reason);
                    }
                    Err(_) => {
                        let _keep_lease = lease;
                        worker_state.fail(WORKER_FAILED);
                        worker_state.phase.store(STOPPING, Release);
                        worker_state.notify_control();
                        // Uncertain native ownership stays on this worker.
                        loop {
                            thread::park();
                        }
                    }
                }
                finish_worker(custody, Some(lease), &worker_state);
            })
            .map_err(InputCaptureError::Spawn)?;
        Ok(Self {
            shared,
            handle,
            error,
        })
    }

    pub(super) fn start(&self) -> bool {
        if self.shared.stop.load(Acquire) {
            return false;
        }
        let accepted = self
            .shared
            .phase
            .compare_exchange(READY, STARTING, AcqRel, Acquire)
            .is_ok();
        if accepted {
            self.shared.notify_control();
            self.handle.thread().unpark();
        }
        accepted && !self.shared.stop.load(Acquire)
    }

    pub(super) fn stop(&self) {
        request_stop(&self.shared, self.handle.thread());
    }

    pub(super) fn failure(&self) -> Option<InputEnd> {
        let fault = self.shared.fault.load(Acquire);
        (fault != NO_FAULT).then(|| end(fault.saturating_add(1)))
    }
}
impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) fn capture_phase<T>(input: &Consumer<Block<T>>, shared: &Shared) -> InputPhase {
    match shared.phase() {
        InputPhase::Finished(_) if !input.is_empty() => InputPhase::Stopping,
        phase => phase,
    }
}

pub(super) fn read<T>(
    input: &mut Consumer<Block<T>>,
    shared: &Shared,
) -> Result<Option<Block<T>>, InputEnd> {
    if let Ok(block) = input.pop() {
        return Ok(Some(block));
    }
    let terminal = shared.terminal.load(Acquire);
    if terminal == 0 {
        return Ok(None);
    }
    if let Ok(block) = input.pop() {
        return Ok(Some(block));
    }
    Err(end(terminal))
}

#[derive(Default)]
pub(super) struct Custody {
    pub(super) stream: Option<cpal::Stream>,
    pub(super) data: Option<crate::native_callback_owner::Terminal<Writer<cpal::StreamInstant>>>,
    pub(super) errors: Option<crate::native_callback_owner::Terminal<Arc<Shared>>>,
}
impl Custody {
    pub(super) fn ready(&mut self) -> bool {
        self.data.as_mut().is_none_or(|terminal| terminal.ready())
            && self.errors.as_mut().is_none_or(|terminal| terminal.ready())
    }
}

pub(super) fn finish_worker(mut custody: Custody, lease: Option<Lease>, shared: &Shared) {
    shared.phase.store(STOPPING, Release);
    shared.notify_control();
    // A blocking or panicking native destructor is contained on this worker.
    // An uncertain owner is retained with the lease held.
    if catch_unwind(AssertUnwindSafe(|| drop(custody.stream.take()))).is_err() {
        let _keep_lease = lease;
        shared.fail(WORKER_FAILED);
        shared.notify_control();
        loop {
            thread::park();
        }
    }
    while !custody.ready() {
        thread::park_timeout(Duration::from_millis(5));
    }
    drop(custody);
    // All native stream and callback ownership is now quiescent. Release the
    // global input lease BEFORE publishing terminal/FINISHED so any caller
    // observing Finished or Err(InputEnd) can immediately reopen capture.
    drop(lease);
    let fault = shared.fault.load(Acquire);
    shared.terminal.store(fault.saturating_add(1), Release);
    shared.phase.store(FINISHED, Release);
    shared.notify_control();
}

fn run_worker(
    custody: &mut Custody,
    shared: &Arc<Shared>,
    id: InputDeviceId,
    config: InputConfig,
    output: WriterOutput<cpal::StreamInstant>,
) -> Result<(), String> {
    let host = crate::native_hosts::selected(id.cpal_id().host())
        .ok_or("audio input belongs to an unavailable host")?;
    let mut selected = None;
    let devices = host
        .devices()
        .map_err(|error| format!("audio input enumeration failed: {error}"))?;
    for (index, device) in devices.enumerate() {
        if index == MAX_DEVICES {
            return Err("audio input device limit exceeded".into());
        }
        let current = device
            .id()
            .map_err(|error| format!("audio input identity failed: {error}"))?;
        if &current == id.cpal_id() {
            if selected.is_some() {
                return Err("audio input identity is ambiguous".into());
            }
            selected = Some(device);
        }
    }
    let device = selected.ok_or("selected audio input is no longer available")?;
    let configs = device
        .supported_input_configs()
        .map_err(|error| format!("audio input formats failed: {error}"))?;
    let mut formats = Vec::new();
    for (index, range) in configs.filter(|range| range.channels() <= 2).enumerate() {
        if index == 128 {
            return Err("audio input format limit exceeded".into());
        }
        if range.channels() == config.channels
            && (range.min_sample_rate()..=range.max_sample_rate()).contains(&config.sample_rate)
        {
            formats.push(range.sample_format());
        }
    }
    let format = crate::input_devices::CAPTURE_FORMATS
        .into_iter()
        .find(|format| formats.contains(format))
        .ok_or("selected audio input does not support this format")?;
    if shared.stop.load(Acquire) {
        return Ok(());
    }
    let writer = Writer {
        output,
        shared: Arc::clone(shared),
        channels: usize::from(config.channels),
        sequence: 0,
        previous: None,
    };
    let (mut data, terminal) = crate::native_callback_owner::reserve(writer);
    let (errors, error_terminal) = crate::native_callback_owner::reserve(Arc::clone(shared));
    custody.data = Some(terminal);
    custody.errors = Some(error_terminal);
    let stream_config = cpal::StreamConfig {
        channels: config.channels,
        sample_rate: config.sample_rate,
        buffer_size: cpal::BufferSize::Default,
    };
    // Select the native sample type once, before entering the callback.
    macro_rules! open {
        ($sample:ty) => {
            device.build_input_stream(
                stream_config,
                move |samples: &[$sample], info: &cpal::InputCallbackInfo| {
                    if let Some(writer) = data.owner_mut() {
                        writer.submit(samples, info.timestamp().capture);
                    }
                },
                move |error: cpal::Error| {
                    if error.kind() == cpal::ErrorKind::Xrun {
                        return;
                    }
                    if let Some(state) = errors.owner_ref() {
                        state.fail(DEVICE_FAILED);
                    }
                },
                None,
            )
        };
    }
    let stream = match format {
        cpal::SampleFormat::F32 => open!(f32),
        cpal::SampleFormat::I32 => open!(i32),
        cpal::SampleFormat::I24 => open!(cpal::I24),
        cpal::SampleFormat::I16 => open!(i16),
        _ => return Err("unsupported audio input format".into()),
    }
    .map_err(|error| format!("audio input open failed: {error}"))?;
    custody.stream = Some(stream);
    if shared.stop.load(Acquire) {
        return Ok(());
    }
    shared.phase.store(READY, Release);
    shared.notify_control();
    while !shared.stop.load(Acquire) {
        if shared.phase.load(Acquire) == STARTING {
            let stream = custody
                .stream
                .as_ref()
                .ok_or("audio input stream is unavailable")?;
            stream
                .play()
                .map_err(|error| format!("audio input start failed: {error}"))?;
            if !shared.stop.load(Acquire) {
                shared.phase.store(CAPTURING, Release);
                shared.notify_control();
            }
            continue;
        }
        thread::park();
    }
    Ok(())
}
