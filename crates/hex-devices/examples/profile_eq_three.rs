//! Finite, asset-free throughput probe for the DSP of both three-band equalizer shapes and automation;
//! run with `cargo run --release --locked -p hex-devices --example profile_eq_three`.
//! This does not measure physical callback deadlines.
use hex_devices::eq_three::{EQ_THREE_DEFINITION, EqThreeDefinition, SPLIT, parameter};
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

fn bengentle_steady(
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

fn bengentle_automated(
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

    // --- Gentle ---
    let gentle_state = EQ_THREE_DEFINITION
        .default_state()
        .and_then(|s| {
            EQ_THREE_DEFINITION.patch_parameter(
                &s,
                parameter::HIGH_PASS,
                ParameterValue::Bool(true),
            )
        })
        .and_then(|s| {
            EQ_THREE_DEFINITION.patch_parameter(&s, parameter::LOW, ParameterValue::Float(3.0))
        })
        .and_then(|s| {
            EQ_THREE_DEFINITION.patch_parameter(&s, parameter::MID, ParameterValue::Float(-2.5))
        })
        .and_then(|s| {
            EQ_THREE_DEFINITION.patch_parameter(&s, parameter::HIGH, ParameterValue::Float(2.0))
        })?;
    let mut rt_gentle_steady =
        EqThreeDefinition::prepare_owned(&gentle_state, rate, &[])?.create_runtime();
    let mut rt_gentle_silent =
        EqThreeDefinition::prepare_owned(&gentle_state, rate, &[])?.create_runtime();
    let mut drain = vec![[0.0_f32; 2]; 30_000];
    rt_gentle_silent.process_block(&mut drain, &EMPTY_DEVICE_RESOURCES);

    let mut rt_gentle_auto_gain =
        EqThreeDefinition::prepare_owned(&gentle_state, rate, &[parameter::OUTPUT_GAIN])?
            .create_runtime();
    let mut rt_gentle_auto_mid =
        EqThreeDefinition::prepare_owned(&gentle_state, rate, &[parameter::MID_FREQ])?
            .create_runtime();
    let gentle_const = ConstantAutomation {
        ids: [parameter::OUTPUT_GAIN],
        value: ParameterValue::Float(-1.5),
    };
    let gentle_gain_ramp = RampAutomation {
        ids: [parameter::OUTPUT_GAIN],
        start: -6.0,
        span: 6.0,
        block_len: block,
    };
    let gentle_mid_ramp = RampAutomation {
        ids: [parameter::MID_FREQ],
        start: 400.0,
        span: 2_000.0,
        block_len: block,
    };

    let (gentle_steady_ns, gentle_steady_h) =
        bengentle_steady(rt_gentle_steady.as_mut(), &source, 1_000, 10_000)?;
    let (gentle_silent_ns, gentle_silent_h) =
        bengentle_steady(rt_gentle_silent.as_mut(), &silence, 1_000, 10_000)?;
    let (gentle_const_ns, gentle_const_h) = bengentle_automated(
        rt_gentle_auto_gain.as_mut(),
        &source,
        &gentle_const,
        1_000,
        10_000,
    )?;
    let (gentle_gain_ns, gentle_gain_h) = bengentle_automated(
        rt_gentle_auto_gain.as_mut(),
        &source,
        &gentle_gain_ramp,
        1_000,
        10_000,
    )?;
    let (gentle_mid_ns, gentle_mid_h) = bengentle_automated(
        rt_gentle_auto_mid.as_mut(),
        &source,
        &gentle_mid_ramp,
        1_000,
        10_000,
    )?;

    println!(
        "gentle rate={rate} block={block} steady={gentle_steady_ns:.1}ns silent={gentle_silent_ns:.1}ns auto_const={gentle_const_ns:.1}ns auto_gain={gentle_gain_ns:.1}ns auto_mid={gentle_mid_ns:.1}ns"
    );
    println!(
        "gentle_hashes steady={gentle_steady_h:#018x} silent={gentle_silent_h:#018x} auto_const={gentle_const_h:#018x} auto_gain={gentle_gain_h:#018x} auto_mid={gentle_mid_h:#018x}"
    );

    // --- Split ---
    let split_24 = EQ_THREE_DEFINITION.patch_parameter(
        &EQ_THREE_DEFINITION.default_state()?,
        parameter::SHAPE,
        ParameterValue::Choice(SPLIT),
    )?;
    let split_48 = EQ_THREE_DEFINITION.patch_parameter(
        &split_24,
        parameter::SLOPE,
        ParameterValue::Choice(1),
    )?;
    let mut rt_split_24 = EqThreeDefinition::prepare_owned(&split_24, rate, &[])?.create_runtime();
    let mut rt_split_48 = EqThreeDefinition::prepare_owned(&split_48, rate, &[])?.create_runtime();
    let mut rt_split_silent =
        EqThreeDefinition::prepare_owned(&split_48, rate, &[])?.create_runtime();
    let mut drain3 = vec![[0.0_f32; 2]; 30_000];
    rt_split_silent.process_block(&mut drain3, &EMPTY_DEVICE_RESOURCES);

    let mut rt_split_auto_gain =
        EqThreeDefinition::prepare_owned(&split_24, rate, &[parameter::LOW])?.create_runtime();
    let mut rt_split_auto_freq =
        EqThreeDefinition::prepare_owned(&split_48, rate, &[parameter::FREQ_LOW])?.create_runtime();
    let split_const = ConstantAutomation {
        ids: [parameter::LOW],
        value: ParameterValue::Float(-3.0),
    };
    let split_gain_ramp = RampAutomation {
        ids: [parameter::LOW],
        start: -12.0,
        span: 12.0,
        block_len: block,
    };
    let split_freq_ramp = RampAutomation {
        ids: [parameter::FREQ_LOW],
        start: 120.0,
        span: 400.0,
        block_len: block,
    };

    let (split_24_ns, split_24_h) = bengentle_steady(rt_split_24.as_mut(), &source, 1_000, 10_000)?;
    let (split_48_ns, split_48_h) = bengentle_steady(rt_split_48.as_mut(), &source, 1_000, 10_000)?;
    let (split_silent_ns, split_silent_h) =
        bengentle_steady(rt_split_silent.as_mut(), &silence, 1_000, 10_000)?;
    let (split_const_ns, split_const_h) = bengentle_automated(
        rt_split_auto_gain.as_mut(),
        &source,
        &split_const,
        1_000,
        10_000,
    )?;
    let (split_gain_ns, split_gain_h) = bengentle_automated(
        rt_split_auto_gain.as_mut(),
        &source,
        &split_gain_ramp,
        1_000,
        10_000,
    )?;
    let (split_freq_ns, split_freq_h) = bengentle_automated(
        rt_split_auto_freq.as_mut(),
        &source,
        &split_freq_ramp,
        500,
        5_000,
    )?;

    println!(
        "split rate={rate} block={block} steady24={split_24_ns:.1}ns steady48={split_48_ns:.1}ns silent={split_silent_ns:.1}ns auto_const={split_const_ns:.1}ns auto_gain={split_gain_ns:.1}ns auto_freq48={split_freq_ns:.1}ns"
    );
    println!(
        "split_hashes steady24={split_24_h:#018x} steady48={split_48_h:#018x} silent={split_silent_h:#018x} auto_const={split_const_h:#018x} auto_gain={split_gain_h:#018x} auto_freq48={split_freq_h:#018x}"
    );
    Ok(())
}
