//! One interleaved interface stream and one clock for an armed scene.
//! Pair indices are zero-based. The first pair selects channels 1 and 2.
use super::*;
use crate::input_devices::InputFormat;

mod setup;
pub use setup::{PreparedSceneInput, SceneInputSetup, check_scene_input, spawn_scene_input_setup};
mod scene;
pub use scene::SceneInput;

pub const MAX_INPUT_PAIRS: usize = 4;
const MAX_CHANNELS: u16 = 32;

pub(super) fn valid_layout(config: InputConfig, pairs: &[u16]) -> bool {
    hex_lattice_contract::is_supported_device_sample_rate(config.sample_rate)
        && (2..=MAX_CHANNELS).contains(&config.channels)
        && (1..=MAX_INPUT_PAIRS).contains(&pairs.len())
        && pairs
            .iter()
            .enumerate()
            .all(|(i, pair)| *pair < config.channels / 2 && !pairs[..i].contains(pair))
}

/// A single owner drains the pairs together, in the requested order.
/// The last queue publishes only after all preceding packets are present.
pub struct PairCapture {
    worker: CaptureWorker,
    id: InputDeviceId,
    config: InputConfig,
    inputs: Vec<Consumer<Block<cpal::StreamInstant>>>,
    packets: Vec<InputPacket>,
}

impl PairCapture {
    /// Pick the narrowest actual native stream that includes every pair.
    /// No implicit downmix, resampling, or fallback to a different device.
    pub fn configuration(
        formats: &[InputFormat],
        sample_rate: u32,
        pairs: &[u16],
    ) -> Option<InputConfig> {
        formats
            .iter()
            .filter(|f| f.supports_recording(sample_rate, f.channels))
            .map(|f| InputConfig {
                sample_rate,
                channels: f.channels,
            })
            .filter(|config| valid_layout(*config, pairs))
            .min_by_key(|config| config.channels)
    }

    /// The optional monitor feeds are separate from recording pressure.
    /// They follow the same pair order and share no packets with the reader.
    pub fn open_on_control(
        id: InputDeviceId,
        config: InputConfig,
        pairs: &[u16],
        monitor: bool,
    ) -> Result<(Self, Vec<InputMonitor>), InputCaptureError> {
        if !valid_layout(config, pairs) {
            return Err(InputCaptureError::InvalidConfiguration);
        }
        let lease = Lease::reserve()?;
        let source = id.clone();
        Self::prepare(id, config, pairs, monitor, |shared, output| {
            CaptureWorker::spawn(source, config, lease, shared, output)
        })
    }

    pub(super) fn prepare(
        id: InputDeviceId,
        config: InputConfig,
        pairs: &[u16],
        monitor: bool,
        spawn: impl FnOnce(
            Arc<Shared>,
            WriterOutput<cpal::StreamInstant>,
        ) -> Result<CaptureWorker, InputCaptureError>,
    ) -> Result<(Self, Vec<InputMonitor>), InputCaptureError> {
        let shared = Shared::opening();
        let mut monitors = Vec::new();
        let mut inputs = Vec::with_capacity(pairs.len());
        let mut writers = Vec::with_capacity(pairs.len());
        for &pair in pairs {
            let (output, input) = recording_queue(config.sample_rate);
            inputs.push(input);
            let feed = monitor.then(|| {
                let (writer, reader) = InputMonitor::channel(
                    id.clone(),
                    InputConfig {
                        channels: 2,
                        ..config
                    },
                    &shared,
                    false,
                );
                monitors.push(reader);
                writer
            });
            writers.push(writer::PairWriter {
                pair,
                output,
                monitor: feed,
            });
        }
        let worker = spawn(shared, WriterOutput::Pairs(writers.into_boxed_slice()))?;
        Ok((
            Self {
                worker,
                id,
                config,
                inputs,
                packets: Vec::with_capacity(pairs.len()),
            },
            monitors,
        ))
    }

    pub fn source(&self) -> (&InputDeviceId, InputConfig) {
        (&self.id, self.config)
    }

    pub fn phase(&self) -> InputPhase {
        match self.worker.shared.phase() {
            InputPhase::Finished(_) if self.inputs.iter().any(|q| !q.is_empty()) => {
                InputPhase::Stopping
            }
            phase => phase,
        }
    }

    pub fn start_on_control(&self) -> bool {
        self.worker.start()
    }

    pub fn stop_on_control(&self) {
        self.worker.stop();
    }

    pub fn stop_handle_on_control(&self) -> InputStop {
        InputStop {
            shared: Arc::clone(&self.worker.shared),
            worker: self.worker.handle.thread().clone(),
        }
    }

    pub fn failure(&self) -> Option<InputEnd> {
        self.worker.failure()
    }

    pub fn take_open_error_on_control(&mut self) -> Option<String> {
        self.worker.error.try_recv().ok()
    }

