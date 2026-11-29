//! Finite, asset-free throughput probe for stereo Shifter DSP and automation;
//! run with `cargo run --release --locked -p hex-devices --example profile_shifter`.
//! This does not measure physical callback deadlines.
use hex_devices::shifter::{SHIFTER_DEFINITION, ShifterDefinition, parameter};
use hex_lattice::{
    EMPTY_DEVICE_RESOURCES, NativeParameterAutomation, PreparedOwnedProcessorRuntime, StereoFrame,
};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
use std::{hint::black_box, time::Instant};

fn fnv1a_frames(frames: &[StereoFrame]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for frame in frames {
        for sample in frame {
            for byte in sample.to_bits().to_le_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
    }
    hash
}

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

fn bench_steady(
    label: &str,
    state: &hex_lattice_contract::NativeDeviceState,
    rate: u32,
    block: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let source: Vec<_> = (0..block)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.25,
                (i as f32 * 0.17).cos() * 0.2,
            ]
        })
        .collect();
    let mut output = source.clone();
    let factory = ShifterDefinition::prepare_owned(state, rate, &[])?;
    let mut hash_rt = factory.create_runtime()?;
    for _ in 0..8 {
        output.copy_from_slice(&source);
        hash_rt.begin_block();
        hash_rt.process_block(&mut output, &EMPTY_DEVICE_RESOURCES);
        hash_rt.commit_block();
    }
    let hash = fnv1a_frames(&output);

    let mut runtime = factory.create_runtime()?;
    for _ in 0..400 {
        output.copy_from_slice(&source);
        runtime.begin_block();
        runtime.process_block(black_box(&mut output), &EMPTY_DEVICE_RESOURCES);
        runtime.commit_block();
    }
    let start = Instant::now();
    for _ in 0..3_000 {
        output.copy_from_slice(&source);
        runtime.begin_block();
        runtime.process_block(black_box(&mut output), &EMPTY_DEVICE_RESOURCES);
        runtime.commit_block();
        black_box(&output);
    }
    let steady_ns = start.elapsed().as_nanos() as f64 / 3_000.0;
    if !output.iter().flatten().all(|v| v.is_finite()) {
        return Err("non-finite shifter output".into());
    }
    println!(
        "shifter mode={label} os={} arch={} rate={rate} block={block} pair_bytes={} steady_ns={steady_ns:.1} hash=0x{hash:016x}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        factory.declared_pair_bytes(),
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base = SHIFTER_DEFINITION.default_state()?;
    let pitch = SHIFTER_DEFINITION.patch_parameter(
        &SHIFTER_DEFINITION.patch_parameter(
            &SHIFTER_DEFINITION.patch_parameter(
                &base,
                parameter::COARSE_ST,
                ParameterValue::Float(7.0),
            )?,
            parameter::TONE_HZ,
            ParameterValue::Float(6_000.0),
        )?,
        parameter::OUTPUT_GAIN_DB,
        ParameterValue::Float(-3.0),
    )?;
    let pitch_delay = SHIFTER_DEFINITION.patch_parameter(
        &SHIFTER_DEFINITION.patch_parameter(
            &pitch,
            parameter::DELAY_ENABLED,
            ParameterValue::Bool(true),
        )?,
        parameter::FEEDBACK,
        ParameterValue::Float(0.4),
    )?;
    let freq = SHIFTER_DEFINITION.patch_parameter(
        &SHIFTER_DEFINITION.patch_parameter(&pitch, parameter::MODE, ParameterValue::Choice(1))?,
        parameter::COARSE_HZ,
        ParameterValue::Float(120.0),
    )?;
    let ring =
        SHIFTER_DEFINITION.patch_parameter(&freq, parameter::MODE, ParameterValue::Choice(2))?;

    for block in [64_usize, 256] {
        bench_steady("pitch", &pitch, 48_000, block)?;
        bench_steady("pitch_delay", &pitch_delay, 48_000, block)?;
        bench_steady("freq", &freq, 48_000, block)?;
        bench_steady("ring", &ring, 48_000, block)?;

        // Automated constant & single-lane varying blocks on Pitch+Delay
        let source: Vec<_> = (0..block)
            .map(|i| {
                [
                    (i as f32 * 0.13).sin() * 0.25,
                    (i as f32 * 0.17).cos() * 0.2,
                ]
            })
            .collect();
        let mut output = source.clone();
        let auto_factory =
            ShifterDefinition::prepare_owned(&pitch_delay, 48_000, &[parameter::DRY_WET])?;
        let constant = ConstantAutomation {
            ids: [parameter::DRY_WET],
            value: ParameterValue::Float(0.75),
        };
        let mut hash_const = auto_factory.create_runtime()?;
        for _ in 0..8 {
            output.copy_from_slice(&source);
            hash_const.begin_block();
            hash_const.process_block_with_automation(
                &mut output,
                None,
                &constant,
                &EMPTY_DEVICE_RESOURCES,
            )?;
            hash_const.commit_block();
        }
        let const_hash = fnv1a_frames(&output);

        let mut auto_rt = auto_factory.create_runtime()?;
        for _ in 0..400 {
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
        for _ in 0..3_000 {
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
        let const_auto_ns = start.elapsed().as_nanos() as f64 / 3_000.0;

        let ramp = RampAutomation {
            ids: [parameter::DRY_WET],
            block_len: block,
        };
        let mut hash_vary = auto_factory.create_runtime()?;
        for _ in 0..8 {
            output.copy_from_slice(&source);
            hash_vary.begin_block();
            hash_vary.process_block_with_automation(
                &mut output,
                None,
                &ramp,
                &EMPTY_DEVICE_RESOURCES,
            )?;
            hash_vary.commit_block();
        }
        let vary_hash = fnv1a_frames(&output);

        let start = Instant::now();
        for _ in 0..3_000 {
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
        let varying_auto_ns = start.elapsed().as_nanos() as f64 / 3_000.0;
        println!(
            "shifter mode=pitch_delay_auto os={} arch={} rate=48000 block={block} const_auto_ns={const_auto_ns:.1} const_hash=0x{const_hash:016x} varying_auto_ns={varying_auto_ns:.1} vary_hash=0x{vary_hash:016x}",
            std::env::consts::OS,
            std::env::consts::ARCH,
        );
    }

    // Silent quiescent and bypassed workloads at 48 kHz / 256 frames
    let block = 256_usize;
    let source: Vec<_> = (0..block)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.25,
                (i as f32 * 0.17).cos() * 0.2,
            ]
        })
        .collect();
    let silent = vec![[0.0_f32; 2]; block];
    let factory = ShifterDefinition::prepare_owned(&pitch, 48_000, &[])?;

    // silent_quiescent
    {
        let mut rt = factory.create_runtime()?;
        let mut buf = silent.clone();
        for _ in 0..400 {
            buf.copy_from_slice(&silent);
            rt.begin_block();
            rt.process_block(black_box(&mut buf), &EMPTY_DEVICE_RESOURCES);
            rt.commit_block();
        }
        let start = Instant::now();
        for _ in 0..5_000 {
            buf.copy_from_slice(&silent);
            rt.begin_block();
            rt.process_block(black_box(&mut buf), &EMPTY_DEVICE_RESOURCES);
            rt.commit_block();
            black_box(&buf);
        }
        let ns = start.elapsed().as_nanos() as f64 / 5_000.0;
        println!("shifter mode=silent_quiescent block={block} ns={ns:.1}");
    }

    // bypassed_silent_quiescent
    {
        let mut rt = factory.create_runtime()?;
        let mut buf = silent.clone();
        for _ in 0..400 {
            buf.copy_from_slice(&silent);
            rt.begin_block();
            rt.process_bypassed_block_with_clock(
                black_box(&mut buf),
                None,
                &EMPTY_DEVICE_RESOURCES,
            );
            rt.commit_block();
        }
        let start = Instant::now();
        for _ in 0..5_000 {
            buf.copy_from_slice(&silent);
            rt.begin_block();
            rt.process_bypassed_block_with_clock(
                black_box(&mut buf),
                None,
                &EMPTY_DEVICE_RESOURCES,
            );
            rt.commit_block();
            black_box(&buf);
        }
        let ns = start.elapsed().as_nanos() as f64 / 5_000.0;
        println!("shifter mode=bypassed_silent_quiescent block={block} ns={ns:.1}");
    }

    // bypassed_pitch_active
    {
        let mut hash_rt = factory.create_runtime()?;
        let mut check = source.clone();
        for _ in 0..4 {
            check.copy_from_slice(&source);
            hash_rt.begin_block();
            hash_rt.process_bypassed_block_with_clock(&mut check, None, &EMPTY_DEVICE_RESOURCES);
            hash_rt.commit_block();
            assert_eq!(check, source);
        }
        check.copy_from_slice(&source);
        hash_rt.begin_block();
        hash_rt.process_block(&mut check, &EMPTY_DEVICE_RESOURCES);
        hash_rt.commit_block();
        let post_hash = fnv1a_frames(&check);

        let mut rt = factory.create_runtime()?;
        let mut buf = source.clone();
        for _ in 0..400 {
            buf.copy_from_slice(&source);
            rt.begin_block();
            rt.process_bypassed_block_with_clock(
                black_box(&mut buf),
                None,
                &EMPTY_DEVICE_RESOURCES,
            );
            rt.commit_block();
        }
        let start = Instant::now();
        for _ in 0..3_000 {
            buf.copy_from_slice(&source);
            rt.begin_block();
            rt.process_bypassed_block_with_clock(
                black_box(&mut buf),
                None,
                &EMPTY_DEVICE_RESOURCES,
            );
            rt.commit_block();
            black_box(&buf);
        }
        let ns = start.elapsed().as_nanos() as f64 / 3_000.0;
        println!(
            "shifter mode=bypassed_pitch_active block={block} ns={ns:.1} post_unbypass_hash=0x{post_hash:016x}"
        );
    }

    Ok(())
}
