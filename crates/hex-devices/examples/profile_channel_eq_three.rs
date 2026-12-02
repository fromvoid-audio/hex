//! Finite, asset-free throughput probe for Channel EQ and EQ Three DSP and automation;
//! run with `cargo run --release --locked -p hex-devices --example profile_channel_eq_three`.
//! This does not measure physical callback deadlines.
use hex_devices::channel_eq::{CHANNEL_EQ_DEFINITION, ChannelEqDefinition, parameter as ch_param};
use hex_devices::eq_three::{EQ_THREE_DEFINITION, EqThreeDefinition, parameter as eq3_param};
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

fn fnv1a_frames(frames: &[[f32; 2]]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &[l, r] in frames {
        for b in l.to_bits().to_le_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        for b in r.to_bits().to_le_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

fn bench_steady(
    runtime: &mut dyn NativeProcessorRuntime,
    source: &[[f32; 2]],
    warmup: usize,
    iters: usize,
) -> Result<(f64, u64), Box<dyn std::error::Error>> {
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
    Ok((ns_per_block, fnv1a_frames(&output)))
}

fn bench_automated(
    runtime: &mut dyn NativeProcessorRuntime,
    source: &[[f32; 2]],
    values: &dyn NativeParameterAutomation,
    warmup: usize,
    iters: usize,
) -> Result<(f64, u64), Box<dyn std::error::Error>> {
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
    Ok((ns_per_block, fnv1a_frames(&output)))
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

    // --- Channel EQ ---
    let ch_state = CHANNEL_EQ_DEFINITION
        .default_state()
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                ch_param::HIGH_PASS,
                ParameterValue::Bool(true),
            )
        })
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                ch_param::LOW_GAIN,
                ParameterValue::Float(3.0),
            )
        })
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                ch_param::MID_GAIN,
                ParameterValue::Float(-2.5),
            )
        })
        .and_then(|s| {
            CHANNEL_EQ_DEFINITION.patch_parameter(
                &s,
                ch_param::HIGH_GAIN,
                ParameterValue::Float(2.0),
            )
        })?;
    let mut rt_ch_steady =
        ChannelEqDefinition::prepare_owned(&ch_state, rate, &[])?.create_runtime();
    let mut rt_ch_silent =
        ChannelEqDefinition::prepare_owned(&ch_state, rate, &[])?.create_runtime();
    let mut drain = vec![[0.0_f32; 2]; 30_000];
    rt_ch_silent.process_block(&mut drain, &EMPTY_DEVICE_RESOURCES);

    let mut rt_ch_auto_gain =
        ChannelEqDefinition::prepare_owned(&ch_state, rate, &[ch_param::OUTPUT_GAIN])?
            .create_runtime();
    let mut rt_ch_auto_mid =
        ChannelEqDefinition::prepare_owned(&ch_state, rate, &[ch_param::MID_FREQ])?
            .create_runtime();
    let ch_const = ConstantAutomation {
        ids: [ch_param::OUTPUT_GAIN],
        value: ParameterValue::Float(-1.5),
    };
    let ch_gain_ramp = RampAutomation {
        ids: [ch_param::OUTPUT_GAIN],
        start: -6.0,
        span: 6.0,
        block_len: block,
    };
    let ch_mid_ramp = RampAutomation {
        ids: [ch_param::MID_FREQ],
        start: 400.0,
        span: 2_000.0,
        block_len: block,
    };

    let (ch_steady_ns, ch_steady_h) = bench_steady(rt_ch_steady.as_mut(), &source, 1_000, 10_000)?;
    let (ch_silent_ns, ch_silent_h) = bench_steady(rt_ch_silent.as_mut(), &silence, 1_000, 10_000)?;
    let (ch_const_ns, ch_const_h) =
        bench_automated(rt_ch_auto_gain.as_mut(), &source, &ch_const, 1_000, 10_000)?;
    let (ch_gain_ns, ch_gain_h) = bench_automated(
        rt_ch_auto_gain.as_mut(),
        &source,
        &ch_gain_ramp,
        1_000,
        10_000,
    )?;
    let (ch_mid_ns, ch_mid_h) = bench_automated(
        rt_ch_auto_mid.as_mut(),
        &source,
        &ch_mid_ramp,
        1_000,
        10_000,
    )?;

    println!(
        "channel_eq rate={rate} block={block} steady={ch_steady_ns:.1}ns silent={ch_silent_ns:.1}ns auto_const={ch_const_ns:.1}ns auto_gain={ch_gain_ns:.1}ns auto_mid={ch_mid_ns:.1}ns"
    );
    println!(
        "channel_eq_hashes steady={ch_steady_h:#018x} silent={ch_silent_h:#018x} auto_const={ch_const_h:#018x} auto_gain={ch_gain_h:#018x} auto_mid={ch_mid_h:#018x}"
    );

    // --- EQ Three ---
    let eq3_24 = EQ_THREE_DEFINITION.default_state()?;
    let eq3_48 = EQ_THREE_DEFINITION.patch_parameter(
        &eq3_24,
        eq3_param::SLOPE,
        ParameterValue::Choice(1),
    )?;
    let mut rt_eq3_24 = EqThreeDefinition::prepare_owned(&eq3_24, rate, &[])?.create_runtime();
    let mut rt_eq3_48 = EqThreeDefinition::prepare_owned(&eq3_48, rate, &[])?.create_runtime();
    let mut rt_eq3_silent = EqThreeDefinition::prepare_owned(&eq3_48, rate, &[])?.create_runtime();
    let mut drain3 = vec![[0.0_f32; 2]; 30_000];
    rt_eq3_silent.process_block(&mut drain3, &EMPTY_DEVICE_RESOURCES);

    let mut rt_eq3_auto_gain =
        EqThreeDefinition::prepare_owned(&eq3_24, rate, &[eq3_param::GAIN_LOW])?.create_runtime();
    let mut rt_eq3_auto_freq =
        EqThreeDefinition::prepare_owned(&eq3_48, rate, &[eq3_param::FREQ_LOW])?.create_runtime();
    let eq3_const = ConstantAutomation {
        ids: [eq3_param::GAIN_LOW],
        value: ParameterValue::Float(-3.0),
    };
    let eq3_gain_ramp = RampAutomation {
        ids: [eq3_param::GAIN_LOW],
        start: -12.0,
        span: 12.0,
        block_len: block,
    };
    let eq3_freq_ramp = RampAutomation {
        ids: [eq3_param::FREQ_LOW],
        start: 120.0,
        span: 400.0,
        block_len: block,
    };

    let (eq3_24_ns, eq3_24_h) = bench_steady(rt_eq3_24.as_mut(), &source, 1_000, 10_000)?;
    let (eq3_48_ns, eq3_48_h) = bench_steady(rt_eq3_48.as_mut(), &source, 1_000, 10_000)?;
    let (eq3_silent_ns, eq3_silent_h) =
        bench_steady(rt_eq3_silent.as_mut(), &silence, 1_000, 10_000)?;
    let (eq3_const_ns, eq3_const_h) = bench_automated(
        rt_eq3_auto_gain.as_mut(),
        &source,
        &eq3_const,
        1_000,
        10_000,
    )?;
    let (eq3_gain_ns, eq3_gain_h) = bench_automated(
        rt_eq3_auto_gain.as_mut(),
        &source,
        &eq3_gain_ramp,
        1_000,
        10_000,
    )?;
    let (eq3_freq_ns, eq3_freq_h) = bench_automated(
        rt_eq3_auto_freq.as_mut(),
        &source,
        &eq3_freq_ramp,
        500,
        5_000,
    )?;

    println!(
        "eq_three   rate={rate} block={block} steady24={eq3_24_ns:.1}ns steady48={eq3_48_ns:.1}ns silent={eq3_silent_ns:.1}ns auto_const={eq3_const_ns:.1}ns auto_gain={eq3_gain_ns:.1}ns auto_freq48={eq3_freq_ns:.1}ns"
    );
    println!(
        "eq_three_hashes   steady24={eq3_24_h:#018x} steady48={eq3_48_h:#018x} silent={eq3_silent_h:#018x} auto_const={eq3_const_h:#018x} auto_gain={eq3_gain_h:#018x} auto_freq48={eq3_freq_h:#018x}"
    );
    Ok(())
}
