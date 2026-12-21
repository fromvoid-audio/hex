//! Boundary tests for browser preview decoding, sharing and cancellation.
use super::*;
use crate::resident_import::{IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT};
use crate::service::service_tests::{TestDir, wav_mono};
use hex_media::waveform::summarize_peaks;
use std::{fs, thread, time::Instant};

static RUNNING: AtomicBool = AtomicBool::new(false);

#[test]
fn captured_resident_audition_uses_the_same_conversion_after_path_removal() {
    let directory = TestDir::new();
    let path = directory.0.join("resident.wav");
    fs::write(
        &path,
        wav_at(48_000, &[8192, -4096, 2048, -1024].repeat(32)),
    )
    .unwrap();
    let sources = PreviewSources::default();
    let captured = sources.source(&path, 48_000, &RUNNING).unwrap();
    let expected = sources.prepare_playback(&path, 44_100, &RUNNING).unwrap();
    fs::remove_file(path).unwrap();
    let actual = PreviewSources::prepare_resident_playback(&captured, 44_100, &RUNNING).unwrap();
    assert_eq!(actual.sample_rate(), 44_100);
    assert_eq!(actual.frames(), expected.frames());
}

/// Uncached single-job playback, as a fresh browser would prepare it.
fn playback(path: impl AsRef<Path>, rate: u32) -> Result<Audio, String> {
    PreviewSources::default()
        .prepare_playback(path, rate, &RUNNING)
        .map_err(|failure| failure.to_string())
}

/// Uncached single-job waveform metadata.
fn waveform(path: impl AsRef<Path>, rate: u32) -> Result<AudioPreview, String> {
    PreviewSources::default()
        .prepare_waveform(path, rate, &RUNNING)
        .map_err(|failure| failure.to_string())
}

