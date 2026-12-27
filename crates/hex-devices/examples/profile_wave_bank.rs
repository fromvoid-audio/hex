//! Headless Wave Bank throughput at 48 kHz. No deadline or device I/O claims.
use hex_devices::wave_bank::{DEFINITION, PreparedWaveBank};
use hex_lattice::{EMPTY_DEVICE_RESOURCES, PreparedNativeProcessor};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
use std::{hint::black_box, time::Instant};

struct PositionRamp([ParameterId; 1]);
impl hex_lattice::NativeParameterAutomation for PositionRamp {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.0
    }
    fn value_at(&self, _: ParameterId, offset: usize) -> Option<ParameterValue> {
        Some(ParameterValue::Float(offset as f32 * 100. / 256.))
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input: [[f32; 2]; 256] = std::array::from_fn(|i| {
        [
            (i as f32 * 0.12).sin() * 0.32,
            (i as f32 * 0.04).cos() * 0.41,
        ]
    });
    let ramp = PositionRamp([ParameterId::from_static(6)]);
    for (name, edits, automated) in [
        ("dry", &[(24, 0.)][..], false),
        ("default", &[], false),
        (
            "three routes",
            &[(25, 1.), (33, 2.), (41, 3.), (23, 1.)],
            false,
        ),
        ("position ramp", &[], true),
    ] {
        let mut state = DEFINITION.default_state()?;
        for &(id, value) in edits {
            state = DEFINITION.patch_parameter(
                &state,
                ParameterId::from_static(id),
                ParameterValue::Float(value),
            )?;
        }
        let prepared =
            PreparedWaveBank::prepare_owned(&state, 48000, if automated { &ramp.0 } else { &[] })?;
        let mut runtime = prepared.create_runtime();
        let meter = hex_lattice::DeviceMeter::default();
        let mut run = || {
            let mut out = input;
            if automated {
                runtime
                    .process_block_with_automation(
                        black_box(&mut out),
                        None,
                        &ramp,
                        &EMPTY_DEVICE_RESOURCES,
                    )
                    .expect("valid ramp");
            } else {
                runtime.process_block(black_box(&mut out), &EMPTY_DEVICE_RESOURCES);
            }
            runtime.publish_meters(Some(black_box(&meter)));
            black_box(out)
        };
        for _ in 0..100 {
            run();
        }
        let mut times = [0u128; 5];
        for t in &mut times {
            let start = Instant::now();
            for _ in 0..2000 {
                run();
            }
            *t = start.elapsed().as_nanos() / 2000;
        }
        times.sort_unstable();
        assert!(run().iter().flatten().all(|v| v.is_finite()));
        println!(
            "{name}: {} ns/block (median of 5 x 2000 stereo blocks of 256 frames)",
            times[2]
        );
    }
    Ok(())
}
