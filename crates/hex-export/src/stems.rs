//! One-pass capture and exclusive publication of a new batch directory.
use super::*;
mod render;
use hex_engine::OutputCaptureId;
use render::render_stems_with_resources_and_hook;
use std::{cell::RefCell, io::Seek, rc::Rc, sync::OnceLock};

/// Upper bound on simultaneously open stem `File` handles during a batch export,
/// kept well below macOS's default soft `RLIMIT_NOFILE = 256` even when
/// exporting up to `hex_engine::MAX_OUTPUT_CAPTURES` (272) stems.
const MAX_OPEN_STEM_FILES: usize = 64;

fn writer_limit(format: ExportFormat, frames: u64) -> usize {
    // Short FLAC streams have a few block headers and seek offsets on
    // top of verbatim PCM. This is an I/O hint only. Any excess flushes
    // or bypasses the bounded buffer through the normal write path.
    let overhead = if format.is_flac() {
        1024
    } else {
        format.header_bytes()
    };
    let file_bytes = frames
        .saturating_mul(u64::from(format.frame_bytes()))
        .saturating_add(overhead);
    file_bytes.min(IO_BUFFER_BYTES as u64) as usize
}

pub(super) fn pipelines_wav(count: usize, frames: u64) -> bool {
    count <= crate::wav_pipeline::MAX_PIPELINED_STEMS
        && frames >= crate::wav_pipeline::MIN_PIPELINED_WAV_FRAMES
}

/// Selection count is already bounded by MAX_OUTPUT_CAPTURES.
pub(super) fn pool_storage_bound(count: usize, encoding: Option<(ExportFormat, u64)>) -> usize {
    let limit = encoding.map_or(IO_BUFFER_BYTES, |(format, frames)| {
        writer_limit(format, frames)
    });
    (count * limit).min(MAX_OPEN_STEM_FILES * IO_BUFFER_BYTES)
        + count
            * (std::mem::size_of::<StemFileSlot>()
                + std::mem::size_of::<StagedStem>()
                + std::mem::size_of::<OnceLock<ClosedStem>>()
                + 2 * std::mem::size_of::<usize>() // shared stamp reference counts
                + std::mem::size_of::<Vec<u8>>()
                + std::mem::size_of::<StemWriter>()
                + std::mem::size_of::<dither::Pcm16Quantiser>())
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
    buffer_limit: usize,
    peak_open: usize,
    tick: u64,
}

impl StemFilePool {
    fn new(max_open: usize, buffer_limit: usize) -> Self {
        Self {
            slots: Vec::new(),
            pending: Vec::new(),
            open_count: 0,
            max_open: max_open.max(1),
            buffer_limit,
            peak_open: 0,
            tick: 0,
        }
    }

    fn for_batch(max_open: usize, stems: usize, buffer_limit: usize) -> Self {
        let mut pool = Self::new(max_open, buffer_limit);
        pool.slots.reserve_exact(stems);
        if stems > pool.max_open {
            let capacity = buffer_limit.min(IO_BUFFER_BYTES * pool.max_open / stems);
            pool.pending = (0..stems).map(|_| Vec::with_capacity(capacity)).collect();
        }
        pool
    }

    fn writer_capacity(&self) -> usize {
        if self.pending.is_empty() {
            self.buffer_limit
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
        self.stage_slot_with_metadata(staging, path, expected_len, |file| file.metadata())
    }

    fn stage_slot_with_metadata(
        &mut self,
        staging: &mut Staging,
        path: PathBuf,
        expected_len: u64,
        inspect: impl FnOnce(&File) -> io::Result<fs::Metadata>,
    ) -> io::Result<usize> {
        let index = self.create_slot(path.clone())?;
        // Register the newly created temp file before inspecting metadata so any
        // subsequent I/O failure still cleans up the staged file on Staging::drop.
        let staged_idx = staging.files.len();
        staging.files.push(StagedStem {
            path,
            identity: None,
            closed: Arc::clone(&self.slots[index].closed),
            expected_len,
        });
        let writer = self
            .slots
            .get(index)
            .and_then(|slot| slot.writer.as_ref())
            .ok_or_else(|| io::Error::other("new stem slot is not open"))?;
        let metadata = inspect(writer.get_ref())?;
        staging.files[staged_idx].identity = Some(StemIdentity::of(&metadata));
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

enum StemWriter {
    Wav(PooledStemWriter),
    Flac(Box<hex_media::FlacStreamWriter<PooledStemWriter>>),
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

/// The published file name for one member of a stem export.
pub fn filename(stem: &Stem, format: ExportFormat) -> String {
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
    identity: Option<StemIdentity>,
    closed: Arc<OnceLock<ClosedStem>>,
    expected_len: u64,
}
impl StagedStem {
    fn metadata(&self) -> io::Result<fs::Metadata> {
        let current = fs::symlink_metadata(&self.path)?;
        let expected = self
            .identity
            .as_ref()
            .ok_or_else(|| io::Error::other("staged stem identity missing"))?;
        if !current.is_file() || StemIdentity::of(&current) != *expected {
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

    fn removable_for_cleanup(&self) -> bool {
        if self.identity.is_some() {
            self.metadata().is_ok()
        } else {
            fs::symlink_metadata(&self.path).is_ok_and(|current| current.is_file())
        }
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
                if file.removable_for_cleanup() {
                    let _ = fs::remove_file(&file.path);
                }
            }
            // Never recursively remove unexpected data or an existing batch.
            let _ = fs::remove_dir(&self.path);
        }
    }
}

#[cfg(test)]
mod tests;
