//! Bit-identity pin for EQ8's steady-state (non-mode-switching) output.
//! The digests were recorded from origin/main before the Pulse #4106
//! mode-fade and audition-blend refactor; the same render must stay
//! bit-identical. The input is integer-generated noise (no libm), so the
//! digest depends only on IEEE f32/f64 arithmetic.
use super::*;

fn patch(state: NativeDeviceState, id: ParameterId, value: ParameterValue) -> NativeDeviceState {
    EQ8_DEFINITION.patch_parameter(&state, id, value).unwrap()
}

fn band(
    state: NativeDeviceState,
    bank: usize,
    band: usize,
    kind: u32,
    hz: f32,
    db: f32,
) -> NativeDeviceState {
    let state = patch(
        state,
        parameter::enabled(bank, band),
        ParameterValue::Bool(true),
    );
    let state = patch(
        state,
        parameter::kind(bank, band),
        ParameterValue::Choice(kind),
    );
    let state = patch(
        state,
        parameter::frequency(bank, band),
        ParameterValue::Float(hz),
    );
    patch(
        state,
        parameter::gain(bank, band),
        ParameterValue::Float(db),
    )
}

fn preset(mode: u32, output_db: f32) -> NativeDeviceState {
    let mut state = patch(
        EQ8_DEFINITION.default_state().unwrap(),
        parameter::MODE,
        ParameterValue::Choice(mode),
    );
    state = patch(
        state,
        parameter::OUTPUT_GAIN,
        ParameterValue::Float(output_db),
    );
    for bank in 0..5 {
        state = band(state, bank, 0, 0, 1_000.0, 12.0);
        state = band(state, bank, 3, 0, 4_200.0 + 300.0 * bank as f32, -7.5);
        state = band(state, bank, 5, 7, 180.0, 0.0);
    }
    state
}

fn noise(frames: usize) -> Vec<StereoFrame> {
    let mut seed = 0x2545_f491_u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed as i32) as f32 / i32::MAX as f32 * 0.5
    };
    (0..frames).map(|_| [next(), next()]).collect()
}

