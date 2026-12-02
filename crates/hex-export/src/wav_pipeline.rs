//! Bounded double-buffered background WAV encoder/writer for sustained Main and Stem exports.
//!
//! Overlaps PCM16/PCM24/Float32 sample encoding and buffered file writes with
//! audio rendering using two recycled stereo frame buffers (zero per-block heap
//! allocation after startup). Guarantees synchronous thread join on completion,
//! error, or cancellation (`Drop`) so no staged file descriptor escapes before
//! cleanup or atomic publication.
use crate::{ExportError, ExportFormat, FRAMES_PER_BLOCK, IO_BUFFER_BYTES, dither, format};
use hex_engine::Frame;
use std::{
    fs::File,
    io::{self, BufWriter, Write},
    sync::{
        Arc,
        atomic::{
            AtomicBool,
            Ordering::{Acquire, Release},
        },
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
};

/// Minimum frame span before spawning a background WAV writer thread so short
/// exports avoid thread-spawn overhead.
pub(crate) const MIN_PIPELINED_WAV_FRAMES: u64 = 8_192;

/// Stereo frames accumulated per handoff to the background Main/CapturedMix WAV writer.
pub(crate) const PIPELINE_CHUNK_FRAMES: usize = 16_384;

/// Stereo frames per stem accumulated per handoff to the background Stem WAV writer.
pub(crate) const STEM_PIPELINE_CHUNK_FRAMES: usize = 8_192;

/// Maximum stem count eligible for pipelined WAV writing (keeps double-buffer
/// memory bounded to `<= 2 MiB` and accounted in `control_storage_allowance`).
pub(crate) const MAX_PIPELINED_STEMS: usize = 16;

/// Upper bound on heap storage owned by one pipelined Main/CapturedMix WAV writer.
pub(crate) const fn max_main_storage_bytes() -> usize {
    2 * PIPELINE_CHUNK_FRAMES * std::mem::size_of::<Frame>()
        + FRAMES_PER_BLOCK * format::MAX_FRAME_BYTES
}

/// Upper bound on heap storage owned by one pipelined Stem WAV writer.
pub(crate) const fn max_stem_storage_bytes(stems: usize) -> usize {
    if stems == 0 || stems > MAX_PIPELINED_STEMS {
        0
    } else {
        2 * stems * STEM_PIPELINE_CHUNK_FRAMES * std::mem::size_of::<Frame>()
            + FRAMES_PER_BLOCK * format::MAX_FRAME_BYTES
    }
}

/// Sync contract shared by production `File` and `#[cfg(test)]` fault-injecting writers.
pub(crate) trait SyncFile: Write + Send + 'static {
    fn sync_file_all(&self) -> io::Result<()>;
}

impl SyncFile for File {
    fn sync_file_all(&self) -> io::Result<()> {
        self.sync_all()
    }
}

struct WavChunk {
    buf: Vec<Frame>,
    len: usize,
    position: u64,
}

/// Bounded double-buffered background writer for a single WAV stream.
pub(crate) struct PipelinedWavWriter {
    work_tx: Option<SyncSender<WavChunk>>,
    recycle_rx: Receiver<Vec<Frame>>,
    abort: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<u64, ExportError>>>,
}

