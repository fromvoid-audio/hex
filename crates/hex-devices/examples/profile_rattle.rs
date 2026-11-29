//! Finite, asset-free throughput probe; run with `cargo run --release --locked
//! -p hex-devices --example profile_rattle`. This does not measure physical
//! device deadlines or establish sound/performance parity with any reference.
use hex_devices::rattle::{RATTLE_DEFINITION as d, RattleDefinition, parameter};
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceDefinition,
    NativeParameterAutomation, PreparedNativeProcessor, StereoFrame, TuningTable,
};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceMetadata, ParameterId, ParameterValue,
};
use std::{hint::black_box, time::Instant};

const BLOCK: usize = 256;
const RATE: u32 = 48_000;
const WARMUP: usize = 400;
const SAMPLES: usize = 25;
const ITERS_PER_SAMPLE: usize = 100;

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

fn measure<F: FnMut()>(mut f: F) -> (f64, f64) {
    for _ in 0..WARMUP {
        f();
    }
    let mut samples = [0.0_f64; SAMPLES];
    for slot in &mut samples {
        let start = Instant::now();
        for _ in 0..ITERS_PER_SAMPLE {
            f();
        }
        *slot = start.elapsed().as_nanos() as f64 / ITERS_PER_SAMPLE as f64;
    }
    samples.sort_by(f64::total_cmp);
    (samples[SAMPLES / 2], samples[0])
}

struct ConstAuto {
    ids: [ParameterId; 1],
    value: ParameterValue,
}

impl NativeParameterAutomation for ConstAuto {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, parameter: ParameterId, _offset: usize) -> Option<ParameterValue> {
        (parameter == self.ids[0]).then_some(self.value)
    }
    fn constant_block_values(
        &self,
        _frames: usize,
        output: &mut [Option<ParameterValue>],
    ) -> Result<bool, DeviceContractError> {
        if let Some(slot) = output.first_mut() {
            *slot = Some(self.value);
        }
        Ok(true)
    }
}

struct SweepAuto {
    ids: [ParameterId; 1],
    values: [Option<ParameterValue>; BLOCK],
}

impl NativeParameterAutomation for SweepAuto {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, parameter: ParameterId, offset: usize) -> Option<ParameterValue> {
        (parameter == self.ids[0])
            .then(|| self.values.get(offset).copied().flatten())
            .flatten()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let state = d.patch_parameter(
        &d.default_state()?,
        parameter::DRIVE,
        ParameterValue::Float(1.0),
    )?;
    for rate in [48_000, 96_000] {
        for block in [64, 256, 1_024] {
            let prepared = d
                .prepare_processor(
                    &state,
                    &DevicePreparationContext {
                        sample_rate: rate,
                        tuning: &TuningTable::default(),
                        resources: &EMPTY_DEVICE_RESOURCES,
                    },
                )?
                .ok_or("missing rattle processor")?;
            let mut runtime = prepared.create_runtime();
            let source: Vec<_> = (0..block)
                .map(|i| {
                    [
                        (i as f32 * 0.13).sin() * 0.2,
                        (i as f32 * 0.17).cos() * 0.15,
                    ]
                })
                .collect();
            let mut output = source.clone();
            let mut run = || {
                output.copy_from_slice(&source);
                runtime.process_block(black_box(&mut output), &EMPTY_DEVICE_RESOURCES);
                black_box(&output);
            };
            for _ in 0..1_000 {
                run();
            }
            let start = Instant::now();
            for _ in 0..10_000 {
                run();
            }
            let ns_per_block = start.elapsed().as_nanos() as f64 / 10_000.0;
            println!(
                "rattle os={} arch={} rate={rate} block={block} warmup=1000 blocks=10000 drive=100% runtime_bytes={} ns_per_block={ns_per_block:.1} audio_time_ratio={:.6}",
                std::env::consts::OS,
                std::env::consts::ARCH,
                prepared.declared_runtime_bytes(),
                ns_per_block / (1.0e9 * block as f64 / f64::from(rate))
            );
        }
    }

