//! Finder WAV analysis cache. The source verifier owns all audio facts.
//! The v2 packet contains a verified page manifest plus project-rate peak and
//! per-bin mean-square (RMS) bins (`count * 24` payload bytes). Legacy v1
//! peak-only packets (`count * 16` bytes) still restore the verified manifest
//! while leaving `waveform = None` so the caller rebuilds peaks + RMS once.
//! Invalid, changed or unauthenticated data is simply prepared again.
use super::*;
use hex_media::waveform::{Peak, Waveform};
use hex_storage::wav_analysis;

const MAX_BINS: usize = hex_media::waveform::MAX_BINS;
const HEADER: usize = 32 + 1 + 4 + 4 + 4 + 8 + 1 + 4;
const RECORDS_PER_CANCEL_CHECK: usize = 4096;
const PEAK_BIN_BYTES: usize = 16;
const RMS_BIN_BYTES: usize = 8;
const PEAK_AND_RMS_BIN_BYTES: usize = PEAK_BIN_BYTES + RMS_BIN_BYTES;

fn wav_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["wav", "wave", "rf64", "bw64"]
            .iter()
            .any(|suffix| e.eq_ignore_ascii_case(suffix))
    })
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
    let (a, b) = bytes.split_at_checked(N)?;
    *bytes = b;
    a.try_into().ok()
}

impl VerifiedAudioFile {
    pub(crate) fn load_analysis(
        dir: &Path,
        path: &Path,
        project_rate: u32,
        conversion: Option<u32>,
        limits: VerifiedWavReaderLimits,
        mut cancel: impl FnMut() -> bool,
    ) -> Option<Self> {
        if cancel() || !wav_path(path) {
            return None;
        }
        let identity = hex_media::SourceFileIdentity::observe(path).ok()??;
        let stamp = identity.analysis_stamp()?;
        let limit = limits
            .max_manifest_bytes
            .checked_add(HEADER + MAX_BINS * PEAK_AND_RMS_BIN_BYTES)?;
        let bytes = wav_analysis::load(dir, path, &stamp, limit, &mut cancel)?;
        let mut input = bytes.as_slice();
        let fingerprint = take(&mut input)?;
        let finite = match take(&mut input)? {
            [0] => false,
            [1] => true,
            _ => return None,
        };
        let pages = u32::from_le_bytes(take(&mut input)?) as usize;
        let (digests, tail) = input.split_at_checked(pages.checked_mul(32)?)?;
        input = tail;
        let manifest = hex_media::VerifiedWavManifest::from_local_analysis(
            identity,
            fingerprint,
            digests,
            finite,
            limits,
        )
        .ok()?;
        let mut reader =
            VerifiedWavReader::open_verified_with_cancel(path, limits, manifest, &mut cancel)
                .ok()?;
        if !wav_analysis::permits_metadata_reuse(path) {
            reader
                .track_complete_verification(limits.max_manifest_bytes)
                .ok()?
                .finish(&mut cancel)
                .ok()?;
        }
        let mut source = Self::from_reader(
            path.to_owned(),
            project_rate,
            conversion,
            limits,
            Some(identity),
            reader,
        )
        .ok()?;
        let rate = u32::from_le_bytes(take(&mut input)?);
        let law = u32::from_le_bytes(take(&mut input)?);
        let frames = u64::from_le_bytes(take(&mut input)?);
        let identical = match take(&mut input)? {
            [0] => false,
            [1] => true,
            _ => return None,
        };
        let count = u32::from_le_bytes(take(&mut input)?) as usize;
        if count > MAX_BINS {
            return None;
        }
        let has_rms = if count == 0 {
            if !input.is_empty() {
                return None;
            }
            false
        } else if count.checked_mul(PEAK_AND_RMS_BIN_BYTES)? == input.len() {
            true
        } else if count.checked_mul(PEAK_BIN_BYTES)? == input.len() {
            // Legacy v1 peak-only sidecar: preserve the verified manifest and
            // let the caller rebuild peak + RMS bins once without re-verifying.
            false
        } else {
            return None;
        };
        let expected_bins = usize::try_from(frames).ok()?.min(MAX_BINS);
        if has_rms
            && rate == project_rate
            && law == source.conversion_version()
            && frames == source.playback_frames()
            && count == expected_bins
            && count != 0
        {
            let mut bins = Vec::new();
            bins.try_reserve_exact(count).ok()?;
            for _ in 0..count {
                let mut peak = || -> Option<Peak> {
                    Some(Peak {
                        min: f32::from_le_bytes(take(&mut input)?),
                        max: f32::from_le_bytes(take(&mut input)?),
                    })
                };
                bins.push([peak()?, peak()?]);
            }
            let mut mean_squares = Vec::new();
            mean_squares.try_reserve_exact(count).ok()?;
            for _ in 0..count {
                let left = f32::from_le_bytes(take(&mut input)?);
                let right = f32::from_le_bytes(take(&mut input)?);
                mean_squares.push([left, right]);
            }
            let mut wf = Waveform::from_peaks_and_mean_squares(
                usize::try_from(frames).ok()?,
                bins,
                mean_squares,
            )
            .ok()?;
            if identical {
                wf = wf.with_identical_channels().ok()?;
            }
            source.waveform = Some(Arc::new(wf));
            source.analysis_restored = true;
            #[cfg(target_os = "macos")]
            {
                use hex_storage::playback_cache::{PlaybackCache, PlaybackKey};
                let key = PlaybackKey {
                    fingerprint: *source.fingerprint(),
                    frames,
                    rate,
                    conversion: law,
                };
                if let Some(cache) =
                    PlaybackCache::reopen_local(&dir.join("prepared-v1"), key, &mut cancel)
                {
                    let _ = source.playback_cache.set((identity, cache));
                }
                source.playback_cache_restored = source.playback_cache.get().is_some();
            }
        }
        // The optional playback cache can stop for cancellation or an ordinary
        // cache miss. Recheck the request and original path before exposing the analysis.
        if cancel() || hex_media::SourceFileIdentity::observe(path).ok()? != Some(identity) {
            return None;
        }
        Some(source)
    }

