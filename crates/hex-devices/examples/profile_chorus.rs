//! Finite, asset-free throughput probe for stereo Chorus DSP and automation;
//! run with `cargo run --release --locked -p hex-devices --example profile_chorus`.
//! This does not measure physical callback deadlines.
use hex_devices::chorus::{CHORUS_DEFINITION, ChorusDefinition, parameter};
use hex_lattice::{
    EMPTY_DEVICE_RESOURCES, NativeParameterAutomation, PreparedOwnedProcessorRuntime,
};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
use std::{hint::black_box, time::Instant};

struct ConstantAutomation {
    ids: [ParameterId; 1],
    value: ParameterValue,
}

impl NativeParameterAutomation for ConstantAutomation {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
        (id == self.ids[0]).then_some(self.value)
    }
    fn constant_block_values(
        &self,
        _frames: usize,
        output: &mut [Option<ParameterValue>],
    ) -> Result<bool, hex_lattice_contract::DeviceContractError> {
        if let Some(slot) = output.first_mut() {
            *slot = Some(self.value);
        }
        Ok(true)
    }
}

struct RampAutomation {
    ids: [ParameterId; 1],
    block_len: usize,
}

impl NativeParameterAutomation for RampAutomation {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
        if id != self.ids[0] {
            return None;
        }
        let t = offset as f32 / self.block_len.max(1) as f32;
        Some(ParameterValue::Float(0.2 + 0.6 * t))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut state = CHORUS_DEFINITION.default_state()?;
    state = CHORUS_DEFINITION.patch_parameter(
        &state,
        parameter::WARMTH,
        ParameterValue::Float(0.45),
    )?;
    state = CHORUS_DEFINITION.patch_parameter(
        &state,
        parameter::HPF_HZ,
        ParameterValue::Float(120.0),
    )?;
    state = CHORUS_DEFINITION.patch_parameter(
        &state,
        parameter::FEEDBACK,
        ParameterValue::Float(0.35),
    )?;
    state = CHORUS_DEFINITION.patch_parameter(
        &state,
        parameter::STEREO_WIDTH,
        ParameterValue::Float(0.75),
    )?;

    for rate in [48_000_u32, 96_000] {
        for block in [64_usize, 256] {
            let source: Vec<_> = (0..block)
                .map(|i| {
                    [
                        (i as f32 * 0.13).sin() * 0.25,
                        (i as f32 * 0.17).cos() * 0.2,
                    ]
                })
                .collect();
            let mut output = source.clone();

            // 1. Steady-state stereo Chorus
            let factory = ChorusDefinition::prepare_owned(&state, rate, &[])?;
            let mut runtime = factory.create_runtime()?;
            for _ in 0..500 {
                output.copy_from_slice(&source);
                runtime.begin_block();
                runtime.process_block(black_box(&mut output), &EMPTY_DEVICE_RESOURCES);
                runtime.commit_block();
            }
            let start = Instant::now();
            for _ in 0..5_000 {
                output.copy_from_slice(&source);
                runtime.begin_block();
                runtime.process_block(black_box(&mut output), &EMPTY_DEVICE_RESOURCES);
                runtime.commit_block();
                black_box(&output);
            }
            let steady_ns = start.elapsed().as_nanos() as f64 / 5_000.0;
            if !output.iter().flatten().all(|v| v.is_finite()) {
                return Err("non-finite steady output".into());
            }

            // 2. Automated constant block
            let auto_factory =
                ChorusDefinition::prepare_owned(&state, rate, &[parameter::DRY_WET])?;
            let mut auto_rt = auto_factory.create_runtime()?;
            let constant = ConstantAutomation {
                ids: [parameter::DRY_WET],
                value: ParameterValue::Float(0.6),
            };
            for _ in 0..500 {
                output.copy_from_slice(&source);
                auto_rt.begin_block();
                auto_rt.process_block_with_automation(
                    black_box(&mut output),
                    None,
                    &constant,
                    &EMPTY_DEVICE_RESOURCES,
                )?;
                auto_rt.commit_block();
            }
            let start = Instant::now();
            for _ in 0..5_000 {
                output.copy_from_slice(&source);
                auto_rt.begin_block();
                auto_rt.process_block_with_automation(
                    black_box(&mut output),
                    None,
                    &constant,
                    &EMPTY_DEVICE_RESOURCES,
                )?;
                auto_rt.commit_block();
                black_box(&output);
            }
            let const_auto_ns = start.elapsed().as_nanos() as f64 / 5_000.0;

            // 3. Single-lane varying automated block
            let ramp = RampAutomation {
                ids: [parameter::DRY_WET],
                block_len: block,
            };
            let start = Instant::now();
            for _ in 0..5_000 {
                output.copy_from_slice(&source);
                auto_rt.begin_block();
                auto_rt.process_block_with_automation(
                    black_box(&mut output),
                    None,
                    &ramp,
                    &EMPTY_DEVICE_RESOURCES,
                )?;
                auto_rt.commit_block();
                black_box(&output);
            }
            let varying_auto_ns = start.elapsed().as_nanos() as f64 / 5_000.0;

            println!(
                "chorus os={} arch={} rate={rate} block={block} pair_bytes={} steady_ns={steady_ns:.1} const_auto_ns={const_auto_ns:.1} varying_auto_ns={varying_auto_ns:.1}",
                std::env::consts::OS,
                std::env::consts::ARCH,
                factory.declared_pair_bytes(),
            );
        }
    }
    Ok(())
}