    // Detailed 48 kHz / 256-frame workload breakdown with deterministic FNV-1a hashes.
    let active_src: Vec<StereoFrame> = (0..BLOCK)
        .map(|i| {
            [
                (i as f32 * 0.13 + 0.1).sin() * 0.25,
                (i as f32 * 0.17 + 0.3).cos() * 0.20,
            ]
        })
        .collect();
    let mut zeros_src = active_src.clone();
    for i in (0..BLOCK).step_by(32) {
        zeros_src[i] = [0.0; 2];
    }
    let silent_src = vec![[0.0_f32; 2]; BLOCK];

    let plain_prepared = RattleDefinition::prepare_owned(&state, RATE, &[])?;
    let auto_prepared = RattleDefinition::prepare_owned(&state, RATE, &[parameter::DRIVE])?;

    // 1. active_drive_100
    {
        let mut hash_rt = plain_prepared.create_runtime();
        let mut check = active_src.clone();
        for _ in 0..8 {
            check.copy_from_slice(&active_src);
            hash_rt.process_block(&mut check, &EMPTY_DEVICE_RESOURCES);
        }
        let hash = fnv1a_frames(&check);
        let mut rt = plain_prepared.create_runtime();
        let mut buf = active_src.clone();
        let (med, best) = measure(|| {
            buf.copy_from_slice(&active_src);
            rt.process_block(black_box(&mut buf), &EMPTY_DEVICE_RESOURCES);
            black_box(&buf);
        });
        println!(
            "workload=active_drive_100 median_ns={med:.1} best_ns={best:.1} hash=0x{hash:016x}"
        );
    }

    // 2. active_with_zeros
    {
        let mut hash_rt = plain_prepared.create_runtime();
        let mut check = zeros_src.clone();
        for _ in 0..8 {
            check.copy_from_slice(&zeros_src);
            hash_rt.process_block(&mut check, &EMPTY_DEVICE_RESOURCES);
        }
        let hash = fnv1a_frames(&check);
        let mut rt = plain_prepared.create_runtime();
        let mut buf = zeros_src.clone();
        let (med, best) = measure(|| {
            buf.copy_from_slice(&zeros_src);
            rt.process_block(black_box(&mut buf), &EMPTY_DEVICE_RESOURCES);
            black_box(&buf);
        });
        println!(
            "workload=active_with_zeros median_ns={med:.1} best_ns={best:.1} hash=0x{hash:016x}"
        );
    }

    // 3. silent_quiescent
    {
        let mut rt = plain_prepared.create_runtime();
        let mut drain = vec![[0.0_f32; 2]; RATE as usize];
        rt.process_block(&mut drain, &EMPTY_DEVICE_RESOURCES);
        let mut check = silent_src.clone();
        rt.process_block(&mut check, &EMPTY_DEVICE_RESOURCES);
        let hash = fnv1a_frames(&check);
        let mut buf = silent_src.clone();
        let (med, best) = measure(|| {
            buf.copy_from_slice(&silent_src);
            rt.process_block(black_box(&mut buf), &EMPTY_DEVICE_RESOURCES);
            black_box(&buf);
        });
        println!(
            "workload=silent_quiescent median_ns={med:.1} best_ns={best:.1} hash=0x{hash:016x}"
        );
    }

    // 4. bypassed_active (hash checks post-unbypass history parity)
    {
        let mut hash_rt = plain_prepared.create_runtime();
        let mut check = active_src.clone();
        for _ in 0..4 {
            check.copy_from_slice(&active_src);
            hash_rt.process_bypassed_block(&mut check, &EMPTY_DEVICE_RESOURCES);
            assert_eq!(check, active_src);
        }
        check.copy_from_slice(&active_src);
        hash_rt.process_block(&mut check, &EMPTY_DEVICE_RESOURCES);
        let hash = fnv1a_frames(&check);

        let mut rt = plain_prepared.create_runtime();
        let mut buf = active_src.clone();
        let (med, best) = measure(|| {
            buf.copy_from_slice(&active_src);
            rt.process_bypassed_block(black_box(&mut buf), &EMPTY_DEVICE_RESOURCES);
            black_box(&buf);
        });
        println!(
            "workload=bypassed_active median_ns={med:.1} best_ns={best:.1} post_unbypass_hash=0x{hash:016x}"
        );
    }

