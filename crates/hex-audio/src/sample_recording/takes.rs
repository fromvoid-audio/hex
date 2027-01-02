//! Off-callback WAV sink. A new directory reserves the take's namespace. Each
//! successful write advances all files together. A write failure preserves the
//! last common prefix, which is finalized as a readable interrupted take.

use super::{End, FRAMES, LiveWaveform, Reader, Source, TakeWaveform, TimingSpan, timing};
use std::{
    fs::OpenOptions,
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub mod recovery;
pub(crate) mod scene;
pub use scene::spawn_scene_writer;

pub(crate) const HEADER: u64 = 44;
pub(crate) const FRAME_BYTES: u64 = 8;
fn file_bytes(frames: u64) -> Option<u64> {
    frames
        .checked_mul(FRAME_BYTES)?
        .checked_add(HEADER + recovery::RECEIPT_BYTES)
}

/// Upper bound for one stereo Arrangement WAV with its recovery receipt.
/// Disk space can change, and an interrupted device can shorten the take.
pub fn arrangement_file_frames(available: u64) -> u64 {
    let audio_bytes = available.saturating_sub(HEADER + recovery::RECEIPT_BYTES);
    (audio_bytes / FRAME_BYTES).min(MAX_FRAMES)
}

/// Space reserved by admission for one open-ended stereo recording.
pub fn console_file_bytes(rate: u32) -> Option<u64> {
    if !(1..=hex_lattice_contract::MAX_DEVICE_SAMPLE_RATE).contains(&rate) {
        return None;
    }
    file_bytes(super::console::audio_frames(rate)? as u64)
}

pub(crate) const MAX_FRAMES: u64 = (u32::MAX as u64 - (HEADER - 8)) / FRAME_BYTES;

#[derive(Clone, Debug)]
pub struct Take {
    pub source: Source,
    pub path: PathBuf,
    pub frames: u64,
    pub sample_rate: u32,
    /// Original playing spans in this recorder session. Gaps indicate
    /// unknown musical time, such as audio recorded while stopped.
    pub timing: Arc<[TimingSpan]>,
}

#[derive(Debug)]
pub struct Takes {
    pub takes: Vec<Take>,
    pub end: End,
    /// A sink write failed or the WAV size limit was reached. Each returned
    /// take still contains the same verified-length prefix.
    pub write_error: Option<io::Error>,
}

/// Structured failure from writing a sample take batch inside a storage root.
#[derive(Debug)]
pub enum TakeWriteError {
    /// Storage root could not be resolved or created.
    Storage(String),
    /// Writing inside `directory` failed; any partial files remain recoverable there.
    Io {
        directory: PathBuf,
        error: io::Error,
    },
}

/// Ensure `root` exists and invoke `write` against the new child take directory.
pub fn write_take_in_root(
    root: Result<PathBuf, String>,
    dir_name: &str,
    write: impl FnOnce(&Path) -> io::Result<Takes>,
) -> Result<Takes, TakeWriteError> {
    let root = root.map_err(TakeWriteError::Storage)?;
    std::fs::create_dir_all(&root).map_err(|error| TakeWriteError::Storage(error.to_string()))?;
    let directory = root.join(dir_name);
    write(&directory).map_err(|error| TakeWriteError::Io { directory, error })
}

/// Owned background worker handle writing sample takes to WAV files.
pub struct TakeWriteJob {
    preview: LiveWaveform,
    scene: Vec<(u64, LiveWaveform)>,
    scene_stop: Option<crate::input_capture::InputStop>,
    preview_source: Option<Source>,
    result: Receiver<Result<Takes, TakeWriteError>>,
    handle: Option<JoinHandle<()>>,
    stop: Option<(Arc<std::sync::atomic::AtomicU8>, Arc<crate::WakeSignal>)>,
}

impl TakeWriteJob {
    /// A synthetic output can run seconds of device time before the file
    /// worker has even run. Only the test driver waits for this transition.
    #[cfg(feature = "worker-test-support")]
    pub fn waiting_for_sink(&self) -> bool {
        self.stop.as_ref().is_some_and(|(state, _)| {
            state.load(std::sync::atomic::Ordering::Acquire) == super::PENDING
        })
    }

    /// The last file written is also the first row in the recorder's take list.
    pub fn preview_source(&self) -> Option<Source> {
        self.preview_source
    }

    pub fn waveform(&self) -> Option<Arc<TakeWaveform>> {
        self.preview.snapshot()
    }

    /// Independent, bounded peaks for a confirmed track in an armed scene.
    pub fn waveform_for(&self, track: u64) -> Option<Arc<TakeWaveform>> {
        if self.preview_source == Some(Source::Track(track)) {
            return self.waveform();
        }
        self.scene.iter().find(|(id, _)| *id == track)?.1.snapshot()
    }

    /// Signal this take only, even if the output has since been replaced.
    pub fn request_stop(&self) {
        if let Some(input) = &self.scene_stop {
            input.stop_on_control();
        }
        if let Some((state, wake)) = &self.stop {
            super::request_stop(state);
            wake.notify();
        }
    }

    /// Poll for writer completion without blocking. Reaps the worker thread once complete.
    pub fn try_recv(&mut self) -> Result<Result<Takes, TakeWriteError>, TryRecvError> {
        let received = self.result.try_recv();
        if !matches!(received, Err(TryRecvError::Empty)) {
            let _ = crate::join_bounded(&mut self.handle, Duration::ZERO);
        }
        received
    }

    /// Wait up to `timeout` for the writer thread to finish and join cleanly.
    /// Callers should stop the paired sample-recording control before calling this.
    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        crate::join_bounded(&mut self.handle, timeout)
    }

    #[cfg(any(test, feature = "worker-test-support"))]
    pub fn from_test_receiver(result: Receiver<Result<Takes, TakeWriteError>>) -> Self {
        Self {
            preview: LiveWaveform::default(),
            scene: Vec::new(),
            scene_stop: None,
            preview_source: None,
            result,
            handle: None,
            stop: None,
        }
    }
}

