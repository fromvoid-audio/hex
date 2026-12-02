//! Bounded-memory offline [`hex_export::PreparedExportPages`] implementation
//! serving content-verified WAV/RF64/AIFF/FLAC pages on demand for `hex-cli`.

use hex_engine::{
    BorrowedMediaPage, Frame, MediaPages, STREAM_PAGE_FRAMES, SessionPlayback,
    StreamResourceExtent, StreamResourceKey, StreamSourceKey,
};
use hex_export::{ExportControl, ExportError};
use hex_media::{ResamplePlan, VerifiedWavReader};
use std::collections::{HashMap, HashSet};

const CLI_PAGE_CACHE_BASE_CAPACITY: usize = 64;
const CLI_PAGE_CACHE_MAX_CAPACITY: usize = 2048;

/// Content-verified streamed source held by [`CliExportPages`].
pub(super) struct CliStreamSource {
    pub(super) key: StreamSourceKey,
    pub(super) reader: VerifiedWavReader,
    pub(super) plan: Option<ResamplePlan>,
    pub(super) playback_frames: u64,
    pub(super) source_scratch: Vec<Frame>,
}

impl CliStreamSource {
    fn decode_page(&mut self, page_index: u64, out: &mut [Frame]) -> Result<usize, ExportError> {
        let start = page_index
            .checked_mul(STREAM_PAGE_FRAMES as u64)
            .ok_or(ExportError::Invalid("stream page index overflow"))?;
        if start >= self.playback_frames {
            return Ok(0);
        }
        let count = (self.playback_frames - start).min(out.len() as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        if let Some(plan) = &self.plan {
            let (src_start, src_end) = plan
                .required_source_range(start, count)
                .map_err(|err| ExportError::Media(err.to_string()))?;
            let halo = usize::try_from(src_end.saturating_sub(src_start))
                .map_err(|_| ExportError::Invalid("resample source halo overflow"))?;
            if self.source_scratch.len() < halo {
                self.source_scratch.resize(halo, [0.0; 2]);
            }
            plan.render_verified_wav_window(
                &mut self.reader,
                start,
                &mut out[..count],
                &mut self.source_scratch[..halo],
            )
            .map_err(|err| ExportError::Media(err.to_string()))?;
        } else {
            self.reader
                .read_frames_into(start, &mut out[..count])
                .map_err(|err| ExportError::Media(err.to_string()))?;
        }
        Ok(count)
    }
}

struct CachedPage {
    key: StreamSourceKey,
    page_index: u64,
    valid_len: usize,
    pinned: bool,
    last_used: u64,
    frames: Box<[Frame; STREAM_PAGE_FRAMES]>,
}

/// Bounded-memory offline [`hex_export::PreparedExportPages`] implementation
/// for `hex-cli`, serving verified WAV/RF64/AIFF/FLAC pages on demand.
pub(super) struct CliExportPages {
    sources: Vec<CliStreamSource>,
    cache: Vec<CachedPage>,
    index: HashMap<(StreamSourceKey, u64), usize>,
    capacity: usize,
    max_capacity: usize,
    requested: Vec<(StreamSourceKey, u64)>,
    requested_set: HashSet<(StreamSourceKey, u64)>,
    clock: u64,
    missed: bool,
}

impl CliExportPages {
    pub(super) fn new(sources: Vec<CliStreamSource>) -> Self {
        let capacity = sources
            .len()
            .saturating_mul(2)
            .clamp(CLI_PAGE_CACHE_BASE_CAPACITY, CLI_PAGE_CACHE_MAX_CAPACITY);
        Self {
            sources,
            cache: Vec::new(),
            index: HashMap::new(),
            capacity,
            max_capacity: CLI_PAGE_CACHE_MAX_CAPACITY,
            requested: Vec::new(),
            requested_set: HashSet::new(),
            clock: 0,
            missed: false,
        }
    }

