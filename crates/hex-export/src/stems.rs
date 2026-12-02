//! One-pass capture and exclusive publication of a new batch directory.
use super::*;
use hex_engine::{Frame, OutputCapture, OutputCaptureId};
use std::{cell::RefCell, io::Seek, rc::Rc, sync::OnceLock};

/// Upper bound on simultaneously open stem `File` handles during a batch export,
/// kept well below macOS's default soft `RLIMIT_NOFILE = 256` even when
/// exporting up to `hex_engine::MAX_OUTPUT_CAPTURES` (272) stems.
const MAX_OPEN_STEM_FILES: usize = 64;

/// Selection count is already bounded by MAX_OUTPUT_CAPTURES.
pub(super) fn pool_storage_bound(count: usize) -> usize {
    count.min(MAX_OPEN_STEM_FILES) * IO_BUFFER_BYTES
        + count
            * (std::mem::size_of::<StemFileSlot>()
                + std::mem::size_of::<StagedStem>()
                + std::mem::size_of::<OnceLock<ClosedStem>>()
                + 2 * std::mem::size_of::<usize>() // shared stamp reference counts
                + std::mem::size_of::<Vec<u8>>()
                + std::mem::size_of::<PooledStemWriter>())
}

pub(super) fn flac_storage_per_stem(frames: u64) -> usize {
    hex_media::FlacStreamWriter::<PooledStemWriter>::stereo_storage_bound(frames)
}

enum ClosedStem {
    Finalized(fs::Metadata),
    Unfinished(fs::Metadata),
}
impl ClosedStem {
    fn metadata(&self) -> &fs::Metadata {
        match self {
            Self::Finalized(m) | Self::Unfinished(m) => m,
        }
    }
}

struct StemFileSlot {
    path: PathBuf,
    pos: u64,
    writer: Option<BufWriter<File>>,
    evicted: Option<fs::Metadata>,
    closed: Arc<OnceLock<ClosedStem>>,
    last_use: u64,
}

impl Drop for StemFileSlot {
    fn drop(&mut self) {
        // The WAV worker joins before staging cleanup. Preserve the last
        // known metadata if it exits with a stem still evicted.
        if let Some(before) = self.evicted.take() {
            let _ = self.closed.set(ClosedStem::Unfinished(before));
        }
    }
}

struct StemFilePool {
    slots: Vec<StemFileSlot>,
    // Above the handle cap, buffer encoded bytes by stem rather than by open file.
    // Eviction can then close a file without flushing a tiny partial block.
    pending: Vec<Vec<u8>>,
    open_count: usize,
    max_open: usize,
    peak_open: usize,
    tick: u64,
}

impl StemFilePool {
    fn new(max_open: usize) -> Self {
        Self {
            slots: Vec::new(),
            pending: Vec::new(),
            open_count: 0,
            max_open: max_open.max(1),
            peak_open: 0,
            tick: 0,
        }
    }

    fn for_batch(max_open: usize, stems: usize) -> Self {
        let mut pool = Self::new(max_open);
        pool.slots.reserve_exact(stems);
        if stems > pool.max_open {
            let capacity = IO_BUFFER_BYTES * pool.max_open / stems;
            pool.pending = (0..stems).map(|_| Vec::with_capacity(capacity)).collect();
        }
        pool
    }

    fn writer_capacity(&self) -> usize {
        if self.pending.is_empty() {
            IO_BUFFER_BYTES
        } else {
            0
        }
    }

    fn write_buffered(&mut self, index: usize, bytes: &[u8]) -> io::Result<()> {
        if self.pending.is_empty() {
            return self.write_all_slot(index, bytes);
        }
        let pending = &self.pending[index];
        if bytes.len() > pending.capacity() - pending.len() {
            self.flush_pending(index)?;
        }
        let pending = &mut self.pending[index];
        if bytes.len() > pending.capacity() {
            return self.write_all_slot(index, bytes);
        }
        pending.extend_from_slice(bytes);
        Ok(())
    }

    fn flush_pending(&mut self, index: usize) -> io::Result<()> {
        if self.pending.is_empty() || self.pending[index].is_empty() {
            return Ok(());
        }
        let mut bytes = std::mem::take(&mut self.pending[index]);
        self.write_all_slot(index, &bytes)?;
        bytes.clear();
        self.pending[index] = bytes;
        Ok(())
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn evict_lru(&mut self) -> io::Result<()> {
        let Some((evict_idx, _)) = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.writer.is_some())
            .min_by_key(|(_, slot)| slot.last_use)
        else {
            return Ok(());
        };
        if let Some(mut writer) = self.slots[evict_idx].writer.take() {
            self.open_count = self.open_count.saturating_sub(1);
            writer.flush()?;
            self.slots[evict_idx].evicted = Some(writer.get_ref().metadata()?);
        }
        Ok(())
    }

