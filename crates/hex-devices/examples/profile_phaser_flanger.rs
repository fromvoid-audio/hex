//! Finite, asset-free throughput probe for stereo Phaser-Flanger-Doubler DSP and automation;
//! run with `cargo run --release --locked -p hex-devices --example profile_phaser_flanger`.
//! This does not measure physical callback deadlines.
use hex_devices::phaser_flanger::{PHASER_FLANGER_DEFINITION, PhaserFlangerDefinition, parameter};
use hex_lattice::{
    EMPTY_DEVICE_RESOURCES, NativeParameterAutomation, NativeProcessorRuntime,
    PreparedNativeProcessor,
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
    start: f32,
    span: f32,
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
        Some(ParameterValue::Float(self.start + self.span * t))
    }
}

fn bench_steady(
    runtime: &mut dyn NativeProcessorRuntime,
    source: &[[f32; 2]],
    warmup: usize,
    iters: usize,
) -> Result<f64, Box<dyn std::error::Error>> {
    let mut output = source.to_vec();
    for _ in 0..warmup {
        output.copy_from_slice(source);
        runtime.process_block(black_box(&mut output), &EMPTY_DEVICE_RESOURCES);
    }
    let start = Instant::now();
    for _ in 0..iters {
        output.copy_from_slice(source);
        runtime.process_block(black_box(&mut output), &EMPTY_DEVICE_RESOURCES);
        black_box(&output);
    }
    let ns_per_block = start.elapsed().as_nanos() as f64 / iters as f64;
    if !output.iter().flatten().all(|v| v.is_finite()) {
        return Err("non-finite steady output".into());
    }
    Ok(ns_per_block)
}

fn bench_automated(
    runtime: &mut dyn NativeProcessorRuntime,
    source: &[[f32; 2]],
    values: &dyn NativeParameterAutomation,
    warmup: usize,
    iters: usize,
) -> Result<f64, Box<dyn std::error::Error>> {
    let mut output = source.to_vec();
    for _ in 0..warmup {
        output.copy_from_slice(source);
        runtime.process_block_with_automation(
            black_box(&mut output),
            None,
            values,
            &EMPTY_DEVICE_RESOURCES,
        )?;
    }
    let start = Instant::now();
    for _ in 0..iters {
        output.copy_from_slice(source);
        runtime.process_block_with_automation(
            black_box(&mut output),
            None,
            values,
            &EMPTY_DEVICE_RESOURCES,
        )?;
        black_box(&output);
    }
    let ns_per_block = start.elapsed().as_nanos() as f64 / iters as f64;
    if !output.iter().flatten().all(|v| v.is_finite()) {
        return Err("non-finite automated output".into());
    }
    Ok(ns_per_block)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rate = 48_000_u32;
    let block = 256_usize;
    let source: Vec<[f32; 2]> = (0..block)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.45,
                (i as f32 * 0.17).cos() * 0.40,
            ]
        })
        .collect();
    let silence = vec![[0.0_f32; 2]; block];

    let phaser_stereo = PHASER_FLANGER_DEFINITION.default_state()?;
    let phaser_mono = PHASER_FLANGER_DEFINITION.patch_parameter(
        &phaser_stereo,
        parameter::LFO_PHASE,
        ParameterValue::Float(0.0),
    )?;
    let phaser_static = PHASER_FLANGER_DEFINITION.patch_parameter(
        &phaser_stereo,
        parameter::LFO_AMOUNT,
        ParameterValue::Float(0.0),
    )?;
    let flanger = PHASER_FLANGER_DEFINITION.patch_parameter(
        &phaser_stereo,
        parameter::MODE,
        ParameterValue::Choice(1),
    )?;
    let doubler = PHASER_FLANGER_DEFINITION.patch_parameter(
        &phaser_stereo,
        parameter::MODE,
        ParameterValue::Choice(2),
    )?;

    let mut rt_phaser =
        PhaserFlangerDefinition::prepare_owned(&phaser_stereo, rate, &[])?.create_runtime();
    let mut rt_phaser_mono =
        PhaserFlangerDefinition::prepare_owned(&phaser_mono, rate, &[])?.create_runtime();
    let mut rt_phaser_static =
        PhaserFlangerDefinition::prepare_owned(&phaser_static, rate, &[])?.create_runtime();
    let mut rt_flanger =
        PhaserFlangerDefinition::prepare_owned(&flanger, rate, &[])?.create_runtime();
    let mut rt_doubler =
        PhaserFlangerDefinition::prepare_owned(&doubler, rate, &[])?.create_runtime();

    let mut rt_silent =
        PhaserFlangerDefinition::prepare_owned(&phaser_stereo, rate, &[])?.create_runtime();
    let mut drain = vec![[0.0_f32; 2]; 200_000];
    rt_silent.process_block(&mut drain, &EMPTY_DEVICE_RESOURCES);

    let mut rt_auto =
        PhaserFlangerDefinition::prepare_owned(&phaser_stereo, rate, &[parameter::DRY_WET])?
            .create_runtime();
    let auto_const = ConstantAutomation {
        ids: [parameter::DRY_WET],
        value: ParameterValue::Float(0.5),
    };
    let auto_ramp = RampAutomation {
        ids: [parameter::DRY_WET],
        start: 0.2,
        span: 0.6,
        block_len: block,
    };

    let phaser_ns = bench_steady(rt_phaser.as_mut(), &source, 500, 5_000)?;
    let phaser_mono_ns = bench_steady(rt_phaser_mono.as_mut(), &source, 500, 5_000)?;
    let phaser_static_ns = bench_steady(rt_phaser_static.as_mut(), &source, 500, 5_000)?;
    let flanger_ns = bench_steady(rt_flanger.as_mut(), &source, 500, 5_000)?;
    let doubler_ns = bench_steady(rt_doubler.as_mut(), &source, 500, 5_000)?;
    let silent_ns = bench_steady(rt_silent.as_mut(), &silence, 10, 100)?;
    let auto_const_ns = bench_automated(rt_auto.as_mut(), &source, &auto_const, 500, 5_000)?;
    let auto_vary_ns = bench_automated(rt_auto.as_mut(), &source, &auto_ramp, 500, 5_000)?;

    println!(
        "phaser_flanger rate={rate} block={block} phaser={phaser_ns:.1}ns phaser_mono={phaser_mono_ns:.1}ns phaser_static={phaser_static_ns:.1}ns flanger={flanger_ns:.1}ns doubler={doubler_ns:.1}ns silent={silent_ns:.1}ns auto_const={auto_const_ns:.1}ns auto_vary={auto_vary_ns:.1}ns"
    );
    Ok(())
}
