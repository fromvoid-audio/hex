//! Pinned page chunk preparation, trait adapters (`MediaPages`,
//! `PreparedExportPages`, `PreparedPrerollPages`), and post-render verification
//! for `VerifiedPages`.
use super::{
    PAGE_POLL, PREPARATION_TIMEOUT,
    derived::{Cancellation, check, media},
};
use hex_engine::{
    BorrowedMediaPage, MediaPages, SessionPlayback, StreamPageExtent, StreamSourceKey,
};
use hex_export::{ExportControl, ExportError, PreparedExportPages};
use hex_session::VerifiedAudioFile;
use hex_stream::{
    PageKey, SourceDefinition, StreamConfig, StreamFailure, StreamFailureKind, StreamRuntime,
};
use std::{sync::atomic::AtomicBool, time::Instant};

pub(super) struct VerifiedPages {
    pub(super) config: StreamConfig,
    pub(super) definitions: Option<Vec<SourceDefinition>>,
    pub(super) granulars: Option<Vec<hex_engine::audio_transform::StreamedGranularRoot>>,
    pub(super) files: Vec<(StreamSourceKey, VerifiedAudioFile)>,
    pub(super) runtime: Option<StreamRuntime>,
    pub(super) extents: Vec<StreamPageExtent>,
    pub(super) keys: Vec<PageKey>,
    pub(super) missed: bool,
}

impl MediaPages for VerifiedPages {
    fn page(&mut self, key: StreamSourceKey, index: u64) -> Option<BorrowedMediaPage<'_>> {
        let page = self
            .runtime
            .as_mut()
            .and_then(|runtime| runtime.page(key, index));
        if page.is_none() {
            self.missed = true;
        }
        page
    }
    fn request_page(&mut self, _key: StreamSourceKey, _index: u64) {
        // A render-side request means preflight was incomplete. Never retry DSP
        // after it has already advanced using source-local fallback silence.
        self.missed = true;
    }
}

