//! Finite, asset-free throughput probe for stereo Erosion and Redux DSP and automation;
//! run with `cargo run --release --locked -p hex-devices --example profile_erosion_redux`.
//! This does not measure physical callback deadlines.
use hex_devices::erosion::{EROSION_DEFINITION, ErosionDefinition, parameter as erosion_param};
use hex_devices::redux::{REDUX_DEFINITION, ReduxDefinition, parameter as redux_param};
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

    // --- Erosion ---
    let erosion_base = EROSION_DEFINITION.default_state()?;
    let erosion_noise = EROSION_DEFINITION
        .patch_parameter(
            &erosion_base,
            erosion_param::MODE,
            ParameterValue::Choice(0),
        )
        .and_then(|s| {
            EROSION_DEFINITION.patch_parameter(
                &s,
                erosion_param::AMOUNT,
                ParameterValue::Float(0.5),
            )
        })?;
    let erosion_wide = EROSION_DEFINITION.patch_parameter(
        &erosion_noise,
        erosion_param::MODE,
        ParameterValue::Choice(1),
    )?;
    let erosion_sine = EROSION_DEFINITION.patch_parameter(
        &erosion_noise,
        erosion_param::MODE,
        ParameterValue::Choice(2),
    )?;

    let mut rt_noise =
        ErosionDefinition::prepare_owned(&erosion_noise, rate, &[])?.create_runtime();
    let mut rt_wide = ErosionDefinition::prepare_owned(&erosion_wide, rate, &[])?.create_runtime();
    let mut rt_sine = ErosionDefinition::prepare_owned(&erosion_sine, rate, &[])?.create_runtime();
    let mut rt_silent =
        ErosionDefinition::prepare_owned(&erosion_wide, rate, &[])?.create_runtime();
    // Drive silent runtime past silence_frames so it is quiescent before timing.
    let mut drain = vec![[0.0_f32; 2]; 14_000];
    rt_silent.process_block(&mut drain, &EMPTY_DEVICE_RESOURCES);

    let mut rt_e_auto =
        ErosionDefinition::prepare_owned(&erosion_wide, rate, &[erosion_param::AMOUNT])?
            .create_runtime();
    let e_const = ConstantAutomation {
        ids: [erosion_param::AMOUNT],
        value: ParameterValue::Float(0.5),
    };
    let e_ramp = RampAutomation {
        ids: [erosion_param::AMOUNT],
        start: 0.2,
        span: 0.6,
        block_len: block,
    };

    let e_noise_ns = bench_steady(rt_noise.as_mut(), &source, 1_000, 10_000)?;
    let e_wide_ns = bench_steady(rt_wide.as_mut(), &source, 1_000, 10_000)?;
    let e_sine_ns = bench_steady(rt_sine.as_mut(), &source, 1_000, 10_000)?;
    let e_silent_ns = bench_steady(rt_silent.as_mut(), &silence, 1_000, 10_000)?;
    let e_const_ns = bench_automated(rt_e_auto.as_mut(), &source, &e_const, 1_000, 10_000)?;
    let e_ramp_ns = bench_automated(rt_e_auto.as_mut(), &source, &e_ramp, 1_000, 10_000)?;

    println!(
        "erosion rate={rate} block={block} noise={e_noise_ns:.1}ns wide={e_wide_ns:.1}ns sine={e_sine_ns:.1}ns silent={e_silent_ns:.1}ns auto_const={e_const_ns:.1}ns auto_vary={e_ramp_ns:.1}ns"
    );

    // --- Redux ---
    let redux_base = REDUX_DEFINITION.default_state()?;
    let redux_uniform = REDUX_DEFINITION
        .patch_parameter(
            &redux_base,
            redux_param::RATE,
            ParameterValue::Float(6_000.0),
        )
        .and_then(|s| {
            REDUX_DEFINITION.patch_parameter(&s, redux_param::BITS, ParameterValue::Float(6.0))
        })?;
    let redux_companded = REDUX_DEFINITION.patch_parameter(
        &redux_uniform,
        redux_param::SHAPE,
        ParameterValue::Float(0.75),
    )?;
    let redux_fullrate_companded = REDUX_DEFINITION.patch_parameter(
        &redux_companded,
        redux_param::RATE,
        ParameterValue::Float(40_000.0),
    )?;

    let mut rt_r_uniform =
        ReduxDefinition::prepare_owned(&redux_uniform, rate, &[])?.create_runtime();
    let mut rt_r_comp =
        ReduxDefinition::prepare_owned(&redux_companded, rate, &[])?.create_runtime();
    let mut rt_r_full =
        ReduxDefinition::prepare_owned(&redux_fullrate_companded, rate, &[])?.create_runtime();
    let mut rt_r_auto =
        ReduxDefinition::prepare_owned(&redux_companded, rate, &[redux_param::DRY_WET])?
            .create_runtime();
    let r_const = ConstantAutomation {
        ids: [redux_param::DRY_WET],
        value: ParameterValue::Float(0.75),
    };
    let r_ramp = RampAutomation {
        ids: [redux_param::DRY_WET],
        start: 0.2,
        span: 0.6,
        block_len: block,
    };

    let r_uniform_ns = bench_steady(rt_r_uniform.as_mut(), &source, 1_000, 10_000)?;
    let r_comp_ns = bench_steady(rt_r_comp.as_mut(), &source, 1_000, 10_000)?;
    let r_full_ns = bench_steady(rt_r_full.as_mut(), &source, 1_000, 10_000)?;
    let r_const_ns = bench_automated(rt_r_auto.as_mut(), &source, &r_const, 1_000, 10_000)?;
    let r_ramp_ns = bench_automated(rt_r_auto.as_mut(), &source, &r_ramp, 1_000, 10_000)?;

    println!(
        "redux   rate={rate} block={block} uniform={r_uniform_ns:.1}ns comp_6k={r_comp_ns:.1}ns comp_40k={r_full_ns:.1}ns auto_const={r_const_ns:.1}ns auto_vary={r_ramp_ns:.1}ns"
    );

    Ok(())
}