impl Drop for TakeWriteJob {
    fn drop(&mut self) {
        if self.scene_stop.is_some() {
            self.request_stop();
        }
        let _ = crate::join_bounded(&mut self.handle, Duration::ZERO);
    }
}

impl Reader {
    /// Worker only. Check the full stereo loop reserve before admitting
    /// packets. Free space can still change while writing the take.
    pub(crate) fn prepare_recording_root(&self, root: PathBuf) -> Result<PathBuf, String> {
        let root = self.recording_root(root, hex_stream::recording_space)?;
        self.reserve_console_audio()
            .map_err(|error| error.to_string())?;
        Ok(root)
    }

    fn recording_root(
        &self,
        root: PathBuf,
        available: impl FnOnce(&Path) -> io::Result<u64>,
    ) -> Result<PathBuf, String> {
        let Some(take) = self.console.as_ref() else {
            return Ok(root);
        };
        // A physical input uses a timing-only output reader with no taps.
        // Its input worker writes one stereo file.
        let files = (self.sources().len() + self.scene_inputs.len()).max(1) as u64;
        let need = file_bytes(take.reserved_audio_frames())
            .and_then(|bytes| bytes.checked_mul(files))
            .ok_or("recording is too large for this volume")?;
        let free = available(&root).map_err(|error| {
            format!("cannot check recording space · check the project folder · {error}")
        })?;
        if free < need {
            const MIB: u64 = 1024 * 1024;
            return Err(format!(
                "free space for recording · {} MiB needed · {} MiB available",
                need.div_ceil(MIB),
                free / MIB
            ));
        }
        Ok(root)
    }
}