impl VerifiedPages {
    pub(super) fn prepare_stream_chunk(
        &mut self,
        playback: &SessionPlayback,
        frames: usize,
        ordinary: bool,
        control: &impl Cancellation,
    ) -> Result<usize, ExportError> {
        check(control)?;
        self.extents.clear();
        self.keys.clear();
        self.missed = false;
        let maximum = self.config.page_buffers;
        let extents = &mut self.extents;
        let mut visit = |extent: hex_engine::StreamResourceExtent| {
            let hex_engine::StreamResourceKey::Audio(source) = extent.source else {
                return Err(hex_engine::Invalid(
                    "offline scalar source capture is not prepared",
                ));
            };
            let extent = StreamPageExtent {
                source,
                page_index: extent.page_index,
                start: extent.start,
                end: extent.end,
            };
            if control.is_cancelled() {
                return Err(hex_engine::Invalid("export cancelled"));
            }
            if extent.start >= extent.end || extent.end > hex_engine::STREAM_PAGE_FRAMES {
                return Err(hex_engine::Invalid("invalid offline stream extent"));
            }
            let key = (extent.source, extent.page_index);
            match extents.binary_search_by_key(&key, |old| (old.source, old.page_index)) {
                Ok(index) => {
                    extents[index].start = extents[index].start.min(extent.start);
                    extents[index].end = extents[index].end.max(extent.end);
                }
                Err(index) => {
                    if extents.len() == maximum {
                        return Err(hex_engine::Invalid(
                            "offline export page demand exceeds its fixed pool",
                        ));
                    }
                    extents.insert(index, extent);
                }
            }
            Ok(())
        };
        let window = (if ordinary {
            playback.visit_ordinary_stream_chunk(frames, None, &mut visit)
        } else {
            playback.visit_next_stream_chunk(frames, None, &mut visit)
        })
        .map_err(|error| {
            if control.is_cancelled() {
                ExportError::Cancelled
            } else {
                ExportError::Render(error)
            }
        })?;
        if self.extents.is_empty() {
            return Ok(window.frames);
        }
        for extent in &self.extents {
            if self
                .files
                .binary_search_by_key(&extent.source, |(key, _)| *key)
                .is_err()
            {
                return Err(ExportError::Invalid("export demand has no captured file"));
            }
            self.keys.push(PageKey {
                source: extent.source,
                page_index: extent.page_index,
            });
        }
        self.ensure_runtime(control, self.keys.len())?;
        let capacity = self
            .runtime
            .as_ref()
            .map_or(0, StreamRuntime::page_capacity);
        if self.keys.len() > capacity {
            return Err(ExportError::Invalid(
                "offline export page demand exceeds simultaneous cache capacity",
            ));
        }
        let first_key = self
            .keys
            .first()
            .copied()
            .ok_or(ExportError::Invalid("offline export page demand is empty"))?;
        if let Some(runtime) = self.runtime.as_mut() {
            runtime.unpin_all();
        }
        let deadline = Instant::now() + PREPARATION_TIMEOUT;
        loop {
            check(control)?;
            let runtime = self
                .runtime
                .as_mut()
                .ok_or(ExportError::Invalid("offline stream worker is unavailable"))?;
            // Protect the required subset across pumps. A full cache could
            // otherwise evict a required page while loading another.
            for key in &self.keys {
                runtime.pin_pages(std::slice::from_ref(key));
            }
            runtime.pump_ready(self.config.max_ready_pages_per_pump);
            let mut failures = [StreamFailure {
                key: first_key.source.into(),
                page_index: 0,
                kind: StreamFailureKind::Cancelled,
            }];
            if runtime.take_failures(&mut failures) != 0 {
                return Err(self.failure(failures[0], control));
            }
            if runtime.pin_pages(&self.keys) {
                for extent in &self.extents {
                    let page = runtime
                        .page(extent.source, extent.page_index)
                        .ok_or(ExportError::Invalid("pinned export page is unavailable"))?;
                    if page.page_index != extent.page_index || page.frames.len() < extent.end {
                        return Err(ExportError::Invalid(
                            "verified export page is short or mismatched",
                        ));
                    }
                }
                // Pipeline the next 2 sequential pages on spare pool slots so
                // the disk worker decodes and verifies ahead of the render loop.
                if capacity >= self.keys.len().saturating_add(4) {
                    let mut prefetched = false;
                    for key in &self.keys {
                        if !key.source.is_raw() {
                            continue;
                        }
                        let Ok(index) = self
                            .files
                            .binary_search_by_key(&key.source, |(source, _)| *source)
                        else {
                            continue;
                        };
                        let total_pages = self.files[index]
                            .1
                            .playback_frames()
                            .div_ceil(hex_engine::STREAM_PAGE_FRAMES as u64);
                        for ahead in 1..=2_u64 {
                            let next_page = key.page_index.saturating_add(ahead);
                            if next_page < total_pages
                                && runtime.page(key.source, next_page).is_none()
                            {
                                runtime.prefetch_page(key.source, next_page);
                                prefetched = true;
                            }
                        }
                    }
                    if prefetched {
                        runtime.wake_worker();
                    }
                }
                return Ok(window.frames);
            }
            // When the pool has spare slots, batch missing keys so multi-page
            // chunks do not stall one page per park cycle. When tight, admit
            // one missing page at a time so pumping returns evicted buffers.
            if capacity >= self.keys.len().saturating_add(2) {
                let mut requested = false;
                for key in &self.keys {
                    if runtime.page(key.source, key.page_index).is_none() {
                        runtime.request_page(key.source, key.page_index);
                        requested = true;
                    }
                }
                if requested {
                    runtime.wake_worker();
                }
            } else if let Some(key) = self
                .keys
                .iter()
                .find(|key| runtime.page(key.source, key.page_index).is_none())
            {
                runtime.request_page(key.source, key.page_index);
                runtime.wake_worker();
            }
            if Instant::now() >= deadline {
                return Err(ExportError::Media(
                    "media pages timed out; check the source disk and retry".into(),
                ));
            }
            std::thread::park_timeout(PAGE_POLL);
        }
    }

    /// A fresh start normally consumes no offline pages. The live stream verifies
    /// its own pages; only a missing or changed file stamp needs a full rescan.
    pub(super) fn finish_fresh_seek(
        &mut self,
        control: &impl Cancellation,
    ) -> Result<(), ExportError> {
        if self.runtime.is_some() {
            return self.finish_pages(control);
        }
        self.verify_originals(control, VerifyStampPolicy::AnySourceStamp)
    }

    pub(super) fn finish_pages(&mut self, control: &impl Cancellation) -> Result<(), ExportError> {
        check(control)?;
        if let Some(mut runtime) = self.runtime.take() {
            runtime.unpin_all();
            let report = runtime.shutdown().map_err(media)?;
            if !report.worker_joined
                || !report.accounting_complete
                || report.page_buffers != self.config.page_buffers
            {
                return Err(ExportError::Invalid(
                    "offline stream cleanup did not balance",
                ));
            }
        }
        // Every rendered page was already SHA-256 verified against the captured
        // manifest during streaming. On volumes with inode + nanosecond ctime
        // guarantees (APFS), an unchanged durable stamp proves the pathname was
        // neither edited in place nor atomically replaced; any mismatch or
        // non-APFS volume falls back to full descriptor re-hashing.
        self.verify_originals(control, VerifyStampPolicy::DurableStampOnly)
    }

    fn verify_originals(
        &self,
        control: &impl Cancellation,
        policy: VerifyStampPolicy,
    ) -> Result<(), ExportError> {
        // Adjacent pitch/warp variants commonly share one original binding.
        let mut last_verified = None;
        let mut last_stamped = None;
        for (_, file) in &self.files {
            check(control)?;
            if last_verified == Some(file)
                || last_stamped.is_some_and(|previous| file.shares_captured_source_stamp(previous))
            {
                continue;
            }
            let stamp_ok = match policy {
                VerifyStampPolicy::AnySourceStamp => file.has_unchanged_source_stamp(),
                VerifyStampPolicy::DurableStampOnly => file.has_unchanged_durable_source_stamp(),
            };
            if stamp_ok {
                last_stamped = Some(file);
            } else {
                verify_original(file, control)?;
                last_verified = Some(file);
                last_stamped = None;
            }
        }
        check(control)
    }
}

