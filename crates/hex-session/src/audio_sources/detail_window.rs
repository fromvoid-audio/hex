//! Bounded, cancellable on-demand PCM detail windows for zoomed file-backed clips.
//! Reads at most [`MAX_WAVEFORM_DETAIL_WINDOW_FRAMES`] project-rate stereo frames
//! from the local playback cache (when available) or a freshly reopened verified
//! WAV reader/resampler, returning a self-contained `Waveform` with retained PCM
//! for exact peak, RMS, overrange and sample-level polyline rendering.
use super::*;
use hex_media::{ResampleKernel, ResamplePlan, ResampleVersion, waveform};

/// Largest on-demand waveform detail window (~5.46 s at 48 kHz, ~2 MiB PCM).
pub const MAX_WAVEFORM_DETAIL_WINDOW_FRAMES: usize = 262_144;
const DETAIL_READ_CHUNK_FRAMES: usize = 4096;
const DETAIL_MAX_SCRATCH_FRAMES: usize = 4096;

/// Content-addressed identity for caching derived waveform detail windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WaveformDetailIdentity {
    pub fingerprint: [u8; 32],
    pub project_rate: u32,
    pub conversion: u32,
    pub playback_frames: u64,
}

/// The verified reader and PCM availability for one detail read. A failed
/// read can be remembered without retaining the manifest, audio or file handle.
#[derive(Debug)]
pub struct WaveformDetailBinding {
    facts: std::sync::Weak<VerifiedAudioFileFacts>,
    prepared: bool,
}

impl WaveformDetailBinding {
    pub fn matches(&self, file: &VerifiedAudioFile) -> bool {
        self.facts.as_ptr() == Arc::as_ptr(&file.facts)
            && self.prepared == file.playback_cache.get().is_some()
    }
}

impl VerifiedAudioFile {
    /// Content-addressed identity of this verified source's project-rate audio.
    pub fn waveform_detail_identity(&self) -> WaveformDetailIdentity {
        WaveformDetailIdentity {
            fingerprint: *self.fingerprint(),
            project_rate: self.project_rate(),
            conversion: self.conversion_version(),
            playback_frames: self.playback_frames(),
        }
    }

    /// Identify this reader for failure caching. Successful PCM remains shareable by content.
    pub fn waveform_detail_binding(&self) -> WaveformDetailBinding {
        WaveformDetailBinding {
            facts: Arc::downgrade(&self.facts),
            prepared: self.playback_cache.get().is_some(),
        }
    }