/// Spawn the off-UI worker thread that resolves storage root, creates it if needed,
/// and drains `reader` into immutable WAV files inside `root/<dir_name>`.
pub fn spawn_take_writer(
    reader: Reader,
    resolve_root: impl FnOnce() -> Result<PathBuf, String> + Send + 'static,
    dir_name: String,
) -> io::Result<TakeWriteJob> {
    let (complete, result) = mpsc::sync_channel(1);
    let preview = LiveWaveform::default();
    let preview_source = reader.sources().last().copied();
    let publishing = preview.clone();
    let stop = Some((Arc::clone(&reader.state), Arc::clone(&reader.wake)));
    let handle = thread::Builder::new()
        .name("hex-sample-takes".into())
        .spawn(move || {
            let root = resolve_root().and_then(|root| reader.prepare_recording_root(root));
            let outcome = write_take_in_root(root, &dir_name, |directory| {
                write_takes_with_preview(reader, directory, Some(&publishing))
            });
            let _ = complete.send(outcome);
        })?;
    Ok(TakeWriteJob {
        preview,
        scene: Vec::new(),
        scene_stop: None,
        preview_source,
        result,
        handle: Some(handle),
        stop,
    })
}

/// Run on a recording worker, with a dedicated directory that must not exist.
/// The caller can Stop through the paired control endpoint. If preparation or
/// finalization fails, the newly created directory remains available for
/// recovery and no earlier take is modified.
pub fn write_takes(reader: Reader, directory: &Path) -> io::Result<Takes> {
    write_takes_with_preview(reader, directory, None)
}

// The audio in this packet may belong to a previous beat, packet or loop.
// Map against the retained recording clock, leaving the raw file untouched.
fn preview_input(
    preview: &LiveWaveform,
    samples: &[[f32; 2]],
    written: u64,
    delay: u64,
    timing: &[TimingSpan],
) {
    let end = written + samples.len() as u64;
    let first = timing.partition_point(|span| span.take_end + delay <= written);
    for span in &timing[first..] {
        let start = span.take_start + delay;
        if start >= end {
            break;
        }
        let left = start.max(written);
        let right = (span.take_end + delay).min(end);
        let part = &samples[(left - written) as usize..(right - written) as usize];
        preview.append_at(span.timeline_start + (left - start), part);
    }
}

fn write_takes_with_preview(
    reader: Reader,
    directory: &Path,
    preview: Option<&LiveWaveform>,
) -> io::Result<Takes> {
    write_bounded(reader, directory, preview, timing::MAX_SPANS)
}