    #[cfg(test)]
    pub(super) fn with_capacity(sources: Vec<CliStreamSource>, capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            sources,
            cache: Vec::new(),
            index: HashMap::new(),
            capacity: cap,
            max_capacity: cap,
            requested: Vec::new(),
            requested_set: HashSet::new(),
            clock: 0,
            missed: false,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    pub(super) fn load_and_pin(
        &mut self,
        key: StreamSourceKey,
        page_index: u64,
    ) -> Result<(), ExportError> {
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        if let Some(&slot_index) = self.index.get(&(key, page_index)) {
            let entry = &mut self.cache[slot_index];
            entry.pinned = true;
            entry.last_used = stamp;
            return Ok(());
        }
        let source = self
            .sources
            .iter_mut()
            .find(|source| source.key == key)
            .ok_or(ExportError::Invalid(
                "streamed export requested an unknown source",
            ))?;
        let slot_index = if self.cache.len() < self.capacity {
            self.cache.push(CachedPage {
                key,
                page_index,
                valid_len: 0,
                pinned: false,
                last_used: 0,
                frames: Box::new([[0.0; 2]; STREAM_PAGE_FRAMES]),
            });
            self.cache.len() - 1
        } else if let Some(evict_index) = self
            .cache
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.pinned)
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(index, _)| index)
        {
            let evicted = &self.cache[evict_index];
            self.index.remove(&(evicted.key, evicted.page_index));
            evict_index
        } else if self.cache.len() < self.max_capacity {
            self.cache.push(CachedPage {
                key,
                page_index,
                valid_len: 0,
                pinned: false,
                last_used: 0,
                frames: Box::new([[0.0; 2]; STREAM_PAGE_FRAMES]),
            });
            self.capacity = self.cache.len();
            self.cache.len() - 1
        } else {
            return Err(ExportError::Invalid(
                "cli export page demand exceeds bounded page cache",
            ));
        };
        let slot = &mut self.cache[slot_index];
        let valid_len = source.decode_page(page_index, slot.frames.as_mut_slice())?;
        slot.frames[valid_len..].fill([0.0; 2]);
        slot.key = key;
        slot.page_index = page_index;
        slot.valid_len = valid_len;
        slot.pinned = true;
        slot.last_used = stamp;
        self.index.insert((key, page_index), slot_index);
        Ok(())
    }
}

impl MediaPages for CliExportPages {
    fn page(&mut self, key: StreamSourceKey, page_index: u64) -> Option<BorrowedMediaPage<'_>> {
        let found = self
            .index
            .get(&(key, page_index))
            .copied()
            .and_then(|slot_index| self.cache.get(slot_index))
            .filter(|entry| entry.pinned);
        match found {
            Some(entry) => Some(BorrowedMediaPage {
                page_index: entry.page_index,
                frames: &entry.frames[..entry.valid_len],
            }),
            None => {
                self.missed = true;
                None
            }
        }
    }

    fn request_page(&mut self, _key: StreamSourceKey, _page_index: u64) {
        self.missed = true;
    }
}

impl hex_export::PreparedExportPages for CliExportPages {
    fn prepare_chunk(
        &mut self,
        playback: &SessionPlayback,
        frames: usize,
        control: &ExportControl,
    ) -> Result<(), ExportError> {
        if control.is_cancelled() {
            return Err(ExportError::Cancelled);
        }
        for entry in &mut self.cache {
            entry.pinned = false;
        }
        self.requested.clear();
        self.requested_set.clear();
        self.missed = false;
        let requested = &mut self.requested;
        let requested_set = &mut self.requested_set;
        let mut visit = |extent: StreamResourceExtent| {
            let StreamResourceKey::Audio(source) = extent.source else {
                return Err(hex_engine::Invalid(
                    "offline scalar source capture is not prepared",
                ));
            };
            if control.is_cancelled() {
                return Err(hex_engine::Invalid("export cancelled"));
            }
            let pair = (source, extent.page_index);
            if requested_set.insert(pair) {
                requested.push(pair);
            }
            Ok(())
        };
        playback
            .visit_next_stream_chunk(frames, None, &mut visit)
            .map_err(|err| {
                if control.is_cancelled() {
                    ExportError::Cancelled
                } else {
                    ExportError::Render(err)
                }
            })?;
        let count = self.requested.len();
        for index in 0..count {
            if control.is_cancelled() {
                return Err(ExportError::Cancelled);
            }
            let (key, page_index) = self.requested[index];
            self.load_and_pin(key, page_index)?;
        }
        Ok(())
    }

    fn complete_chunk(&mut self) -> Result<(), ExportError> {
        for entry in &mut self.cache {
            entry.pinned = false;
        }
        if self.missed {
            return Err(ExportError::Media(
                "streamed media page miss during cli export".into(),
            ));
        }
        Ok(())
    }

    fn finish(&mut self, control: &ExportControl) -> Result<(), ExportError> {
        if control.is_cancelled() {
            return Err(ExportError::Cancelled);
        }
        Ok(())
    }
}