#[derive(Clone, Copy)]
enum VerifyStampPolicy {
    AnySourceStamp,
    DurableStampOnly,
}

fn verify_original(
    file: &VerifiedAudioFile,
    control: &impl Cancellation,
) -> Result<(), ExportError> {
    // The digest belongs to the opened descriptor. An external editor can
    // replace its pathname while a long final verification is reading it.
    let before = hex_media::SourceFileIdentity::observe(file.path()).map_err(media)?;
    let reader =
        hex_media::VerifiedWavReader::open_with_cancel(file.path(), file.reader_limits(), || {
            control.is_cancelled()
        })
        .map_err(|error| {
            if control.is_cancelled() {
                ExportError::Cancelled
            } else {
                media(error)
            }
        })?;
    if reader.fingerprint() != file.fingerprint()
        || hex_media::SourceFileIdentity::observe(file.path()).map_err(media)? != before
    {
        return Err(ExportError::Media(format!(
            "original media changed; reopen or relink {}",
            file.path().display()
        )));
    }
    Ok(())
}

impl PreparedExportPages for VerifiedPages {
    fn prepare_chunk(
        &mut self,
        playback: &SessionPlayback,
        frames: usize,
        control: &ExportControl,
    ) -> Result<(), ExportError> {
        let width = self.prepare_stream_chunk(playback, frames, false, control)?;
        if width != frames {
            return Err(ExportError::Invalid("linear export demand width differs"));
        }
        Ok(())
    }
    fn complete_chunk(&mut self) -> Result<(), ExportError> {
        if let Some(runtime) = self.runtime.as_mut() {
            runtime.unpin_all();
        }
        if self.missed {
            Err(ExportError::Invalid(
                "export encountered an unexpected media page miss",
            ))
        } else {
            Ok(())
        }
    }
    fn finish(&mut self, control: &ExportControl) -> Result<(), ExportError> {
        self.finish_pages(control)
    }
}

pub(super) fn seek_error(error: ExportError) -> hex_engine::ArrangementPrerollError {
    match error {
        ExportError::Cancelled => hex_engine::ArrangementPrerollError::Cancelled,
        ExportError::Invalid(message) => {
            hex_engine::ArrangementPrerollError::MediaPreparation(message)
        }
        _ => hex_engine::ArrangementPrerollError::MediaPreparation(
            "file-backed seek media unavailable; reopen or relink the source",
        ),
    }
}

impl hex_engine::PreparedPrerollPages for VerifiedPages {
    fn prepare_chunk(
        &mut self,
        playback: &SessionPlayback,
        maximum_frames: usize,
        cancelled: &AtomicBool,
    ) -> Result<usize, hex_engine::ArrangementPrerollError> {
        self.prepare_stream_chunk(playback, maximum_frames, true, cancelled)
            .map_err(seek_error)
    }
    fn complete_chunk(&mut self) -> Result<(), hex_engine::ArrangementPrerollError> {
        PreparedExportPages::complete_chunk(self).map_err(seek_error)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::path::Path;

    #[test]
    fn original_path_replacement_during_final_hash_refuses_publication() {
        let dir = crate::test_temp::TestTempDir::new("hex-verify-original");
        let path = dir.join("source.wav");
        let replacement = dir.join("changed.wav");
        let cancelled = AtomicBool::new(false);
        for (target, sample) in [(&path, 0.25), (&replacement, -0.5)] {
            hex_export::write_float_wav_new(target, 48_000, 8192, &cancelled, |output| {
                output.fill([sample; 2]);
                Ok(())
            })
            .unwrap();
        }
        let limits = hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(1 << 20, 65536, 128, 4096),
            1 << 20,
        );
        let file = VerifiedAudioFile::inspect(path.clone(), 48000, limits, || false).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(modified)
            .unwrap();

        // The reader checks cancellation once before opening, then again at
        // the first digest chunk. Replace the path while it holds the old file.
        struct Swap<'a> {
            path: &'a Path,
            replacement: &'a Path,
            polls: Cell<usize>,
        }
        impl Cancellation for Swap<'_> {
            fn is_cancelled(&self) -> bool {
                let n = self.polls.get();
                self.polls.set(n + 1);
                if n == 1 {
                    std::fs::rename(self.replacement, self.path).unwrap();
                }
                false
            }
        }
        let swap = Swap {
            path: &path,
            replacement: &replacement,
            polls: Cell::new(0),
        };
        let result = verify_original(&file, &swap);
        assert!(swap.polls.get() >= 2 && !replacement.exists());
        assert!(
            matches!(result, Err(ExportError::Media(_))),
            "replaced original passed final verification"
        );
    }
}