fn write_bounded(
    mut reader: Reader,
    directory: &Path,
    preview: Option<&LiveWaveform>,
    timing_limit: usize,
) -> io::Result<Takes> {
    if !reader.scene_inputs.is_empty() {
        reader.abort_scene();
        return Err(io::Error::other("this scene requires an interface writer"));
    }
    std::fs::create_dir(directory)?;
    let rate = reader.sample_rate();
    let mut files = Vec::with_capacity(reader.sources().len());
    for &source in reader.sources() {
        let name = match source {
            Source::Track(id) => format!("track-{id}.wav"),
            Source::Return(id) => format!("return-{}.wav", id.value()),
            Source::Main => "main.wav".into(),
        };
        let path = directory.join(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        write_open_header(&mut file, rate)?;
        let file = recovery::TakeFile::new(
            file,
            &path,
            rate,
            Some(source),
            reader.console.as_ref(),
            reader.input_offset,
        )?;
        let sink = super::live_writer::Sink::new(file, reader.console.as_ref())?;
        files.push((source, path, sink));
    }
    reader.ready();
    // A Console clip plays the complete file from zero, across any loop wraps.
    let follow_arrangement = !reader.input_gains.is_empty() && reader.console.is_none();
    let input_offset = reader.input_offset;
    let mut written: u64 = 0;
    let mut timing_index = Vec::new();
    let mut write_error = None;
    let mut encoded = [0; FRAMES * FRAME_BYTES as usize];
    let end = loop {
        let seen = reader.wake_generation();
        let terminal = reader.drain_with_timing(|frames, _, pcm, clock| {
            if write_error.is_some() {
                return;
            }
            let Some(end) = written.checked_add(frames as u64) else {
                write_error = Some(io::Error::other(
                    "sample recording exceeded the WAV size limit",
                ));
                return;
            };
            if end > MAX_FRAMES {
                write_error = Some(io::Error::other(
                    "sample recording exceeded the WAV size limit",
                ));
                return;
            }
            for (layer, (_, _, sink)) in files.iter_mut().enumerate() {
                let Some(samples) = Reader::source_frames(pcm, frames, layer) else {
                    write_error = Some(io::Error::other("sample recording packet is incomplete"));
                    return;
                };
                let result = sink.submit(written, samples, |file| {
                    file.timeline(clock.first().map(|span| span.timeline_start));
                    let bytes = encode_frames(samples, &mut encoded);
                    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
                    {
                        write_fault::packet(file, layer, written, bytes)
                    }
                    #[cfg(not(all(test, target_os = "macos", target_arch = "aarch64")))]
                    {
                        file.write_all(bytes)
                    }
                });
                if let Err(error) = result {
                    write_error = Some(error);
                    return;
                }
            }
            let previous_len = timing_index.len();
            let previous_last = timing_index.last().copied();
            for span in clock {
                if !timing::append(
                    &mut timing_index,
                    TimingSpan {
                        take_start: written + span.take_start,
                        take_end: written + span.take_end,
                        ..*span
                    },
                    timing_limit,
                ) {
                    // A coalesced first span can already have extended the
                    // previous packet. Roll it back along with any new entries.
                    timing_index.truncate(previous_len);
                    if let (Some(last), Some(original)) = (timing_index.last_mut(), previous_last) {
                        *last = original;
                    }
                    write_error = Some(io::Error::other("recording timing index full"));
                    return;
                }
            }
            // Console previews follow confirmed samples even while disk is behind.
            if let Some(preview) = preview
                && let Some(layer) = files.len().checked_sub(1)
                && let Some(samples) = Reader::source_frames(pcm, frames, layer)
            {
                if follow_arrangement {
                    preview_input(preview, samples, written, input_offset, &timing_index);
                } else {
                    preview.append(samples);
                }
            }
            written = end;
        });
        // A terminal confirms production, but the last queued write can still fail.
        if write_error.is_some() {
            reader.stop();
            break End::StorageFailed;
        }
        if let Some(end) = terminal {
            break end;
        }
        reader.wait_for_activity(seen, Duration::from_millis(1));
    };
    if reader.scene_owner.is_some()
        && (end != End::Stopped
            || written == 0
            || reader.console.as_ref().and_then(|take| take.length()) != Some(written))
    {
        reader.abort_scene();
        write_error.get_or_insert_with(|| {
            io::Error::other("scene print did not reach its confirmed finish")
        });
    }
    let mut finished = Vec::with_capacity(files.len());
    let mut end = end;
    for (source, path, sink) in files {
        let (file, saved, result) = sink.finish(written)?;
        if let Err(error) = result {
            written = written.min(saved);
            write_error = Some(error);
            end = End::StorageFailed;
        }
        finished.push((source, path, file));
    }
    timing_index.retain(|span| span.take_start < written);
    if let Some(last) = timing_index.last_mut() {
        last.take_end = last.take_end.min(written);
    }
    let timing: Arc<[TimingSpan]> = timing_index.into();
    let mut takes = Vec::with_capacity(finished.len());
    let mut failure = None;
    for (source, path, mut file) in finished {
        // One failed header or sync must not strand sibling PCM behind empty headers.
        if let Err(error) = finalize(&mut file, rate, written) {
            failure.get_or_insert(error);
            continue;
        }
        if written == 0 {
            recovery::clear(&path)?;
        } else {
            takes.push(Take {
                source,
                path,
                frames: written,
                sample_rate: rate,
                timing: timing.clone(),
            });
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }
    if end == End::Stopped && write_error.is_none() {
        for take in &takes {
            recovery::clear(&take.path)?;
        }
    }
    Ok(Takes {
        takes,
        end,
        write_error,
    })
}

/// Pack a validated stereo block into the caller's packet-sized scratch space.
pub(crate) fn encode_frames<'a>(frames: &[[f32; 2]], scratch: &'a mut [u8]) -> &'a [u8] {
    let bytes = &mut scratch[..std::mem::size_of_val(frames)];
    for (out, sample) in bytes.chunks_exact_mut(4).zip(frames.as_flattened()) {
        out.copy_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn finalize(file: &mut recovery::TakeFile, rate: u32, written: u64) -> io::Result<()> {
    // Preserve the WAV close attempt even when the checkpoint disk is full.
    let journal = file.finish_data(written);
    let file = &mut file.wav;
    let len = written
        .checked_mul(FRAME_BYTES)
        .and_then(|bytes| HEADER.checked_add(bytes))
        .ok_or_else(|| io::Error::other("invalid sample recording WAV size"))?;
    file.set_len(len)?;
    file.seek(SeekFrom::Start(0))?;
    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    write_fault::finalize_header(file, rate, written)?;
    #[cfg(not(all(test, target_os = "macos", target_arch = "aarch64")))]
    write_header(file, rate, written)?;
    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    write_fault::finalize_sync(file)?;
    #[cfg(not(all(test, target_os = "macos", target_arch = "aarch64")))]
    file.sync_all()?;
    journal
}

// The fault is armed on the recording worker, never on the audio callback.
#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
pub(super) mod write_fault {
    use super::write_header;
    use std::{
        cell::Cell,
        fs::File,
        io::{self, Write},
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(in crate::sample_recording) enum Mode {
        None,
        PacketOnce,
        PacketThenHeaderEnospc,
        PacketThenSyncEnospc,
    }

    thread_local! { static MODE: Cell<Mode> = const { Cell::new(Mode::None) }; }

    pub(in crate::sample_recording) fn arm() {
        MODE.with(|mode| mode.set(Mode::PacketOnce));
    }

    pub(in crate::sample_recording) fn arm_mode(next: Mode) {
        MODE.with(|mode| mode.set(next));
    }

    pub(super) fn packet(
        file: &mut impl Write,
        layer: usize,
        written: u64,
        bytes: &[u8],
    ) -> io::Result<()> {
        let current = MODE.with(Cell::get);
        if layer == 1 && written == 64 && current != Mode::None {
            if current == Mode::PacketOnce {
                MODE.with(|mode| mode.set(Mode::None));
            }
            file.write_all(&bytes[..bytes.len() / 2])?;
            return Err(io::Error::from_raw_os_error(
                rustix::io::Errno::NOSPC.raw_os_error(),
            ));
        }
        file.write_all(bytes)
    }

    pub(super) fn finalize_header(file: &mut File, rate: u32, frames: u64) -> io::Result<()> {
        if MODE.with(Cell::get) == Mode::PacketThenHeaderEnospc {
            MODE.with(|mode| mode.set(Mode::None));
            return Err(io::Error::from_raw_os_error(
                rustix::io::Errno::NOSPC.raw_os_error(),
            ));
        }
        write_header(file, rate, frames)
    }

    pub(super) fn finalize_sync(file: &File) -> io::Result<()> {
        if MODE.with(Cell::get) == Mode::PacketThenSyncEnospc {
            MODE.with(|mode| mode.set(Mode::None));
            return Err(io::Error::from_raw_os_error(
                rustix::io::Errno::NOSPC.raw_os_error(),
            ));
        }
        file.sync_all()
    }
}

/// Until finalization the sizes signal an unfinished recording. Ordinary
/// import refuses it. Explicit WAV recovery reads only whole frames into a
/// new copy, even when the last write was interrupted in the middle of a frame.
pub(crate) fn write_open_header(file: &mut impl Write, rate: u32) -> io::Result<()> {
    write_layout(file, rate, u32::MAX, u32::MAX)
}

pub(crate) fn write_header(file: &mut impl Write, rate: u32, frames: u64) -> io::Result<()> {
    let bytes = frames
        .checked_mul(FRAME_BYTES)
        .and_then(|bytes| u32::try_from(bytes).ok())
        .ok_or_else(|| io::Error::other("invalid sample recording WAV size"))?;
    let riff_size = bytes
        .checked_add(36)
        .ok_or_else(|| io::Error::other("invalid sample recording WAV size"))?;
    write_layout(file, rate, riff_size, bytes)
}

fn write_layout(file: &mut impl Write, rate: u32, riff_size: u32, bytes: u32) -> io::Result<()> {
    let byte_rate = rate
        .checked_mul(8)
        .ok_or_else(|| io::Error::other("invalid sample recording WAV sample rate"))?;
    file.write_all(b"RIFF")?;
    file.write_all(&riff_size.to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&3u16.to_le_bytes())?; // IEEE float
    file.write_all(&2u16.to_le_bytes())?;
    file.write_all(&rate.to_le_bytes())?;
    file.write_all(&byte_rate.to_le_bytes())?;
    file.write_all(&8u16.to_le_bytes())?;
    file.write_all(&32u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&bytes.to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn routed_console_preview_keeps_the_written_mix_without_an_arrangement_clock() {
        let (mut control, mut callback) = crate::sample_recording::channel(48_000);
        let mut reader = control.start(2, &[], true).unwrap();
        reader.input_gains = Box::new([0.5]);
        control
            .arm_console(1, 1, 2, 3, None, Some(&mut reader))
            .unwrap();
        assert!(reader.ready());
        for level in [0.25, 0.75] {
            callback.begin(8);
            let (layout, stage) = callback.observation().unwrap();
            stage.observe(
                layout,
                hex_engine::ProjectSignal::Master,
                0,
                &[[level, -level]; 8],
            );
            callback.finish(true);
        }
        control.stop();
        callback.begin(0);
        let directory = crate::test_temp::unique_path("hex-console-preview");
        let preview = LiveWaveform::default();
        let batch = write_takes_with_preview(reader, &directory, Some(&preview)).unwrap();
        std::fs::remove_dir_all(directory).unwrap();
        assert_eq!(batch.takes[0].frames, 16);
        let wave = preview.snapshot().expect("the full written take");
        assert_eq!(wave.frames(), 16);
        assert_eq!(wave.extrema(0..8), Some([-0.125, 0.125]));
        assert_eq!(wave.extrema(8..16), Some([-0.375, 0.375]));
    }

    #[test]
    fn delayed_preview_follows_the_original_clock_across_packets_and_a_loop() {
        let project = hex_project::Project::new(48_000).unwrap();
        let map =
            hex_engine::PreparedTempoMap::prepare(project.tempo_map().clone(), 48_000).unwrap();
        let tempo = map.capture_tempo(0).unwrap().0;
        let timing = [
            TimingSpan {
                take_start: 0,
                take_end: 5,
                timeline_start: 100,
                tempo,
            },
            TimingSpan {
                take_start: 5,
                take_end: 12,
                timeline_start: 80,
                tempo,
            },
        ];
        let preview = LiveWaveform::default();
        preview_input(&preview, &[[0.; 2]; 4], 0, 5, &timing[..1]);
        assert!(preview.snapshot().is_none());
        preview_input(
            &preview,
            &[[0.; 2], [-0.5, 0.75], [0.; 2], [0.; 2]],
            4,
            5,
            &timing,
        );
        let first = preview.snapshot().unwrap();
        assert_eq!((first.timeline_start(), first.frames()), (Some(100), 3));
        assert_eq!(first.extrema(0..1), Some([-0.5, 0.75]));
        preview_input(
            &preview,
            &[[0.; 2], [0.; 2], [0.1, -0.8], [0.; 2]],
            8,
            5,
            &timing,
        );
        let wrapped = preview.snapshot().unwrap();
        assert_eq!((wrapped.timeline_start(), wrapped.frames()), (Some(80), 2));
        assert_eq!(wrapped.extrema(0..1), Some([-0.8, 0.1]));
    }

    #[test]
    fn unfinished_take_recovers_only_whole_frames_without_touching_the_source() {
        let path = crate::test_temp::unique_path("hex-unterminated-take");
        let frames = [[0.25, -0.5], [-0.75, 1.0]];
        let mut bytes = Vec::new();
        write_open_header(&mut bytes, 48_000).unwrap();
        bytes.extend_from_slice(encode_frames(&frames, &mut [0; 16]));
        bytes.extend_from_slice(&[1, 2, 3]);
        std::fs::write(&path, &bytes).unwrap();
        let limits = hex_media::Limits::new(8192, 512);
        let normal = hex_media::decode_wav_file(&path, limits);
        let recovered = hex_media::recover_wav_file(&path, limits);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(normal, Err(hex_media::ImportError::Truncated(_))));
        let (decoded, report) = recovered.unwrap();
        assert_eq!(decoded.audio().frames(), &frames);
        assert_eq!(report.unwrap().partial_frame_bytes, 3);
    }

    #[test]
    fn discontinuous_clock_at_the_limit_ends_on_the_last_common_packet() {
        let (mut control, mut callback) = crate::sample_recording::channel(48_000);
        let reader = control.start(1, &[], true).unwrap();
        assert!(reader.ready());
        let project = hex_project::Project::new(48_000).unwrap();
        let map =
            hex_engine::PreparedTempoMap::prepare(project.tempo_map().clone(), 48_000).unwrap();
        for start in [0, 8, 16] {
            callback.begin(8);
            let (layout, stage) = callback.observation().unwrap();
            stage.observe(
                layout,
                hex_engine::ProjectSignal::Master,
                0,
                &[[0.25; 2]; 8],
            );
            stage.observe_timing(0, start, 4, &map);
            stage.observe_timing(4, if start == 16 { 0 } else { start + 4 }, 4, &map);
            callback.finish(true);
        }
        control.stop();
        callback.begin(0);
        let directory = crate::test_temp::unique_path("hex-take-index-limit");
        let batch = write_bounded(reader, &directory, None, 1).unwrap();
        let take = &batch.takes[0];
        let decoded =
            hex_media::decode_wav_file(&take.path, hex_media::Limits::new(8192, 512)).unwrap();
        std::fs::remove_dir_all(directory).unwrap();
        assert_eq!(batch.end, End::StorageFailed);
        assert!(batch.write_error.unwrap().to_string().contains("timing"));
        assert_eq!(decoded.audio().frames(), &[[0.25; 2]; 16]);
        assert_eq!(take.frames, 16);
        assert_eq!(take.timing.len(), 1);
        assert_eq!(take.timing[0].take_end, 16);
    }

    #[test]
    fn write_header_checks_wav_size_and_byte_rate_overflow() {
        let mut ok = Vec::new();
        write_header(&mut ok, 48_000, MAX_FRAMES).unwrap();
        assert_eq!(ok.len(), HEADER as usize);

        for (rate, frames) in [
            (48_000, MAX_FRAMES + 1),
            (48_000, u64::MAX),
            (u32::MAX, 16),
            (u32::MAX / 8 + 1, 0),
        ] {
            let mut buf = Vec::new();
            assert!(
                write_header(&mut buf, rate, frames).is_err(),
                "expected overflow error for rate={rate}, frames={frames}"
            );
            assert!(buf.is_empty());
        }
    }

    #[test]
    fn arrangement_capacity_counts_stereo_frames_and_recovery_metadata() {
        for frames in [1, 48_000 * 90 * 60, MAX_FRAMES] {
            let bytes = 44 + 160 + frames * 8;
            assert_eq!(arrangement_file_frames(bytes - 1), frames - 1);
            assert_eq!(arrangement_file_frames(bytes), frames);
        }
        assert_eq!(arrangement_file_frames(0), 0);
        assert_eq!(arrangement_file_frames(u64::MAX), MAX_FRAMES);
    }
    #[test]
    fn console_storage_admission_checks_every_wav_before_accepting_input() {
        let path = crate::test_temp::unique_path("hex-missing-take-root");
        for (physical, files) in [(true, 1_u64), (false, 1), (false, 2)] {
            let (mut control, _callback) = crate::sample_recording::channel(8_000);
            let mut reader = control
                .start_inner(2, &[], !physical, None, physical.then(Default::default))
                .unwrap();
            assert_eq!(reader.sources().len(), usize::from(!physical));
            if files == 2 {
                reader.sources = Box::new([Source::Track(1), Source::Track(2)]);
            }
            // An ordinary take has no fixed Console reservation.
            assert_eq!(
                reader
                    .recording_root(path.clone(), |_| panic!("unexpected query"))
                    .unwrap(),
                path
            );
            control
                .arm_console(1, 1, 2, 3, None, Some(&mut reader))
                .unwrap();
            let bytes = (44 + 160 + (60 * 8_000 + 256) * 8) * files;
            assert_eq!(console_file_bytes(8_000).unwrap() * files, bytes);
            assert_eq!(console_file_bytes(0), None);
            assert_eq!(console_file_bytes(u32::MAX), None);
            let short = reader
                .recording_root(path.clone(), |root| {
                    assert_eq!(root, path);
                    Ok(bytes - 1)
                })
                .unwrap_err();
            assert!(short.contains("free") && short.contains("MiB"), "{short}");
            assert!(
                reader
                    .recording_root(
                        path.clone(),
                        |_| Err(io::ErrorKind::PermissionDenied.into())
                    )
                    .is_err()
            );
            assert_eq!(
                reader.recording_root(path.clone(), |_| Ok(bytes)).unwrap(),
                path
            );
            assert!(!path.exists());
            assert!(
                reader.ready(),
                "checking the volume must not start recording"
            );
        }
    }

    #[test]
    fn console_writer_declines_an_invalid_volume_before_creating_a_take() {
        let (mut control, mut callback) = crate::sample_recording::channel(8_000);
        let mut reader = control.start(1, &[], true).unwrap();
        control
            .arm_console(1, 2, 1, 3, None, Some(&mut reader))
            .unwrap();
        let occupied = crate::test_temp::unique_path("hex-occupied-take-root");
        std::fs::write(&occupied, b"preserve").unwrap();
        let root = occupied.clone();
        let mut job = spawn_take_writer(reader, move || Ok(root), "new".into()).unwrap();
        assert!(job.shutdown(Duration::from_millis(500)));
        assert!(matches!(
            job.try_recv(),
            Ok(Err(TakeWriteError::Storage(message)))
                if message.contains("cannot check recording space")
        ));
        callback.begin(4);
        callback.begin_console(1, 3, 0, true, |_| None, |_| true);
        assert!(callback.console_take().is_none());
        assert_eq!(std::fs::read(&occupied).unwrap(), b"preserve");
        std::fs::remove_file(occupied).unwrap();
    }

    #[test]
    fn spawn_take_writer_reports_root_failure_and_joins_cleanly() {
        let (mut control, mut callback) = crate::sample_recording::channel(48_000);
        let reader = control.start(1, &[], true).unwrap();
        let mut job = spawn_take_writer(
            reader,
            || Err("sample take storage is unavailable".into()),
            "take-missing-root".into(),
        )
        .unwrap();
        // Drive callback once so the capture can retire cleanly.
        callback.begin(0);
        callback.finish(true);
        assert!(job.shutdown(Duration::from_millis(500)));
        assert!(matches!(
            job.try_recv(),
            Ok(Err(TakeWriteError::Storage(message)))
                if message == "sample take storage is unavailable"
        ));
    }

    #[test]
    fn reader_wait_for_activity_wakes_immediately_on_control_stop() {
        let (mut control, _callback) = crate::sample_recording::channel(48_000);
        let reader = control.start(1, &[], true).unwrap();
        let entered = Arc::new(std::sync::Barrier::new(2));
        let waiter_entered = Arc::clone(&entered);
        let waiter = thread::spawn(move || {
            let seen = reader.wake_generation();
            waiter_entered.wait();
            let started = Instant::now();
            reader.wait_for_activity(seen, Duration::from_millis(500));
            started.elapsed()
        });
        entered.wait();
        thread::sleep(Duration::from_millis(2));
        let stop_at = Instant::now();
        control.stop();
        let waited = waiter.join().unwrap();
        let latency = stop_at.elapsed();
        assert!(
            waited < Duration::from_millis(100) && latency < Duration::from_millis(50),
            "expected immediate sample_recording wakeup on Control::stop, waited={waited:?} latency={latency:?}"
        );
    }
}