    pub(crate) fn publish_analysis(
        &self,
        dir: &Path,
        mut cancel: impl FnMut() -> bool,
    ) -> Option<()> {
        if !wav_path(self.path()) {
            return None;
        }
        if self.analysis_restored
            && (self.playback_cache.get().is_none() || self.playback_cache_restored)
        {
            return (!cancel()).then_some(());
        }
        let identity = self.analysis_identity?;
        let source_is_current = || {
            hex_media::SourceFileIdentity::observe(self.path())
                .ok()
                .flatten()
                == Some(identity)
        };
        if !source_is_current() || cancel() {
            return None;
        }
        #[cfg(target_os = "macos")]
        if !self.playback_cache_restored
            && let Some((_, cache)) = self.playback_cache.get()
        {
            let _ = cache.retain_local(&dir.join("prepared-v1"), &mut cancel);
        }
        if self.analysis_restored {
            return (!cancel() && source_is_current()).then_some(());
        }
        let stamp = identity.analysis_stamp()?;
        let manifest = self.verified_manifest();
        let pages = manifest.page_digests();
        let bins = self.waveform.as_ref().map_or(&[][..], |w| w.bins());
        if bins.len() > MAX_BINS {
            return None;
        }
        let rms_bins = self
            .waveform
            .as_ref()
            .and_then(|w| w.rms_bins())
            .filter(|rms| rms.len() == bins.len());
        let bin_stride = if rms_bins.is_some() {
            PEAK_AND_RMS_BIN_BYTES
        } else {
            PEAK_BIN_BYTES
        };
        let capacity = HEADER
            .checked_add(pages.len().checked_mul(32)?)?
            .checked_add(bins.len().checked_mul(bin_stride)?)?;
        let mut out = Vec::new();
        out.try_reserve_exact(capacity).ok()?;
        out.extend(manifest.fingerprint());
        out.push(u8::from(manifest.has_finite_samples()));
        out.extend(u32::try_from(pages.len()).ok()?.to_le_bytes());
        for chunk in pages.chunks(RECORDS_PER_CANCEL_CHECK) {
            if cancel() {
                return None;
            }
            out.extend_from_slice(chunk.as_flattened());
        }
        out.extend(self.project_rate().to_le_bytes());
        out.extend(self.conversion_version().to_le_bytes());
        out.extend(self.playback_frames().to_le_bytes());
        out.push(u8::from(
            self.waveform
                .as_ref()
                .is_some_and(|w| w.has_identical_channels()),
        ));
        out.extend(u32::try_from(bins.len()).ok()?.to_le_bytes());
        for chunk in bins.chunks(RECORDS_PER_CANCEL_CHECK) {
            if cancel() {
                return None;
            }
            for p in chunk.as_flattened() {
                out.extend(p.min.to_le_bytes());
                out.extend(p.max.to_le_bytes());
            }
        }
        if let Some(rms_bins) = rms_bins {
            for chunk in rms_bins.chunks(RECORDS_PER_CANCEL_CHECK) {
                if cancel() {
                    return None;
                }
                for value in chunk.as_flattened() {
                    out.extend(value.to_le_bytes());
                }
            }
        }
        if cancel() || !source_is_current() {
            return None;
        }
        wav_analysis::publish(dir, self.path(), &stamp, &out).ok()
    }
}

