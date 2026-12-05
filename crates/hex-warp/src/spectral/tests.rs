use super::*;

struct SliceSource<'a> {
    frames: &'a [Frame],
}

impl GranularSource for SliceSource<'_> {
    type Error = Error;

    fn window(&mut self, start: i128, output: &mut [[f64; 2]]) -> Result<(), Self::Error> {
        for (offset, slot) in output.iter_mut().enumerate() {
            *slot = self.frame(start + offset as i128)?;
        }
        Ok(())
    }

    fn frame(&mut self, index: i128) -> Result<[f64; 2], Self::Error> {
        let sample = if index < 0 || index >= self.frames.len() as i128 {
            [0.0; 2]
        } else {
            let frame = self.frames[index as usize];
            [f64::from(frame[0]), f64::from(frame[1])]
        };
        Ok(sample)
    }
}

fn verify_bit_identical(mode: Mode, pitch_cents: i16, resampler: Resampler) {
    let sample_rate = 16_000;
    let len = 4_096usize;
    let frames: Vec<Frame> = (0..len)
        .map(|i| {
            let t = i as f64 / f64::from(sample_rate);
            let l = (2.0 * std::f64::consts::PI * 220.0 * t).sin() * 0.5
                + (2.0 * std::f64::consts::PI * 660.0 * t).sin() * 0.25;
            let r = (2.0 * std::f64::consts::PI * 330.0 * t).cos() * 0.45
                + (2.0 * std::f64::consts::PI * 880.0 * t).sin() * 0.2;
            [l as f32, r as f32]
        })
        .collect();
    let output_frames = 5_120usize;
    let map = TimeMap::new(
        vec![MapSegment {
            output_start: 0,
            output_end: output_frames as u64,
            source_start_q32: 0,
            source_end_q32: i128::from(len as u64) * Q32,
        }],
        output_frames,
    )
    .unwrap();
    let input = Input {
        frames: &frames,
        sample_rate,
        region_start: 0,
        region_length: len as u64,
        phase: 0,
        looping: false,
        envelope: &[],
    };
    let request = Request {
        attacks: &[],
        input,
        map: &map,
        output_frames,
        mode,
        pitch_cents,
    };
    let mut never_cancel = || false;
    let resident = crate::render_with_resampler(&request, resampler, &mut never_cancel).unwrap();

    let mut seq = SequentialSpectral::new(
        SequentialSpectralConfig {
            map,
            sample_rate,
            mode,
            pitch_cents,
            resampler,
        },
        &mut never_cancel,
    )
    .unwrap();
    let mut source = SliceSource { frames: &frames };
    let mut scratch = vec![[0.0_f64; 2]; seq.max_source_frames()];
    let mut sequential = Vec::with_capacity(output_frames);
    while !seq.is_complete() {
        let _ = seq
            .advance(&mut source, &mut scratch, &mut never_cancel)
            .unwrap();
        let avail = seq.available();
        if avail > 0 {
            let start = sequential.len();
            sequential.resize(start + avail, [0.0; 2]);
            seq.drain(&mut sequential[start..]).unwrap();
        }
    }
    assert_eq!(resident.frames.len(), sequential.len());
    for (idx, (a, b)) in resident.frames.iter().zip(&sequential).enumerate() {
        assert_eq!(
            [a[0].to_bits(), a[1].to_bits()],
            [b[0].to_bits(), b[1].to_bits()],
            "sample mismatch at frame {idx} for {mode:?} {resampler:?}"
        );
    }
}

#[test]
fn complex_resident_and_sequential_outputs_are_bit_identical() {
    verify_bit_identical(Mode::Complex, 300, Resampler::V1);
    verify_bit_identical(Mode::Complex, 300, Resampler::V2);
}