impl PipelinedWavWriter {
    /// Attempt to spawn a background WAV encoder/writer owning `writer`.
    /// On thread-spawn failure, returns `Err(writer)` so the caller falls back
    /// cleanly to inline writing without losing the already-written header.
    pub(crate) fn spawn<W: SyncFile>(
        writer: BufWriter<W>,
        encoding: ExportFormat,
        quantiser: dither::Pcm16Quantiser,
    ) -> Result<(Self, Vec<Frame>), BufWriter<W>> {
        let (writer_tx, writer_rx) = mpsc::sync_channel::<BufWriter<W>>(1);
        let (work_tx, work_rx) = mpsc::sync_channel::<WavChunk>(2);
        let (recycle_tx, recycle_rx) = mpsc::channel::<Vec<Frame>>();
        let buf_a = vec![[0.0_f32; 2]; PIPELINE_CHUNK_FRAMES];
        let buf_b = vec![[0.0_f32; 2]; PIPELINE_CHUNK_FRAMES];
        if recycle_tx.send(buf_b).is_err() {
            return Err(writer);
        }
        let abort = Arc::new(AtomicBool::new(false));
        let worker_abort = Arc::clone(&abort);
        let frame_bytes = encoding.frame_bytes() as usize;
        let builder = thread::Builder::new().name("hex-export-wav-writer".to_owned());
        let handle = match builder.spawn(move || -> Result<u64, ExportError> {
            let Ok(mut writer) = writer_rx.recv() else {
                return Ok(0);
            };
            let mut clipped = 0_u64;
            let mut encoded = [0_u8; FRAMES_PER_BLOCK * format::MAX_FRAME_BYTES];
            while let Ok(chunk) = work_rx.recv() {
                if worker_abort.load(Acquire) {
                    return Ok(clipped);
                }
                let mut offset = 0_usize;
                let mut pos = chunk.position;
                while offset < chunk.len {
                    if worker_abort.load(Acquire) {
                        return Ok(clipped);
                    }
                    let count = (chunk.len - offset).min(FRAMES_PER_BLOCK);
                    let bytes = &mut encoded[..count * frame_bytes];
                    clipped += format::encode_wav_block(
                        encoding,
                        quantiser,
                        &chunk.buf[offset..offset + count],
                        pos,
                        bytes,
                    )?;
                    writer.write_all(bytes).map_err(|source| ExportError::Io {
                        operation: "write samples",
                        source,
                    })?;
                    offset += count;
                    pos = pos.wrapping_add(count as u64);
                }
                let _ = recycle_tx.send(chunk.buf);
            }
            if worker_abort.load(Acquire) {
                return Ok(clipped);
            }
            writer.flush().map_err(|source| ExportError::Io {
                operation: "flush the temporary wav",
                source,
            })?;
            writer
                .get_ref()
                .sync_file_all()
                .map_err(|source| ExportError::Io {
                    operation: "synchronize the temporary wav",
                    source,
                })?;
            Ok(clipped)
        }) {
            Ok(handle) => handle,
            Err(_) => return Err(writer),
        };
        if let Err(err) = writer_tx.send(writer) {
            abort.store(true, Release);
            drop(work_tx);
            let _ = handle.join();
            return Err(err.0);
        }
        Ok((
            Self {
                work_tx: Some(work_tx),
                recycle_rx,
                abort,
                handle: Some(handle),
            },
            buf_a,
        ))
    }

    /// Hand off a filled chunk to the background writer and return a recycled buffer.
    pub(crate) fn submit_and_recycle(
        &mut self,
        buf: Vec<Frame>,
        len: usize,
        position: u64,
    ) -> Result<Vec<Frame>, ExportError> {
        let Some(tx) = self.work_tx.as_ref() else {
            return Err(ExportError::Invalid("wav writer already closed"));
        };
        if tx.send(WavChunk { buf, len, position }).is_err() {
            return match self.join_inner() {
                Err(err) => Err(err),
                Ok(_) => Err(ExportError::Invalid("wav writer terminated unexpectedly")),
            };
        }
        match self.recycle_rx.recv() {
            Ok(next) => Ok(next),
            Err(_) => match self.join_inner() {
                Err(err) => Err(err),
                Ok(_) => Err(ExportError::Invalid("wav writer terminated unexpectedly")),
            },
        }
    }