    /// One packet per pair or no packet at all. The terminal is exposed
    /// after every complete block, including after an input failure.
    pub fn try_read_on_control(&mut self) -> Result<Option<&[InputPacket]>, InputEnd> {
        let (last, prefix) = self
            .inputs
            .split_last_mut()
            .ok_or(InputEnd::InvalidBuffer)?;
        let Some(commit) = worker::read(last, &self.worker.shared)? else {
            return Ok(None);
        };
        self.packets.clear();
        for input in prefix {
            let Ok(block) = input.pop() else {
                self.worker.shared.fail(INVALID_BUFFER);
                return Err(InputEnd::InvalidBuffer);
            };
            if block.sequence != commit.sequence
                || block.frames != commit.frames
                || block.stamp != commit.stamp
                || block.offset_frames != commit.offset_frames
            {
                self.worker.shared.fail(INVALID_BUFFER);
                return Err(InputEnd::InvalidBuffer);
            }
            self.packets.push(packet(block));
        }
        self.packets.push(packet(commit));
        Ok(Some(&self.packets))
    }
}

/// Timestamped interleaved device packets for the mixed scene test.
#[cfg(all(test, feature = "allocation-probe"))]
pub(crate) struct SceneInterface {
    writer: Writer<cpal::StreamInstant>,
    capture: Option<PairCapture>,
    rate: u32,
}