    /// Read a bounded, verified project-rate PCM window `[start..end)` for zoomed
    /// clip waveform rendering without retaining whole-file PCM.
    pub fn read_waveform_detail_window(
        &self,
        start: u64,
        end: u64,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Arc<waveform::Waveform>, SessionError> {
        if start >= end || end > self.playback_frames() {
            return Err(SessionError::Invalid(
                "waveform detail window outside playback range",
            ));
        }
        let len = usize::try_from(end - start)
            .map_err(|_| SessionError::Invalid("waveform detail window exceeds platform"))?;
        if len > MAX_WAVEFORM_DETAIL_WINDOW_FRAMES {
            return Err(SessionError::Invalid(
                "waveform detail window exceeds frame budget",
            ));
        }
        if cancelled() {
            return Err(SessionError::Invalid("waveform detail window cancelled"));
        }

        let mut original = if self.playback_cache.get().is_none() {
            Some(self.open_waveform_reader(&mut cancelled)?)
        } else {
            None
        };
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(len)
            .map_err(|_| SessionError::Allocation)?;
        frames.resize(len, [0.0; 2]);

        if let Some((_, cache)) = self.playback_cache.get() {
            let mut offset = 0usize;
            for chunk in frames.chunks_mut(DETAIL_READ_CHUNK_FRAMES) {
                if cancelled() {
                    return Err(SessionError::Invalid("waveform detail window cancelled"));
                }
                if cache.read(start + offset as u64, chunk).is_err() {
                    original = Some(self.open_waveform_reader(&mut cancelled)?);
                    break;
                }
                offset += chunk.len();
            }
        }

        if let Some(reader) = original {
            self.read_original_detail_frames(reader, start, &mut frames, &mut cancelled)?;
        }

        summarize_detail_frames(self.project_rate(), frames, cancelled)
    }

    /// Prepare just the attack of a marked project sample on a control worker.
    /// Use the same verified data and conversion as streaming playback.
    pub fn live_paste_window(
        &self,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<hex_engine::playback::LivePasteWindow, SessionError> {
        use hex_engine::playback::LivePasteWindow;
        let end = self
            .playback_frames()
            .min(LivePasteWindow::MAX_FRAMES as u64);
        let mut frames = Vec::with_capacity(end as usize);
        self.for_each_playback_chunk(0, end, &mut cancelled, &mut |chunk| {
            frames.extend_from_slice(chunk);
            Ok(())
        })?;
        Ok(LivePasteWindow::new(self.project_rate(), &frames)?)
    }

    /// Stream verified project-rate stereo PCM over `[start..end)` in bounded
    /// chunks without allocating whole-file PCM. Uses the local playback cache
    /// when available and falls back to the verified WAV reader/resampler.
    pub(crate) fn for_each_playback_chunk(
        &self,
        start: u64,
        end: u64,
        cancelled: &mut impl FnMut() -> bool,
        on_chunk: &mut impl FnMut(&[[f32; 2]]) -> Result<(), SessionError>,
    ) -> Result<(), SessionError> {
        if start > end || end > self.playback_frames() {
            return Err(SessionError::Invalid(
                "audio scan window outside playback range",
            ));
        }
        if start == end {
            return Ok(());
        }
        if cancelled() {
            return Err(SessionError::Invalid("audio scan cancelled"));
        }

        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(DETAIL_READ_CHUNK_FRAMES)
            .map_err(|_| SessionError::Allocation)?;
        buffer.resize(DETAIL_READ_CHUNK_FRAMES, [0.0; 2]);

        let mut cursor = start;
        if let Some((_, cache)) = self.playback_cache.get() {
            let mut cache_ok = true;
            while cursor < end {
                if cancelled() {
                    return Err(SessionError::Invalid("audio scan cancelled"));
                }
                let take = usize::try_from((end - cursor).min(DETAIL_READ_CHUNK_FRAMES as u64))
                    .map_err(|_| SessionError::Invalid("audio scan chunk overflow"))?;
                if cache.read(cursor, &mut buffer[..take]).is_err() {
                    cache_ok = false;
                    break;
                }
                on_chunk(&buffer[..take])?;
                cursor += take as u64;
            }
            if cache_ok {
                return Ok(());
            }
        }

        let mut reader = self.open_waveform_reader(cancelled)?;
        if self.source_rate() == self.project_rate() {
            let chunk_size = reader.max_window_frames().min(DETAIL_READ_CHUNK_FRAMES);
            if chunk_size == 0 {
                return Err(SessionError::Invalid(
                    "audio scan source window exceeds reservation",
                ));
            }
            while cursor < end {
                if cancelled() {
                    return Err(SessionError::Invalid("audio scan cancelled"));
                }
                let take = usize::try_from((end - cursor).min(chunk_size as u64))
                    .map_err(|_| SessionError::Invalid("audio scan chunk overflow"))?;
                let read = reader.read_frames_into_with_cancel(
                    cursor,
                    &mut buffer[..take],
                    &mut *cancelled,
                )?;
                if read != take {
                    return Err(SessionError::Invalid("audio scan source window incomplete"));
                }
                on_chunk(&buffer[..take])?;
                cursor += take as u64;
            }
            return Ok(());
        }

        let kernel = ResampleKernel::with_version(
            self.source_rate(),
            self.project_rate(),
            ResampleVersion::for_conversion(self.conversion_version())?,
        )?;
        let plan = ResamplePlan::with_kernel(
            kernel,
            self.source_frames(),
            self.source_frames(),
            self.playback_frames(),
            DETAIL_READ_CHUNK_FRAMES,
        )?;
        let scratch_count = reader.max_window_frames().min(DETAIL_MAX_SCRATCH_FRAMES);
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(scratch_count)
            .map_err(|_| SessionError::Allocation)?;
        scratch.resize(scratch_count, [0.0; 2]);

        while cursor < end {
            if cancelled() {
                return Err(SessionError::Invalid("audio scan cancelled"));
            }
            let mut take = usize::try_from((end - cursor).min(DETAIL_READ_CHUNK_FRAMES as u64))
                .map_err(|_| SessionError::Invalid("audio scan chunk overflow"))?;
            loop {
                let (first, last) = plan.required_source_range(cursor, take)?;
                if last
                    .checked_sub(first)
                    .is_some_and(|count| count <= scratch_count as u64)
                {
                    break;
                }
                if take == 1 {
                    return Err(SessionError::Invalid(
                        "audio scan source window exceeds reservation",
                    ));
                }
                take /= 2;
            }
            plan.render_verified_wav_window_with_cancel(
                &mut reader,
                cursor,
                &mut buffer[..take],
                &mut scratch,
                &mut *cancelled,
            )?;
            on_chunk(&buffer[..take])?;
            cursor += take as u64;
        }
        Ok(())
    }

    fn read_original_detail_frames(
        &self,
        mut reader: VerifiedWavReader,
        start: u64,
        frames: &mut [[f32; 2]],
        cancelled: &mut impl FnMut() -> bool,
    ) -> Result<(), SessionError> {
        if self.source_rate() == self.project_rate() {
            let chunk_size = reader.max_window_frames().min(DETAIL_READ_CHUNK_FRAMES);
            if chunk_size == 0 {
                return Err(SessionError::Invalid(
                    "waveform detail source window exceeds reservation",
                ));
            }
            let mut cursor = start;
            for chunk in frames.chunks_mut(chunk_size) {
                let read = reader.read_frames_into_with_cancel(cursor, chunk, &mut *cancelled)?;
                if read != chunk.len() {
                    return Err(SessionError::Invalid(
                        "waveform detail source window incomplete",
                    ));
                }
                cursor += read as u64;
            }
            return Ok(());
        }
        let kernel = ResampleKernel::with_version(
            self.source_rate(),
            self.project_rate(),
            ResampleVersion::for_conversion(self.conversion_version())?,
        )?;
        let plan = ResamplePlan::with_kernel(
            kernel,
            self.source_frames(),
            self.source_frames(),
            self.playback_frames(),
            DETAIL_READ_CHUNK_FRAMES,
        )?;
        let scratch_count = reader.max_window_frames().min(DETAIL_MAX_SCRATCH_FRAMES);
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(scratch_count)
            .map_err(|_| SessionError::Allocation)?;
        scratch.resize(scratch_count, [0.0; 2]);

        let mut done = 0usize;
        while done < frames.len() {
            if cancelled() {
                return Err(SessionError::Invalid("waveform detail window cancelled"));
            }
            let cursor = start + done as u64;
            let mut take = (frames.len() - done).min(DETAIL_READ_CHUNK_FRAMES);
            loop {
                let (first, last) = plan.required_source_range(cursor, take)?;
                if last
                    .checked_sub(first)
                    .is_some_and(|count| count <= scratch_count as u64)
                {
                    break;
                }
                if take == 1 {
                    return Err(SessionError::Invalid(
                        "waveform detail source window exceeds reservation",
                    ));
                }
                take /= 2;
            }
            plan.render_verified_wav_window_with_cancel(
                &mut reader,
                cursor,
                &mut frames[done..done + take],
                &mut scratch,
                &mut *cancelled,
            )?;
            done += take;
        }
        Ok(())
    }
}

fn summarize_detail_frames(
    project_rate: u32,
    frames: Vec<[f32; 2]>,
    mut cancelled: impl FnMut() -> bool,
) -> Result<Arc<waveform::Waveform>, SessionError> {
    if cancelled() {
        return Err(SessionError::Invalid("waveform detail window cancelled"));
    }
    let count = frames.len().min(waveform::MAX_BINS);
    let audio = Audio::new(project_rate, frames)
        .map_err(|_| SessionError::Invalid("waveform detail window contained invalid audio"))?;
    let summary = waveform::summarize_with_cancel(&audio, count, cancelled)?;
    Ok(Arc::new(summary))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn cancellation_after_reading_pcm_interrupts_the_detail_summary() {
        let mut polls = 0;
        let result = summarize_detail_frames(48_000, vec![[0.25, -0.5]; 16_384], || {
            polls += 1;
            polls == 3
        });
        assert!(matches!(
            result,
            Err(SessionError::Media(hex_media::ImportError::Cancelled))
        ));
    }

    fn write_stereo_16bit_wav(path: &Path, rate: u32, frames: usize) -> Vec<[f32; 2]> {
        let data_bytes = (frames * 4) as u32;
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend(b"RIFF");
        bytes.extend((36 + data_bytes).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        bytes.extend((rate * 4).to_le_bytes());
        bytes.extend(4u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data_bytes.to_le_bytes());
        let mut expected = Vec::with_capacity(frames);
        for i in 0..frames {
            let l_i16 = if i == 12_345 {
                32_000i16
            } else {
                (((i as f32) * 0.031).sin() * 18_000.0) as i16
            };
            let r_i16 = if i == 12_346 {
                -30_000i16
            } else {
                (((i as f32) * 0.017).cos() * 12_000.0) as i16
            };
            bytes.extend(l_i16.to_le_bytes());
            bytes.extend(r_i16.to_le_bytes());
            expected.push([f32::from(l_i16) / 32_768.0, f32::from(r_i16) / 32_768.0]);
        }
        std::fs::write(path, &bytes).unwrap();
        expected
    }

    #[test]
    fn detail_window_reads_exact_identity_and_cached_pcm_and_rejects_invalid_bounds() {
        let temp = crate::test_temp::TempFile::new("detail-window-id", "wav");
        let path: &Path = temp.as_ref();
        let expected = write_stereo_16bit_wav(path, 48_000, 24_000);
        let limits = VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(1 << 20, 100_000, 20, 4096),
            64 * 1024,
        );
        let mut file =
            VerifiedAudioFile::inspect(path.to_owned(), 48_000, limits, || false).unwrap();

        // Direct verified WAV reader path (no playback cache yet).
        assert!(file.playback_cache().is_none());
        // GPUI schedules waveform reads on a macOS dispatch worker with a small stack.
        assert!(
            std::mem::size_of::<hex_media::VerifiedWavReader>() < 16 * 1024,
            "verified reader carries its page on the worker stack"
        );
        let direct = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(512 * 1024)
                .spawn_scoped(scope, || {
                    file.read_waveform_detail_window(10_000, 14_500, || false)
                })
                .expect("start waveform worker")
                .join()
                .expect("waveform worker should finish")
                .expect("direct verified detail window")
        });
        assert_eq!(direct.source_frames(), 4_500);
        assert!(direct.rms_bins().is_some());
        let samples = direct
            .bounded_samples(0..4_500, 4_500)
            .expect("detail window must retain exact PCM");
        assert_eq!(samples, &expected[10_000..14_500]);

        let original_binding = file.waveform_detail_binding();
        assert!(original_binding.matches(&file.clone()));
        // Playback-cache fast path matches bit-for-bit.
        file.prepare_waveform_with_progress(true, || false, |_, _| {})
            .unwrap();
        assert!(file.playback_cache().is_some());
        assert!(!original_binding.matches(&file));
        std::fs::remove_file(path).unwrap();
        let cached = file
            .read_waveform_detail_window(10_000, 14_500, || false)
            .expect("cached detail window");
        assert_eq!(
            cached.bounded_samples(0..4_500, 4_500).unwrap(),
            &expected[10_000..14_500]
        );

        // Reject invalid ranges, oversized windows, and cancellation.
        assert!(
            file.read_waveform_detail_window(100, 100, || false)
                .is_err()
        );
        assert!(
            file.read_waveform_detail_window(200, 100, || false)
                .is_err()
        );
        assert!(
            file.read_waveform_detail_window(0, 24_001, || false)
                .is_err()
        );
        assert!(
            file.read_waveform_detail_window(
                0,
                MAX_WAVEFORM_DETAIL_WINDOW_FRAMES as u64 + 1,
                || false,
            )
            .is_err()
        );
        assert!(
            file.read_waveform_detail_window(10_000, 14_500, || true)
                .is_err()
        );
        let cached_binding = file.waveform_detail_binding();
        assert!(cached_binding.matches(&file));
        drop(file);
        assert!(cached_binding.facts.upgrade().is_none());
    }