    /// Submit a final chunk (if non-empty), close the channel, join synchronously,
    /// and return the total clipped-sample count after flush + sync.
    pub(crate) fn finish(
        mut self,
        buf: Vec<Frame>,
        len: usize,
        position: u64,
    ) -> Result<u64, ExportError> {
        if len > 0
            && let Some(tx) = self.work_tx.as_ref()
            && tx.send(WavChunk { buf, len, position }).is_err()
        {
            return self.join_inner();
        }
        self.work_tx = None;
        self.join_inner()
    }

    fn join_inner(&mut self) -> Result<u64, ExportError> {
        self.work_tx = None;
        let Some(handle) = self.handle.take() else {
            return Ok(0);
        };
        match handle.join() {
            Ok(result) => result,
            Err(_) => Err(ExportError::Invalid("wav writer thread panicked")),
        }
    }
}

impl Drop for PipelinedWavWriter {
    fn drop(&mut self) {
        self.abort.store(true, Release);
        self.work_tx = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Sink abstraction implemented by `stems::StemFilePool` so the pipelined stem
/// writer can write and sync all stems on a background thread without `Rc`/`RefCell`.
pub(crate) trait StemWavSink: Send + 'static {
    fn stem_count(&self) -> usize;
    fn write_stem_bytes(&mut self, index: usize, bytes: &[u8]) -> io::Result<()>;
    fn sync_and_close_stem(&mut self, index: usize) -> io::Result<()>;
}

/// Bounded double-buffered background writer for a WAV stem batch.
pub(crate) struct PipelinedStemWavWriter {
    work_tx: Option<SyncSender<WavChunk>>,
    recycle_rx: Receiver<Vec<Frame>>,
    abort: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<u64, ExportError>>>,
}

impl PipelinedStemWavWriter {
    /// Attempt to spawn a background WAV stem encoder/writer owning `sink`.
    /// On thread-spawn failure, returns `Err(sink)` for clean inline fallback.
    pub(crate) fn spawn<S: StemWavSink>(
        sink: S,
        encoding: ExportFormat,
        quantisers: Vec<dither::Pcm16Quantiser>,
    ) -> Result<(Self, Vec<Frame>), S> {
        let stem_count = sink.stem_count();
        let total_frames = match stem_count.checked_mul(STEM_PIPELINE_CHUNK_FRAMES) {
            Some(n) if n > 0 => n,
            _ => return Err(sink),
        };
        let (sink_tx, sink_rx) = mpsc::sync_channel::<S>(1);
        let (work_tx, work_rx) = mpsc::sync_channel::<WavChunk>(2);
        let (recycle_tx, recycle_rx) = mpsc::channel::<Vec<Frame>>();
        let buf_a = vec![[0.0_f32; 2]; total_frames];
        let buf_b = vec![[0.0_f32; 2]; total_frames];
        if recycle_tx.send(buf_b).is_err() {
            return Err(sink);
        }
        let abort = Arc::new(AtomicBool::new(false));
        let worker_abort = Arc::clone(&abort);
        let frame_bytes = encoding.frame_bytes() as usize;
        let builder = thread::Builder::new().name("hex-export-stem-writer".to_owned());
        let handle = match builder.spawn(move || -> Result<u64, ExportError> {
            let Ok(mut sink) = sink_rx.recv() else {
                return Ok(0);
            };
            let mut clipped = 0_u64;
            let mut encoded = [0_u8; FRAMES_PER_BLOCK * format::MAX_FRAME_BYTES];
            while let Ok(chunk) = work_rx.recv() {
                if worker_abort.load(Acquire) {
                    return Ok(clipped);
                }
                for (stem_idx, quantiser) in quantisers.iter().enumerate().take(stem_count) {
                    if worker_abort.load(Acquire) {
                        return Ok(clipped);
                    }
                    let base = stem_idx * STEM_PIPELINE_CHUNK_FRAMES;
                    let mut offset = 0_usize;
                    let mut pos = chunk.position;
                    while offset < chunk.len {
                        let count = (chunk.len - offset).min(FRAMES_PER_BLOCK);
                        let bytes = &mut encoded[..count * frame_bytes];
                        clipped += format::encode_wav_block(
                            encoding,
                            *quantiser,
                            &chunk.buf[base + offset..base + offset + count],
                            pos,
                            bytes,
                        )?;
                        sink.write_stem_bytes(stem_idx, bytes).map_err(|source| {
                            ExportError::Io {
                                operation: "write staged stem samples",
                                source,
                            }
                        })?;
                        offset += count;
                        pos = pos.wrapping_add(count as u64);
                    }
                }
                let _ = recycle_tx.send(chunk.buf);
            }
            if worker_abort.load(Acquire) {
                return Ok(clipped);
            }
            for stem_idx in 0..stem_count {
                if worker_abort.load(Acquire) {
                    return Ok(clipped);
                }
                sink.sync_and_close_stem(stem_idx)
                    .map_err(|source| ExportError::Io {
                        operation: "synchronize a staged stem",
                        source,
                    })?;
            }
            Ok(clipped)
        }) {
            Ok(handle) => handle,
            Err(_) => return Err(sink),
        };
        if let Err(err) = sink_tx.send(sink) {
            abort.store(true, Release);
            drop(work_tx);
            let _ = handle.join();
            return Err(err.0);
        }
        Ok((
            Self {
                work_tx: Some(work_tx),
                recycle_rx,
                abort,
                handle: Some(handle),
            },
            buf_a,
        ))
    }