impl crate::PreparedImport {
    // Resident audio keeps its full-resolution display and editable source PCM.
    // Publish a compact project-rate preview and manifest for future file-backed imports.
    pub(crate) fn publish_finder_analysis(
        &self,
        dir: &Path,
        rate: u32,
        limits: VerifiedWavReaderLimits,
        mut cancel: impl FnMut() -> bool,
    ) -> Option<()> {
        if !wav_path(&self.path) {
            return None;
        }
        let identity = self.file_identity?;
        if hex_media::SourceFileIdentity::observe(&self.path).ok()? != Some(identity) {
            return None;
        }
        if VerifiedAudioFile::load_analysis(dir, &self.path, rate, None, limits, &mut cancel)
            .is_some_and(|s| s.cached_waveform().is_some())
        {
            return Some(());
        }
        let mut source = VerifiedAudioFile::inspect_inner(
            self.path.clone(),
            rate,
            Some(self.conversion_version),
            limits,
            &mut cancel,
            |_, _| {},
        )
        .ok()?;
        if source.analysis_identity != Some(identity) || cancel() {
            return None;
        }
        // The import already summarized this exact project-rate PCM at MAX_BINS.
        // The receipt writer serializes only its peak, RMS and channel metadata.
        source.waveform = Some(Arc::clone(&self.waveform));
        source.publish_analysis(dir, cancel)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    /// Measures preparation and checked reuse on a private copy, excluding the copy itself.
    #[test]
    #[cfg(target_os = "macos")]
    #[ignore = "opt-in timing with HEX_ANALYSIS_BENCH_WAV"]
    fn measure_repeat_wav_analysis() {
        let input = std::env::var_os("HEX_ANALYSIS_BENCH_WAV").unwrap();
        let temp = crate::test_temp::TempDir::new("analysis-bench");
        let path = temp.join("fixture.wav");
        std::fs::copy(input, &path).unwrap();
        let cache = temp.join("receipts");
        let limits = VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(1 << 32, 1 << 29, 128, 4096),
            32 << 20,
        );
        let rate = std::env::var("HEX_ANALYSIS_BENCH_RATE")
            .ok()
            .map_or(44_100, |r| r.parse().unwrap());
        let cold = std::time::Instant::now();
        let mut source = VerifiedAudioFile::inspect(path.clone(), rate, limits, || false).unwrap();
        source
            .prepare_waveform_with_progress(true, || false, |_, _| {})
            .unwrap();
        source.publish_analysis(&cache, || false).unwrap();
        let cold = cold.elapsed();
        let expected = source.cached_waveform().unwrap().bins().to_vec();
        let cursor = source.playback_frames() - 128;
        let mut expected_pcm = [[0.; 2]; 128];
        source
            .playback_cache()
            .unwrap()
            .1
            .read(cursor, &mut expected_pcm)
            .unwrap();
        drop(source);
        let warm = std::time::Instant::now();
        let source =
            VerifiedAudioFile::load_analysis(&cache, &path, rate, None, limits, || false).unwrap();
        #[cfg(target_os = "macos")]
        assert!(
            source.playback_cache().is_some(),
            "repeat import must restore playable data"
        );
        let warm = warm.elapsed();
        let mut pcm = [[0.; 2]; 128];
        source
            .playback_cache()
            .unwrap()
            .1
            .read(cursor, &mut pcm)
            .unwrap();
        assert_eq!(expected_pcm, pcm);
        assert_eq!(expected, source.cached_waveform().unwrap().bins());
        eprintln!(
            "{} playback frames, first analysis and publish {cold:?}, reopen {warm:?}",
            source.playback_frames()
        );
    }