    // 5. bypassed_silent_quiescent
    {
        let mut rt = plain_prepared.create_runtime();
        let mut drain = vec![[0.0_f32; 2]; RATE as usize];
        rt.process_bypassed_block(&mut drain, &EMPTY_DEVICE_RESOURCES);
        let mut check = silent_src.clone();
        rt.process_bypassed_block(&mut check, &EMPTY_DEVICE_RESOURCES);
        let hash = fnv1a_frames(&check);
        let mut buf = silent_src.clone();
        let (med, best) = measure(|| {
            buf.copy_from_slice(&silent_src);
            rt.process_bypassed_block(black_box(&mut buf), &EMPTY_DEVICE_RESOURCES);
            black_box(&buf);
        });
        println!(
            "workload=bypassed_silent_quiescent median_ns={med:.1} best_ns={best:.1} hash=0x{hash:016x}"
        );
    }

    // 6. auto_const_active
    {
        let auto = ConstAuto {
            ids: [parameter::DRIVE],
            value: ParameterValue::Float(0.75),
        };
        let mut hash_rt = auto_prepared.create_runtime();
        let mut check = active_src.clone();
        for _ in 0..8 {
            check.copy_from_slice(&active_src);
            hash_rt.process_block_with_automation(
                &mut check,
                None,
                &auto,
                &EMPTY_DEVICE_RESOURCES,
            )?;
        }
        let hash = fnv1a_frames(&check);
        let mut rt = auto_prepared.create_runtime();
        let mut buf = active_src.clone();
        let (med, best) = measure(|| {
            buf.copy_from_slice(&active_src);
            let _ = rt.process_block_with_automation(
                black_box(&mut buf),
                None,
                &auto,
                &EMPTY_DEVICE_RESOURCES,
            );
            black_box(&buf);
        });
        println!(
            "workload=auto_const_active median_ns={med:.1} best_ns={best:.1} hash=0x{hash:016x}"
        );
    }

    // 7. auto_bypassed_silent
    {
        let auto = ConstAuto {
            ids: [parameter::DRIVE],
            value: ParameterValue::Float(1.0),
        };
        let mut rt = auto_prepared.create_runtime();
        let mut drain = vec![[0.0_f32; 2]; RATE as usize];
        rt.process_bypassed_block_with_automation(
            &mut drain,
            None,
            &auto,
            &EMPTY_DEVICE_RESOURCES,
        )?;
        let mut check = silent_src.clone();
        rt.process_bypassed_block_with_automation(
            &mut check,
            None,
            &auto,
            &EMPTY_DEVICE_RESOURCES,
        )?;
        let hash = fnv1a_frames(&check);
        let mut buf = silent_src.clone();
        let (med, best) = measure(|| {
            buf.copy_from_slice(&silent_src);
            let _ = rt.process_bypassed_block_with_automation(
                black_box(&mut buf),
                None,
                &auto,
                &EMPTY_DEVICE_RESOURCES,
            );
            black_box(&buf);
        });
        println!(
            "workload=auto_bypassed_silent median_ns={med:.1} best_ns={best:.1} hash=0x{hash:016x}"
        );
    }

    // 8. auto_drive_sweep
    {
        let auto = SweepAuto {
            ids: [parameter::DRIVE],
            values: std::array::from_fn(|i| {
                Some(ParameterValue::Float(i as f32 / (BLOCK - 1) as f32))
            }),
        };
        let mut hash_rt = auto_prepared.create_runtime();
        let mut check = active_src.clone();
        for _ in 0..8 {
            check.copy_from_slice(&active_src);
            hash_rt.process_block_with_automation(
                &mut check,
                None,
                &auto,
                &EMPTY_DEVICE_RESOURCES,
            )?;
        }
        let hash = fnv1a_frames(&check);
        let mut rt = auto_prepared.create_runtime();
        let mut buf = active_src.clone();
        let (med, best) = measure(|| {
            buf.copy_from_slice(&active_src);
            let _ = rt.process_block_with_automation(
                black_box(&mut buf),
                None,
                &auto,
                &EMPTY_DEVICE_RESOURCES,
            );
            black_box(&buf);
        });
        println!(
            "workload=auto_drive_sweep median_ns={med:.1} best_ns={best:.1} hash=0x{hash:016x}"
        );
    }

    Ok(())
}
