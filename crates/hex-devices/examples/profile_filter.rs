//! Finite, asset-free throughput probe for Filter DSP modes and automation;
//! run with `cargo run --release --locked -p hex-devices --example profile_filter`.
//! This does not measure physical callback deadlines.
use hex_devices::filter::{DEFINITION, parameter};
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceDefinition,
    NativeParameterAutomation, OwnedProcessorRuntime, PreparedProcessorFactory,
    ProcessorChainOwner, ProcessorInstanceIdentity, TuningTable,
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

fn build_owned(
    device_id: u64,
    state: &hex_lattice_contract::NativeDeviceState,
    ctx: &DevicePreparationContext<'_>,
    params: &[ParameterId],
) -> Result<Box<dyn OwnedProcessorRuntime>, Box<dyn std::error::Error>> {
    let id = ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, device_id)?;
    let prepared = DEFINITION.prepare_automated_runtime_instance(id, state, ctx, params)?;
    let Some(PreparedProcessorFactory::Owned(owned)) = prepared.processor else {
        return Err("expected owned processor factory".into());
    };
    Ok(owned.create_runtime()?)
}

fn bench_steady(
    runtime: &mut dyn OwnedProcessorRuntime,
    source: &[[f32; 2]],
    warmup: usize,
    iters: usize,
) -> Result<f64, Box<dyn std::error::Error>> {
    let mut output = source.to_vec();
    for _ in 0..warmup {
        output.copy_from_slice(source);
        runtime.begin_block();
        runtime.process_block(black_box(&mut output), &EMPTY_DEVICE_RESOURCES);
        runtime.commit_block();
    }
    let start = Instant::now();
    for _ in 0..iters {
        output.copy_from_slice(source);
        runtime.begin_block();
        runtime.process_block(black_box(&mut output), &EMPTY_DEVICE_RESOURCES);
        runtime.commit_block();
        black_box(&output);
    }
    let ns_per_block = start.elapsed().as_nanos() as f64 / iters as f64;
    if !output.iter().flatten().all(|v| v.is_finite()) {
        return Err("non-finite steady output".into());
    }
    Ok(ns_per_block)
}

fn bench_automated(
    runtime: &mut dyn OwnedProcessorRuntime,
    source: &[[f32; 2]],
    values: &dyn NativeParameterAutomation,
    warmup: usize,
    iters: usize,
) -> Result<f64, Box<dyn std::error::Error>> {
    let mut output = source.to_vec();
    for _ in 0..warmup {
        output.copy_from_slice(source);
        runtime.begin_block();
        runtime.process_block_with_automation(
            black_box(&mut output),
            None,
            values,
            &EMPTY_DEVICE_RESOURCES,
        )?;
        runtime.commit_block();
    }
    let start = Instant::now();
    for _ in 0..iters {
        output.copy_from_slice(source);
        runtime.begin_block();
        runtime.process_block_with_automation(
            black_box(&mut output),
            None,
            values,
            &EMPTY_DEVICE_RESOURCES,
        )?;
        runtime.commit_block();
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
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: rate,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let source: Vec<[f32; 2]> = (0..block)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.45,
                (i as f32 * 0.17).cos() * 0.40,
            ]
        })
        .collect();

    let svf_state = DEFINITION.default_state()?;
    let svf_env = DEFINITION.patch_parameter(
        &svf_state,
        parameter::ENV_AMOUNT,
        ParameterValue::Float(1.5),
    )?;
    let notch_lp =
        DEFINITION.patch_parameter(&svf_state, parameter::TYPE, ParameterValue::Choice(6))?;
    let comb =
        DEFINITION.patch_parameter(&svf_state, parameter::TYPE, ParameterValue::Choice(7))?;
    let vowel =
        DEFINITION.patch_parameter(&svf_state, parameter::TYPE, ParameterValue::Choice(9))?;
    let vowel_env =
        DEFINITION.patch_parameter(&vowel, parameter::ENV_AMOUNT, ParameterValue::Float(1.0))?;

    let mut rt_svf = build_owned(1, &svf_state, &ctx, &[])?;
    let mut rt_svf_env = build_owned(2, &svf_env, &ctx, &[])?;
    let mut rt_notch_lp = build_owned(3, &notch_lp, &ctx, &[])?;
    let mut rt_comb = build_owned(4, &comb, &ctx, &[])?;
    let mut rt_vowel = build_owned(5, &vowel, &ctx, &[])?;
    let mut rt_vowel_env = build_owned(6, &vowel_env, &ctx, &[])?;
    let mut rt_auto = build_owned(7, &svf_state, &ctx, &[parameter::CUTOFF])?;

    let auto_const = ConstantAutomation {
        ids: [parameter::CUTOFF],
        value: ParameterValue::Float(1_200.0),
    };
    let auto_ramp = RampAutomation {
        ids: [parameter::CUTOFF],
        start: 400.0,
        span: 2_000.0,
        block_len: block,
    };

    let svf_ns = bench_steady(rt_svf.as_mut(), &source, 1_000, 10_000)?;
    let svf_env_ns = bench_steady(rt_svf_env.as_mut(), &source, 1_000, 10_000)?;
    let notch_lp_ns = bench_steady(rt_notch_lp.as_mut(), &source, 1_000, 10_000)?;
    let comb_ns = bench_steady(rt_comb.as_mut(), &source, 1_000, 10_000)?;
    let vowel_ns = bench_steady(rt_vowel.as_mut(), &source, 500, 5_000)?;
    let vowel_env_ns = bench_steady(rt_vowel_env.as_mut(), &source, 500, 5_000)?;
    let auto_const_ns = bench_automated(rt_auto.as_mut(), &source, &auto_const, 1_000, 10_000)?;
    let auto_vary_ns = bench_automated(rt_auto.as_mut(), &source, &auto_ramp, 500, 5_000)?;

    println!(
        "filter rate={rate} block={block} svf={svf_ns:.1}ns svf_env={svf_env_ns:.1}ns notch_lp={notch_lp_ns:.1}ns comb={comb_ns:.1}ns vowel={vowel_ns:.1}ns vowel_env={vowel_env_ns:.1}ns auto_const={auto_const_ns:.1}ns auto_vary={auto_vary_ns:.1}ns"
    );
    Ok(())
}