fn fnv(frames: &[StereoFrame]) -> u64 {
    frames
        .iter()
        .flatten()
        .fold(0xcbf2_9ce4_8422_2325, |hash, value| {
            value
                .to_bits()
                .to_le_bytes()
                .iter()
                .fold(hash, |hash, byte| {
                    (hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
                })
        })
}

/// Render with same-mode handoffs every block (an output-gain retarget and a
/// band audition that is requested, changed and released), varying blocks.
fn render(mode: u32, rate: u32) -> u64 {
    let first = PreparedEq8::new(decode(&preset(mode, 0.0)).unwrap(), rate).unwrap();
    let second = PreparedEq8::new(decode(&preset(mode, 4.5)).unwrap(), rate).unwrap();
    let mut live = first.runtime();
    let mut frames = noise(6_000);
    let mut offset = 0;
    for (block_index, size) in [1_usize, 7, 64, 128, 113].into_iter().cycle().enumerate() {
        if offset >= frames.len() {
            break;
        }
        let end = (offset + size).min(frames.len());
        let prepared = if offset < 2_000 { &first } else { &second };
        let mut next = prepared.runtime();
        assert!(next.inherit_history_from(&live));
        let selection = match block_index {
            20 => Some(Some(Eq8AuditionSelection::new(0, 0).unwrap())),
            45 => Some(Some(Eq8AuditionSelection::new(3, 1).unwrap())),
            70 => Some(None),
            _ => None,
        };
        if let Some(selection) = selection {
            next.set_audition_selection(selection).unwrap();
        }
        next.process(&mut frames[offset..end]);
        live = next;
        offset = end;
    }
    fnv(&frames)
}

#[test]
fn steady_state_output_is_bit_identical_to_main() {
    let digests: Vec<u64> = [
        (0, 48_000),
        (1, 48_000),
        (2, 48_000),
        (2, 44_100),
        (0, 192_000),
    ]
    .into_iter()
    .map(|(mode, rate)| render(mode, rate))
    .collect();
    assert_eq!(digests, MAIN_DIGESTS, "{digests:#018x?}");
}

const MAIN_DIGESTS: [u64; 5] = [
    0x1dfb_4011_052c_be3a,
    0x9e7e_3b6b_b397_0a38,
    0x5278_814f_c3ab_6dbc,
    // Non-48 kHz rates updated for rate-scaled audition crossfade (#13492).
    0x6150_8d55_9a5f_052a,
    0xe24d_fd09_9f4b_1d0e,
];

#[test]
fn steady_block_fast_path_matches_frame_by_frame_and_rollback_bit_for_bit() {
    for mode in [0_u32, 1, 2] {
        let mut state = preset(mode, 1.5);
        // Add a 4-stage 48 dB/oct high-pass on bank 0/1/3 and 48 dB/oct low-pass on bank 2/4
        // so single-stage and multi-stage bands mix asymmetrically across L/R and M/S.
        state = band(state, 0, 1, 4, 80.0, 0.0);
        state = band(state, 1, 1, 4, 95.0, 0.0);
        state = band(state, 2, 2, 6, 9_500.0, 0.0);
        state = band(state, 3, 1, 4, 70.0, 0.0);
        state = band(state, 4, 2, 6, 8_200.0, 0.0);
        let prepared = PreparedEq8::new(decode(&state).unwrap(), 48_000).unwrap();
        let mut block_rt = prepared.runtime();
        let mut frame_rt = prepared.runtime();

        // Exercise silent quiescence, normal noise across chunk boundaries (513 > 256),
        // ringing silence, negative zero, non-finite/extreme fallback, and rollback.
        let mut blocks: Vec<Vec<StereoFrame>> = vec![
            vec![[0.0, 0.0]; 128],
            noise(513),
            vec![[0.0, 0.0]; 64],
            vec![[-0.0, 1.0e-35], [f32::NAN, 0.25], [f32::INFINITY, 1.0e12]],
            noise(127),
        ];

        for (index, input) in blocks.iter_mut().enumerate() {
            let mut block_out = input.clone();
            let mut frame_out = input.clone();

            if index == 1 {
                // Verify begin_block -> process -> rollback_block restores history cleanly.
                let mut probe = input.clone();
                block_rt.begin_block();
                block_rt.process(&mut probe);
                block_rt.rollback_block();
            }

            block_rt.begin_block();
            block_rt.process(&mut block_out);
            block_rt.commit_block();

            for sample in &mut frame_out {
                *sample = frame_rt.process_frame(*sample);
            }

            assert_eq!(
                block_out.len(),
                frame_out.len(),
                "mode={mode} block={index}"
            );
            for (i, (a, b)) in block_out.iter().zip(frame_out.iter()).enumerate() {
                assert_eq!(
                    [a[0].to_bits(), a[1].to_bits()],
                    [b[0].to_bits(), b[1].to_bits()],
                    "bit mismatch mode={mode} block={index} frame={i}: {a:?} vs {b:?}"
                );
            }
        }
    }

    // Also verify all-inactive (zero active bands) in Stereo and MidSide.
    for mode in [0_u32, 2] {
        let mut state = patch(
            EQ8_DEFINITION.default_state().unwrap(),
            parameter::MODE,
            ParameterValue::Choice(mode),
        );
        state = patch(state, parameter::OUTPUT_GAIN, ParameterValue::Float(0.5));
        for bank_idx in 0..5 {
            for band_idx in 0..BAND_COUNT {
                state = patch(
                    state,
                    parameter::enabled(bank_idx, band_idx),
                    ParameterValue::Bool(false),
                );
            }
        }
        let prepared = PreparedEq8::new(decode(&state).unwrap(), 48_000).unwrap();
        let mut block_rt = prepared.runtime();
        let mut frame_rt = prepared.runtime();
        let mut block_out = noise(300);
        let mut frame_out = block_out.clone();
        block_rt.process(&mut block_out);
        for sample in &mut frame_out {
            *sample = frame_rt.process_frame(*sample);
        }
        for (i, (a, b)) in block_out.iter().zip(frame_out.iter()).enumerate() {
            assert_eq!(
                [a[0].to_bits(), a[1].to_bits()],
                [b[0].to_bits(), b[1].to_bits()],
                "all-inactive mismatch mode={mode} frame={i}"
            );
        }
    }
}

#[test]
fn steady_block_exact_chunks_and_scan_boundaries_match_frame_by_frame() {
    let just_below_limit = f32::from_bits(1.0e10_f32.to_bits() - 1);
    let at_limit = 1.0e10_f32;
    let mut with_below_limit = noise(256);
    with_below_limit[13] = [just_below_limit, -just_below_limit];
    let mut with_at_limit = noise(256);
    with_at_limit[199] = [-at_limit, 0.1];
    let mut with_nan = noise(256);
    with_nan[255] = [0.1, f32::NAN];
    let neg_zero_block = vec![[-0.0_f32, 0.0_f32]; 64];

    for mode in [0_u32, 1, 2] {
        let mut state = preset(mode, 1.25);
        state = band(state, 0, 1, 4, 110.0, 0.0);
        state = band(state, 0, 2, 0, 1_400.0, 4.0);
        state = band(state, 0, 4, 0, 6_200.0, -3.5);
        let prepared = PreparedEq8::new(decode(&state).unwrap(), 48_000).unwrap();
        let mut block_rt = prepared.runtime();
        let mut frame_rt = prepared.runtime();

        let cases = [
            neg_zero_block.clone(),
            noise(1),
            noise(63),
            noise(64),
            noise(65),
            noise(255),
            noise(256),
            noise(257),
            with_below_limit.clone(),
            with_at_limit.clone(),
            with_nan.clone(),
        ];

        for (case_idx, input) in cases.iter().enumerate() {
            let mut block_out = input.clone();
            let mut frame_out = input.clone();
            block_rt.process(&mut block_out);
            for sample in &mut frame_out {
                *sample = frame_rt.process_frame(*sample);
            }
            for (i, (a, b)) in block_out.iter().zip(frame_out.iter()).enumerate() {
                assert_eq!(
                    [a[0].to_bits(), a[1].to_bits()],
                    [b[0].to_bits(), b[1].to_bits()],
                    "mode={mode} case={case_idx} frame={i}"
                );
            }
        }
    }
}
