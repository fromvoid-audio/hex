//! Control-side live input for an armed Arrangement track. The device keeps
//! publishing to its existing bounded queues. Until a take claims them, retain
//! only a recent suffix of the stream and discard whole earlier callbacks.
use super::*;
use crate::input_capture::{Block, InputMonitor, InputPhase};
use rtrb::Consumer;

type Root = Box<dyn FnOnce() -> Result<PathBuf, String> + Send>;

struct Start {
    reader: Reader,
    root: Root,
}

pub struct ArmedInput {
    start: mpsc::SyncSender<Start>,
    ready: Arc<AtomicBool>,
    setup: TakeSetupJob,
}

impl ArmedInput {
    pub fn prepare(
        rate: u32,
        selected: Option<InputDeviceId>,
        software_monitor: bool,
    ) -> io::Result<Self> {
        Self::spawn(move || {
            let (id, config) = selected_input_config(rate, selected.as_ref())?;
            if software_monitor {
                InputCapture::open_with_monitor_on_control(id, config)
                    .map(|(input, monitor)| (input, Some(monitor)))
                    .map_err(|error| error.to_string())
            } else {
                InputCapture::open_on_control(id, config)
                    .map(|input| (input, None))
                    .map_err(|error| error.to_string())
            }
        })
    }

    #[cfg(feature = "worker-test-support")]
    pub fn from_test_input(input: InputCapture, monitor: Option<InputMonitor>) -> io::Result<Self> {
        Self::spawn(move || Ok((input, monitor)))
    }

    fn spawn(
        open: impl FnOnce() -> Result<(InputCapture, Option<InputMonitor>), String> + Send + 'static,
    ) -> io::Result<Self> {
        let (start, receive) = mpsc::sync_channel(1);
        let (sender, result) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&cancel);
        let ready = Arc::new(AtomicBool::new(false));
        let active = Arc::clone(&ready);
        let handle = thread::Builder::new()
            .name("hex-armed-input".into())
            .spawn(move || {
                let take = open().and_then(|(input, monitor)| {
                    prime(input, monitor, receive, &active, &stopping)
                });
                active.store(false, Release);
                let _ = sender.send(take);
            })?;
        Ok(Self {
            start,
            ready,
            setup: TakeSetupJob {
                cancel,
                result,
                handle: Some(handle),
            },
        })
    }

    /// The device must have delivered samples. An open request alone does not
    /// authorize starting a paired MIDI take or advancing a stopped song.
    pub fn poll(&mut self) -> Result<bool, String> {
        match self.setup.try_recv() {
            Err(TryRecvError::Empty) => Ok(self.ready.load(Acquire)),
            Ok(Err(reason)) => Err(reason),
            _ => Err("armed input stopped before recording".into()),
        }
    }

    pub fn start(
        mut self,
        reader: Reader,
        root: impl FnOnce() -> Result<PathBuf, String> + Send + 'static,
    ) -> io::Result<TakeSetupJob> {
        if !self.poll().map_err(io::Error::other)? {
            return Err(io::Error::other("wait for the armed input"));
        }
        // The input is already delivering. Admit the output clock here so
        // directory creation and launching the writer cannot move the punch.
        if !reader.ready() {
            return Err(io::Error::other("output recording is not ready"));
        }
        self.start
            .try_send(Start {
                reader,
                root: Box::new(root),
            })
            .map_err(|_| io::Error::other("armed input stopped before recording"))?;
        Ok(self.setup)
    }

    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        self.setup.shutdown(timeout)
    }
}

// rtrb guarantees that the prefix stays immutable until we release it. Leave
// the consumer at a callback boundary, including multi-packet device bursts.
fn retain_recent<T>(queue: &mut Consumer<Block<T>>, keep: usize) -> bool {
    let count = queue.slots();
    if count <= keep {
        return false;
    }
    if let Ok(chunk) = queue.read_chunk(count) {
        let (first, last) = chunk.as_slices();
        let cut = first
            .iter()
            .chain(last)
            .take(count - keep + 1)
            .enumerate()
            .filter_map(|(i, packet)| (packet.offset_frames == 0).then_some(i))
            .last()
            .unwrap_or(0);
        chunk.commit(cut);
        return cut != 0;
    }
    false
}

