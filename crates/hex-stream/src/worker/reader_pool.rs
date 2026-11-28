//! Bounded LRU file-descriptor pool of verified WAV readers owned by the stream worker.
use super::render::map_import_error;
use crate::types::StreamFailureKind;
use hex_media::{
    VerifiedReaderDataLayout, VerifiedWavManifest, VerifiedWavReader, VerifiedWavReaderLimits,
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

/// Maximum simultaneously open `VerifiedWavReader` file descriptors held by the
/// ordinary stream worker. Kept well below macOS's default soft
/// `RLIMIT_NOFILE = 256` so 512-source projects never fail with `EMFILE`.
pub(crate) const MAX_OPEN_STREAM_READERS: usize = 64;

pub(super) struct AssetEntry {
    pub(super) path: PathBuf,
    pub(super) limits: VerifiedWavReaderLimits,
    pub(super) manifest: VerifiedWavManifest,
    pub(super) source_rate: u32,
    pub(super) source_frames: u64,
    pub(super) max_window_frames: usize,
    pub(super) data_layout: VerifiedReaderDataLayout,
    reader: Option<Box<VerifiedWavReader>>,
    last_used: u64,
    retired_raw_page_reads: u64,
}

pub(crate) struct ReaderPool {
    pub(super) assets: Vec<AssetEntry>,
    max_open: usize,
    open_count: usize,
    tick: u64,
}

impl ReaderPool {
    pub(super) fn with_capacity(
        max_open: usize,
        capacity: usize,
    ) -> Result<Self, StreamFailureKind> {
        let mut assets = Vec::new();
        assets
            .try_reserve_exact(capacity)
            .map_err(|_| StreamFailureKind::DecodeFailed)?;
        Ok(Self {
            assets,
            max_open: max_open.max(1),
            open_count: 0,
            tick: 0,
        })
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }

    pub(super) fn find_matching(
        &self,
        path: &Path,
        fingerprint: &[u8; 32],
        limits: VerifiedWavReaderLimits,
    ) -> Option<usize> {
        self.assets.iter().position(|entry| {
            entry.path == path
                && entry.manifest.fingerprint() == fingerprint
                && entry.limits == limits
        })
    }

    pub(super) fn evict_if_full(&mut self) {
        while self.open_count >= self.max_open {
            let Some(victim) = self
                .assets
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.reader.is_some())
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(index, _)| index)
            else {
                break;
            };
            if let Some(reader) = self.assets[victim].reader.take() {
                self.assets[victim].retired_raw_page_reads = self.assets[victim]
                    .retired_raw_page_reads
                    .saturating_add(reader.raw_page_reads());
                self.assets[victim].last_used = 0;
                self.open_count = self.open_count.saturating_sub(1);
            }
        }
    }

    pub(super) fn insert_open(
        &mut self,
        path: PathBuf,
        limits: VerifiedWavReaderLimits,
        reader: VerifiedWavReader,
    ) -> Result<usize, StreamFailureKind> {
        let entry = AssetEntry {
            path,
            limits,
            manifest: reader.manifest().clone(),
            source_rate: reader.sample_rate(),
            source_frames: reader.source_frames(),
            max_window_frames: reader.max_window_frames(),
            data_layout: reader.control_data_layout(),
            reader: Some(Box::new(reader)),
            last_used: self.next_tick(),
            retired_raw_page_reads: 0,
        };
        let index = self.assets.len();
        self.assets
            .try_reserve(1)
            .map_err(|_| StreamFailureKind::DecodeFailed)?;
        self.assets.push(entry);
        self.open_count += 1;
        Ok(index)
    }

    pub(super) fn reader_mut(
        &mut self,
        asset_index: usize,
        stop: &AtomicBool,
    ) -> Result<&mut VerifiedWavReader, StreamFailureKind> {
        if self.assets[asset_index].reader.is_none() {
            self.evict_if_full();
            let entry = &self.assets[asset_index];
            let opened = VerifiedWavReader::open_verified_with_cancel(
                &entry.path,
                entry.limits,
                entry.manifest.clone(),
                || stop.load(Ordering::Acquire),
            )
            .map_err(map_import_error)?;
            self.assets[asset_index].reader = Some(Box::new(opened));
            self.open_count += 1;
        }
        let tick = self.next_tick();
        let entry = &mut self.assets[asset_index];
        entry.last_used = tick;
        entry
            .reader
            .as_deref_mut()
            .ok_or(StreamFailureKind::DecodeFailed)
    }

    pub(super) fn asset(&self, asset_index: usize) -> &AssetEntry {
        &self.assets[asset_index]
    }

    #[cfg(test)]
    pub(super) fn open_reader_count(&self) -> usize {
        self.open_count
    }

    #[cfg(test)]
    pub(super) fn asset_count(&self) -> usize {
        self.assets.len()
    }

    #[cfg(test)]
    pub(super) fn raw_page_reads(&self, asset_index: usize) -> u64 {
        let entry = &self.assets[asset_index];
        entry.retired_raw_page_reads + entry.reader.as_ref().map_or(0, |r| r.raw_page_reads())
    }

    #[cfg(test)]
    pub(super) fn page_digests(&self, asset_index: usize) -> &[[u8; 32]] {
        self.assets[asset_index].manifest.page_digests()
    }
}