    #[test]
    fn unchanged_analysis_restores_verified_pages_and_exact_peaks_after_reopen() {
        let temp = crate::test_temp::TempFile::new("analysis-reopen", "wav");
        let cache = crate::test_temp::TempDir::new("analysis-reopen");
        let mut bytes = Vec::new();
        let data = 131_072u32;
        bytes.extend(b"RIFF");
        bytes.extend((36 + data).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(44_100u32.to_le_bytes());
        bytes.extend(88_200u32.to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data.to_le_bytes());
        for i in 0..data / 2 {
            bytes.extend((i as i16).to_le_bytes());
        }
        std::fs::write(&temp, &bytes).unwrap();
        let path: &Path = temp.as_ref();
        let limits = VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(1 << 20, 100_000, 20, 4096),
            4096,
        );
        let mut first =
            VerifiedAudioFile::inspect(path.to_owned(), 44_100, limits, || false).unwrap();
        first.prepare_waveform_on_control(|| false).unwrap();
        first.publish_analysis(&cache, || false).unwrap();
        let reopened =
            VerifiedAudioFile::load_analysis(&cache, path, 44_100, None, limits, || false).unwrap();
        assert_eq!(reopened.fingerprint(), first.fingerprint());
        assert_eq!(
            reopened.cached_waveform().unwrap().bins(),
            first.cached_waveform().unwrap().bins()
        );
        assert!(
            first.cached_waveform().unwrap().rms_bins().is_some(),
            "prepared file waveform must populate rms_bins"
        );
        assert_eq!(
            reopened.cached_waveform().unwrap().rms_bins(),
            first.cached_waveform().unwrap().rms_bins()
        );
        assert_eq!(
            reopened.cached_waveform().unwrap().has_identical_channels(),
            first.cached_waveform().unwrap().has_identical_channels()
        );
        if reopened.has_unchanged_durable_source_stamp() {
            let mut warm = reopened.clone();
            assert!(warm.reuse_waveform_on_control(&first, || true).is_err());
            let mut polls = 0;
            assert!(
                warm.reuse_waveform_on_control(&first, || {
                    polls += 1;
                    false
                })
                .unwrap()
            );
            // A second verification pass polls cancellation for every page.
            assert!(
                polls < warm.verified_manifest().page_digests().len(),
                "{polls} polls"
            );
            assert!(Arc::ptr_eq(
                warm.cached_waveform().unwrap(),
                first.cached_waveform().unwrap()
            ));
        }
        let other_rate =
            VerifiedAudioFile::load_analysis(&cache, path, 48_000, None, limits, || false).unwrap();
        assert!(other_rate.cached_waveform().is_none());
        let resident_cache = crate::test_temp::TempDir::new("resident-finder-analysis");
        let resident = crate::PreparedImport::new(
            hex_media::decode_wav_file(path, hex_media::Limits::new(1 << 20, 100_000)).unwrap(),
        )
        .unwrap();
        assert!(
            resident
                .publish_finder_analysis(&resident_cache, 44_100, limits, || true)
                .is_none()
        );
        assert!(
            VerifiedAudioFile::load_analysis(&resident_cache, path, 44_100, None, limits, || false)
                .is_none()
        );
        resident
            .publish_finder_analysis(&resident_cache, 44_100, limits, || false)
            .unwrap();
        let recovered =
            VerifiedAudioFile::load_analysis(&resident_cache, path, 44_100, None, limits, || false)
                .unwrap();
        let waveform = recovered.cached_waveform().unwrap();
        assert_eq!(waveform.bins(), resident.waveform().bins());
        assert_eq!(waveform.rms_bins(), resident.waveform().rms_bins());
        assert_eq!(
            waveform.has_identical_channels(),
            resident.waveform().has_identical_channels()
        );
        assert_eq!(
            waveform.source_frames(),
            resident.waveform().source_frames()
        );
        let mut dest = [[0.; 2]; 4];
        let mut reader = VerifiedWavReader::open_verified_with_cancel(
            path,
            limits,
            reopened.verified_manifest().clone(),
            || false,
        )
        .unwrap();
        reader.read_frames_into(64, &mut dest).unwrap();
        assert!(dest[0][0] > 0.);
        bytes[44..46].copy_from_slice(&(-8i16).to_le_bytes());
        std::fs::write(path, bytes).unwrap();
        assert!(
            VerifiedAudioFile::load_analysis(&cache, path, 44_100, None, limits, || false)
                .is_none()
        );
        assert!(
            resident
                .publish_finder_analysis(&resident_cache, 44_100, limits, || false)
                .is_none()
        );
        let mut side = path.as_os_str().to_os_string();
        side.push(".hex-analysis");
        std::fs::remove_file(side).unwrap();
    }

