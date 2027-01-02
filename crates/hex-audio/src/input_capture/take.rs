//! Off-callback physical-input WAV writing and bounded capture-clock indexing.
//! Input timestamps retain their original stream origin; they are not an
//! Arrangement clock or evidence of physical input/output synchronization.
use super::input_timings::MAX_TIMING;
use super::{Block, FRAMES, InputCapture, InputConfig, InputEnd, InputTimings};
use crate::input_devices::InputDeviceId;
use crate::sample_recording::takes::{
    FRAME_BYTES, HEADER, MAX_FRAMES, encode_frames, write_header, write_open_header,
};
#[cfg(test)]
use std::thread;
use std::{
    fs::{File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// One original callback's accepted part in the take. `captured_at` is the
/// timestamp supplied by CPAL; `offset_frames` is relative to that callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputTiming<T = cpal::StreamInstant> {
    pub take_start: u64,
    pub frames: u32,
    pub captured_at: T,
    pub offset_frames: u32,
}

/// Why the finite take ended. Only `Stopped` indicates a normal Stop.
#[derive(Debug)]
pub enum InputTakeEnd {
    Stopped,
    Empty,
    Capture(InputEnd),
    InvalidPacket,
    TimingLimit,
    WavLimit,
    Storage(io::Error),
}

/// An already finalized WAV. An interrupted end is not a successful take;
/// its frame count and index describe only the complete prefix on disk.
pub struct InputTake {
    pub path: PathBuf,
    /// Exact host-qualified device and requested format used for capture.
    pub input_device: InputDeviceId,
    pub input_config: InputConfig,
    pub sample_rate: u32,
    pub frames: u64,
    /// Input frames observed before the coordinator declared recording ready.
    pub preroll_frames: u64,
    pub timing: InputTimings,
    pub end: InputTakeEnd,
    /// Backend detail, when opening or starting the input failed.
    pub open_error: Option<String>,
}

/// Prepare the new file and drain a capture on a non-audio worker. If the
/// capture has not started, start it only after its WAV header is written.
/// A capture started by the caller can overflow while file setup is in progress.
/// The caller must retain its independent stop handle. `path` must not already
/// exist. Setup or finalization errors return an error; the file is not removed.
pub fn write_input_take(capture: InputCapture, path: &Path) -> io::Result<InputTake> {
    write_input_take_with_preview(capture, path, None)
}

pub(super) enum PreviewSender<T = cpal::StreamInstant> {
    Arrangement(rtrb::Producer<Block<T>>, Option<(u64, Option<u64>)>),
    Console {
        first_performance: Option<u64>,
        take: std::sync::Arc<crate::sample_recording::console::Take>,
        wave: crate::sample_recording::LiveWaveform,
    },
}

pub(super) fn write_input_take_with_preview(
    mut capture: InputCapture,
    path: &Path,
    preview: Option<PreviewSender>,
) -> io::Result<InputTake> {
    let (device, config) = capture.source();
    let device = device.clone();
    let rate = config.sample_rate;
    let preroll_frames = capture.preroll_frames;
    let first = capture
        .prefetched
        .as_ref()
        .map(|block| (block.sequence, block.offset_frames));
    let file = open_take(path)?;
    let first = first.unwrap_or((0, 0));
    // Standalone captures do not have a project track to recover.
    let journal = match &preview {
        Some(PreviewSender::Console { take, .. }) => Some(TakeFile::new(
            file.try_clone()?,
            path,
            rate,
            None,
            Some(take),
            0,
        )?),
        Some(PreviewSender::Arrangement(_, Some((track, anchor)))) => {
            let mut wav = TakeFile::new(file.try_clone()?, path, rate, None, None, 0)?;
            wav.interface(*track, *anchor);
            Some(wav)
        }
        _ => None,
    };
    let result = if let Some(wav) = journal {
        drop(file);
        run_from(
            &mut capture,
            wav,
            rate,
            MAX_TIMING,
            MAX_FRAMES,
            first,
            preview,
        )
    } else {
        run_from(
            &mut capture,
            file,
            rate,
            MAX_TIMING,
            MAX_FRAMES,
            first,
            preview,
        )
    }?;
    Ok(InputTake {
        path: path.to_owned(),
        input_device: device,
        input_config: config,
        sample_rate: rate,
        frames: result.frames,
        preroll_frames: preroll_frames.saturating_add(result.skipped),
        timing: result.timing,
        end: result.end,
        open_error: capture.take_open_error_on_control(),
    })
}

fn open_take(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

trait Source {
    type Stamp: Copy + Ord;
    fn start(&mut self);
    fn read(&mut self) -> Result<Option<Block<Self::Stamp>>, InputEnd>;
    fn wait_for_data(&mut self);
    fn stop(&self);
}
impl Source for InputCapture {
    type Stamp = cpal::StreamInstant;
    fn start(&mut self) {
        loop {
            let seen = self.worker.shared.control_snapshot();
            match self.phase() {
                super::InputPhase::Opening | super::InputPhase::Starting => {
                    self.worker
                        .shared
                        .wait_control_since(seen, Duration::from_millis(5));
                }
                super::InputPhase::Ready => {
                    self.start_on_control();
                }
                _ => break,
            }
        }
        if let Some(ready) = &self.recording_ready
            && self
                .worker
                .shared
                .phase
                .load(std::sync::atomic::Ordering::Acquire)
                == super::CAPTURING
            && !self
                .worker
                .shared
                .stop
                .load(std::sync::atomic::Ordering::Acquire)
        {
            let _ = ready.compare_exchange(
                0,
                1,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            );
        }
    }
    fn read(&mut self) -> Result<Option<Block<Self::Stamp>>, InputEnd> {
        self.read_block()
    }
    fn wait_for_data(&mut self) {
        let seen = self.worker.shared.control_snapshot();
        if !self.input.is_empty()
            || self.prefetched.is_some()
            || self
                .worker
                .shared
                .terminal
                .load(std::sync::atomic::Ordering::Acquire)
                != 0
        {
            return;
        }
        self.worker
            .shared
            .wait_control_since(seen, Duration::from_millis(1));
    }
    fn stop(&self) {
        self.stop_on_control();
    }
}

use crate::sample_recording::recovery::TakeFile;

impl Output for TakeFile {
    fn truncate(&mut self, bytes: u64) -> io::Result<()> {
        let checkpoint = self.finish_data((bytes - HEADER) / FRAME_BYTES);
        self.wav.set_len(bytes)?;
        checkpoint
    }
    fn sync(&mut self) -> io::Result<()> {
        self.wav.sync_all()
    }
}

trait Output: Write + Seek + Send + 'static {
    fn truncate(&mut self, bytes: u64) -> io::Result<()>;
    fn sync(&mut self) -> io::Result<()>;
}
impl Output for File {
    fn truncate(&mut self, bytes: u64) -> io::Result<()> {
        self.set_len(bytes)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}

struct ResultTake<T> {
    skipped: u64,
    frames: u64,
    timing: InputTimings<T>,
    end: InputTakeEnd,
}

#[cfg(test)]
fn run<S: Source, W: Output>(
    source: &mut S,
    file: W,
    rate: u32,
    timing_limit: usize,
    frame_limit: u64,
) -> io::Result<ResultTake<S::Stamp>> {
    run_from(source, file, rate, timing_limit, frame_limit, (0, 0), None)
}

fn run_from<S: Source, W: Output>(
    source: &mut S,
    mut file: W,
    rate: u32,
    timing_limit: usize,
    frame_limit: u64,
    first: (u64, u32),
    mut preview: Option<PreviewSender<S::Stamp>>,
) -> io::Result<ResultTake<S::Stamp>> {
    if !hex_lattice_contract::is_supported_device_sample_rate(rate) {
        source.stop();
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid input sample rate",
        ));
    }
    if let Err(error) = write_open_header(&mut file, rate) {
        source.stop();
        return Err(error);
    }
    let live = match &preview {
        Some(PreviewSender::Console { take, .. }) => Some(take),
        _ => None,
    };
    let mut sink = crate::sample_recording::live_writer::Sink::new(file, live)
        .inspect_err(|_| source.stop())?;
    source.start();
    let mut prior = None;
    let mut skipped = 0_u64;
    let mut frames = 0_u64;
    let mut sequence = first.0;
    let mut timing = InputTimings::default();
    let mut encoded = [0_u8; FRAMES * FRAME_BYTES as usize];
    let end = loop {
        let mut block = match source.read() {
            Ok(Some(block)) => block,
            Ok(None) => {
                source.wait_for_data();
                continue;
            }
            Err(InputEnd::Stopped) => {
                break if frames == 0 {
                    InputTakeEnd::Empty
                } else {
                    InputTakeEnd::Stopped
                };
            }
            Err(error) => break InputTakeEnd::Capture(error),
        };
        let count = block.frames;
        let valid = count > 0
            && count <= FRAMES
            && block
                .offset_frames
                .checked_add(count as u32)
                .is_some_and(|n| n <= super::MAX_CALLBACK_FRAMES as u32)
            && block.sequence == sequence
            && hex_engine::all_finite_frames(&block.pcm[..count]);
        let new_callback = block.offset_frames == 0;
        let first_packet = timing.is_empty();
        let ordered = match prior {
            None => block.offset_frames == first.1,
            Some((stamp, _)) if new_callback => block.stamp >= stamp,
            Some((stamp, end)) => block.stamp == stamp && end == block.offset_frames,
        };
        if !valid || !ordered || sequence.checked_add(1).is_none() {
            source.stop();
            break InputTakeEnd::InvalidPacket;
        }
        prior = Some((block.stamp, block.offset_frames + count as u32));
        if first_packet
            && let Some(PreviewSender::Console {
                take,
                first_performance,
                ..
            }) = &preview
        {
            take.input_ready();
            if let Some(first) = first_performance {
                let current = first.saturating_add(skipped);
                let skip = match take.punch() {
                    Some((start, _)) if start < current => {
                        source.stop();
                        break InputTakeEnd::InvalidPacket;
                    }
                    Some((start, _)) => (start - current).min(count as u64) as usize,
                    None => count,
                };
                skipped = skipped.saturating_add(skip as u64);
                if skip == count {
                    sequence += 1;
                    continue;
                }
                block.pcm.copy_within(skip..count, 0);
                block.offset_frames += skip as u32;
                block.frames -= skip;
            }
        }
        let count = block.frames;
        let remaining = match &preview {
            Some(PreviewSender::Console { take, .. }) => {
                take.length().map(|n| n.saturating_sub(frames))
            }
            _ => None,
        };
        let count = remaining.map_or(count, |n| count.min(n as usize));
        if count == 0 {
            source.stop();
            break InputTakeEnd::Stopped;
        }
        if frames
            .checked_add(count as u64)
            .is_none_or(|end| end > frame_limit.min(MAX_FRAMES))
        {
            source.stop();
            break InputTakeEnd::WavLimit;
        }
        if (new_callback || first_packet) && timing.len() == timing_limit {
            source.stop();
            break InputTakeEnd::TimingLimit;
        }
        if new_callback || first_packet {
            if let Err(reason) = timing.push(InputTiming {
                take_start: frames,
                frames: count as u32,
                captured_at: block.stamp,
                offset_frames: block.offset_frames,
            }) {
                source.stop();
                break reason;
            }
        } else if let Some(last) = timing.last_mut() {
            last.frames += count as u32;
        }
        if let Err(error) = sink.submit(frames, &block.pcm[..count], |file| {
            file.write_all(encode_frames(&block.pcm[..count], &mut encoded))
        }) {
            source.stop();
            timing.truncate(frames);
            break InputTakeEnd::Storage(error);
        }
        // The Console waveform follows live coverage, independently of disk.
        match &mut preview {
            Some(PreviewSender::Console { wave, .. }) => {
                wave.append(&block.pcm[..count]);
            }
            Some(PreviewSender::Arrangement(queue, _)) => {
                let _ = queue.push(block);
            }
            None => {}
        }
        frames += count as u64;
        if remaining == Some(count as u64) {
            source.stop();
            break InputTakeEnd::Stopped;
        }
        sequence += 1;
    };
    let (mut file, saved, result) = sink.finish(frames)?;
    let end = if let Err(error) = result {
        frames = saved;
        timing.truncate(saved);
        InputTakeEnd::Storage(error)
    } else {
        end
    };
    file.truncate(HEADER + frames * FRAME_BYTES)?;
    file.seek(SeekFrom::Start(0))?;
    write_header(&mut file, rate, frames)?;
    file.sync()?;
    Ok(ResultTake {
        skipped,
        frames,
        timing,
        end,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, collections::VecDeque, io::Read};

    struct Fake {
        blocks: VecDeque<Result<Option<Block<u64>>, InputEnd>>,
        stopped: Cell<bool>,
        started: bool,
        expected_header: Option<PathBuf>,
    }
    impl Source for Fake {
        type Stamp = u64;
        fn start(&mut self) {
            if let Some(path) = &self.expected_header {
                assert_eq!(std::fs::metadata(path).unwrap().len(), HEADER);
            }
            self.started = true;
        }
        fn read(&mut self) -> Result<Option<Block<u64>>, InputEnd> {
            assert!(
                self.started,
                "the sink must start its source before reading"
            );
            self.blocks.pop_front().unwrap_or(Err(InputEnd::Stopped))
        }
        fn wait_for_data(&mut self) {}
        fn stop(&self) {
            self.stopped.set(true);
        }
    }
    fn block(seq: u64, stamp: u64, offset: u32, samples: &[[f32; 2]]) -> Block<u64> {
        let mut pcm = [[0.0; 2]; FRAMES];
        pcm[..samples.len()].copy_from_slice(samples);
        Block {
            stamp,
            offset_frames: offset,
            sequence: seq,
            frames: samples.len(),
            pcm,
        }
    }
    fn source(blocks: Vec<Block<u64>>, end: InputEnd) -> Fake {
        let mut blocks: VecDeque<_> = blocks.into_iter().map(|block| Ok(Some(block))).collect();
        blocks.push_back(Err(end));
        Fake {
            blocks,
            stopped: Cell::new(false),
            started: false,
            expected_header: None,
        }
    }
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            Self(crate::test_temp::unique_path("hex-input-take"))
        }
        fn file(&self) -> File {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&self.0)
                .unwrap()
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn clocked_impulses_keep_the_first_and_last_sample_on_every_repeat() {
        use crate::sample_recording::OutputClock;
        use cpal::StreamInstant;
        const LEN: usize = 279;
        const PRE: usize = 99;
        for rate in [44_100, 48_000, 96_000] {
            let temp = Temp::new();
            let start = 50_000;
            let latency = 71;
            // Output callback starts 13 samples before this packet. Input
            // capture starts 99 samples before the audible grid line.
            let stamp = |at: u64| {
                StreamInstant::new(
                    1,
                    ((at * 1_000_000_000 + u64::from(rate) / 2) / u64::from(rate)) as u32,
                )
            };
            let clock = OutputClock {
                playback: stamp(0),
                offset_frames: 13,
                graph_latency_frames: Some(latency),
                origin: crate::sample_recording::OutputClockOrigin::CoreAudioHostTime,
            };
            let first = crate::input_capture::coordinated::console_clock::first_performance(
                rate,
                stamp(13 + u64::from(latency) + 201 - 5),
                5,
                clock,
                start - 300,
            )
            .unwrap();
            assert_eq!(first, start - PRE as u64);
            let mut input_frames = vec![[0.0; 2]; PRE + LEN + 64];
            input_frames[PRE - 1] = [0.75; 2];
            input_frames[PRE] = [1.0; 2];
            input_frames[PRE + LEN - 1] = [-1.0; 2];
            input_frames[PRE + LEN] = [-0.75; 2];
            let mut input = source(
                input_frames
                    .chunks(73)
                    .enumerate()
                    .map(|(i, data)| block(i as u64, i as u64, if i == 0 { 5 } else { 0 }, data))
                    .collect(),
                InputEnd::Stopped,
            );
            let console = crate::sample_recording::console::scheduled_input_at(start, LEN as u64);
            let preview = PreviewSender::Console {
                first_performance: Some(first),
                take: console.clone(),
                wave: crate::sample_recording::LiveWaveform::default(),
            };
            let take = run_from(
                &mut input,
                temp.file(),
                rate,
                32,
                MAX_FRAMES,
                (0, 5),
                Some(preview),
            )
            .unwrap();
            assert!(matches!(take.end, InputTakeEnd::Stopped));
            assert_eq!((take.frames, take.skipped), (LEN as u64, PRE as u64));
            assert_eq!(
                take.timing.last().unwrap().frames,
                ((PRE + LEN) % 73) as u32
            );
            let mut out = vec![[0.0; 2]; 16 * LEN];
            for (i, dst) in out.chunks_mut(127).enumerate() {
                console.mix(start + LEN as u64 + (i * 127) as u64, dst);
            }
            for pass in out.chunks_exact(LEN) {
                assert_eq!(pass, &input_frames[PRE..PRE + LEN]);
            }
        }
    }

    #[test]
    fn a_grid_punch_trims_input_inside_a_split_callback_and_keeps_raw_offsets() {
        let temp = Temp::new();
        let samples = [[0.125, -0.25], [0.5, 0.5], [1.0; 2]];
        let mut input = source(
            vec![
                block(0, 10, 0, &samples),
                block(1, 10, 3, &samples),
                block(2, 11, 0, &samples),
            ],
            InputEnd::Stopped,
        );
        let console = crate::sample_recording::console::scheduled_input_at(104, 4);
        let preview = PreviewSender::Console {
            first_performance: Some(100),
            take: console.clone(),
            wave: crate::sample_recording::LiveWaveform::default(),
        };
        let take = run_from(
            &mut input,
            temp.file(),
            48_000,
            8,
            MAX_FRAMES,
            (0, 0),
            Some(preview),
        )
        .unwrap();
        assert!(matches!(take.end, InputTakeEnd::Stopped));
        assert_eq!((take.frames, take.skipped), (4, 4));
        assert_eq!(take.timing.iter().next().unwrap().offset_frames, 4);
        assert_eq!(take.timing.iter().next().unwrap().frames, 2);
        assert_eq!(take.timing.iter().nth(1).unwrap().take_start, 2);
        let mut out = [[0.0; 2]; 4];
        console.mix(108, &mut out);
        assert_eq!(out, [samples[1], samples[2], samples[0], samples[1]]);
    }
    #[test]
    fn console_input_stops_inside_the_packet_and_replays_the_written_prefix() {
        let temp = Temp::new();
        let samples = [[0.125, -0.25], [0.5, 0.5], [1.0; 2]];
        let mut input = source(vec![block(0, 10, 0, &samples)], InputEnd::Stopped);
        let console = crate::sample_recording::console::scheduled_input(2);
        let wave = crate::sample_recording::LiveWaveform::default();
        let preview = PreviewSender::Console {
            first_performance: None,
            take: console.clone(),
            wave: wave.clone(),
        };
        let take = run_from(
            &mut input,
            temp.file(),
            48_000,
            8,
            MAX_FRAMES,
            (0, 0),
            Some(preview),
        )
        .unwrap();
        assert!(matches!(take.end, InputTakeEnd::Stopped));
        assert_eq!(
            (take.frames, take.timing.iter().next().unwrap().frames),
            (2, 2)
        );
        let mut out = [[0.0; 2]; 2];
        console.mix(2, &mut out);
        assert_eq!(&out, &samples[..2]);
        let preview = wave.snapshot().unwrap();
        assert_eq!(preview.frames(), 2);
        assert_eq!(preview.extrema(0..3), Some([-0.25, 0.5]));
    }

    #[test]
    fn writes_pcm_and_ordered_callback_timing_to_a_readable_wav() {
        let temp = Temp::new();
        let samples = [[0.25, 0.25], [0.5, -0.5], [-0.75, 0.75]];
        let mut input = source(
            vec![
                block(0, 10, 0, &samples[..2]),
                block(1, 10, 2, &samples[2..]),
                block(2, 20, 0, &samples[..1]),
            ],
            InputEnd::Stopped,
        );
        input.expected_header = Some(temp.0.clone());
        // Saturate the display immediately. All subsequent frames must still
        // reach the WAV and timing index in order.
        let (sender, mut preview) = rtrb::RingBuffer::new(1);
        let take = run_from(
            &mut input,
            temp.file(),
            48_000,
            8,
            MAX_FRAMES,
            (0, 0),
            Some(PreviewSender::Arrangement(sender, None)),
        )
        .unwrap();
        let displayed = preview.pop().unwrap();
        assert_eq!(&displayed.pcm[..displayed.frames], &samples[..2]);
        assert!(preview.is_empty());
        assert!(matches!(take.end, InputTakeEnd::Stopped));
        assert_eq!(take.frames, 4);
        assert_eq!(
            take.timing.iter().collect::<Vec<_>>(),
            vec![
                InputTiming {
                    take_start: 0,
                    frames: 3,
                    captured_at: 10,
                    offset_frames: 0
                },
                InputTiming {
                    take_start: 3,
                    frames: 1,
                    captured_at: 20,
                    offset_frames: 0
                }
            ]
        );
        let mut wav = hex_media::WavFrameReader::open(
            &temp.0,
            hex_media::WavReaderLimits::new(1_024, 4, 32, 4),
        )
        .unwrap();
        assert_eq!(wav.sample_rate(), 48_000);
        assert_eq!(wav.source_frames(), 4);
        assert_eq!(
            wav.read_frames(0, 4).unwrap(),
            vec![samples[0], samples[1], samples[2], samples[0]]
        );
    }

    #[test]
    fn prefetched_mid_callback_preserves_offsets_pcm_and_sequence_checks() {
        let temp = Temp::new();
        let samples = [[0.25, 0.25], [0.5, -0.5], [-0.75, 0.75]];
        let mut input = source(
            vec![
                block(7, 10, 64, &samples[..2]),
                block(8, 10, 66, &samples[2..]),
                block(10, 20, 0, &samples[..1]), // a missing packet must still fail
            ],
            InputEnd::Stopped,
        );
        let take = run_from(
            &mut input,
            temp.file(),
            48_000,
            8,
            MAX_FRAMES,
            (7, 64),
            None,
        )
        .unwrap();
        assert!(matches!(take.end, InputTakeEnd::InvalidPacket));
        assert_eq!(take.frames, 3);
        assert_eq!(
            take.timing.iter().collect::<Vec<_>>(),
            vec![InputTiming {
                take_start: 0,
                frames: 3,
                captured_at: 10,
                offset_frames: 64
            }]
        );
        let mut wav = hex_media::WavFrameReader::open(
            &temp.0,
            hex_media::WavReaderLimits::new(1_024, 4, 32, 4),
        )
        .unwrap();
        assert_eq!(wav.read_frames(0, 3).unwrap(), samples);
    }

    #[test]
    fn gaps_invalid_samples_and_index_pressure_stop_with_a_valid_prefix() {
        for (second, limit, timing_limit) in [
            (block(2, 20, 0, &[[0.4, 0.4]]), false, 8),
            (block(1, 10, 4, &[[0.4, 0.4]]), false, 8),
            (block(1, 9, 0, &[[0.4, 0.4]]), false, 8),
            (block(1, 20, 0, &[[f32::NAN, 0.4]]), false, 8),
            (block(1, 20, 0, &[[0.4, 0.4]]), true, 1),
        ] {
            let temp = Temp::new();
            let mut input = source(
                vec![block(0, 10, 0, &[[0.2, 0.2]]), second],
                InputEnd::Stopped,
            );
            let take = run(&mut input, temp.file(), 44_100, timing_limit, MAX_FRAMES).unwrap();
            assert_eq!(take.frames, 1);
            assert!(input.stopped.get());
            assert!(if limit {
                matches!(take.end, InputTakeEnd::TimingLimit)
            } else {
                matches!(take.end, InputTakeEnd::InvalidPacket)
            });
            let mut wav = hex_media::WavFrameReader::open(
                &temp.0,
                hex_media::WavReaderLimits::new(1_024, 1, 32, 1),
            )
            .unwrap();
            assert_eq!(wav.read_frames(0, 1).unwrap(), vec![[0.2, 0.2]]);
        }
    }

    #[test]
    fn device_failure_is_not_reported_as_normal_stop() {
        let temp = Temp::new();
        let mut input = source(vec![block(0, 10, 0, &[[0.3, 0.3]])], InputEnd::DeviceFailed);
        let take = run(&mut input, temp.file(), 48_000, 8, MAX_FRAMES).unwrap();
        assert_eq!(take.frames, 1);
        assert!(matches!(
            take.end,
            InputTakeEnd::Capture(InputEnd::DeviceFailed)
        ));
        assert!(!input.stopped.get());
    }

    #[test]
    fn stopping_before_input_arrives_is_an_empty_take() {
        let temp = Temp::new();
        let mut input = source(vec![], InputEnd::Stopped);
        let take = run(&mut input, temp.file(), 48_000, 8, MAX_FRAMES).unwrap();
        assert_eq!(take.frames, 0);
        assert!(matches!(take.end, InputTakeEnd::Empty));
    }

    #[test]
    fn wav_size_limit_stops_before_publishing_the_excess_packet() {
        let temp = Temp::new();
        let mut input = source(
            vec![
                block(0, 10, 0, &[[0.2, 0.2]]),
                block(1, 20, 0, &[[0.4, 0.4]]),
            ],
            InputEnd::Stopped,
        );
        let take = run(&mut input, temp.file(), 48_000, 8, 1).unwrap();
        assert_eq!(take.frames, 1);
        assert!(matches!(take.end, InputTakeEnd::WavLimit));
        assert!(input.stopped.get());
        assert_eq!(
            std::fs::metadata(&temp.0).unwrap().len(),
            HEADER + FRAME_BYTES
        );
    }

    #[test]
    fn existing_take_is_never_overwritten() {
        let temp = Temp::new();
        let mut existing = temp.file();
        existing.write_all(b"existing audio").unwrap();
        drop(existing);
        assert_eq!(
            open_take(&temp.0).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&temp.0).unwrap(), b"existing audio");
    }

    #[test]
    fn writer_retains_the_original_open_error_for_its_consumer() {
        use std::sync::{Arc, atomic::AtomicU8, mpsc};
        let temp = Temp::new();
        let (_, input) = rtrb::RingBuffer::new(super::super::PACKETS);
        let shared = Arc::new(super::super::Shared {
            phase: AtomicU8::new(super::super::FINISHED),
            stop: std::sync::atomic::AtomicBool::new(true),
            fault: AtomicU8::new(super::super::OPEN_FAILED),
            terminal: AtomicU8::new(super::super::OPEN_FAILED + 1),
            control_wake: crate::WakeSignal::new(),
        });
        let (sender, error) = mpsc::sync_channel(1);
        sender.send("microphone unavailable".into()).unwrap();
        let capture = InputCapture {
            worker: super::super::CaptureWorker {
                shared,
                handle: thread::spawn(|| {}),
                error,
            },
            id: format!("{}:test-input", cpal::default_host().id())
                .parse()
                .unwrap(),
            config: super::super::InputConfig {
                sample_rate: 48_000,
                channels: 1,
            },
            input,
            prefetched: None,
            preroll_frames: 0,
            recording_ready: None,
        };
        let take = write_input_take(capture, &temp.0).unwrap();
        assert!(matches!(
            take.end,
            InputTakeEnd::Capture(InputEnd::OpenFailed)
        ));
        assert_eq!(take.open_error.as_deref(), Some("microphone unavailable"));
    }

    struct PartialWrite(File, bool, u64);
    impl Write for PartialWrite {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.0.stream_position()? >= self.2 && !self.1 {
                self.1 = true;
                self.0.write_all(&bytes[..bytes.len() / 2])?;
                return Err(io::Error::other("simulated disk full"));
            }
            self.0.write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }
    impl Seek for PartialWrite {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.0.seek(pos)
        }
    }
    impl Output for PartialWrite {
        fn truncate(&mut self, bytes: u64) -> io::Result<()> {
            self.0.set_len(bytes)
        }
        fn sync(&mut self) -> io::Result<()> {
            self.0.sync_all()
        }
    }
    #[test]
    fn partial_disk_write_returns_an_error_and_finalizes_only_the_prior_prefix() {
        let temp = Temp::new();
        let mut input = source(
            vec![
                block(0, 10, 0, &[[0.3, 0.3]]),
                block(1, 20, 0, &[[0.6, 0.6]]),
            ],
            InputEnd::Stopped,
        );
        let take = run(
            &mut input,
            PartialWrite(temp.file(), false, HEADER + FRAME_BYTES),
            48_000,
            8,
            MAX_FRAMES,
        )
        .unwrap();
        assert_eq!(take.frames, 1);
        assert!(matches!(take.end, InputTakeEnd::Storage(_)));
        assert!(input.stopped.get());
        let mut bytes = Vec::new();
        File::open(&temp.0)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes.len(), (HEADER + FRAME_BYTES) as usize);
        assert_eq!(&bytes[40..44], &8_u32.to_le_bytes());
    }

    #[test]
    fn header_failure_stops_without_starting_input() {
        let temp = Temp::new();
        let mut input = source(vec![block(0, 10, 0, &[[0.3, 0.3]])], InputEnd::Stopped);
        let result = run(
            &mut input,
            PartialWrite(temp.file(), false, 0),
            48_000,
            8,
            MAX_FRAMES,
        );
        assert!(result.is_err());
        assert!(input.stopped.get());
        assert!(!input.started);
    }

    #[test]
    fn start_and_data_wait_wake_immediately_on_stop_signal() {
        use std::sync::{Arc, Barrier, atomic::AtomicU8, mpsc};
        use std::time::Instant;

        let shared = Arc::new(super::super::Shared {
            phase: AtomicU8::new(super::super::OPENING),
            stop: std::sync::atomic::AtomicBool::new(false),
            fault: AtomicU8::new(super::super::NO_FAULT),
            terminal: AtomicU8::new(0),
            control_wake: crate::WakeSignal::new(),
        });
        let waiter_shared = Arc::clone(&shared);
        let entered = Arc::new(Barrier::new(2));
        let waiter_entered = Arc::clone(&entered);
        let waiter = thread::spawn(move || {
            let seen = waiter_shared.control_snapshot();
            waiter_entered.wait();
            let started = Instant::now();
            waiter_shared.wait_control_since(seen, Duration::from_millis(500));
            started.elapsed()
        });
        entered.wait();
        let notify_at = Instant::now();
        shared
            .stop
            .store(true, std::sync::atomic::Ordering::Release);
        shared.notify_control();
        let waited = waiter.join().unwrap();
        assert!(
            waited < Duration::from_millis(100) && notify_at.elapsed() < Duration::from_millis(50),
            "expected immediate input control_wake wakeup, waited={waited:?}"
        );

        // Full InputCapture path: stop wakes write_input_take cleanly and promptly.
        let temp = Temp::new();
        let (_, input) = rtrb::RingBuffer::new(super::super::PACKETS);
        let shared = Arc::new(super::super::Shared {
            phase: AtomicU8::new(super::super::OPENING),
            stop: std::sync::atomic::AtomicBool::new(false),
            fault: AtomicU8::new(super::super::NO_FAULT),
            terminal: AtomicU8::new(0),
            control_wake: crate::WakeSignal::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::spawn(move || {
            while !worker_shared
                .stop
                .load(std::sync::atomic::Ordering::Acquire)
            {
                thread::park_timeout(Duration::from_millis(5));
            }
            worker_shared.terminal.store(
                super::super::NO_FAULT + 1,
                std::sync::atomic::Ordering::Release,
            );
            worker_shared
                .phase
                .store(super::super::FINISHED, std::sync::atomic::Ordering::Release);
            worker_shared.notify_control();
        });
        let (_err_tx, error) = mpsc::sync_channel(1);
        let capture = InputCapture {
            worker: super::super::CaptureWorker {
                shared,
                handle: worker,
                error,
            },
            id: format!("{}:test-input", cpal::default_host().id())
                .parse()
                .unwrap(),
            config: super::super::InputConfig {
                sample_rate: 48_000,
                channels: 1,
            },
            input,
            prefetched: None,
            preroll_frames: 0,
            recording_ready: None,
        };
        let stop = capture.stop_handle_on_control();
        let stop_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(2));
            stop.stop_on_control();
        });
        let started = Instant::now();
        let take = write_input_take(capture, &temp.0).unwrap();
        let elapsed = started.elapsed();
        stop_thread.join().unwrap();
        assert!(matches!(take.end, InputTakeEnd::Empty));
        assert!(
            elapsed < Duration::from_millis(100),
            "write_input_take stop wakeup lingered: {elapsed:?}"
        );
    }
}
