//! Finite, asset-free throughput probe for Gate and Compressor DSP and automation;
//! run with `cargo run --release --locked -p hex-devices --example profile_dynamics`.
//! This does not measure physical callback deadlines.
use hex_devices::compressor::{COMPRESSOR_DEFINITION, parameter as comp_param};
use hex_devices::gate::{GATE_DEFINITION, parameter as gate_param};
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
    def: &dyn NativeDeviceDefinition,
    device_id: u64,
    state: &hex_lattice_contract::NativeDeviceState,
    ctx: &DevicePreparationContext<'_>,
    params: &[ParameterId],
) -> Result<Box<dyn OwnedProcessorRuntime>, Box<dyn std::error::Error>> {
    let id = ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, device_id)?;
    let prepared = def.prepare_automated_runtime_instance(id, state, ctx, params)?;
    let Some(PreparedProcessorFactory::Owned(owned)) = prepared.processor else {
        return Err("expected owned processor factory".into());
    };
    Ok(owned.create_runtime()?)
}

fn hash_frames(frames: &[[f32; 2]]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &[l, r] in frames {
        for bits in [l.to_bits(), r.to_bits()] {
            hash ^= u64::from(bits);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn bench_steady(
    runtime: &mut dyn OwnedProcessorRuntime,
    source: &[[f32; 2]],
    warmup: usize,
    iters: usize,
) -> Result<(f64, u64), Box<dyn std::error::Error>> {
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
    Ok((ns_per_block, hash_frames(&output)))
}

fn bench_automated(
    runtime: &mut dyn OwnedProcessorRuntime,
    source: &[[f32; 2]],
    values: &dyn NativeParameterAutomation,
    warmup: usize,
    iters: usize,
) -> Result<(f64, u64), Box<dyn std::error::Error>> {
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
    Ok((ns_per_block, hash_frames(&output)))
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
    let silence = vec![[0.0_f32; 2]; block];

    // --- Gate ---
    let gate_state = GATE_DEFINITION.default_state()?;
    let mut rt_gate_open = build_owned(&GATE_DEFINITION, 1, &gate_state, &ctx, &[])?;
    let mut rt_gate_closed = build_owned(&GATE_DEFINITION, 2, &gate_state, &ctx, &[])?;
    let mut rt_gate_auto =
        build_owned(&GATE_DEFINITION, 3, &gate_state, &ctx, &[gate_param::FLOOR])?;
    let gate_const = ConstantAutomation {
        ids: [gate_param::FLOOR],
        value: ParameterValue::Float(-24.0),
    };
    let gate_ramp = RampAutomation {
        ids: [gate_param::FLOOR],
        start: -40.0,
        span: 24.0,
        block_len: block,
    };

    let (g_open_ns, g_open_h) = bench_steady(rt_gate_open.as_mut(), &source, 1_000, 10_000)?;
    let (g_closed_ns, g_closed_h) = bench_steady(rt_gate_closed.as_mut(), &silence, 1_000, 10_000)?;
    let (g_const_ns, g_const_h) =
        bench_automated(rt_gate_auto.as_mut(), &source, &gate_const, 1_000, 10_000)?;
    let (g_vary_ns, g_vary_h) =
        bench_automated(rt_gate_auto.as_mut(), &source, &gate_ramp, 1_000, 10_000)?;
    println!(
        "gate       rate={rate} block={block} open={g_open_ns:.1}ns closed={g_closed_ns:.1}ns auto_const={g_const_ns:.1}ns auto_vary={g_vary_ns:.1}ns"
    );
    println!(
        "gate_hashes open={g_open_h:#018x} closed={g_closed_h:#018x} auto_const={g_const_h:#018x} auto_vary={g_vary_h:#018x}"
    );

    // --- Compressor ---
    let comp_lin = COMPRESSOR_DEFINITION.default_state()?;
    let comp_log = COMPRESSOR_DEFINITION.patch_parameter(
        &comp_lin,
        comp_param::ENVELOPE,
        ParameterValue::Choice(1),
    )?;
    let mut rt_comp_lin = build_owned(&COMPRESSOR_DEFINITION, 4, &comp_lin, &ctx, &[])?;
    let mut rt_comp_log = build_owned(&COMPRESSOR_DEFINITION, 5, &comp_log, &ctx, &[])?;
    let mut rt_comp_auto = build_owned(
        &COMPRESSOR_DEFINITION,
        6,
        &comp_log,
        &ctx,
        &[comp_param::THRESHOLD],
    )?;
    let mut rt_comp_silent_auto = build_owned(
        &COMPRESSOR_DEFINITION,
        7,
        &comp_lin,
        &ctx,
        &[comp_param::THRESHOLD],
    )?;
    let comp_const = ConstantAutomation {
        ids: [comp_param::THRESHOLD],
        value: ParameterValue::Float(-18.0),
    };
    let comp_ramp = RampAutomation {
        ids: [comp_param::THRESHOLD],
        start: -24.0,
        span: 12.0,
        block_len: block,
    };

    let (c_lin_ns, c_lin_h) = bench_steady(rt_comp_lin.as_mut(), &source, 1_000, 10_000)?;
    let (c_log_ns, c_log_h) = bench_steady(rt_comp_log.as_mut(), &source, 1_000, 10_000)?;
    let (c_const_ns, c_const_h) =
        bench_automated(rt_comp_auto.as_mut(), &source, &comp_const, 1_000, 10_000)?;
    let (c_vary_ns, c_vary_h) =
        bench_automated(rt_comp_auto.as_mut(), &source, &comp_ramp, 1_000, 10_000)?;
    let (c_silent_const_ns, c_silent_const_h) = bench_automated(
        rt_comp_silent_auto.as_mut(),
        &silence,
        &comp_const,
        1_000,
        10_000,
    )?;
    println!(
        "compressor rate={rate} block={block} lin={c_lin_ns:.1}ns log={c_log_ns:.1}ns auto_const={c_const_ns:.1}ns auto_vary={c_vary_ns:.1}ns silent_auto_const={c_silent_const_ns:.1}ns"
    );
    println!(
        "comp_hashes lin={c_lin_h:#018x} log={c_log_h:#018x} auto_const={c_const_h:#018x} auto_vary={c_vary_h:#018x} silent_auto_const={c_silent_const_h:#018x}"
    );

    Ok(())
}