#[cfg(all(test, feature = "allocation-probe"))]
impl SceneInterface {
    pub(crate) fn prepare(rate: u32) -> (Self, Box<MonitorStream>) {
        let (writer, input, mut feeds) = tests::fixture_at_rate(&[2], true, rate);
        let stream = MonitorStream::new_on_control(feeds.pop().unwrap(), rate)
            .ok()
            .unwrap();
        (
            Self {
                writer,
                capture: Some(input),
                rate,
            },
            Box::new(stream),
        )
    }
    pub(crate) fn start(mut self, reader: crate::sample_recording::Reader) -> (Self, SceneInput) {
        let scene = SceneInput::with_origin(
            self.capture.take().unwrap(),
            reader,
            crate::sample_recording::OutputClockOrigin::CoreAudioHostTime,
        )
        .unwrap();
        (self, scene)
    }
    pub(crate) fn submit(&mut self, frame: u64, n: usize) {
        let mut input = [-0.25; 8 * 256];
        for pair in input.chunks_exact_mut(8) {
            pair[4] = 1. / 32.;
            pair[5] = 1. / 64.;
        }
        self.writer
            .submit(&input[..8 * n], self.clock(frame).playback);
    }
    pub(crate) fn clock(&self, frame: u64) -> crate::sample_recording::OutputClock {
        let rate = u64::from(self.rate);
        let ns = (frame * 1_000_000_000 + rate / 2) / rate;
        crate::sample_recording::OutputClock {
            playback: cpal::StreamInstant::new(1 + ns / 1_000_000_000, (ns % 1_000_000_000) as u32),
            graph_latency_frames: Some(0),
            offset_frames: 0,
            origin: crate::sample_recording::OutputClockOrigin::CoreAudioHostTime,
        }
    }
    pub(crate) fn finish(scene: &SceneInput) {
        scene.finish_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn fixture(
        pairs: &[u16],
        monitor: bool,
    ) -> (Writer<cpal::StreamInstant>, PairCapture, Vec<InputMonitor>) {
        fixture_at_rate(pairs, monitor, 48_000)
    }

    pub(super) fn fixture_at_rate(
        pairs: &[u16],
        monitor: bool,
        rate: u32,
    ) -> (Writer<cpal::StreamInstant>, PairCapture, Vec<InputMonitor>) {
        let config = InputConfig {
            channels: 8,
            sample_rate: rate,
        };
        let id = format!("{}:test-pairs", cpal::default_host().id())
            .parse()
            .unwrap();
        let mut output = None;
        let (reader, feeds) =
            PairCapture::prepare(id, config, pairs, monitor, |shared, writers| {
                shared.phase.store(CAPTURING, Release);
                output = Some(writers);
                Ok(CaptureWorker {
                    shared,
                    handle: thread::spawn(|| ()),
                    error: mpsc::sync_channel(1).1,
                })
            })
            .unwrap();
        let writer = Writer {
            output: output.unwrap(),
            shared: Arc::clone(&reader.worker.shared),
            channels: 8,
            sequence: 0,
            previous: None,
        };
        (writer, reader, feeds)
    }

    #[test]
    fn scene_setup_withholds_opening_or_failed_owners_until_the_device_is_ready() {
        use std::sync::mpsc::TryRecvError;
        for outcome in [READY, FINISHED, STOPPING] {
            let config = InputConfig {
                channels: 8,
                sample_rate: 48000,
            };
            let id = format!("{}:test-setup", cpal::default_host().id())
                .parse()
                .unwrap();
            let (capture, _) = PairCapture::prepare(id, config, &[0, 2], false, |shared, _| {
                Ok(CaptureWorker {
                    shared,
                    handle: thread::spawn(|| {}),
                    error: mpsc::sync_channel(1).1,
                })
            })
            .unwrap();
            let shared = Arc::clone(&capture.worker.shared);
            let mut job = SceneInputSetup::prepared(PreparedSceneInput {
                input: capture,
                monitors: vec![None, None],
            });
            assert!(
                matches!(job.try_recv(), Err(TryRecvError::Empty)),
                "a successful open request is not a ready input"
            );
            if outcome == STOPPING {
                drop(job);
                assert!(shared.stop.load(Acquire));
                continue;
            }
            shared.terminal.store(OPEN_FAILED + 1, Release);
            shared.phase.store(outcome, Release);
            let result = job.try_recv().unwrap();
            if outcome == READY {
                let input = result.unwrap().input;
                assert_eq!(input.phase(), InputPhase::Ready);
                assert!(input.start_on_control());
            } else {
                assert!(result.is_err());
            }
        }
    }
    #[test]
    fn one_clock_orders_each_pair_and_drains_a_common_prefix_after_disconnect() {
        let pairs = [3, 0, 2, 1];
        for disconnected in [true, false] {
            let (mut writer, mut capture, mut monitors) = fixture(&pairs, true);
            let input: Vec<f32> = (0..(FRAMES + 19) * 8)
                .map(|i| (i as f32 - 200.) / 4096.)
                .collect();
            let stamp = cpal::StreamInstant::new(1, 0);
            let mut submit = || writer.submit(&input, stamp);
            #[cfg(feature = "allocation-probe")]
            assert_eq!(allocation_counter::measure(&mut submit), Default::default());
            #[cfg(not(feature = "allocation-probe"))]
            submit();
            assert_eq!(capture.phase(), InputPhase::Capturing);
            for (i, feed) in monitors.iter_mut().enumerate() {
                let packet = feed.try_read().unwrap().unwrap();
                let start = 2 * usize::from(pairs[i]);
                assert_eq!(packet.frames()[0], [input[start], input[start + 1]]);
            }
            if disconnected {
                writer.shared.fail(DEVICE_FAILED);
                assert_eq!(capture.failure(), Some(InputEnd::DeviceFailed));
            } else {
                capture.stop_handle_on_control().stop_on_control();
            }
            writer.submit(&input, stamp);
            drop(writer);
            finish_worker(Custody::default(), None, &capture.worker.shared);
            assert_eq!(capture.phase(), InputPhase::Stopping);
            for part in 0..2 {
                let packets = capture.try_read_on_control().unwrap().unwrap();
                assert_eq!(packets.len(), pairs.len());
                for (j, packet) in packets.iter().enumerate() {
                    assert_eq!(
                        (packet.captured_at, packet.sequence, packet.offset_frames),
                        (stamp, part as u64, (part * FRAMES) as u32)
                    );
                    assert_eq!(packet.frames().len(), if part == 0 { FRAMES } else { 19 });
                    for (n, &pcm) in packet.frames().iter().enumerate() {
                        let at = (part * FRAMES + n) * 8 + 2 * usize::from(pairs[j]);
                        assert_eq!(pcm, [input[at], input[at + 1]]);
                    }
                }
            }
            let end = if disconnected {
                InputEnd::DeviceFailed
            } else {
                InputEnd::Stopped
            };
            assert_eq!(capture.phase(), InputPhase::Finished(end));
            assert_eq!(capture.try_read_on_control().err(), Some(end));
        }
    }

    #[test]
    fn no_partial_publish_when_only_one_queue_is_full() {
        let (mut writer, mut capture, _) = fixture(&[0, 1, 3], false);
        let stamp = cpal::StreamInstant::new(1, 0);
        let max = capture.inputs[1].buffer().capacity();
        for _ in 0..max {
            writer.submit(&[0.125_f32; 8], stamp);
            capture.inputs[0].pop().unwrap();
            capture.inputs[2].pop().unwrap();
        }
        writer.submit(&[0.5_f32; 8], stamp);
        assert!(capture.inputs[0].is_empty() && capture.inputs[2].is_empty());
        assert_eq!(capture.inputs[1].slots(), max);
        assert_eq!(capture.failure(), Some(InputEnd::Backpressure));
        assert_eq!(writer.sequence, max as u64);
    }

    #[test]
    fn choose_smallest_exact_format_and_refuse_invalid_pair_layouts_before_open() {
        let formats = [12, 4, 8, 2, 64].map(|channels| InputFormat {
            channels,
            min_sample_rate: 44_100,
            max_sample_rate: 48_000,
            sample_format: cpal::SampleFormat::F32,
        });
        let config = |pairs: &[u16]| PairCapture::configuration(&formats, 48_000, pairs);
        assert_eq!(config(&[2, 0]).unwrap().channels, 8);
        assert_eq!(config(&[5, 0, 3, 1]).unwrap().channels, 12);
        assert_eq!(config(&[0]).unwrap().channels, 2);
        for pairs in [&[][..], &[2, 2], &[0, 1, 2, 3, 4], &[6], &[u16::MAX]] {
            assert!(config(pairs).is_none());
        }
        assert!(PairCapture::configuration(&formats, 96_000, &[0]).is_none());
        let id = format!("{}:absent-test-input", cpal::default_host().id())
            .parse()
            .unwrap();
        assert!(matches!(
            PairCapture::open_on_control(id, config(&[0]).unwrap(), &[1], false),
            Err(InputCaptureError::InvalidConfiguration)
        ));
    }
}

#[cfg(test)]
mod scene_tests;