    fn write_analysis_wav(path: &Path, sample: f32) {
        hex_export::write_float_wav_new(
            path,
            48_000,
            256,
            &std::sync::atomic::AtomicBool::new(false),
            |out| {
                out.fill([sample; 2]);
                Ok(())
            },
        )
        .unwrap();
    }

    fn analysis_limits() -> VerifiedWavReaderLimits {
        VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(1 << 20, 8192, 32, 4096),
            1 << 16,
        )
    }

    #[test]
    fn cancelled_analysis_publication_leaves_cold_receipts_absent() {
        let temp = crate::test_temp::TempDir::new("cancel-analysis-publication");
        let path = temp.join("original.wav");
        let cache = temp.join("receipts");
        write_analysis_wav(&path, 0.25);
        let mut file =
            VerifiedAudioFile::inspect(path.clone(), 48_000, analysis_limits(), || false).unwrap();
        file.prepare_waveform_on_control(|| false).unwrap();
        let mut started = false;
        let result = file.publish_analysis(&cache, || std::mem::replace(&mut started, true));
        assert!(
            result.is_none(),
            "late cancellation still published analysis"
        );
        assert!(!path.with_extension("wav.hex-analysis").exists());
        assert!(
            VerifiedAudioFile::load_analysis(
                &cache,
                &path,
                48_000,
                None,
                analysis_limits(),
                || false
            )
            .is_none()
        );
    }

    #[test]
    fn superseded_analysis_writer_preserves_the_replacement_receipt() {
        let temp = crate::test_temp::TempDir::new("replace-analysis-publication");
        let path = temp.join("original.wav");
        let replacement = temp.join("replacement.wav");
        let cache = temp.join("receipts");
        write_analysis_wav(&path, 0.25);
        write_analysis_wav(&replacement, -0.5);
        let limits = analysis_limits();
        let prepare = || {
            let mut file =
                VerifiedAudioFile::inspect(path.clone(), 48_000, limits, || false).unwrap();
            file.prepare_waveform_on_control(|| false).unwrap();
            file
        };
        let old = prepare();
        let mut total = 0;
        old.publish_analysis(&cache, || {
            total += 1;
            false
        })
        .unwrap();
        let mut polls = 0;
        let mut newer = None;
        let result = old.publish_analysis(&cache, || {
            polls += 1;
            if polls == total {
                std::fs::rename(&replacement, &path).unwrap();
                let new = prepare();
                new.publish_analysis(&cache, || false).unwrap();
                newer = Some(new);
            }
            false
        });
        assert!(
            result.is_none(),
            "superseded analysis overwrote the new receipt"
        );
        let restored =
            VerifiedAudioFile::load_analysis(&cache, &path, 48_000, None, limits, || false)
                .unwrap();
        let expected = newer.unwrap();
        assert_eq!(restored.fingerprint(), expected.fingerprint());
        assert_eq!(
            restored.cached_waveform().unwrap().bins(),
            expected.cached_waveform().unwrap().bins()
        );
    }

    #[test]
    fn cached_analysis_checks_late_cancellation_and_the_original_path_before_return() {
        let temp = crate::test_temp::TempDir::new("analysis-handoff");
        let path = temp.join("original.wav");
        let replacement = temp.join("replacement.wav");
        let cache = temp.join("receipts");
        write_analysis_wav(&path, 0.25);
        write_analysis_wav(&replacement, -0.5);
        let limits = analysis_limits();
        let mut file = VerifiedAudioFile::inspect(path.clone(), 48_000, limits, || false).unwrap();
        file.prepare_waveform_on_control(|| false).unwrap();
        file.publish_analysis(&cache, || false).unwrap();
        // Locate the final cancellation opportunity on this platform without
        // depending on a particular page count or persistent-cache implementation.
        let mut total = 0;
        let clean = VerifiedAudioFile::load_analysis(&cache, &path, 48_000, None, limits, || {
            total += 1;
            false
        })
        .unwrap();
        assert!(clean.cached_waveform().is_some() && total > 0);
        let mut polls = 0;
        let cancelled =
            VerifiedAudioFile::load_analysis(&cache, &path, 48_000, None, limits, || {
                polls += 1;
                polls >= total
            });
        let mut polls = 0;
        let swapped = VerifiedAudioFile::load_analysis(&cache, &path, 48_000, None, limits, || {
            polls += 1;
            if polls == total {
                std::fs::rename(&replacement, &path).unwrap();
            }
            false
        });
        assert!(
            !replacement.exists(),
            "the original path was replaced during restore"
        );
        assert!(
            swapped.is_none(),
            "a replaced original must not publish the captured waveform"
        );
        assert!(
            cancelled.is_none(),
            "cancelling an optional playback-cache reopen must still cancel the analysis restore"
        );
    }

    #[test]
    fn single_pass_verified_open_matches_two_pass_waveform_and_marks_float_finite() {
        let temp = crate::test_temp::TempFile::new("single-pass-f32", "wav");
        let wav_path = temp.as_ref().to_path_buf();
        let frames = 20_000_usize;
        let data_bytes = (frames * 8) as u32;
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend(b"RIFF");
        bytes.extend((36 + data_bytes).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(3u16.to_le_bytes()); // IEEE float
        bytes.extend(2u16.to_le_bytes()); // stereo
        bytes.extend(44_100u32.to_le_bytes());
        bytes.extend((44_100u32 * 8).to_le_bytes());
        bytes.extend(8u16.to_le_bytes());
        bytes.extend(32u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data_bytes.to_le_bytes());
        for i in 0..frames {
            let l = ((i as f32) * 0.002_3).sin() * 0.75;
            let r = -l * 0.4;
            bytes.extend(l.to_le_bytes());
            bytes.extend(r.to_le_bytes());
        }
        std::fs::write(&wav_path, &bytes).unwrap();

        let limits = VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(2 << 20, 100_000, 20, 4096),
            64 * 1024,
        );

        // Two-pass baseline (inspect without waveform, then prepare_waveform_with_progress).
        let mut two_pass =
            VerifiedAudioFile::inspect(wav_path.clone(), 44_100, limits, || false).unwrap();
        two_pass
            .prepare_waveform_with_progress(true, || false, |_, _| {})
            .unwrap();

        // Single-pass path (builds manifest + finite proof + waveform + playback cache in one read).
        let single_pass = VerifiedAudioFile::inspect_with_waveform_inner(
            wav_path.clone(),
            VerifiedAudioInspectOptions {
                project_rate: 44_100,
                conversion: None,
                limits,
                prepare_waveform: true,
                dense: true,
            },
            || false,
            |_, _| {},
        )
        .unwrap();

        assert!(single_pass.verified_manifest().has_finite_samples());
        assert_eq!(single_pass.fingerprint(), two_pass.fingerprint());
        assert_eq!(
            single_pass.cached_waveform().unwrap().bins(),
            two_pass.cached_waveform().unwrap().bins()
        );
        assert_eq!(
            single_pass
                .cached_waveform()
                .unwrap()
                .has_identical_channels(),
            two_pass.cached_waveform().unwrap().has_identical_channels()
        );
        let (_, cache_single) = single_pass
            .playback_cache()
            .expect("single-pass playback cache");
        let (_, cache_two) = two_pass.playback_cache().expect("two-pass playback cache");
        let mut a = [[0.0; 2]; 256];
        let mut b = [[0.0; 2]; 256];
        cache_single.read(4096, &mut a).unwrap();
        cache_two.read(4096, &mut b).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn stale_low_res_analysis_sidecar_is_not_restored_and_refreshes_to_high_res() {
        let temp = crate::test_temp::TempDir::new("analysis-refresh");
        let wav_path = temp.join("stem.wav");
        let cache_dir = temp.join("receipts");
        // 80,000 mono 16-bit frames (> MAX_BINS = 65_536) ensures high-res reaches 65,536 bins.
        let frames = 80_000_u32;
        let data_bytes = frames * 2;
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend(b"RIFF");
        bytes.extend((36 + data_bytes).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(48_000u32.to_le_bytes());
        bytes.extend((48_000u32 * 2).to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data_bytes.to_le_bytes());
        for i in 0..frames {
            let sample: i16 = if i == 40_000 { 24_000 } else { 0 };
            bytes.extend(sample.to_le_bytes());
        }
        std::fs::write(&wav_path, &bytes).unwrap();

        let limits = VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(2 << 20, 200_000, 20, 4096),
            64 * 1024,
        );
        let mut high_res = VerifiedAudioFile::inspect_with_waveform_inner(
            wav_path.clone(),
            VerifiedAudioInspectOptions {
                project_rate: 48_000,
                conversion: None,
                limits,
                prepare_waveform: true,
                dense: false,
            },
            || false,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(high_res.cached_waveform().unwrap().bins().len(), MAX_BINS);

        // Simulate a legacy 1024-bin sidecar written before the resolution upgrade.
        let legacy_bins = vec![[Peak { min: 0.0, max: 0.0 }; 2]; 1024];
        high_res.waveform = Some(Arc::new(
            Waveform::from_peaks(frames as usize, legacy_bins).unwrap(),
        ));
        high_res.publish_analysis(&cache_dir, || false).unwrap();

        // Loading the legacy 1024-bin sidecar must leave waveform as None so caller rebuilds 65,536 bins.
        let restored =
            VerifiedAudioFile::load_analysis(&cache_dir, &wav_path, 48_000, None, limits, || false)
                .expect("manifest still restored");
        assert!(restored.cached_waveform().is_none());
        assert!(!restored.was_analysis_restored());

        // Rebuilding produces 65,536 bins and restores cleanly on next load.
        let mut rebuilt = restored;
        rebuilt
            .prepare_waveform_with_progress(false, || false, |_, _| {})
            .unwrap();
        assert_eq!(rebuilt.cached_waveform().unwrap().bins().len(), MAX_BINS);
        rebuilt.publish_analysis(&cache_dir, || false).unwrap();

        let fresh =
            VerifiedAudioFile::load_analysis(&cache_dir, &wav_path, 48_000, None, limits, || false)
                .expect("fresh high-res analysis restored");
        assert!(fresh.was_analysis_restored());
        assert_eq!(fresh.cached_waveform().unwrap().bins().len(), MAX_BINS);
        assert_eq!(
            fresh.cached_waveform().unwrap().rms_bins().map(<[_]>::len),
            Some(MAX_BINS)
        );
    }

    #[test]
    fn legacy_v1_peak_only_sidecar_keeps_manifest_and_rebuilds_with_rms() {
        let temp = crate::test_temp::TempDir::new("analysis-v1-upgrade");
        let wav_path = temp.join("v1-stem.wav");
        let cache_dir = temp.join("receipts");
        let frames = 8_192_u32;
        let data_bytes = frames * 4; // 16-bit stereo
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend(b"RIFF");
        bytes.extend((36 + data_bytes).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(48_000u32.to_le_bytes());
        bytes.extend((48_000u32 * 4).to_le_bytes());
        bytes.extend(4u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data_bytes.to_le_bytes());
        for i in 0..frames {
            let l = (((i as f32) * 0.04).sin() * 20_000.0) as i16;
            let r = (((i as f32) * 0.02).cos() * 10_000.0) as i16;
            bytes.extend(l.to_le_bytes());
            bytes.extend(r.to_le_bytes());
        }
        std::fs::write(&wav_path, &bytes).unwrap();

        let limits = VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(1 << 20, 100_000, 20, 4096),
            64 * 1024,
        );
        let mut source = VerifiedAudioFile::inspect_with_waveform_inner(
            wav_path.clone(),
            VerifiedAudioInspectOptions {
                project_rate: 48_000,
                conversion: None,
                limits,
                prepare_waveform: true,
                dense: false,
            },
            || false,
            |_, _| {},
        )
        .unwrap();
        let expected_bins = source.cached_waveform().unwrap().bins().to_vec();
        let expected_rms = source
            .cached_waveform()
            .unwrap()
            .rms_bins()
            .expect("single-pass waveform must have RMS")
            .to_vec();

        // Publish a peak-only waveform (no RMS) matching expected bin count to simulate a v1 sidecar.
        source.waveform = Some(Arc::new(
            Waveform::from_peaks(frames as usize, expected_bins.clone()).unwrap(),
        ));
        source.publish_analysis(&cache_dir, || false).unwrap();

        // Loading v1 preserves the verified manifest while requesting a one-time RMS rebuild.
        let mut restored =
            VerifiedAudioFile::load_analysis(&cache_dir, &wav_path, 48_000, None, limits, || false)
                .expect("manifest must still restore from v1 sidecar");
        assert!(restored.cached_waveform().is_none());
        assert!(!restored.was_analysis_restored());

        // Rebuilding populates peaks + RMS and publishes v2, which restores directly next time.
        restored
            .prepare_waveform_with_progress(false, || false, |_, _| {})
            .unwrap();
        restored.publish_analysis(&cache_dir, || false).unwrap();

        let upgraded =
            VerifiedAudioFile::load_analysis(&cache_dir, &wav_path, 48_000, None, limits, || false)
                .expect("v2 sidecar must restore");
        assert!(upgraded.was_analysis_restored());
        let wf = upgraded.cached_waveform().expect("v2 waveform restored");
        assert_eq!(wf.bins(), expected_bins.as_slice());
        assert_eq!(wf.rms_bins(), Some(expected_rms.as_slice()));
        let rms = wf
            .rms_for_frames(0, frames as usize)
            .expect("rms query works");
        assert!(rms[0] > 0.3 && rms[1] > 0.15);
    }
}
