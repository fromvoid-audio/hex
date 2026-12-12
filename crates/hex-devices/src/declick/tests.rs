use super::*;
use hex_lattice::EMPTY_DEVICE_RESOURCES;
use hex_lattice_contract::{NativeDeviceMetadata, NativeDeviceState};

fn render(runtime: &mut DeclickRuntime, input: &[StereoFrame], block: usize) -> Vec<StereoFrame> {
    let delay = runtime.config.delay();
    let mut output = input.to_vec();
    output.resize(input.len() + delay, [0.0; 2]);
    for part in output.chunks_mut(block) {
        runtime.process_block(part, &EMPTY_DEVICE_RESOURCES);
    }
    output.drain(..delay);
    output
}

#[test]
fn repairs_short_stereo_pops_but_preserves_clean_attacks_and_block_boundaries() {
    for rate in [44_100, 48_000, 96_000, 192_000] {
        let state = DEFINITION.default_state().unwrap();
        let prepared = PreparedDeclick::prepare_owned(&state, rate, &[]).unwrap();
        let mut clean = vec![[0.0, 0.1]; 220];
        // Abrupt note onset with a sustained and then decaying response.
        for (i, sample) in clean[114..].iter_mut().enumerate() {
            sample[0] = 0.75 * (1.0 - i as f32 / 106.0);
        }
        let mut damaged = clean.clone();
        damaged[34][0] = 0.95;
        for frame in &mut damaged[73..79] {
            frame[1] = -0.85;
        }
        for block in [1, 7, 64, 256] {
            let output = render(&mut prepared.create_inline_runtime(), &damaged, block);
            assert_eq!(output, clean, "{rate} Hz, {block} frames");
        }
    }
}

#[test]
fn clean_bright_material_is_unchanged_and_reset_clears_delayed_audio() {
    let state = DEFINITION.default_state().unwrap();
    let prepared = PreparedDeclick::prepare_owned(&state, 48_000, &[]).unwrap();
    let clean: Vec<_> = (0..256)
        .map(|i| {
            let sample = (i as f32 * 0.65).sin() * 0.8;
            [sample, -sample]
        })
        .collect();
    let mut runtime = prepared.create_inline_runtime();
    assert_eq!(render(&mut runtime, &clean, 13), clean);
    runtime.reset();
    let mut short = [[1.0; 2]; 1];
    runtime.process_block(&mut short, &EMPTY_DEVICE_RESOURCES);
    runtime.reset();
    let mut silence = [[0.0; 2]; 48];
    runtime.process_block(&mut silence, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(silence, [[0.0; 2]; 48]);
}

#[test]
fn rejects_malformed_and_unsupported_device_settings() {
    let new = |version, bytes| NativeDeviceState::new(TYPE_ID, version, bytes).unwrap();
    for state in [
        new(1, vec![0; 3]),
        new(1, f32::NAN.to_le_bytes().to_vec()),
        new(2, 45.0_f32.to_le_bytes().to_vec()),
    ] {
        assert!(PreparedDeclick::prepare_owned(&state, 48_000, &[]).is_err());
    }
}