    fn create_slot(&mut self, path: PathBuf) -> io::Result<usize> {
        if self.open_count >= self.max_open {
            self.evict_lru()?;
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let tick = self.next_tick();
        let index = self.slots.len();
        self.slots.push(StemFileSlot {
            path,
            pos: 0,
            writer: Some(BufWriter::with_capacity(self.writer_capacity(), file)),
            evicted: None,
            closed: Arc::default(),
            last_use: tick,
        });
        self.open_count += 1;
        self.peak_open = self.peak_open.max(self.open_count);
        Ok(index)
    }

    fn stage_slot(
        &mut self,
        staging: &mut Staging,
        path: PathBuf,
        expected_len: u64,
    ) -> io::Result<usize> {
        let index = self.create_slot(path.clone())?;
        let writer = self.slots[index].writer.as_ref().expect("new stem is open");
        let metadata = writer.get_ref().metadata()?;
        staging.files.push(StagedStem {
            path,
            identity: StemIdentity::of(&metadata),
            closed: Arc::clone(&self.slots[index].closed),
            expected_len,
        });
        Ok(index)
    }

    fn ensure_open(&mut self, index: usize) -> io::Result<&mut StemFileSlot> {
        let needs_open = self
            .slots
            .get(index)
            .ok_or_else(|| io::Error::other("stem file pool slot out of bounds"))?
            .writer
            .is_none();
        if needs_open {
            if self.open_count >= self.max_open {
                self.evict_lru()?;
            }
            let capacity = self.writer_capacity();
            let slot = &mut self.slots[index];
            let before = slot
                .evicted
                .as_ref()
                .ok_or_else(|| io::Error::other("stem file is already closed"))?;
            // A FIFO replacing a closed stem must not hang the export thread
            // before the opened handle can be checked.
            let mut options = OpenOptions::new();
            options.write(true);
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            {
                use rustix::fs::OFlags;
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags((OFlags::NONBLOCK | OFlags::NOFOLLOW).bits() as i32);
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            if !publication::unchanged_metadata(before, &fs::symlink_metadata(&slot.path)?) {
                return Err(io::Error::other("staged stem changed while closed"));
            }
            let mut file = options.open(&slot.path)?;
            if !publication::unchanged_metadata(before, &file.metadata()?) {
                return Err(io::Error::other("staged stem changed while closed"));
            }
            file.seek(io::SeekFrom::Start(slot.pos))?;
            slot.writer = Some(BufWriter::with_capacity(capacity, file));
            slot.evicted = None;
            self.open_count += 1;
            self.peak_open = self.peak_open.max(self.open_count);
        }
        let tick = self.next_tick();
        let slot = &mut self.slots[index];
        slot.last_use = tick;
        Ok(slot)
    }

    fn write_all_slot(&mut self, index: usize, buf: &[u8]) -> io::Result<()> {
        let slot = self.ensure_open(index)?;
        let Some(writer) = slot.writer.as_mut() else {
            return Err(io::Error::other("stem file slot not open"));
        };
        writer.write_all(buf)?;
        slot.pos = slot
            .pos
            .checked_add(buf.len() as u64)
            .ok_or_else(|| io::Error::other("stem file offset overflow"))?;
        Ok(())
    }

    fn sync_and_close(&mut self, index: usize) -> io::Result<()> {
        self.flush_pending(index)?;
        let slot = self.ensure_open(index)?;
        let mut writer = slot
            .writer
            .take()
            .ok_or_else(|| io::Error::other("stem file is already closed"))?;
        self.open_count -= 1;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        // On Windows the last write timestamp can settle on handle close.
        #[cfg(not(windows))]
        let metadata = writer.get_ref().metadata()?;
        drop(writer);
        #[cfg(windows)]
        let metadata = fs::symlink_metadata(&self.slots[index].path)?;
        self.slots[index]
            .closed
            .set(ClosedStem::Finalized(metadata))
            .map_err(|_| io::Error::other("stem file already finalized"))
    }
}

impl crate::wav_pipeline::StemWavSink for StemFilePool {
    fn stem_count(&self) -> usize {
        self.slots.len()
    }
    fn write_stem_bytes(&mut self, index: usize, bytes: &[u8]) -> io::Result<()> {
        self.write_all_slot(index, bytes)
    }
    fn sync_and_close_stem(&mut self, index: usize) -> io::Result<()> {
        self.sync_and_close(index)
    }
}

struct PooledStemWriter {
    pool: Rc<RefCell<StemFilePool>>,
    index: usize,
}

impl PooledStemWriter {
    fn sync_and_close(self) -> io::Result<()> {
        let mut pool = self
            .pool
            .try_borrow_mut()
            .map_err(|_| io::Error::other("stem file pool already borrowed"))?;
        pool.sync_and_close(self.index)
    }
}

impl Write for PooledStemWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut pool = self
            .pool
            .try_borrow_mut()
            .map_err(|_| io::Error::other("stem file pool already borrowed"))?;
        if !pool.pending.is_empty() {
            pool.write_buffered(self.index, buf)?;
            return Ok(buf.len());
        }
        let slot = pool.ensure_open(self.index)?;
        let Some(writer) = slot.writer.as_mut() else {
            return Err(io::Error::other("stem file slot not open"));
        };
        let written = writer.write(buf)?;
        slot.pos = slot
            .pos
            .checked_add(written as u64)
            .ok_or_else(|| io::Error::other("stem file offset overflow"))?;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut pool = self
            .pool
            .try_borrow_mut()
            .map_err(|_| io::Error::other("stem file pool already borrowed"))?;
        pool.flush_pending(self.index)?;
        if let Some(slot) = pool.slots.get_mut(self.index)
            && let Some(writer) = slot.writer.as_mut()
        {
            writer.flush()?;
        }
        Ok(())
    }
}

impl Seek for PooledStemWriter {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        let mut pool = self
            .pool
            .try_borrow_mut()
            .map_err(|_| io::Error::other("stem file pool already borrowed"))?;
        if pos == io::SeekFrom::Current(0) {
            let slot = pool
                .slots
                .get(self.index)
                .ok_or_else(|| io::Error::other("stem file pool slot out of bounds"))?;
            let buffered = pool.pending.get(self.index).map_or(0, Vec::len);
            return slot
                .pos
                .checked_add(buffered as u64)
                .ok_or_else(|| io::Error::other("stem file offset overflow"));
        }
        // FLAC rewrites its seek table at finish. Commit pending data
        // before repositioning the underlying file.
        pool.flush_pending(self.index)?;
        let slot = pool.ensure_open(self.index)?;
        let Some(writer) = slot.writer.as_mut() else {
            return Err(io::Error::other("stem file slot not open"));
        };
        let new_pos = writer.seek(pos)?;
        slot.pos = new_pos;
        Ok(new_pos)
    }
}

#[derive(Clone, Debug)]
pub struct Stem {
    pub id: OutputCaptureId,
    /// Original snapshot name; only filename-unsafe characters are replaced.
    pub name: String,
}

/// Render all requested stems through one complete contributor graph. The batch
/// destination must be new, even when individual WAV overwrite is enabled.
/// Files remain in task-owned staging until one exclusive directory rename.
pub fn render_stems_new(
    path: &Path,
    revision: Arc<PreparedRevision>,
    start: u64,
    frames: u64,
    stems: &[Stem],
    control: &ExportControl,
) -> Result<ExportReport, ExportError> {
    render_stems_using(path, revision, None, start, frames, stems, control)
}

/// One complete ordinary resource graph feeds all pre-Main captures. The caller admits/pins the
/// exact source set; this synchronous operation retains no live keyboard or Session history.
pub fn render_stems_new_with_device_resources(
    path: &Path,
    revision: Arc<PreparedRevision>,
    resources: &PreparedDeviceResources,
    start: u64,
    frames: u64,
    stems: &[Stem],
    control: &ExportControl,
) -> Result<ExportReport, ExportError> {
    render_stems_using(
        path,
        revision,
        Some(resources),
        start,
        frames,
        stems,
        control,
    )
}
pub(super) struct StemBatchSpec<'a> {
    pub(super) path: &'a Path,
    pub(super) revision: Arc<PreparedRevision>,
    pub(super) resources: Option<&'a PreparedDeviceResources>,
    pub(super) start: u64,
    pub(super) frames: u64,
    pub(super) stems: &'a [Stem],
    pub(super) format: ExportFormat,
    pub(super) control: &'a ExportControl,
}