impl InputCapture {
    pub(in crate::input_capture) fn keep_count_in_history(&mut self) {
        if self.prefetched.is_some() {
            let keep = crate::sample_recording::writer_packets(self.source().1.sample_rate, 1) / 2;
            if retain_recent(&mut self.input, keep) {
                self.prefetched = self.input.pop().ok();
            }
        }
    }
}

fn prime(
    mut input: InputCapture,
    mut monitor: Option<InputMonitor>,
    requests: Receiver<Start>,
    ready: &AtomicBool,
    cancel: &AtomicBool,
) -> Result<PreparedTake, String> {
    let rate = input.source().1.sample_rate;
    let keep = crate::sample_recording::writer_packets(rate, 1) / 2;
    let began = std::time::Instant::now();
    loop {
        if cancel.load(Acquire) {
            return Err("audio recording canceled".into());
        }
        if let Some(reason) = input.failure() {
            return Err(input
                .take_open_error_on_control()
                .unwrap_or_else(|| format!("armed input stopped · {reason:?}")));
        }
        match input.phase() {
            InputPhase::Ready => {
                input.start_on_control();
            }
            InputPhase::Capturing => {
                retain_recent(&mut input.input, keep);
                if let Some(feed) = &mut monitor {
                    feed.status().map_err(|e| e.to_string())?;
                    retain_recent(&mut feed.input, 2);
                }
                if !input.input.is_empty() {
                    ready.store(true, Release);
                }
            }
            InputPhase::Stopping | InputPhase::Finished(_) => {
                return Err(input
                    .take_open_error_on_control()
                    .unwrap_or_else(|| "armed input stopped".into()));
            }
            _ => {}
        }
        if !ready.load(Acquire) && began.elapsed() >= Duration::from_secs(5) {
            return Err("armed input did not deliver audio".into());
        }
        match requests.recv_timeout(Duration::from_millis(1)) {
            Ok(Start { reader, root }) => {
                input.prefetched = Some(input.input.pop().map_err(|_| "armed input has no audio")?);
                let stream = monitor
                    .map(|feed| {
                        MonitorStream::new_on_control(feed, rate)
                            .map(Box::new)
                            .map_err(|_| "input and output sample rates differ")
                    })
                    .transpose()?;
                return finish_setup(input, stream, reader, root, cancel);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("audio recording canceled".into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_capture::FRAMES;

    #[test]
    fn retaining_recent_audio_respects_callback_boundaries_across_queue_wrap() {
        let (mut writer, mut queue) = rtrb::RingBuffer::new(8);
        let packet = |sequence, offset_frames| Block {
            stamp: (),
            sequence,
            offset_frames,
            frames: FRAMES,
            pcm: [[0.; 2]; FRAMES],
        };
        for sequence in 0..7 {
            assert!(writer.push(packet(sequence, 0)).is_ok());
        }
        retain_recent(&mut queue, 2);
        for sequence in 7..13 {
            assert!(
                writer
                    .push(packet(
                        sequence,
                        ((sequence - 7) % 3) as u32 * FRAMES as u32
                    ))
                    .is_ok()
            );
        }
        retain_recent(&mut queue, 2);
        assert_eq!(queue.slots(), 3);
        assert_eq!(queue.pop().unwrap().sequence, 10);
        assert_eq!(queue.pop().unwrap().offset_frames, FRAMES as u32);
        assert_eq!(queue.pop().unwrap().sequence, 12);
    }

    #[test]
    fn failed_preparation_never_authorizes_a_take() {
        let mut input = ArmedInput::spawn(|| Err("input disconnected".into())).unwrap();
        let limit = std::time::Instant::now() + Duration::from_millis(500);
        loop {
            match input.poll() {
                Ok(false) => assert!(std::time::Instant::now() < limit),
                Ok(true) => panic!("a failed device became ready"),
                Err(reason) => {
                    assert_eq!(reason, "input disconnected");
                    break;
                }
            }
            thread::yield_now();
        }
        assert!(input.shutdown(Duration::from_millis(500)));
    }
}