    pub(crate) fn submit_and_recycle(
        &mut self,
        buf: Vec<Frame>,
        len: usize,
        position: u64,
    ) -> Result<Vec<Frame>, ExportError> {
        let Some(tx) = self.work_tx.as_ref() else {
            return Err(ExportError::Invalid("stem wav writer already closed"));
        };
        if tx.send(WavChunk { buf, len, position }).is_err() {
            return match self.join_inner() {
                Err(err) => Err(err),
                Ok(_) => Err(ExportError::Invalid(
                    "stem wav writer terminated unexpectedly",
                )),
            };
        }
        match self.recycle_rx.recv() {
            Ok(next) => Ok(next),
            Err(_) => match self.join_inner() {
                Err(err) => Err(err),
                Ok(_) => Err(ExportError::Invalid(
                    "stem wav writer terminated unexpectedly",
                )),
            },
        }
    }

    pub(crate) fn finish(
        mut self,
        buf: Vec<Frame>,
        len: usize,
        position: u64,
    ) -> Result<u64, ExportError> {
        if len > 0
            && let Some(tx) = self.work_tx.as_ref()
            && tx.send(WavChunk { buf, len, position }).is_err()
        {
            return self.join_inner();
        }
        self.work_tx = None;
        self.join_inner()
    }