    #[test]
    fn identity_detail_obeys_small_and_empty_reader_windows() {
        let temp = crate::test_temp::TempFile::new("identity-detail-bounds", "wav");
        let path: &Path = temp.as_ref();
        let expected = write_stereo_16bit_wav(path, 48_000, 80);
        for window in [0, 7] {
            let limits = VerifiedWavReaderLimits::new(
                hex_media::WavReaderLimits::new(1 << 20, 100_000, 20, window),
                64 * 1024,
            );
            let file =
                VerifiedAudioFile::inspect(path.to_owned(), 48_000, limits, || false).unwrap();
            let detail = file.read_waveform_detail_window(41, 80, || false);
            if window == 0 {
                assert!(detail.is_err());
            } else {
                assert_eq!(
                    detail.unwrap().bounded_samples(0..39, 39).unwrap(),
                    &expected[41..]
                );
            }
        }
    }

    #[test]
    fn detail_window_matches_resampled_project_rate_audio() {
        let temp = crate::test_temp::TempFile::new("detail-window-resample", "wav");
        let path: &Path = temp.as_ref();
        write_stereo_16bit_wav(path, 44_100, 16_000);
        let limits = VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(1 << 20, 100_000, 20, 4096),
            64 * 1024,
        );
        let mut file =
            VerifiedAudioFile::inspect(path.to_owned(), 48_000, limits, || false).unwrap();

        // Direct verified resampled read without playback cache.
        let direct = file
            .read_waveform_detail_window(4_096, 8_192, || false)
            .expect("resampled detail window");
        assert_eq!(direct.source_frames(), 4_096);
        let direct_samples = direct.bounded_samples(0..4_096, 4_096).unwrap();

        // Compare against full prepared playback cache at the exact same window.
        file.prepare_waveform_with_progress(true, || false, |_, _| {})
            .unwrap();
        let (_, cache) = file.playback_cache().expect("resampled playback cache");
        let mut cached_pcm = vec![[0.0; 2]; 4_096];
        cache.read(4_096, &mut cached_pcm).unwrap();
        assert_eq!(direct_samples, cached_pcm.as_slice());
    }
}