pub(super) fn render_stems_using(
    path: &Path,
    revision: Arc<PreparedRevision>,
    resources: Option<&PreparedDeviceResources>,
    start: u64,
    frames: u64,
    stems: &[Stem],
    control: &ExportControl,
) -> Result<ExportReport, ExportError> {
    render_stems_using_pages(
        StemBatchSpec {
            path,
            revision,
            resources,
            start,
            frames,
            stems,
            format: ExportFormat::Pcm16,
            control,
        },
        None,
    )
}
pub(super) fn render_stems_using_pages(
    spec: StemBatchSpec<'_>,
    pages: Option<&mut dyn PreparedExportPages>,
) -> Result<ExportReport, ExportError> {
    render_stems_with_resources_and_hook(spec, MAX_OPEN_STEM_FILES, || {}, pages, None)
}
pub(super) fn render_stems_using_pages_and_foreign(
    spec: StemBatchSpec<'_>,
    pages: Option<&mut dyn PreparedExportPages>,
    foreign: &mut dyn crate::ForeignBounceRenderer,
) -> Result<ExportReport, ExportError> {
    render_stems_with_resources_and_hook(spec, MAX_OPEN_STEM_FILES, || {}, pages, Some(foreign))
}
#[cfg(test)]
fn render_stems_with_hook(
    path: &Path,
    revision: Arc<PreparedRevision>,
    start: u64,
    frames: u64,
    stems: &[Stem],
    control: &ExportControl,
    before_publication: impl FnOnce(),
) -> Result<ExportReport, ExportError> {
    render_stems_with_resources_and_hook(
        StemBatchSpec {
            path,
            revision,
            resources: None,
            start,
            frames,
            stems,
            format: ExportFormat::Pcm16,
            control,
        },
        MAX_OPEN_STEM_FILES,
        before_publication,
        None,
        None,
    )
}