/// Mono 16-bit PCM at `rate`.
fn wav_at(rate: u32, samples: &[i16]) -> Vec<u8> {
    let mut bytes = wav_mono(samples);
    bytes[24..28].copy_from_slice(&rate.to_le_bytes());
    bytes[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
    bytes
}

#[test]
fn windowed_wav_matches_whole_preview_at_matched_and_converted_rates() {
    let directory = TestDir::new();
    let path = directory.0.join("windowed.wav");
    let samples: Vec<i16> = (0..10_003)
        .map(|n| ((n * 37 % 24_000) as i16) - 12_000)
        .collect();
    for (source_rate, rate) in [(44_100, 44_100), (44_100, 48_000), (192_000, 8_000)] {
        fs::write(&path, wav_at(source_rate, &samples)).unwrap();
        let expected = playback(&path, rate).unwrap();
        let mut source = PreviewWindowSource::open(&path, rate, &RUNNING).unwrap();
        assert_eq!(source.source_rate(), source_rate);
        assert_eq!(source.output_rate(), rate);
        assert_eq!(source.output_frames(), expected.frames().len() as u64);
        let mut actual = Vec::new();
        let mut offset = 0_u64;
        for size in [1, 511, BROWSER_PREVIEW_WINDOW_FRAMES, 37]
            .into_iter()
            .cycle()
        {
            if offset == source.output_frames() {
                break;
            }
            let count = size.min((source.output_frames() - offset) as usize);
            actual.extend(source.read_window(offset, count, &RUNNING).unwrap());
            offset += count as u64;
        }
        assert_eq!(actual.len(), expected.frames().len());
        for (actual, expected) in actual
            .iter()
            .flatten()
            .zip(expected.frames().iter().flatten())
        {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
    }
}

#[test]
fn windowed_wav_refuses_cancelled_changed_and_invalid_requests() {
    let directory = TestDir::new();
    let path = directory.0.join("windowed.wav");
    fs::write(&path, wav_at(48_000, &[100; 512])).unwrap();
    let cancelled = AtomicBool::new(true);
    assert!(matches!(
        PreviewWindowSource::open(&path, 48_000, &cancelled),
        Err(PreviewFailure::Cancelled)
    ));
    let mut source = PreviewWindowSource::open(&path, 48_000, &RUNNING).unwrap();
    assert!(matches!(
        source.read_window(0, 32, &cancelled),
        Err(PreviewFailure::Cancelled)
    ));
    assert!(source.read_window(0, 0, &RUNNING).is_err());
    assert!(
        source
            .read_window(0, BROWSER_PREVIEW_WINDOW_FRAMES + 1, &RUNNING)
            .is_err()
    );
    assert!(source.read_window(500, 13, &RUNNING).is_err());
    assert!(source.read_window(u64::MAX, 1, &RUNNING).is_err());
    assert!(PreviewWindowSource::open(&path, 0, &RUNNING).is_err());
    fs::write(&path, wav_at(48_000, &[100; 513])).unwrap();
    assert_eq!(
        source.read_window(0, 32, &RUNNING),
        Err(PreviewFailure::SourceChanged)
    );
    fs::write(&path, b"not a wav").unwrap();
    assert!(PreviewWindowSource::open(&path, 48_000, &RUNNING).is_err());
    let oversized = directory.0.join("oversized.wav");
    fs::File::create(&oversized)
        .unwrap()
        .set_len(BROWSER_PREVIEW_FILE_LIMIT as u64 + 1)
        .unwrap();
    assert!(PreviewWindowSource::open(&oversized, 48_000, &RUNNING).is_err());
}

#[cfg(unix)]
#[test]
fn windowed_wav_rejects_a_replaced_path_while_the_old_descriptor_remains_open() {
    let directory = TestDir::new();
    let path = directory.0.join("current.wav");
    fs::write(&path, wav_at(48_000, &[100; 512])).unwrap();
    let mut source = PreviewWindowSource::open(&path, 48_000, &RUNNING).unwrap();
    fs::rename(&path, directory.0.join("original.wav")).unwrap();
    fs::write(&path, wav_at(48_000, &[100; 513])).unwrap();
    assert!(source.read_window(0, 32, &RUNNING).is_err());
}

#[test]
fn repeat_waveforms_share_only_the_current_pcm_and_rate_and_release_on_eviction() {
    let directory = TestDir::new();
    let sources = PreviewSources::default();
    let path = directory.0.join("repeat.wav");
    fs::write(&path, wav_mono(&[127; 48])).unwrap();
    let first = sources.prepare_waveform(&path, 48_000, &RUNNING).unwrap();
    let again = sources.prepare_waveform(&path, 48_000, &RUNNING).unwrap();
    assert!(Arc::ptr_eq(&first.waveform, &again.waveform));
    assert!(matches!(
        sources.prepare_waveform(&path, 48_000, &AtomicBool::new(true)),
        Err(PreviewFailure::Cancelled)
    ));
    let previous_rate = Arc::downgrade(&first.waveform);
    drop((first, again));
    let converted = sources.prepare_waveform(&path, 24_000, &RUNNING).unwrap();
    assert_eq!(converted.playback_frames, 24);
    assert!(previous_rate.upgrade().is_none());
    let old_source = Arc::downgrade(&converted.waveform);
    drop(converted);
    fs::write(&path, wav_mono(&[-127; 96])).unwrap();
    let replaced = sources.prepare_waveform(&path, 24_000, &RUNNING).unwrap();
    assert_eq!(replaced.playback_frames, 48);
    assert!(replaced.waveform.bins()[0][0].max < 0.0);
    assert!(old_source.upgrade().is_none());
    let retained = Arc::downgrade(&replaced.waveform);
    drop(replaced);
    assert!(retained.upgrade().is_some());
    for i in 0..SOURCE_CACHE_ENTRIES {
        let other = directory.0.join(format!("other-{i}.wav"));
        fs::write(&other, wav_mono(&[1; 8])).unwrap();
        sources.prepare_playback(other, 48_000, &RUNNING).unwrap();
    }
    assert!(retained.upgrade().is_none());
}

#[test]
fn waveform_then_audition_of_one_file_decodes_it_once() {
    let directory = TestDir::new();
    let path = directory.0.join("shared.wav");
    fs::write(&path, wav_at(44_100, &[1_000; 441])).unwrap();
    let sources = PreviewSources::default();
    let preview = sources.prepare_waveform(&path, 48_000, &RUNNING).unwrap();
    let pcm = sources.prepare_playback(&path, 48_000, &RUNNING).unwrap();
    // A second audition at another output rate reuses the source as well.
    sources.prepare_playback(&path, 96_000, &RUNNING).unwrap();
    assert_eq!(
        sources.decode_count(),
        1,
        "selection and audition share one decode"
    );
    assert_eq!(preview.playback_frames, pcm.frames().len() as u64);
}

#[test]
fn waveform_at_another_rate_is_the_unconverted_source_summary() {
    let directory = TestDir::new();
    let path = directory.0.join("rate.wav");
    let samples: Vec<i16> = (0..10_000)
        .map(|index| ((index * 37) % 20_000) as i16)
        .collect();
    fs::write(&path, wav_at(44_100, &samples)).unwrap();
    let source = hex_media::decode_wav_file(&path, Limits::new(1 << 20, 1 << 20))
        .unwrap()
        .into_audio();
    let expected = summarize_peaks(&source, BROWSER_PREVIEW_BINS).unwrap();
    let preview = waveform(&path, 48_000).unwrap();
    let converted = hex_project::converted_frame_count(10_000, 44_100, 48_000).unwrap();
    assert!(expected.has_identical_channels());
    assert!(preview.waveform.has_identical_channels());
    assert_eq!(preview.waveform.bins(), expected.bins());
    assert_eq!(preview.playback_frames, converted);
    assert_eq!(preview.waveform.source_frames() as u64, converted);
    assert_eq!(
        playback(&path, 48_000).unwrap().frames().len() as u64,
        converted
    );
}

#[test]
fn a_rewritten_file_is_decoded_again_and_old_sources_are_evicted() {
    let directory = TestDir::new();
    let sources = PreviewSources::default();
    let path = directory.0.join("rewrite.wav");
    fs::write(&path, wav_mono(&[100; 8])).unwrap();
    let first = sources.prepare_playback(&path, 48_000, &RUNNING).unwrap();
    assert_eq!(first.frames().len(), 8);
    fs::write(&path, wav_mono(&[100; 12])).unwrap();
    let second = sources.prepare_playback(&path, 48_000, &RUNNING).unwrap();
    assert_eq!(second.frames().len(), 12);
    assert_eq!(sources.decode_count(), 2);
    assert_eq!(sources.lock().entries.len(), 1, "a path keeps one entry");

    for index in 0..SOURCE_CACHE_ENTRIES {
        let other = directory.0.join(format!("other-{index}.wav"));
        fs::write(&other, wav_mono(&[7; 4])).unwrap();
        sources.prepare_waveform(&other, 48_000, &RUNNING).unwrap();
    }
    assert_eq!(sources.lock().entries.len(), SOURCE_CACHE_ENTRIES);
    sources.prepare_waveform(&path, 48_000, &RUNNING).unwrap();
    assert_eq!(
        sources.decode_count(),
        2 + SOURCE_CACHE_ENTRIES + 1,
        "the least recently used source was evicted"
    );
}

#[test]
fn cancelled_jobs_stop_promptly_and_cache_nothing() {
    let directory = TestDir::new();
    let path = directory.0.join("cancel.wav");
    fs::write(&path, wav_mono(&[100; 64])).unwrap();
    let sources = PreviewSources::default();
    let cancelled = AtomicBool::new(true);
    assert_eq!(
        sources
            .prepare_waveform(&path, 48_000, &cancelled)
            .unwrap_err(),
        PreviewFailure::Cancelled
    );
    assert_eq!(
        sources
            .prepare_playback(&path, 24_000, &cancelled)
            .unwrap_err(),
        PreviewFailure::Cancelled
    );
    assert_eq!(sources.decode_count(), 0);

    // A job waiting behind another job's decode of the same path stops when
    // cancelled, without waiting for that decode to finish.
    sources.lock().loading.push(path.clone());
    let cancel = Arc::new(AtomicBool::new(false));
    let waiter = {
        let (sources, path, cancel) = (sources.clone(), path.clone(), Arc::clone(&cancel));
        thread::spawn(move || sources.prepare_playback(&path, 48_000, &cancel))
    };
    let started = Instant::now();
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(
        waiter.join().unwrap().unwrap_err(),
        PreviewFailure::Cancelled
    );
    assert!(started.elapsed() < crate::test_wait::HANG_BOUND);
    sources.lock().loading.clear();
    assert!(sources.lock().entries.is_empty());
    let pcm = sources.prepare_playback(&path, 48_000, &RUNNING).unwrap();
    assert_eq!(pcm.frames().len(), 64);
}

#[test]
fn cancellation_after_decode_refuses_waveform_and_preserves_cached_source() {
    let directory = TestDir::new();
    let path = directory.0.join("cancel-after-decode.wav");
    fs::write(&path, wav_mono(&[100; 64])).unwrap();
    let sources = PreviewSources::default();
    let cancel = AtomicBool::new(false);
    let source = sources.source(&path, 48_000, &cancel).unwrap();
    cancel.store(true, Ordering::Relaxed);
    assert!(matches!(
        waveform_from_source(&source, 48_000, &cancel),
        Err(PreviewFailure::Cancelled)
    ));
    let retry = sources.prepare_waveform(&path, 48_000, &RUNNING).unwrap();
    assert_eq!(retry.playback_frames, 64);
    assert_eq!(
        sources.decode_count(),
        1,
        "a cancelled summary keeps decoded PCM"
    );
}

#[test]
fn a_waiting_job_reuses_the_decode_only_if_the_file_still_matches() {
    let directory = TestDir::new();
    let path = directory.0.join("single-flight.wav");
    for changed in [false, true] {
        fs::write(&path, wav_mono(&[100; 64])).unwrap();
        let sources = PreviewSources::default();
        sources.lock().loading.push(path.clone());
        let (send, recv) = std::sync::mpsc::channel();
        sources.lock().waiting = Some(send);
        let waiter = {
            let (sources, path) = (sources.clone(), path.clone());
            thread::spawn(move || sources.prepare_waveform(&path, 48_000, &RUNNING))
        };
        recv.recv_timeout(Duration::from_secs(1)).unwrap();
        // Complete the simulated in-flight decode the way `source` does.
        let (PreviewPcm::Decoded(audio), identity) =
            decode_preview_source(&path, 48_000, &RUNNING).unwrap()
        else {
            panic!("short sample must decode")
        };
        if changed {
            fs::write(&path, wav_mono(&[200; 96])).unwrap();
        }
        {
            let mut cache = sources.lock();
            cache.loading.clear();
            cache.insert(
                Entry {
                    path: path.clone(),
                    identity: identity.unwrap(),
                    audio,
                    waveform: None,
                },
                SOURCE_CACHE_BYTES,
            );
        }
        sources.shared.loaded.notify_all();
        assert_eq!(
            waiter.join().unwrap().unwrap().playback_frames,
            if changed { 96 } else { 64 }
        );
        assert_eq!(sources.decode_count(), usize::from(changed));
    }
}

#[test]
fn browser_preview_keeps_full_audio_above_old_byte_and_frame_limits() {
    use std::io::{Seek, SeekFrom, Write};
    let directory = TestDir::new();
    let path = directory.0.join("large.wav");
    // Sparse IEEE-float mono audio crosses both old limits without a large
    // test-construction buffer. The last sample proves no prefix truncation.
    let frames = IMPORT_FILE_LIMIT / 8 + 1;
    let data_bytes = u32::try_from(frames * 8).unwrap();
    let mut header = wav_mono(&[]);
    header[4..8].copy_from_slice(&(36 + data_bytes).to_le_bytes());
    header[20..22].copy_from_slice(&3_u16.to_le_bytes());
    header[28..32].copy_from_slice(&(48_000_u32 * 8).to_le_bytes());
    header[32..34].copy_from_slice(&8_u16.to_le_bytes());
    header[34..36].copy_from_slice(&64_u16.to_le_bytes());
    header[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    let mut file = fs::File::create(&path).unwrap();
    file.write_all(&header).unwrap();
    file.set_len(44 + u64::from(data_bytes)).unwrap();
    file.seek(SeekFrom::End(-8)).unwrap();
    file.write_all(&0.5_f64.to_le_bytes()).unwrap();
    drop(file);
    assert!(fs::metadata(&path).unwrap().len() > IMPORT_FILE_LIMIT as u64);
    assert!(frames > IMPORT_FRAME_LIMIT);

    let audio = playback(&path, 48_000).unwrap();
    assert_eq!(audio.sample_rate(), 48_000);
    assert_eq!(audio.frames().len(), frames);
    assert_eq!(audio.frames()[0], [0.0; 2]);
    assert_eq!(audio.frames().last(), Some(&[0.5; 2]));
    drop(audio);
    let preview = waveform(&path, 48_000).unwrap();
    assert_eq!(preview.playback_frames, frames as u64);
    assert_eq!(preview.sample_rate, 48_000);
    assert_eq!(preview.waveform.source_frames(), frames);
    assert!(preview.waveform.bins().len() <= BROWSER_PREVIEW_BINS);
    assert_eq!(
        preview
            .waveform
            .peaks_for_frames(frames - 1, frames)
            .unwrap(),
        [hex_media::waveform::Peak { min: 0.0, max: 0.5 }; 2]
    );
}

#[test]
fn browser_preview_enforces_distinct_resident_and_windowed_limits() {
    use std::io::Write;
    let directory = TestDir::new();
    let path = directory.0.join("too-long.wav");
    let frames = u32::try_from(BROWSER_PREVIEW_FRAME_LIMIT + 1).unwrap();
    let mut header = wav_mono(&[]);
    header[28..32].copy_from_slice(&48_000_u32.to_le_bytes());
    header[32..34].copy_from_slice(&1_u16.to_le_bytes());
    header[34..36].copy_from_slice(&8_u16.to_le_bytes());
    header[40..44].copy_from_slice(&frames.to_le_bytes());
    // The odd data payload has a required padding byte.
    header[4..8].copy_from_slice(&(37 + frames).to_le_bytes());
    let mut file = fs::File::create(&path).unwrap();
    file.write_all(&header).unwrap();
    file.set_len(45 + u64::from(frames)).unwrap();
    drop(file);
    assert!(
        playback(&path, 48_000)
            .unwrap_err()
            .contains("decoded frames")
    );

    assert_eq!(
        PreviewSources::default()
            .prepare_waveform(&path, 48_000, &RUNNING)
            .unwrap_err(),
        PreviewFailure::SourceFrameLimit
    );
    {
        let mut source = PreviewWindowSource::open(&path, 48_000, &RUNNING).unwrap();
        assert_eq!(source.output_frames(), u64::from(frames));
        for offset in [0, u64::from(frames) - 1] {
            assert_eq!(
                source.read_window(offset, 1, &RUNNING).unwrap(),
                [[-1.0; 2]]
            );
        }
    }

    // At 24x expansion this same sparse file exceeds even the windowed limit.
    header[24..28].copy_from_slice(&8_000_u32.to_le_bytes());
    header[28..32].copy_from_slice(&8_000_u32.to_le_bytes());
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .write_all(&header)
        .unwrap();
    assert!(matches!(
        PreviewWindowSource::open(&path, 192_000, &RUNNING),
        Err(PreviewFailure::OutputFrameLimit)
    ));

    let source_frames = BROWSER_PREVIEW_FRAME_LIMIT / 24 + 1;
    let mut bytes = wav_mono(&vec![0; source_frames]);
    bytes[24..28].copy_from_slice(&8_000_u32.to_le_bytes());
    bytes[28..32].copy_from_slice(&16_000_u32.to_le_bytes());
    fs::write(&path, bytes).unwrap();
    assert!(
        playback(&path, 192_000)
            .unwrap_err()
            .contains("output frames")
    );
    assert_eq!(
        PreviewWindowSource::open(&path, 192_000, &RUNNING)
            .unwrap()
            .output_frames(),
        source_frames as u64 * 24
    );
    let sources = PreviewSources::default();
    let mut existing = Vec::new();
    for index in 0..SOURCE_CACHE_ENTRIES {
        let small = directory.0.join(format!("short-{index}.wav"));
        fs::write(&small, wav_mono(&[0; 8])).unwrap();
        sources.prepare_waveform(&small, 48_000, &RUNNING).unwrap();
        existing.push(small);
    }
    assert_eq!(
        sources
            .prepare_waveform(&path, 192_000, &RUNNING)
            .unwrap_err(),
        PreviewFailure::OutputFrameLimit
    );
    let loads = sources.decode_count();
    for small in existing {
        sources.prepare_waveform(small, 48_000, &RUNNING).unwrap();
    }
    assert_eq!(
        sources.decode_count(),
        loads,
        "refused waveform evicted cached PCM"
    );
    let retry = sources.prepare_waveform(&path, 8_000, &RUNNING).unwrap();
    assert_eq!(retry.playback_frames, source_frames as u64);
}

#[test]
fn browser_audio_preview_reports_converted_bounded_waveform_metadata() {
    let directory = TestDir::new();
    let path = directory.0.join("tone.WAV");
    for overrun in [0, 4] {
        let mut bytes = wav_mono(&[4_000; 96]);
        let size = u32::try_from(bytes.len() - 8).unwrap() + overrun;
        bytes[4..8].copy_from_slice(&size.to_le_bytes());
        fs::write(&path, &bytes).expect("write wav fixture");

        let preview = waveform(&path, 24_000).expect("prepare preview");
        assert_eq!(preview.playback_frames, 48);
        assert_eq!(preview.sample_rate, 24_000);
        assert_eq!(preview.waveform.source_frames(), 48);
        assert!(preview.waveform.bins().len() <= BROWSER_PREVIEW_BINS);
        assert!(!preview.waveform.bins().is_empty());
        let pcm = playback(&path, 24_000).expect("prepare playback");
        assert_eq!(pcm.sample_rate(), 24_000);
        assert_eq!(pcm.frames().len(), 48);
        assert!(
            pcm.frames()
                .iter()
                .all(|frame| frame[0] > 0.0 && frame[0] == frame[1])
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn browser_preview_has_detail_beyond_legacy_48_bars_and_keeps_edge_transients() {
    let directory = TestDir::new();
    let path = directory.0.join("detail.wav");
    let mut frames = vec![0_i16; 8195];
    frames[4097] = 24_000;
    frames[8194] = -16_000;
    fs::write(&path, wav_mono(&frames)).unwrap();
    let preview = waveform(&path, 48_000).unwrap();
    assert_eq!(preview.waveform.bins().len(), 4096);
    assert_eq!(preview.waveform.source_frames(), 8195);
    let first = preview.waveform.peaks_for_frames(0, 2).unwrap();
    assert_eq!(first, [hex_media::waveform::Peak { min: 0.0, max: 0.0 }; 2]);
    let middle = preview.waveform.peaks_for_frames(4097, 4098).unwrap();
    assert!(
        middle
            .iter()
            .all(|peak| peak.min == 0.0 && peak.max == 24_000.0 / 32768.0)
    );
    let last = preview.waveform.peaks_for_frames(8194, 8195).unwrap();
    assert!(
        last.iter()
            .all(|peak| peak.min == -16_000.0 / 32768.0 && peak.max == 0.0)
    );
}

#[test]
fn browser_sample_playback_decodes_at_output_rate_and_reports_bad_sources() {
    let directory = TestDir::new();
    let path = directory.0.join("tone.WAV");
    fs::write(&path, wav_mono(&[4_000; 96])).unwrap();
    let pcm = playback(&path, 24_000).unwrap();
    assert_eq!(pcm.sample_rate(), 24_000);
    assert_eq!(pcm.frames().len(), 48);
    assert!(
        pcm.frames()
            .iter()
            .all(|frame| { frame[0] > 0.0 && frame[0] == frame[1] && frame[0].is_finite() })
    );
    assert!(playback(directory.0.join("missing.wav"), 48_000).is_err());
    fs::write(&path, b"bad wave").unwrap();
    assert!(playback(&path, 48_000).is_err());
}

#[cfg(unix)]
#[test]
fn windowed_wav_refuses_replacement_with_same_length_and_time() {
    let directory = TestDir::new();
    let path = directory.0.join("current.wav");
    fs::write(&path, wav_at(48_000, &[100; 512])).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let mut source = PreviewWindowSource::open(&path, 48_000, &RUNNING).unwrap();
    let cache = PreviewSources::default();
    let first = cache.source(&path, 48_000, &RUNNING).unwrap();
    fs::rename(&path, directory.0.join("original.wav")).unwrap();
    fs::write(&path, wav_at(48_000, &[200; 512])).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(
        source.read_window(0, 32, &RUNNING),
        Err(PreviewFailure::SourceChanged)
    );
    let fresh = cache.source(&path, 48_000, &RUNNING).unwrap();
    assert_ne!(first.frames()[0], fresh.frames()[0]);
    assert_eq!(cache.decode_count(), 2);
}

fn rf64_mono(rate: u32, samples: &[i16]) -> Vec<u8> {
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut fmt = Vec::with_capacity(16);
    fmt.extend_from_slice(&1_u16.to_le_bytes());
    fmt.extend_from_slice(&1_u16.to_le_bytes());
    fmt.extend_from_slice(&rate.to_le_bytes());
    fmt.extend_from_slice(&(rate * 2).to_le_bytes());
    fmt.extend_from_slice(&2_u16.to_le_bytes());
    fmt.extend_from_slice(&16_u16.to_le_bytes());
    let data_pad = data.len() & 1;
    let riff_size = (4 + 8 + 28 + 8 + fmt.len() + 8 + data.len() + data_pad) as u64;
    let mut out = Vec::new();
    out.extend_from_slice(b"RF64");
    out.extend_from_slice(&u32::MAX.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"ds64");
    out.extend_from_slice(&28_u32.to_le_bytes());
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(&0_u64.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    out.extend_from_slice(&fmt);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&u32::MAX.to_le_bytes());
    out.extend_from_slice(&data);
    if data_pad == 1 {
        out.push(0);
    }
    out
}

fn aiff_mono_16bit(rate: u32, samples: &[i16]) -> Vec<u8> {
    // 80-bit IEEE 754 extended encoding for standard integer sample rates.
    let rate_f64 = f64::from(rate);
    let bits = rate_f64.to_bits();
    let exp11 = ((bits >> 52) & 0x7ff) as i32;
    let mant52 = bits & ((1_u64 << 52) - 1);
    let ext_exp = ((exp11 - 1023) + 16383) as u16;
    let ext_mant = (1_u64 << 63) | (mant52 << 11);
    let mut rate_ext = [0_u8; 10];
    rate_ext[0..2].copy_from_slice(&ext_exp.to_be_bytes());
    rate_ext[2..10].copy_from_slice(&ext_mant.to_be_bytes());

    let audio: Vec<u8> = samples.iter().flat_map(|s| s.to_be_bytes()).collect();
    let mut chunks = Vec::new();
    chunks.extend_from_slice(b"COMM");
    chunks.extend_from_slice(&18_u32.to_be_bytes());
    chunks.extend_from_slice(&1_u16.to_be_bytes());
    chunks.extend_from_slice(&(samples.len() as u32).to_be_bytes());
    chunks.extend_from_slice(&16_u16.to_be_bytes());
    chunks.extend_from_slice(&rate_ext);
    let ssnd_len = 8 + audio.len();
    chunks.extend_from_slice(b"SSND");
    chunks.extend_from_slice(&(ssnd_len as u32).to_be_bytes());
    chunks.extend_from_slice(&0_u32.to_be_bytes());
    chunks.extend_from_slice(&0_u32.to_be_bytes());
    chunks.extend_from_slice(&audio);
    if ssnd_len % 2 == 1 {
        chunks.push(0);
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&((4 + chunks.len()) as u32).to_be_bytes());
    out.extend_from_slice(b"AIFF");
    out.extend_from_slice(&chunks);
    out
}

fn flac_stereo_16bit(rate: u32, samples: &[i16]) -> Vec<u8> {
    let mut writer = hex_media::FlacStreamWriter::new(
        std::io::Cursor::new(Vec::new()),
        rate,
        2,
        16,
        samples.len() as u64,
    )
    .unwrap();
    let frames: Vec<[i32; 2]> = samples
        .iter()
        .map(|&s| [i32::from(s), -i32::from(s) / 2])
        .collect();
    writer.write_stereo_frames(&frames).unwrap();
    let (cursor, _) = writer.finish().unwrap();
    cursor.into_inner()
}

#[test]
fn windowed_preview_matches_whole_preview_across_rf64_aiff_and_flac() {
    let directory = TestDir::new();
    let samples: Vec<i16> = (0..5_123)
        .map(|n| ((n * 53 % 20_000) as i16) - 10_000)
        .collect();
    let fixtures = [
        ("fixture.rf64", 44_100, rf64_mono(44_100, &samples)),
        ("fixture.aiff", 44_100, aiff_mono_16bit(44_100, &samples)),
        ("fixture.flac", 44_100, flac_stereo_16bit(44_100, &samples)),
    ];
    for (name, source_rate, bytes) in fixtures {
        let path = directory.0.join(name);
        fs::write(&path, bytes).unwrap();
        for output_rate in [44_100, 48_000] {
            let expected = playback(&path, output_rate).unwrap();
            let mut source = PreviewWindowSource::open(&path, output_rate, &RUNNING).unwrap();
            assert_eq!(source.source_rate(), source_rate, "{name}");
            assert_eq!(source.output_rate(), output_rate, "{name}");
            assert_eq!(
                source.output_frames(),
                expected.frames().len() as u64,
                "{name} @ {output_rate}"
            );
            let mut actual = Vec::new();
            let mut offset = 0_u64;
            while offset < source.output_frames() {
                let count =
                    ((source.output_frames() - offset) as usize).min(BROWSER_PREVIEW_WINDOW_FRAMES);
                actual.extend(source.read_window(offset, count, &RUNNING).unwrap());
                offset += count as u64;
            }
            assert_eq!(actual.len(), expected.frames().len(), "{name}");
            for (actual, expected) in actual
                .iter()
                .flatten()
                .zip(expected.frames().iter().flatten())
            {
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "{name} @ {output_rate}"
                );
            }
        }
    }
}

#[test]
fn cache_charges_spare_pcm_capacity_and_returns_retired_owners() {
    let dir = TestDir::new();
    let path = dir.0.join("test.wav");
    fs::write(&path, wav_mono(&[1])).unwrap();
    let identity = SourceFileIdentity::observe(&path).unwrap().unwrap();
    let entry = |name: &str, capacity| {
        let mut frames = Vec::with_capacity(capacity);
        frames.push([0.0; 2]);
        Entry {
            path: name.into(),
            identity,
            audio: Audio::new(48_000, frames).unwrap(),
            waveform: None,
        }
    };
    let mut cache = Cache::default();
    let budget = 8 * 8;
    assert!(cache.insert(entry("a", 4), budget).is_empty());
    assert!(cache.insert(entry("b", 4), budget).is_empty());
    let retired = cache.insert(entry("a", 9), budget);
    assert_eq!(retired.len(), 2);
    assert_eq!(cache.entries.len(), 1);
    assert_eq!(cache.entries[0].path, Path::new("b"));
    let retired = cache.insert(entry("c", 5), budget);
    assert_eq!(retired[0].path, Path::new("b"));
    assert_eq!(cache.entries.len(), 1);
}

#[test]
fn loading_guard_clears_loading_slot_and_wakes_waiters_on_unwind() {
    let sources = PreviewSources::default();
    let path = PathBuf::from("/tmp/hex-loading-guard-unwind.wav");
    {
        let mut cache = sources.lock();
        cache.loading.push(path.clone());
    }
    let guard_sources = sources.clone();
    let guard_path = path.clone();
    let unwind = std::thread::spawn(move || {
        let _guard = LoadingGuard::new(&guard_sources, guard_path);
        panic!("simulated decode unwind");
    })
    .join();
    assert!(unwind.is_err());
    assert!(
        !sources.lock().loading.iter().any(|entry| entry == &path),
        "RAII guard must clear cache.loading on unwind"
    );
}

#[test]
fn cancel_and_wake_unblocks_waiting_preview_thread_promptly() {
    let sources = PreviewSources::default();
    let path = PathBuf::from("/tmp/hex-cancel-wake.wav");
    let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
    {
        let mut cache = sources.lock();
        cache.loading.push(path.clone());
        cache.waiting = Some(waiting_tx);
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let waiter_sources = sources.clone();
    let waiter_path = path.clone();
    let waiter_cancel = Arc::clone(&cancel);
    let waiter =
        std::thread::spawn(move || waiter_sources.source(&waiter_path, 48_000, &waiter_cancel));

    waiting_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("waiter entered loading wait");
    let started = std::time::Instant::now();
    sources.cancel_and_wake(&cancel);
    let result = waiter.join().unwrap();
    assert!(started.elapsed() < std::time::Duration::from_millis(200));
    assert!(matches!(result, Err(PreviewFailure::Cancelled)));
    sources.lock().loading.retain(|entry| entry != &path);
}

#[test]
fn unsupported_aifc_preview_identifies_codec_without_source_name() {
    let directory = TestDir::new();
    let path = directory.0.join("private-recording.aifc");
    let mut bytes = aiff_mono_16bit(44_100, &[0; 8]);
    // Replace AIFF COMM with a 24-byte AIFC COMM and an empty Pascal name.
    bytes[8..12].copy_from_slice(b"AIFC");
    bytes[16..20].copy_from_slice(&24_u32.to_be_bytes());
    bytes.splice(38..38, *b"ima4\0\0");
    let size = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&size.to_be_bytes());
    fs::write(&path, bytes).unwrap();
    let error = playback(&path, 44_100).expect_err("unsupported encoding");
    assert!(
        error.contains("ima4") && error.contains("696d6134"),
        "{error}"
    );
    assert!(error.contains("pcm wav") && !error.contains("private-recording"));
}