#[test]
fn wrap_matches_rem_euclid_bit_for_bit() {
    const PI: f64 = std::f64::consts::PI;
    const TAU: f64 = std::f64::consts::TAU;
    let oracle = |phase: f64| (phase + PI).rem_euclid(TAU) - PI;
    let edge_cases = [
        0.0,
        -0.0,
        PI,
        -PI,
        TAU,
        -TAU,
        2.0 * TAU,
        -2.0 * TAU,
        PI.next_up(),
        PI.next_down(),
        (-PI).next_up(),
        (-PI).next_down(),
        1e-15,
        -1e-15,
        1e-300,
        -1e-300,
        12_345.678_9,
        -12_345.678_9,
        1e13,
        -1e13,
    ];
    for phase in edge_cases {
        assert_eq!(
            wrap(phase).to_bits(),
            oracle(phase).to_bits(),
            "edge phase={phase}"
        );
    }
    assert!(wrap(f64::NAN).is_nan());
    assert!(wrap(f64::INFINITY).is_nan());
    assert!(wrap(f64::NEG_INFINITY).is_nan());
    for i in -2_000..=2_000 {
        let phase = i as f64 * 0.371_928_374_615;
        assert_eq!(
            wrap(phase).to_bits(),
            oracle(phase).to_bits(),
            "sweep i={i} phase={phase}"
        );
    }
}

#[test]
fn complex_pro_resident_and_sequential_outputs_are_bit_identical() {
    let mode = Mode::ComplexPro {
        formants: 80,
        envelope: 128,
    };
    verify_bit_identical(mode, -400, Resampler::V1);
    verify_bit_identical(mode, -400, Resampler::V2);
}

#[test]
fn parse_spectral_mode_rejects_invalid_modes_and_rates() {
    assert_eq!(parse_spectral_mode(Mode::Complex, 48_000), Ok(None));
    assert_eq!(
        parse_spectral_mode(
            Mode::ComplexPro {
                formants: 50,
                envelope: 128,
            },
            44_100,
        ),
        Ok(Some((0.5, 128)))
    );
    assert!(parse_spectral_mode(Mode::RePitch, 48_000).is_err());
    assert!(
        parse_spectral_mode(
            Mode::ComplexPro {
                formants: 101,
                envelope: 128,
            },
            48_000,
        )
        .is_err()
    );
    assert!(
        parse_spectral_mode(
            Mode::ComplexPro {
                formants: 50,
                envelope: 16,
            },
            48_000,
        )
        .is_err()
    );
    assert!(parse_spectral_mode(Mode::Complex, 4_000).is_err());
    assert!(parse_spectral_mode(Mode::Complex, 384_000).is_err());
}

#[test]
fn spectral_core_state_rejects_mismatched_bin_count() {
    let mut cancel = || false;
    let mut work = Work {
        cancel: &mut cancel,
        used: 0,
        limit: MAX_WORK_UNITS,
        scratch: 0,
        base_scratch: 0,
        resampler: Resampler::V1,
    };
    let core_16k = SpectralCore::new(16_000, 1.0, None, &mut work).unwrap();
    let mut core_48k = SpectralCore::new(48_000, 1.0, None, &mut work).unwrap();
    let mut state_16k = core_16k.snapshot_state().unwrap();
    assert_eq!(state_16k.backing_bytes(), core_16k.checkpoint_state_bytes());
    assert!(core_48k.refresh_state(&mut state_16k).is_err());
    assert!(core_48k.restore_state(&state_16k).is_err());
}

#[test]
fn spectral_core_rejects_short_slice_and_honors_mid_hop_cancel() {
    let mut cancel = || false;
    let mut work = Work {
        cancel: &mut cancel,
        used: 0,
        limit: MAX_WORK_UNITS,
        scratch: 0,
        base_scratch: 0,
        resampler: Resampler::V1,
    };
    let mut core = SpectralCore::new(16_000, 1.0, None, &mut work).unwrap();
    let mut overlap = GranularOverlap::new(2_048, core.ring_len()).unwrap();
    let short_slice = vec![[0.0_f64; 2]; 16];
    let err = core.step_hop(
        0.5,
        SpectralSource::Slice {
            start: 0,
            frames: &short_slice,
        },
        SpectralSink::Sequential(&mut overlap),
        None,
    );
    assert!(matches!(err, Err(Error::Invalid(_))));

    let (start, count) = core.source_window_span(0.5).unwrap();
    let full_slice = vec![[0.0_f64; 2]; count];
    let mut cancelled = || true;
    let err = core.step_hop(
        0.5,
        SpectralSource::Slice {
            start,
            frames: &full_slice,
        },
        SpectralSink::Sequential(&mut overlap),
        Some(&mut cancelled),
    );
    assert_eq!(err, Err(Error::Cancelled));
}
