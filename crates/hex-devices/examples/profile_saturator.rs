//! Finite, asset-free throughput probe for Saturator DSP, bypass, and
//! automation paths; run with:
//!   cargo run --release --locked -p hex-devices --example profile_saturator
//! This does not measure physical device deadlines.
use hex_devices::saturator::{SATURATOR_DEFINITION as d, parameter};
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
        .ok_or("missing saturator processor")?;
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
        return Err("missing saturator owned processor".into());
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
    println!("{label:<26} avg={avg_ns:9.1} ns  best={best_ns:9.1} ns  hash={hash:#018x}");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rate = 48_000_u32;
    let block = 256_usize;
    let source: Vec<[f32; 2]> = (0..block)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.2,
                (i as f32 * 0.17).cos() * 0.15,
            ]
        })
        .collect();
    let silent = vec![[0.0_f32; 2]; block];

    println!(
        "saturator profile (os={} arch={} rate={rate} block={block})",
        std::env::consts::OS,
        std::env::consts::ARCH
    );

    let mut clean = d.default_state()?;
    clean = d.patch_parameter(&clean, parameter::DRIVE, ParameterValue::Float(18.0))?;
    clean = d.patch_parameter(&clean, parameter::DRY_WET, ParameterValue::Float(0.75))?;
    clean = d.patch_parameter(&clean, parameter::DC_FILTER, ParameterValue::Bool(false))?;

    let mut dc_only =
        d.patch_parameter(&clean, parameter::DC_FILTER, ParameterValue::Bool(true))?;
    dc_only = d.patch_parameter(
        &dc_only,
        parameter::SOFT_CLIP_OUT,
        ParameterValue::Bool(true),
    )?;

    let mut filtered = dc_only.clone();
    filtered = d.patch_parameter(&filtered, parameter::BASE, ParameterValue::Float(12.0))?;
    filtered = d.patch_parameter(&filtered, parameter::COLOR, ParameterValue::Bool(true))?;
    filtered = d.patch_parameter(
        &filtered,
        parameter::COLOR_FREQ,
        ParameterValue::Float(1_400.0),
    )?;
    filtered = d.patch_parameter(
        &filtered,
        parameter::COLOR_WIDTH,
        ParameterValue::Float(0.45),
    )?;
    filtered = d.patch_parameter(
        &filtered,
        parameter::COLOR_DEPTH,
        ParameterValue::Float(9.0),
    )?;

    // 1. Clean 8x oversampled block (existing fast path)
    {
        let mut rt = prepare_native(&clean, rate)?;
        bench(
            "soft_clean",
            200,
            2_000,
            |buf| rt.process_block(buf, &EMPTY_DEVICE_RESOURCES),
            &source,
        );
    }

    // 2. DC filter + soft clip enabled (currently falls back to scalar render_frame)
    {
        let mut rt = prepare_native(&dc_only, rate)?;
        bench(
            "soft_dc_only",
            200,
            2_000,
            |buf| rt.process_block(buf, &EMPTY_DEVICE_RESOURCES),
            &source,
        );
    }

    // 3. Base + Color + DC filter enabled (currently falls back to scalar render_frame)
    {
        let mut rt = prepare_native(&filtered, rate)?;
        bench(
            "soft_base_color_dc",
            200,
            2_000,
            |buf| rt.process_block(buf, &EMPTY_DEVICE_RESOURCES),
            &source,
        );
    }

    // 4. Bypassed on active audio (base+color+dc)
    {
        let mut rt = prepare_native(&filtered, rate)?;
        bench(
            "bypassed_active_filtered",
            200,
            2_000,
            |buf| rt.process_bypassed_block(buf, &EMPTY_DEVICE_RESOURCES),
            &source,
        );
    }

    // 5. Bypassed on silent audio (quiescent)
    {
        let mut rt = prepare_native(&filtered, rate)?;
        bench(
            "bypassed_silent_quiescent",
            200,
            5_000,
            |buf| rt.process_bypassed_block(buf, &EMPTY_DEVICE_RESOURCES),
            &silent,
        );
    }

    // 6. Automated constant block (base+color+dc)
    {
        let mut rt = prepare_owned(&filtered, rate, &[parameter::DRY_WET])?;
        let auto = ConstantAutomation {
            ids: [parameter::DRY_WET],
            value: ParameterValue::Float(0.6),
        };
        bench(
            "auto_const_filtered",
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

    // 7. Automated varying DRY_WET sweep (post-shaper only)
    {
        let mut rt = prepare_owned(&filtered, rate, &[parameter::DRY_WET])?;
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

    // 8. Automated varying OUTPUT sweep (post-shaper only)
    {
        let mut rt = prepare_owned(&filtered, rate, &[parameter::OUTPUT])?;
        let auto = RampAutomation {
            ids: [parameter::OUTPUT],
            start: -6.0,
            span: 12.0,
            block_len: block,
        };
        bench(
            "auto_output_sweep",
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
        let mut rt = prepare_owned(&filtered, rate, &[parameter::DRY_WET])?;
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