fn render_stems_with_resources_and_hook(
    spec: StemBatchSpec<'_>,
    max_open_files: usize,
    before_publication: impl FnOnce(),
    mut pages: Option<&mut dyn PreparedExportPages>,
    mut foreign: Option<&mut dyn crate::ForeignBounceRenderer>,
) -> Result<ExportReport, ExportError> {
    let StemBatchSpec {
        path,
        revision,
        resources,
        start,
        frames,
        stems,
        format,
        control,
    } = spec;
    let block_frames = if let Some(provider) = foreign.as_deref() {
        if provider.requires_realtime_fallback() {
            return Err(ExportError::Invalid(
                "offline vst3 plugin requires real-time render fallback",
            ));
        }
        let chunk = provider.max_block_frames().min(FRAMES_PER_BLOCK);
        if chunk == 0 || frames == 0 {
            return Err(ExportError::Invalid(
                "invalid foreign export block or range",
            ));
        }
        chunk
    } else {
        FRAMES_PER_BLOCK
    };
    control.claim()?;
    if stems.is_empty()
        || stems.len() > hex_engine::MAX_OUTPUT_CAPTURES
        || stems.iter().any(|stem| stem.name.len() > 4096)
    {
        return Err(ExportError::Invalid("invalid stem selection count"));
    }
    start
        .checked_add(frames)
        .ok_or(ExportError::Invalid("frame range overflows"))?;
    let rate = revision.arrangement().sample_rate();
    let frame_bytes = format.frame_bytes();
    let (bytes, byte_rate) = if format.is_flac() {
        if frames == 0 {
            return Err(ExportError::Invalid(
                "flac export requires at least one frame",
            ));
        }
        if !(8_000..=192_000).contains(&rate) {
            return Err(ExportError::Invalid("invalid sample rate"));
        }
        if frames >= (1_u64 << 36) {
            return Err(ExportError::Invalid("flac exceeds the 36-bit sample limit"));
        }
        (0_u32, 0_u32)
    } else {
        let bytes = frames
            .checked_mul(u64::from(frame_bytes))
            .and_then(|bytes| u32::try_from(bytes).ok())
            .filter(|bytes| *bytes <= u32::MAX - format.riff_overhead())
            .ok_or(ExportError::Invalid("wav exceeds the RIFF size limit"))?;
        let byte_rate = rate
            .checked_mul(frame_bytes)
            .filter(|_| rate > 0)
            .ok_or(ExportError::Invalid("invalid sample rate"))?;
        (bytes, byte_rate)
    };
    if path.file_name().is_none() {
        return Err(ExportError::Invalid(
            "batch destination has no directory name",
        ));
    }
    match fs::symlink_metadata(path) {
        Ok(_) => {
            return Err(ExportError::Invalid(
                "stem batch destination already exists",
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(ExportError::Io {
                operation: "inspect the stem batch destination",
                source,
            });
        }
    }
    let mut playback = if let Some(provider) = foreign.as_deref_mut() {
        controlled::prepare_runtime_with_foreign(
            controlled::RuntimePrepSpec {
                revision,
                resources,
                start,
                frames,
                control,
            },
            pages.as_deref_mut(),
            provider,
            block_frames,
        )?
    } else {
        controlled::prepare_runtime_with_pages(
            revision,
            resources,
            start,
            frames,
            control,
            pages.as_deref_mut(),
        )?
    };
    let mut ordered = stems.to_vec();
    ordered.sort_by_key(|stem| match stem.id {
        OutputCaptureId::Track(id) => (0, id.value()),
        OutputCaptureId::Return(id) => (1, id.value()),
    });
    let ids: Vec<_> = ordered.iter().map(|stem| stem.id).collect();
    let stem_count = ordered.len();

    let use_pipelined_wav = !format.is_flac()
        && frames >= crate::wav_pipeline::MIN_PIPELINED_WAV_FRAMES
        && stem_count <= crate::wav_pipeline::MAX_PIPELINED_STEMS;
    let stem_render_batch = if use_pipelined_wav && foreign.is_none() && pages.is_none() {
        crate::wav_pipeline::STEM_PIPELINE_CHUNK_FRAMES
    } else {
        block_frames
    };
    let plan = playback
        .output_capture_plan(&ids, stem_render_batch)
        .map_err(|_| ExportError::Invalid("invalid stem owner selection"))?;
    let mut staging = Staging::new(path)?;
    staging.files.reserve_exact(ordered.len());
    let wav_len = format.header_bytes() + u64::from(bytes);
    let mut wave = if foreign.is_none() {
        crate::wave_pool::OfflineWaveExecutor::for_playback(&playback, frames)
    } else {
        None
    };
    let quantisers: Vec<_> = ordered
        .iter()
        .map(|stem| dither::Pcm16Quantiser::stem(stem.id))
        .collect();
    let mut main = vec![[0.0; 2]; stem_render_batch];
    let mut clipped_samples = 0_u64;
    let mut max_flac_bytes = 0_u64;

    if use_pipelined_wav {
        let mut pool = StemFilePool::new(max_open_files);
        let mut header_bytes = Vec::with_capacity(FLOAT32_WAV_HEADER_BYTES as usize);
        write_header_encoded(&mut header_bytes, rate, bytes, byte_rate, format)?;
        for stem in &ordered {
            control.check()?;
            let filename = filename(stem, format);
            let target = staging.path.join(filename);
            let slot_index = pool
                .stage_slot(&mut staging, target, wav_len)
                .map_err(|source| ExportError::Io {
                    operation: "create a staged stem",
                    source,
                })?;
            pool.write_all_slot(slot_index, &header_bytes)
                .map_err(|source| ExportError::Io {
                    operation: "write a staged stem header",
                    source,
                })?;
        }
        match crate::wav_pipeline::PipelinedStemWavWriter::spawn(pool, format, quantisers.clone()) {
            Ok((mut pipelined, mut chunk)) => {
                let mut chunk_used = 0_usize;
                let mut chunk_start = start;
                let mut remaining = frames;
                while remaining > 0 {
                    control.check()?;
                    let count = remaining
                        .min(stem_render_batch as u64)
                        .min((crate::wav_pipeline::STEM_PIPELINE_CHUNK_FRAMES - chunk_used) as u64)
                        as usize;
                    let count = if count == 0 {
                        chunk = pipelined.submit_and_recycle(chunk, chunk_used, chunk_start)?;
                        chunk_start = chunk_start.wrapping_add(chunk_used as u64);
                        chunk_used = 0;
                        remaining.min(stem_render_batch as u64) as usize
                    } else {
                        count
                    };
                    let mut stack_slices: [&mut [Frame]; crate::wav_pipeline::MAX_PIPELINED_STEMS] =
                        std::array::from_fn(|_| &mut [][..]);
                    for (slot, stem_buf) in stack_slices.iter_mut().zip(
                        chunk.chunks_exact_mut(crate::wav_pipeline::STEM_PIPELINE_CHUNK_FRAMES),
                    ) {
                        *slot = &mut stem_buf[chunk_used..chunk_used + count];
                    }
                    let mut capture = OutputCapture::new(&plan, &mut stack_slices[..stem_count]);
                    if let Some(provider) = foreign.as_deref_mut() {
                        if let Some(pages) = pages.as_deref_mut() {
                            pages.prepare_chunk(&playback, count, control)?;
                            let mut view = crate::pages::PageView(pages);
                            provider.render_block_with_capture(
                                &mut playback,
                                &mut main[..count],
                                Some(&mut view),
                                &mut capture,
                                control,
                            )?;
                            pages.complete_chunk()?;
                        } else {
                            provider.render_block_with_capture(
                                &mut playback,
                                &mut main[..count],
                                None,
                                &mut capture,
                                control,
                            )?;
                        }
                    } else if let Some(pages) = pages.as_deref_mut() {
                        pages.prepare_chunk(&playback, count, control)?;
                        let wave_exec = wave
                            .as_mut()
                            .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
                        playback
                            .render_with_pages_capture_and_wave(
                                &mut main[..count],
                                &mut crate::pages::PageView(pages),
                                &mut capture,
                                wave_exec,
                            )
                            .map_err(ExportError::SessionRender)?;
                        pages.complete_chunk()?;
                    } else {
                        let wave_exec = wave
                            .as_mut()
                            .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
                        playback
                            .render_with_capture_and_wave(
                                &mut main[..count],
                                &mut capture,
                                wave_exec,
                            )
                            .map_err(ExportError::SessionRender)?;
                    }
                    for index in 0..stem_count {
                        if capture.output(index).is_none() {
                            return Err(ExportError::Invalid("stem capture was not committed"));
                        }
                    }
                    chunk_used += count;
                    control.advance(count);
                    remaining -= count as u64;
                }
                control.check()?;
                clipped_samples = pipelined.finish(chunk, chunk_used, chunk_start)?;
            }
            Err(mut pool) => {
                // Fallback to synchronous stem WAV writing if thread spawn fails.
                let mut buffers = vec![[[0.0; 2]; FRAMES_PER_BLOCK]; stem_count];
                let frame_bytes = frame_bytes as usize;
                let mut encoded = [0_u8; FRAMES_PER_BLOCK * crate::format::MAX_FRAME_BYTES];
                let mut position = start;
                let mut remaining = frames;
                while remaining > 0 {
                    control.check()?;
                    let count = remaining.min(block_frames as u64) as usize;
                    let mut stack_slices: [&mut [Frame]; crate::wav_pipeline::MAX_PIPELINED_STEMS] =
                        std::array::from_fn(|_| &mut [][..]);
                    for (slot, buffer) in stack_slices.iter_mut().zip(buffers.iter_mut()) {
                        *slot = &mut buffer[..count];
                    }
                    let mut capture = OutputCapture::new(&plan, &mut stack_slices[..stem_count]);
                    if let Some(provider) = foreign.as_deref_mut() {
                        if let Some(pages) = pages.as_deref_mut() {
                            pages.prepare_chunk(&playback, count, control)?;
                            let mut view = crate::pages::PageView(pages);
                            provider.render_block_with_capture(
                                &mut playback,
                                &mut main[..count],
                                Some(&mut view),
                                &mut capture,
                                control,
                            )?;
                            pages.complete_chunk()?;
                        } else {
                            provider.render_block_with_capture(
                                &mut playback,
                                &mut main[..count],
                                None,
                                &mut capture,
                                control,
                            )?;
                        }
                    } else if let Some(pages) = pages.as_deref_mut() {
                        pages.prepare_chunk(&playback, count, control)?;
                        let wave_exec = wave
                            .as_mut()
                            .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
                        playback
                            .render_with_pages_capture_and_wave(
                                &mut main[..count],
                                &mut crate::pages::PageView(pages),
                                &mut capture,
                                wave_exec,
                            )
                            .map_err(ExportError::SessionRender)?;
                        pages.complete_chunk()?;
                    } else {
                        let wave_exec = wave
                            .as_mut()
                            .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
                        playback
                            .render_with_capture_and_wave(
                                &mut main[..count],
                                &mut capture,
                                wave_exec,
                            )
                            .map_err(ExportError::SessionRender)?;
                    }
                    for (index, quantiser) in quantisers.iter().enumerate() {
                        let output = capture
                            .output(index)
                            .ok_or(ExportError::Invalid("stem capture was not committed"))?;
                        let bytes = &mut encoded[..count * frame_bytes];
                        clipped_samples += crate::format::encode_wav_block(
                            format, *quantiser, output, position, bytes,
                        )?;
                        pool.write_all_slot(index, bytes)
                            .map_err(|source| ExportError::Io {
                                operation: "write staged stem samples",
                                source,
                            })?;
                    }
                    control.advance(count);
                    remaining -= count as u64;
                    position = position.wrapping_add(count as u64);
                }
                for index in 0..stem_count {
                    control.check()?;
                    pool.sync_and_close(index)
                        .map_err(|source| ExportError::Io {
                            operation: "synchronize a staged stem",
                            source,
                        })?;
                }
            }
        }
    } else {
        enum StemWriter {
            Wav(PooledStemWriter),
            Flac(Box<hex_media::FlacStreamWriter<PooledStemWriter>>),
        }
        let file_pool = Rc::new(RefCell::new(StemFilePool::for_batch(
            max_open_files,
            stem_count,
        )));
        let mut writers = Vec::with_capacity(ordered.len());
        for stem in &ordered {
            control.check()?;
            let filename = filename(stem, format);
            let target = staging.path.join(filename);
            let slot_index = file_pool
                .try_borrow_mut()
                .map_err(|_| ExportError::Invalid("stem file pool already borrowed"))?
                .stage_slot(&mut staging, target, wav_len)
                .map_err(|source| ExportError::Io {
                    operation: "create a staged stem",
                    source,
                })?;
            let mut writer = PooledStemWriter {
                pool: Rc::clone(&file_pool),
                index: slot_index,
            };
            if format.is_flac() {
                let flac = Box::new(
                    hex_media::FlacStreamWriter::new(
                        writer,
                        rate,
                        2,
                        format.bits_per_sample(),
                        frames,
                    )
                    .map_err(map_flac_encode_error)?,
                );
                writers.push(StemWriter::Flac(flac));
            } else {
                write_header_encoded(&mut writer, rate, bytes, byte_rate, format)?;
                writers.push(StemWriter::Wav(writer));
            }
        }
        let mut buffers = vec![[[0.0; 2]; FRAMES_PER_BLOCK]; stem_count];
        let frame_bytes = frame_bytes as usize;
        let mut encoded = [0_u8; FRAMES_PER_BLOCK * crate::format::MAX_FRAME_BYTES];
        let mut pcm = [[0_i32; 2]; FRAMES_PER_BLOCK];
        // The capture contract commits just the rendered prefix, so even
        // the final short block can reuse these full-capacity views.
        let mut slices: Vec<_> = buffers
            .iter_mut()
            .map(|buffer| &mut buffer[..block_frames])
            .collect();
        let mut position = start;
        let mut remaining = frames;
        while remaining > 0 {
            control.check()?;
            let count = remaining.min(block_frames as u64) as usize;
            let mut capture = OutputCapture::new(&plan, &mut slices);
            if let Some(provider) = foreign.as_deref_mut() {
                if let Some(pages) = pages.as_deref_mut() {
                    pages.prepare_chunk(&playback, count, control)?;
                    let mut view = crate::pages::PageView(pages);
                    provider.render_block_with_capture(
                        &mut playback,
                        &mut main[..count],
                        Some(&mut view),
                        &mut capture,
                        control,
                    )?;
                    pages.complete_chunk()?;
                } else {
                    provider.render_block_with_capture(
                        &mut playback,
                        &mut main[..count],
                        None,
                        &mut capture,
                        control,
                    )?;
                }
            } else if let Some(pages) = pages.as_deref_mut() {
                pages.prepare_chunk(&playback, count, control)?;
                let wave_exec = wave
                    .as_mut()
                    .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
                playback
                    .render_with_pages_capture_and_wave(
                        &mut main[..count],
                        &mut crate::pages::PageView(pages),
                        &mut capture,
                        wave_exec,
                    )
                    .map_err(ExportError::SessionRender)?;
                pages.complete_chunk()?;
            } else {
                let wave_exec = wave
                    .as_mut()
                    .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
                playback
                    .render_with_capture_and_wave(&mut main[..count], &mut capture, wave_exec)
                    .map_err(ExportError::SessionRender)?;
            }
            if format.is_flac() {
                for ((index, writer), quantiser) in writers.iter_mut().enumerate().zip(&quantisers)
                {
                    let output = capture
                        .output(index)
                        .ok_or(ExportError::Invalid("stem capture was not committed"))?;
                    if let StemWriter::Flac(flac_writer) = writer {
                        clipped_samples += crate::format::quantise_integer_block(
                            format,
                            *quantiser,
                            output,
                            position,
                            &mut pcm[..count],
                        )?;
                        flac_writer
                            .write_stereo_frames(&pcm[..count])
                            .map_err(map_flac_encode_error)?;
                    }
                }
            } else {
                let mut pool = file_pool
                    .try_borrow_mut()
                    .map_err(|_| ExportError::Invalid("stem file pool already borrowed"))?;
                for ((index, writer), quantiser) in writers.iter().enumerate().zip(&quantisers) {
                    let output = capture
                        .output(index)
                        .ok_or(ExportError::Invalid("stem capture was not committed"))?;
                    if let StemWriter::Wav(wav_writer) = writer {
                        let bytes = &mut encoded[..count * frame_bytes];
                        clipped_samples += crate::format::encode_wav_block(
                            format, *quantiser, output, position, bytes,
                        )?;
                        pool.write_buffered(wav_writer.index, bytes)
                            .map_err(|source| ExportError::Io {
                                operation: "write staged stem samples",
                                source,
                            })?;
                    }
                }
            }
            control.advance(count);
            remaining -= count as u64;
            position = position.wrapping_add(count as u64);
        }
        for writer in writers {
            control.check()?;
            let pooled = match writer {
                StemWriter::Wav(w) => w,
                StemWriter::Flac(f) => {
                    let (w, bytes_written) = f.finish().map_err(map_flac_encode_error)?;
                    staging.files[w.index].expected_len = bytes_written;
                    max_flac_bytes = max_flac_bytes.max(bytes_written);
                    w
                }
            };
            pooled.sync_and_close().map_err(|source| ExportError::Io {
                operation: "synchronize a staged stem",
                source,
            })?;
        }
    }
    let report_bytes = if format.is_flac() {
        max_flac_bytes
    } else {
        u64::from(bytes)
    };
    #[cfg(unix)]
    sync_directory(&staging.path).map_err(|source| ExportError::Io {
        operation: "synchronize the staged batch directory",
        source,
    })?;
    before_publication();
    if let Some(pages) = pages {
        pages.finish(control)?;
    }
    if let Some(provider) = foreign {
        provider.finish(control)?;
    }
    control.check()?;
    staging.verify().map_err(|source| ExportError::Io {
        operation: "verify the staged stem batch",
        source,
    })?;
    control.begin_publication()?;
    publication::rename_directory_exclusive(&staging.path, path).map_err(|source| {
        ExportError::Io {
            operation: "publish the stem batch without replacement",
            source,
        }
    })?;
    staging.published = true;
    #[cfg(unix)]
    sync_parent_directory(path).map_err(|source| ExportError::PublishedButNotDurable {
        path: path.to_owned(),
        recovery_path: None,
        retained_stage: None,
        operation: "synchronize the stem batch parent",
        source,
    })?;
    Ok(ExportReport {
        path: path.to_owned(),
        sample_rate: rate,
        frames,
        data_bytes: report_bytes,
        // Summed across every stem file in the batch.
        clipped_samples,
        recovery_path: None,
        retained_stage: None,
        applied_gain_linear: AppliedGain::UNITY.linear,
        applied_gain_db: AppliedGain::UNITY.db,
    })
}

fn filename(stem: &Stem, format: ExportFormat) -> String {
    let (kind, id) = match stem.id {
        OutputCaptureId::Track(id) => ("track", id.value()),
        OutputCaptureId::Return(id) => ("return", id.value()),
    };
    let mut label = String::new();
    for character in stem.name.chars() {
        let character = if character.is_alphanumeric() || character == '-' || character == '_' {
            character
        } else {
            '_'
        };
        if label.len() + character.len_utf8() > 64 {
            break;
        }
        label.push(character);
    }
    format!("{kind}-{id}-{label}.{}", format.extension())
}

#[derive(PartialEq, Eq)]
struct StemIdentity {
    #[cfg(unix)]
    inode: (u64, u64),
    created: Option<std::time::SystemTime>,
}
impl StemIdentity {
    fn of(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            #[cfg(unix)]
            inode: (metadata.dev(), metadata.ino()),
            created: metadata.created().ok(),
        }
    }
}

struct StagedStem {
    path: PathBuf,
    identity: StemIdentity,
    closed: Arc<OnceLock<ClosedStem>>,
    expected_len: u64,
}
impl StagedStem {
    fn metadata(&self) -> io::Result<fs::Metadata> {
        let current = fs::symlink_metadata(&self.path)?;
        if !current.is_file() || StemIdentity::of(&current) != self.identity {
            return Err(io::Error::other("staged stem replaced"));
        }
        if self
            .closed
            .get()
            .is_some_and(|before| !publication::unchanged_metadata(before.metadata(), &current))
        {
            return Err(io::Error::other("closed stem changed"));
        }
        Ok(current)
    }
}

struct Staging {
    path: PathBuf,
    directory: StemIdentity,
    files: Vec<StagedStem>,
    published: bool,
}
impl Staging {
    fn owns_directory(&self) -> bool {
        fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.is_dir() && StemIdentity::of(&m) == self.directory)
    }
    fn verify(&self) -> io::Result<()> {
        if !self.owns_directory() {
            return Err(io::Error::other("staged stem directory replaced"));
        }
        for file in &self.files {
            if !matches!(file.closed.get(), Some(ClosedStem::Finalized(_))) {
                return Err(io::Error::other("stem was not finalized"));
            }
            if file.metadata()?.len() != file.expected_len {
                return Err(io::Error::other("staged stem length changed"));
            }
        }
        // The directory rename would publish unexpected entries as well.
        let mut entries = fs::read_dir(&self.path)?;
        for _ in &self.files {
            entries
                .next()
                .transpose()?
                .ok_or_else(|| io::Error::other("staged stem missing"))?;
        }
        if entries.next().transpose()?.is_some() {
            return Err(io::Error::other("unexpected file in stem directory"));
        }
        Ok(())
    }

    fn new(destination: &Path) -> Result<Self, ExportError> {
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        for _ in 0..MAX_TEMP_ATTEMPTS {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".hex-stems-{}-{id}.tmp", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => {
                    let metadata =
                        fs::symlink_metadata(&path).map_err(|source| ExportError::Io {
                            operation: "inspect stem staging directory",
                            source,
                        })?;
                    return Ok(Self {
                        directory: StemIdentity::of(&metadata),
                        path,
                        files: Vec::new(),
                        published: false,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => {
                    return Err(ExportError::Io {
                        operation: "reserve a stem staging directory",
                        source,
                    });
                }
            }
        }
        Err(ExportError::Invalid("stem staging attempts exhausted"))
    }
}
impl Drop for Staging {
    fn drop(&mut self) {
        if !self.published && self.owns_directory() {
            for file in &self.files {
                if file.metadata().is_ok() {
                    let _ = fs::remove_file(&file.path);
                }
            }
            // Never recursively remove unexpected data or an existing batch.
            let _ = fs::remove_dir(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{Command, Created, Editor};

    fn fixture() -> (Arc<PreparedRevision>, [Stem; 2]) {
        let mut editor = Editor::new(hex_project::Project::new(48000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::AddTrack { name: "dry".into() })
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Track(second) = editor
            .execute(Command::AddTrack { name: "wet".into() })
            .unwrap()
        else {
            panic!("second track")
        };
        let revision = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &std::collections::BTreeMap::new(),
                Arc::new(hex_engine::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        (
            revision,
            [
                Stem {
                    id: OutputCaptureId::Track(track),
                    name: "dry".into(),
                },
                Stem {
                    id: OutputCaptureId::Track(second),
                    name: "wet".into(),
                },
            ],
        )
    }

    #[test]
    fn every_stem_file_uses_the_selected_export_format() {
        let parent = crate::test_temp::TempDir::new("hex-stems-format");
        let (revision, stems) = fixture();
        for (format, tag, bits) in [
            (ExportFormat::Pcm16, 1_u16, 16_u16),
            (ExportFormat::Pcm24, 1, 24),
            (ExportFormat::Float32, 3, 32),
        ] {
            let path = parent.join(format!("{format:?}"));
            let report = crate::render_prepared_with_policy(crate::ExportJobSpec {
                path: &path,
                revision: Arc::clone(&revision),
                resources: None,
                start: 0,
                frames: 257,
                signal: ExportSignal::Stems(stems.to_vec()),
                format,
                control: &ExportControl::default(),
                publication: &Publication::CreateNew,
            })
            .unwrap();
            assert_eq!(report.data_bytes, 257 * u64::from(format.frame_bytes()));
            assert_eq!(report.clipped_samples, 0);
            for stem in &stems {
                let bytes = fs::read(path.join(filename(stem, format))).unwrap();
                let header = format.header_bytes() as usize;
                assert_eq!(bytes.len(), header + 257 * format.frame_bytes() as usize);
                let word = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
                assert_eq!(
                    (word(20), word(32), word(34)),
                    (tag, format.frame_bytes() as u16, bits)
                );
                assert_eq!(&bytes[header - 8..header - 4], b"data");
                assert!(
                    bytes[header..].iter().all(|byte| *byte == 0),
                    "silent stems"
                );
            }
        }
    }

    #[test]
    fn changed_staged_batch_never_publishes_or_removes_foreign_files() {
        let (revision, stems) = fixture();
        for change in ["missing", "short", "extra", "replace", "rewrite"] {
            let dir = crate::test_temp::TempDir::new("hex-stems-change");
            let path = dir.path().join("out");
            let mut foreign = None;
            let mut rewritten = None;
            let result = render_stems_with_hook(
                &path,
                Arc::clone(&revision),
                0,
                257,
                &stems,
                &ExportControl::default(),
                || {
                    let stage = fs::read_dir(dir.path())
                        .unwrap()
                        .next()
                        .unwrap()
                        .unwrap()
                        .path();
                    let stem = fs::read_dir(&stage)
                        .unwrap()
                        .next()
                        .unwrap()
                        .unwrap()
                        .path();
                    match change {
                        "rewrite" => {
                            let mut file = OpenOptions::new().write(true).open(&stem).unwrap();
                            file.write_all(b"keep").unwrap();
                            file.set_modified(
                                std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000),
                            )
                            .unwrap();
                            rewritten = Some(stem);
                        }
                        "missing" => fs::remove_file(stem).unwrap(),
                        "short" => fs::write(stem, b"short").unwrap(),
                        "extra" => {
                            let other = stage.join("other");
                            fs::write(&other, b"keep").unwrap();
                            foreign = Some(other);
                        }
                        _ => {
                            fs::rename(&stem, dir.path().join("moved")).unwrap();
                            fs::write(&stem, b"keep").unwrap();
                            foreign = Some(stem);
                        }
                    }
                },
            );
            assert!(result.is_err());
            assert!(!path.exists());
            if let Some(file) = rewritten {
                assert!(fs::read(file).unwrap().starts_with(b"keep"));
            }
            if let Some(other) = foreign {
                assert_eq!(fs::read(other).unwrap(), b"keep");
            }
        }
    }

    #[test]
    fn cancelled_complete_staging_and_late_batch_collision_leave_no_partial_output() {
        let parent = crate::test_temp::TempDir::new("hex-stems-failure");
        let path = parent.join("batch");
        let neighbor = parent.join("unrelated");
        fs::write(&neighbor, b"preserve").unwrap();
        let (revision, stems) = fixture();
        let control = ExportControl::default();
        let result = render_stems_with_hook(
            &path,
            Arc::clone(&revision),
            0,
            257,
            &stems,
            &control,
            || {
                assert!(!path.exists());
                let stages: Vec<_> = fs::read_dir(&parent)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .filter(|entry| entry.is_dir())
                    .collect();
                assert_eq!(stages.len(), 1);
                let files: Vec<_> = fs::read_dir(&stages[0])
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .collect();
                assert_eq!(files.len(), 2);
                for stem in &stems {
                    let staged = stages[0].join(filename(stem, ExportFormat::Pcm16));
                    assert!(files.contains(&staged));
                    let bytes = fs::read(staged).unwrap();
                    assert_eq!(bytes.len(), 44 + 257 * 4);
                    assert_eq!(&bytes[..4], b"RIFF");
                    assert_eq!(&bytes[8..12], b"WAVE");
                    assert_eq!(&bytes[36..40], b"data");
                    assert_eq!(
                        u32::from_le_bytes(bytes[40..44].try_into().unwrap()),
                        257 * 4
                    );
                    assert!(bytes[44..].iter().all(|byte| *byte == 0));
                }
                assert!(control.cancel());
            },
        );
        assert!(matches!(result, Err(ExportError::Cancelled)));
        assert!(!path.exists());
        assert_eq!(fs::read(&neighbor).unwrap(), b"preserve");
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
        let result = render_stems_with_hook(
            &path,
            revision,
            0,
            257,
            &stems,
            &ExportControl::default(),
            || {
                fs::create_dir(&path).unwrap();
                fs::write(path.join("unrelated"), b"preserve").unwrap();
            },
        );
        assert!(result.is_err());
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 2);
        assert_eq!(fs::read(path.join("unrelated")).unwrap(), b"preserve");
        assert_eq!(fs::read(&neighbor).unwrap(), b"preserve");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn file_size_limit_cleans_all_staged_stems_without_publishing_a_batch() {
        const CHILD: &str = "HEX_STEMS_FILE_LIMIT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let parent = crate::test_temp::TempDir::new("hex-stems-limit");
            let neighbor = parent.join("unrelated");
            fs::write(&neighbor, b"preserve").unwrap();
            let path = parent.join("batch");
            let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
            let mut stems = Vec::new();
            for name in ["first", "second"] {
                let Created::Track(track) = editor
                    .execute(Command::AddTrack { name: name.into() })
                    .unwrap()
                else {
                    panic!("track")
                };
                stems.push(Stem {
                    id: OutputCaptureId::Track(track),
                    name: name.into(),
                });
            }
            let revision = Arc::new(
                PreparedRevision::prepare(
                    editor.project(),
                    &std::collections::BTreeMap::new(),
                    Arc::new(hex_engine::SineTable::new()),
                    None,
                )
                .unwrap(),
            );
            let mid_write_frames = (crate::IO_BUFFER_BYTES / 4 + 1_024) as u64;
            let error = render_stems_new(
                &path,
                revision,
                0,
                mid_write_frames,
                &stems,
                &ExportControl::default(),
            )
            .unwrap_err();
            assert!(
                matches!(error, ExportError::Io { operation: "write staged stem samples", source }
                if source.kind() == io::ErrorKind::FileTooLarge)
            );
            assert!(!path.exists());
            assert_eq!(fs::read(&neighbor).unwrap(), b"preserve");
            assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
            return;
        }

        // Keep the limit and signal disposition inside the child process.
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", "ulimit -f 1; trap '' XFSZ; exec \"$@\"", "_"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "stems::tests::file_size_limit_cleans_all_staged_stems_without_publishing_a_batch",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[test]
    fn large_wav_batches_keep_pcm_order_and_bound_file_access() {
        for count in [65, 128] {
            let root = crate::test_temp::TempDir::new("hex-stems-batch");
            let mut pool = StemFilePool::for_batch(64, count);
            for i in 0..count {
                pool.create_slot(root.join(format!("{i}"))).unwrap();
            }
            for block in 0..64u8 {
                for i in 0..count {
                    pool.write_buffered(i, &[block ^ i as u8; 2048]).unwrap();
                }
            }
            for i in 0..count {
                pool.flush_pending(i).unwrap();
                let bytes = fs::read(&pool.slots[i].path).unwrap();
                assert_eq!(bytes.len(), 64 * 2048);
                for (block, chunk) in bytes.chunks_exact(2048).enumerate() {
                    assert_eq!(chunk, &[block as u8 ^ i as u8; 2048]);
                }
            }
            // One create and at most two PCM writes per stem, even at 128.
            assert!(pool.tick <= 3 * count as u64);
            assert!(pool.peak_open <= 64);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn reopening_an_evicted_pipe_does_not_wait_for_a_reader() {
        let root = crate::test_temp::TempDir::new("hex-stem-pipe");
        let path = root.join("first.wav");
        let mut pool = StemFilePool::new(1);
        let slot = pool.create_slot(path.clone()).unwrap();
        pool.create_slot(root.join("second.wav")).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let (done, result) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            done.send(pool.write_all_slot(slot, b"data").is_err())
                .unwrap()
        });
        assert!(
            result
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap()
        );
        worker.join().unwrap();
    }

    #[test]
    fn changed_stem_is_not_written_after_eviction() {
        for replace in [true, false] {
            let root = crate::test_temp::TempDir::new("hex-stem-reopen");
            let mut stage = Staging::new(&root.join("batch")).unwrap();
            let mut pool = StemFilePool::new(1);
            let first = stage.path.join("first.wav");
            let second = stage.path.join("next.wav");
            let slot = pool.stage_slot(&mut stage, first.clone(), 4).unwrap();
            pool.write_all_slot(slot, b"data").unwrap();
            pool.stage_slot(&mut stage, second.clone(), 0).unwrap();
            if replace {
                fs::rename(&first, root.join("original.wav")).unwrap();
            }
            let contents: &[u8] = if replace { b"edit" } else { b"x" };
            fs::write(&first, contents).unwrap();
            assert!(pool.write_all_slot(slot, b"next").is_err());
            drop(pool);
            assert!(stage.verify().is_err());
            drop(stage);
            assert!(!second.exists());
            assert_eq!(fs::read(&first).unwrap(), contents);
        }
    }

    #[test]
    fn stem_file_pool_caps_open_handles_and_preserves_random_access_seeks() {
        for mode in [StemFilePool::new(4), StemFilePool::for_batch(4, 20)] {
            let parent = crate::test_temp::TempDir::new("hex-stems-pool");
            let pool = Rc::new(RefCell::new(mode));
            let mut writers = Vec::new();
            let mut paths = Vec::new();
            for i in 0..20_u8 {
                let path = parent.join(format!("stem-{i:03}.bin"));
                let idx = pool.borrow_mut().create_slot(path.clone()).unwrap();
                let mut writer = PooledStemWriter {
                    pool: Rc::clone(&pool),
                    index: idx,
                };
                writer.write_all(&[0, 0, 0, 0]).unwrap();
                writers.push(writer);
                paths.push(path);
            }
            for round in 0..3_u8 {
                for (i, writer) in writers.iter_mut().enumerate() {
                    writer.write_all(&[i as u8, round]).unwrap();
                }
            }
            for (i, writer) in writers.into_iter().enumerate() {
                let mut w = writer;
                assert_eq!(w.stream_position().unwrap(), 10);
                w.seek(io::SeekFrom::Start(0)).unwrap();
                w.write_all(&(i as u32).to_le_bytes()).unwrap();
                w.sync_and_close().unwrap();
            }
            assert!(pool.borrow().peak_open <= 4);
            assert_eq!(pool.borrow().open_count, 0);
            for (i, path) in paths.iter().enumerate() {
                let bytes = fs::read(path).unwrap();
                let mut expected = (i as u32).to_le_bytes().to_vec();
                for round in 0..3_u8 {
                    expected.extend_from_slice(&[i as u8, round]);
                }
                assert_eq!(bytes, expected);
            }
        }
    }

    #[test]
    fn capped_flac_batches_match_uncapped_bytes_including_seek_tables() {
        let root = crate::test_temp::TempDir::new("flac-pool-seek");
        let (revision, stems) = fixture();
        let format = ExportFormat::Flac16;
        for cap in [1, 2] {
            render_stems_with_resources_and_hook(
                StemBatchSpec {
                    path: &root.join(cap.to_string()),
                    revision: Arc::clone(&revision),
                    resources: None,
                    start: 0,
                    frames: 52_000,
                    stems: &stems,
                    format,
                    control: &ExportControl::default(),
                },
                cap,
                || {},
                None,
                None,
            )
            .unwrap();
        }
        for stem in &stems {
            let name = filename(stem, format);
            assert_eq!(
                fs::read(root.join("1").join(&name)).unwrap(),
                fs::read(root.join("2").join(name)).unwrap()
            );
        }
    }

    #[test]
    fn zero_frame_flac_stem_export_is_refused_before_creating_staging() {
        let parent = crate::test_temp::TempDir::new("hex-stems-empty-flac");
        let (revision, stems) = fixture();
        let error = crate::render_prepared_with_policy(crate::ExportJobSpec {
            path: &parent.join("empty-flac-stems"),
            revision,
            resources: None,
            start: 0,
            frames: 0,
            signal: ExportSignal::Stems(stems.to_vec()),
            format: ExportFormat::Flac16,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        })
        .unwrap_err();
        assert!(matches!(error, ExportError::Invalid(_)));
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
    }

    #[test]
    fn multi_stem_export_above_fd_cap_succeeds_for_wav_and_flac() {
        const { assert!(MAX_OPEN_STEM_FILES <= 64) };
        let parent = crate::test_temp::TempDir::new("hex-stems-fdcap");
        let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
        let stem_count = 16;
        let mut stems = Vec::with_capacity(stem_count);
        for i in 0..stem_count {
            let Created::Track(track) = editor
                .execute(Command::AddTrack {
                    name: format!("stem-{i:03}"),
                })
                .unwrap()
            else {
                panic!("track")
            };
            stems.push(Stem {
                id: OutputCaptureId::Track(track),
                name: format!("stem-{i:03}"),
            });
        }
        let revision = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &std::collections::BTreeMap::new(),
                Arc::new(hex_engine::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        for format in [ExportFormat::Pcm16, ExportFormat::Flac16] {
            let batch_path = parent.join(format!("batch-{format:?}"));
            let report = render_stems_with_resources_and_hook(
                StemBatchSpec {
                    path: &batch_path,
                    revision: Arc::clone(&revision),
                    resources: None,
                    start: 0,
                    frames: 257,
                    stems: &stems,
                    format,
                    control: &ExportControl::default(),
                },
                4,
                || {},
                None,
                None,
            )
            .unwrap();
            assert_eq!(report.frames, 257);
            assert_eq!(fs::read_dir(&batch_path).unwrap().count(), stem_count);
            for stem in [&stems[0], &stems[stem_count - 1]] {
                let stem_path = batch_path.join(filename(stem, format));
                assert!(stem_path.is_file());
                if format.is_flac() {
                    let decoded = hex_media::decode_audio_file(
                        &stem_path,
                        hex_media::Limits::new(8 * 1024 * 1024, 65_536),
                    )
                    .unwrap();
                    assert_eq!(decoded.audio().frames().len(), 257);
                }
            }
        }
    }
}
