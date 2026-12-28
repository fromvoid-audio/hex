use super::*;
use hex_engine::Audio;

// Generate sample positions independently from the analyzer's time bins.
// Opposite-polarity channels also guard against summing to silence.
fn impulses(rate: u32, length: u32, bpm: f64, start: f64, busy: bool) -> AudioSourceBinding {
    let mut frames = vec![[0.0; 2]; (rate * length) as usize];
    let mut position = start;
    let mut index = 0;
    while position < f64::from(length) {
        let i = (position * f64::from(rate)).round() as usize;
        if let Some(frame) = frames.get_mut(i) {
            *frame = [0.8, -0.8];
        }
        if busy && index % 4 != 0 {
            let extra = ((position + 30.0 / bpm) * f64::from(rate)).round() as usize;
            if let Some(frame) = frames.get_mut(extra) {
                *frame = [0.12, -0.08];
            }
        }
        position += 60.0 / bpm;
        index += 1;
    }
    AudioSourceBinding::Resident(Audio::new(rate, frames).unwrap())
}

fn check_grid(result: &BeatDetection, bpm: f64, anchor: f64, end: f64) {
    assert!((result.bpm - bpm).abs() < 0.05, "{result:?} expected {bpm}");
    let beat = 60.0 / bpm;
    for t in [anchor, end / 2.0, end - 1.0] {
        let expected = anchor + ((t - anchor) / beat).round() * beat;
        let found = result.first_beat_seconds
            + ((expected - result.first_beat_seconds) * result.bpm / 60.0).round() * 60.0
                / result.bpm;
        assert!(
            (expected - found).abs() < 0.010,
            "{expected} vs {found} in {result:?}"
        );
    }
}

#[test]
fn full_duration_grid_stays_aligned_after_quiet_intro_and_syncopation() {
    let source = impulses(8000, 194, 137.35, 8.127, true);
    let result = detect(&source, || false).unwrap();
    check_grid(&result, 137.35, 8.127, 194.0);
    assert!(result.steady);
    for (check, at) in result.checks.iter().zip([0.05, 0.5, 0.95]) {
        assert!((check.beat_seconds - at * 194.0).abs() < 0.25, "{check:?}");
        assert!(check.offset_ms.unwrap().abs() < 5.0);
    }
}

#[test]
fn distinguishes_half_and_double_rate_at_fractional_bin_boundaries() {
    for bpm in [78.0, 156.0, 184.5] {
        let source = impulses(11025, 28, bpm, 0.073, false);
        check_grid(&detect(&source, || false).unwrap(), bpm, 0.073, 28.0);
    }
}

#[test]
fn silence_sparse_noise_and_cancellation_never_suggest_a_grid() {
    let source = impulses(8000, 16, 120.0, 20.0, false);
    assert!(detect(&source, || false).is_err());
    let source = impulses(8000, 16, 120.0, 14.0, false);
    assert!(detect(&source, || false).is_err());
    let source = impulses(8000, 16, 120.0, 0.0, false);
    let mut visits = 0;
    assert!(
        detect(&source, || {
            visits += 1;
            visits > 4
        })
        .is_err()
    );
    assert!(visits > 4);
}

#[test]
fn changing_tempo_does_not_claim_a_steady_grid() {
    let mut frames = Vec::new();
    for tempo in [112.0, 136.0] {
        let AudioSourceBinding::Resident(audio) = impulses(8000, 30, tempo, 0.0, false) else {
            unreachable!()
        };
        frames.extend_from_slice(audio.frames());
    }
    let source = AudioSourceBinding::Resident(Audio::new(8000, frames).unwrap());
    assert!(!detect(&source, || false).is_ok_and(|grid| grid.steady));
}

#[test]
fn verified_source_matches_resident_timing_across_windows_and_refuses_changed_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pulse.wav");
    let source = impulses(44_100, 11, 126.0, 0.079, false);
    let AudioSourceBinding::Resident(audio) = &source else {
        unreachable!()
    };
    let mut frames = audio.frames();
    hex_export::write_float_wav_new(
        &path,
        44_100,
        frames.len() as u64,
        &std::sync::atomic::AtomicBool::new(false),
        |output| {
            let (chunk, rest) = frames.split_at(output.len());
            output.copy_from_slice(chunk);
            frames = rest;
            Ok(())
        },
    )
    .unwrap();
    let file = crate::VerifiedAudioFile::inspect(
        path.clone(),
        44_100,
        hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(1 << 24, 1 << 20, 32, 4096),
            1 << 20,
        ),
        || false,
    )
    .unwrap();
    let verified = AudioSourceBinding::VerifiedFile(file);
    let result = detect(&verified, || false).unwrap();
    check_grid(&result, 126.0, 0.079, 11.0);
    assert_eq!(result.bpm, detect(&source, || false).unwrap().bpm);
    std::fs::write(path, b"replaced").unwrap();
    assert!(detect(&verified, || false).is_err());
}
