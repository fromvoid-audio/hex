//! Finite, asset-free throughput probe for Overdrive DSP, decay-tail, bypass,
//! and automation paths; run with:
//!   cargo run --release --locked -p hex-devices --example profile_overdrive
//! This does not measure physical device deadlines.
use hex_devices::overdrive::{OVERDRIVE_DEFINITION as d, parameter};
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceDefinition,
    NativeParameterAutomation, NativeProcessorRuntime, OwnedProcessorRuntime,
    PreparedProcessorFactory, ProcessorChainOwner, ProcessorInstanceIdentity, TuningTable,
};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
use std::{hint::black_box, time::Instant};

fn fnv1a(frames: &[[f32; 2]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &[l, r] in frames {
        for b in l.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        for b in r.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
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

fn prepare_native(
    state: &hex_lattice_contract::NativeDeviceState,
    rate: u32,
) -> Result<Box<dyn NativeProcessorRuntime>, Box<dyn std::error::Error>> {
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: rate,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let prepared = d
        .prepare_processor(state, &ctx)?
        .ok_or("missing overdrive processor")?;
    Ok(prepared.create_runtime())
}

fn prepare_owned(
    state: &hex_lattice_contract::NativeDeviceState,
    rate: u32,
    auto_params: &[ParameterId],
) -> Result<Box<dyn OwnedProcessorRuntime>, Box<dyn std::error::Error>> {
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: rate,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let id = ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, 1)?;
    let prepared = d.prepare_automated_runtime_instance(id, state, &ctx, auto_params)?;
    let Some(PreparedProcessorFactory::Owned(owned)) = prepared.processor else {
        return Err("missing overdrive owned processor".into());
    };
    Ok(owned.create_runtime()?)
}

fn bench(
    label: &str,
    warmup: usize,
    iters: usize,
    mut run: impl FnMut(&mut [[f32; 2]]),
    source: &[[f32; 2]],
) {
    let mut output = source.to_vec();
    for _ in 0..warmup {
        output.copy_from_slice(source);
        run(black_box(&mut output));
        black_box(&output);
    }
    let hash = fnv1a(&output);
    let mut best_ns = f64::INFINITY;
    let mut total_ns = 0.0;
    for _ in 0..iters {
        output.copy_from_slice(source);
        let t0 = Instant::now();
        run(black_box(&mut output));
        let ns = t0.elapsed().as_nanos() as f64;
        black_box(&output);
        if ns < best_ns {
            best_ns = ns;
        }
        total_ns += ns;
    }
    let avg_ns = total_ns / iters as f64;
    println!("{label:<28} avg={avg_ns:9.1} ns  best={best_ns:9.1} ns  hash={hash:#018x}");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rate = 48_000_u32;
    let block = 256_usize;
    let source: Vec<[f32; 2]> = (0..block)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.25 + 0.001,
                (i as f32 * 0.17).cos() * 0.2 - 0.001,
            ]
        })
        .collect();
    let mut sparse = source.clone();
    // Periodically zero one sample per chunk (e.g. zero crossing / gated silence)
    for idx in (0..block).step_by(32) {
        sparse[idx] = [0.0; 2];
    }
    let silent = vec![[0.0_f32; 2]; block];

    println!(
        "overdrive profile (os={} arch={} rate={rate} block={block})",
        std::env::consts::OS,
        std::env::consts::ARCH
    );

    let mut driven = d.default_state()?;
    driven = d.patch_parameter(&driven, parameter::DRIVE, ParameterValue::Float(1.0))?;
    driven = d.patch_parameter(&driven, parameter::DRY_WET, ParameterValue::Float(0.8))?;
    driven = d.patch_parameter(&driven, parameter::DYNAMICS, ParameterValue::Float(0.5))?;

    let no_dyn = d.patch_parameter(&driven, parameter::DYNAMICS, ParameterValue::Float(0.0))?;

    // 1. Steady active block (dynamics=0.5)
    {
        let mut rt = prepare_native(&driven, rate)?;
        bench(
            "steady_active",
            200,
            2_000,
            |buf| rt.process_block(buf, &EMPTY_DEVICE_RESOURCES),
            &source,
        );
    }

    // 2. Steady active with dynamics=0.0
    {
        let mut rt = prepare_native(&no_dyn, rate)?;
        bench(
            "steady_no_dynamics",
            200,
            2_000,
            |buf| rt.process_block(buf, &EMPTY_DEVICE_RESOURCES),
            &source,
        );
    }

    // 3. Active block containing exact zero frames (or tail decay before 4s limit)
    {
        let mut rt = prepare_native(&driven, rate)?;
        bench(
            "active_with_zeros",
            200,
            2_000,
            |buf| rt.process_block(buf, &EMPTY_DEVICE_RESOURCES),
            &sparse,
        );
    }

    // 4. Quiescent silent block
    {
        let mut rt = prepare_native(&driven, rate)?;
        bench(
            "silent_quiescent",
            200,
            5_000,
            |buf| rt.process_block(buf, &EMPTY_DEVICE_RESOURCES),
            &silent,
        );
    }

    // 5. Bypassed on active audio
    {
        let mut rt = prepare_native(&driven, rate)?;
        bench(
            "bypassed_active",
            200,
            2_000,
            |buf| rt.process_bypassed_block(buf, &EMPTY_DEVICE_RESOURCES),
            &source,
        );
    }

    // 6. Bypassed on silent quiescent audio
    {
        let mut rt = prepare_native(&driven, rate)?;
        bench(
            "bypassed_silent_quiescent",
            200,
            5_000,
            |buf| rt.process_bypassed_block(buf, &EMPTY_DEVICE_RESOURCES),
            &silent,
        );
    }

    // 7. Automated varying DRY_WET sweep (post-shaper only)
    {
        let mut rt = prepare_owned(&driven, rate, &[parameter::DRY_WET])?;
        let auto = RampAutomation {
            ids: [parameter::DRY_WET],
            start: 0.1,
            span: 0.8,
            block_len: block,
        };
        bench(
            "auto_dry_wet_sweep",
            200,
            2_000,
            |buf| {
                rt.begin_block();
                rt.process_block_with_automation(buf, None, &auto, &EMPTY_DEVICE_RESOURCES)
                    .unwrap();
                rt.commit_block();
            },
            &source,
        );
    }

    // 8. Automated varying DYNAMICS sweep (post-shaper only)
    {
        let mut rt = prepare_owned(&driven, rate, &[parameter::DYNAMICS])?;
        let auto = RampAutomation {
            ids: [parameter::DYNAMICS],
            start: 0.0,
            span: 1.0,
            block_len: block,
        };
        bench(
            "auto_dynamics_sweep",
            200,
            2_000,
            |buf| {
                rt.begin_block();
                rt.process_block_with_automation(buf, None, &auto, &EMPTY_DEVICE_RESOURCES)
                    .unwrap();
                rt.commit_block();
            },
            &source,
        );
    }

    // 9. Automated bypassed silent (constant block)
    {
        let mut rt = prepare_owned(&driven, rate, &[parameter::DRY_WET])?;
        let auto = ConstantAutomation {
            ids: [parameter::DRY_WET],
            value: ParameterValue::Float(0.6),
        };
        bench(
            "auto_bypassed_silent",
            200,
            5_000,
            |buf| {
                rt.begin_block();
                rt.process_bypassed_block_with_automation(
                    buf,
                    None,
                    &auto,
                    &EMPTY_DEVICE_RESOURCES,
                )
                .unwrap();
                rt.commit_block();
            },
            &silent,
        );
    }

    Ok(())
}