    fn join_inner(&mut self) -> Result<u64, ExportError> {
        self.work_tx = None;
        let Some(handle) = self.handle.take() else {
            return Ok(0);
        };
        match handle.join() {
            Ok(result) => result,
            Err(_) => Err(ExportError::Invalid("stem wav writer thread panicked")),
        }
    }
}

impl Drop for PipelinedStemWavWriter {
    fn drop(&mut self) {
        self.abort.store(true, Release);
        self.work_tx = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Helper to construct a `BufWriter` sized to `IO_BUFFER_BYTES` for pipelined WAV writes.
pub(crate) fn buffered_wav_writer<W: SyncFile>(file: W) -> BufWriter<W> {
    BufWriter::with_capacity(IO_BUFFER_BYTES, file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MemorySyncFile {
        bytes: Arc<Mutex<Vec<u8>>>,
        synced: Arc<AtomicBool>,
        fail_after: Option<usize>,
        written: usize,
    }

    impl Write for MemorySyncFile {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(limit) = self.fail_after
                && self.written >= limit
            {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "injected error"));
            }
            let take = self
                .fail_after
                .map_or(buf.len(), |limit| buf.len().min(limit - self.written));
            self.bytes
                .lock()
                .map_err(|_| io::Error::other("poisoned"))?
                .extend_from_slice(&buf[..take]);
            self.written += take;
            Ok(take)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl SyncFile for MemorySyncFile {
        fn sync_file_all(&self) -> io::Result<()> {
            self.synced.store(true, Release);
            Ok(())
        }
    }

    #[test]
    fn pipelined_wav_writer_matches_inline_encoding_and_syncs_on_finish() {
        let total_frames = PIPELINE_CHUNK_FRAMES + 300;
        let input: Vec<Frame> = (0..total_frames)
            .map(|i| {
                let x = (i as f32 * 0.013).sin();
                [x * 1.15, -x * 0.6]
            })
            .collect();
        let quantiser = dither::Pcm16Quantiser::main();
        let start_pos = 123_u64;

        let mut expected_bytes = Vec::new();
        let mut expected_clipped = 0_u64;
        let mut encoded = [0_u8; FRAMES_PER_BLOCK * format::MAX_FRAME_BYTES];
        let mut offset = 0;
        while offset < total_frames {
            let count = (total_frames - offset).min(FRAMES_PER_BLOCK);
            let slice = &mut encoded[..count * 4];
            expected_clipped += format::encode_wav_block(
                ExportFormat::Pcm16,
                quantiser,
                &input[offset..offset + count],
                start_pos + offset as u64,
                slice,
            )
            .unwrap();
            expected_bytes.extend_from_slice(slice);
            offset += count;
        }

        let captured = Arc::new(Mutex::new(Vec::new()));
        let synced = Arc::new(AtomicBool::new(false));
        let sink = MemorySyncFile {
            bytes: Arc::clone(&captured),
            synced: Arc::clone(&synced),
            fail_after: None,
            written: 0,
        };
        let (mut writer, mut chunk) =
            PipelinedWavWriter::spawn(buffered_wav_writer(sink), ExportFormat::Pcm16, quantiser)
                .ok()
                .expect("spawn pipelined wav writer");

        let mut chunk_used = 0;
        let mut chunk_start = start_pos;
        let mut cursor = 0;
        while cursor < total_frames {
            let count = (total_frames - cursor).min(FRAMES_PER_BLOCK);
            if chunk_used + count > PIPELINE_CHUNK_FRAMES {
                chunk = writer
                    .submit_and_recycle(chunk, chunk_used, chunk_start)
                    .unwrap();
                chunk_start += chunk_used as u64;
                chunk_used = 0;
            }
            chunk[chunk_used..chunk_used + count].copy_from_slice(&input[cursor..cursor + count]);
            chunk_used += count;
            cursor += count;
        }
        let clipped = writer.finish(chunk, chunk_used, chunk_start).unwrap();
        assert_eq!(clipped, expected_clipped);
        assert!(synced.load(Acquire));
        assert_eq!(*captured.lock().unwrap(), expected_bytes);
    }

    #[test]
    fn pipelined_wav_writer_propagates_io_errors_and_aborts_cleanly_on_drop() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let synced = Arc::new(AtomicBool::new(false));
        let sink = MemorySyncFile {
            bytes: Arc::clone(&captured),
            synced: Arc::clone(&synced),
            fail_after: Some(64),
            written: 0,
        };
        let (writer, chunk) = PipelinedWavWriter::spawn(
            buffered_wav_writer(sink),
            ExportFormat::Pcm16,
            dither::Pcm16Quantiser::main(),
        )
        .ok()
        .expect("spawn failing writer");
        let err = writer.finish(chunk, 256, 0).unwrap_err();
        assert!(matches!(err, ExportError::Io { .. }));
        assert!(!synced.load(Acquire));

        let synced_drop = Arc::new(AtomicBool::new(false));
        let sink_drop = MemorySyncFile {
            bytes: Arc::new(Mutex::new(Vec::new())),
            synced: Arc::clone(&synced_drop),
            fail_after: None,
            written: 0,
        };
        let (writer_drop, _chunk) = PipelinedWavWriter::spawn(
            buffered_wav_writer(sink_drop),
            ExportFormat::Pcm16,
            dither::Pcm16Quantiser::main(),
        )
        .ok()
        .expect("spawn aborted writer");
        drop(writer_drop);
        assert!(!synced_drop.load(Acquire));
    }

    #[test]
    fn pipelined_stem_wav_writer_matches_inline_and_syncs_every_stem() {
        struct MemoryStemSink {
            stems: Arc<Mutex<Vec<Vec<u8>>>>,
            synced: Arc<Mutex<Vec<bool>>>,
        }
        impl StemWavSink for MemoryStemSink {
            fn stem_count(&self) -> usize {
                self.stems.lock().unwrap().len()
            }
            fn write_stem_bytes(&mut self, index: usize, bytes: &[u8]) -> io::Result<()> {
                self.stems.lock().unwrap()[index].extend_from_slice(bytes);
                Ok(())
            }
            fn sync_and_close_stem(&mut self, index: usize) -> io::Result<()> {
                self.synced.lock().unwrap()[index] = true;
                Ok(())
            }
        }

        let total_frames = STEM_PIPELINE_CHUNK_FRAMES + 200;
        let quantisers = vec![
            dither::Pcm16Quantiser::main(),
            dither::Pcm16Quantiser::main(),
        ];
        let inputs: Vec<Vec<Frame>> = (0..2)
            .map(|s| {
                (0..total_frames)
                    .map(|i| {
                        let x = ((i as f32) * (0.01 + s as f32 * 0.007)).sin();
                        [x * 0.8, -x * 1.1]
                    })
                    .collect()
            })
            .collect();

        let mut expected = vec![Vec::new(), Vec::new()];
        let mut expected_clipped = 0_u64;
        let mut enc = [0_u8; FRAMES_PER_BLOCK * format::MAX_FRAME_BYTES];
        for (s, q) in quantisers.iter().enumerate() {
            let mut off = 0;
            while off < total_frames {
                let n = (total_frames - off).min(FRAMES_PER_BLOCK);
                let slice = &mut enc[..n * 4];
                expected_clipped += format::encode_wav_block(
                    ExportFormat::Pcm16,
                    *q,
                    &inputs[s][off..off + n],
                    off as u64,
                    slice,
                )
                .unwrap();
                expected[s].extend_from_slice(slice);
                off += n;
            }
        }

        let stems = Arc::new(Mutex::new(vec![Vec::new(), Vec::new()]));
        let synced = Arc::new(Mutex::new(vec![false, false]));
        let sink = MemoryStemSink {
            stems: Arc::clone(&stems),
            synced: Arc::clone(&synced),
        };
        let (mut writer, mut chunk) =
            PipelinedStemWavWriter::spawn(sink, ExportFormat::Pcm16, quantisers)
                .ok()
                .expect("spawn stem writer");
        let mut used = 0;
        let mut start_pos = 0_u64;
        let mut cursor = 0;
        while cursor < total_frames {
            let n = (total_frames - cursor).min(FRAMES_PER_BLOCK);
            if used + n > STEM_PIPELINE_CHUNK_FRAMES {
                chunk = writer.submit_and_recycle(chunk, used, start_pos).unwrap();
                start_pos += used as u64;
                used = 0;
            }
            for (s, input) in inputs.iter().enumerate() {
                let base = s * STEM_PIPELINE_CHUNK_FRAMES;
                chunk[base + used..base + used + n].copy_from_slice(&input[cursor..cursor + n]);
            }
            used += n;
            cursor += n;
        }
        let clipped = writer.finish(chunk, used, start_pos).unwrap();
        assert_eq!(clipped, expected_clipped);
        assert_eq!(*synced.lock().unwrap(), vec![true, true]);
        assert_eq!(*stems.lock().unwrap(), expected);
    }
}
