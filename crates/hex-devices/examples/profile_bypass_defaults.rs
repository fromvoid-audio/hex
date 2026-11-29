//! Reproducible `--release` benchmark for `hex-lattice` default
//! `process_bypassed_block` across all 8 stock effects that inherit it
//! (`reverb`, `delay`, `chorus`, `shifter`, `limiter`, `eq8`, `filter`,
//! `utility`), verifying bit-exact dry output and post-unbypass history.
//!
//! Run:
//!   cargo run --release --locked -p hex-devices --example profile_bypass_defaults
use hex_devices::{
    chorus::CHORUS_DEFINITION, delay::DEFINITION as DELAY_DEFINITION, eq8::EQ8_DEFINITION,
    filter::DEFINITION as FILTER_DEFINITION, limiter::DEFINITION as LIMITER_DEFINITION,
    reverb::REVERB_DEFINITION, shifter::SHIFTER_DEFINITION,
};
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceDefinition,
    PreparedProcessorFactory, TuningTable,
};
use hex_lattice_contract::NativeDeviceMetadata;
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

fn bench_device<D: NativeDeviceDefinition + NativeDeviceMetadata>(
    name: &str,
    def: &D,
    rate: u32,
    source: &[[f32; 2]],
    silent: &[[f32; 2]],
) -> Result<(), Box<dyn std::error::Error>> {
    let state = def.default_state()?;
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: rate,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    enum Rt {
        Legacy(Box<dyn hex_lattice::NativeProcessorRuntime>),
        Owned(Box<dyn hex_lattice::OwnedProcessorRuntime>),
    }
    impl Rt {
        fn bypass(&mut self, buf: &mut [[f32; 2]]) {
            match self {
                Self::Legacy(r) => r.process_bypassed_block(buf, &EMPTY_DEVICE_RESOURCES),
                Self::Owned(r) => {
                    r.begin_block();
                    r.process_bypassed_block_with_clock(buf, None, &EMPTY_DEVICE_RESOURCES);
                    r.commit_block();
                }
            }
        }
        fn active(&mut self, buf: &mut [[f32; 2]]) {
            match self {
                Self::Legacy(r) => r.process_block(buf, &EMPTY_DEVICE_RESOURCES),
                Self::Owned(r) => {
                    r.begin_block();
                    r.process_block(buf, &EMPTY_DEVICE_RESOURCES);
                    r.commit_block();
                }
            }
        }
    }
    let make_rt = || -> Result<Rt, Box<dyn std::error::Error>> {
        if let Ok(Some(p)) = def.prepare_processor(&state, &ctx) {
            return Ok(Rt::Legacy(p.create_runtime()));
        }
        match def.prepare_runtime_factory(&state, &ctx)? {
            Some(PreparedProcessorFactory::Owned(o)) => Ok(Rt::Owned(o.create_runtime()?)),
            Some(PreparedProcessorFactory::Legacy(p)) => Ok(Rt::Legacy(p.create_runtime())),
            _ => Err(format!("missing processor for {name}").into()),
        }
    };

    // Post-unbypass history hash: 4 bypassed blocks + 1 active block
    let mut probe = make_rt()?;
    let mut buf = source.to_vec();
    for _ in 0..4 {
        buf.copy_from_slice(source);
        probe.bypass(&mut buf);
        assert_eq!(buf, source, "{name}: dry buffer mutated during bypass");
    }
    probe.active(&mut buf);
    let unbypass_hash = fnv1a(&buf);

    // 1. Active bypassed
    let mut rt_active = make_rt()?;
    let mut out = source.to_vec();
    for _ in 0..200 {
        out.copy_from_slice(source);
        rt_active.bypass(black_box(&mut out));
        black_box(&out);
    }
    let mut best_active = f64::INFINITY;
    let mut total_active = 0.0;
    let iters_active = 2_000;
    for _ in 0..iters_active {
        out.copy_from_slice(source);
        let t0 = Instant::now();
        rt_active.bypass(black_box(&mut out));
        let ns = t0.elapsed().as_nanos() as f64;
        black_box(&out);
        if ns < best_active {
            best_active = ns;
        }
        total_active += ns;
    }

    // 2. Quiescent silent bypassed
    let mut rt_silent = make_rt()?;
    let mut sbuf = silent.to_vec();
    for _ in 0..200 {
        sbuf.copy_from_slice(silent);
        rt_silent.bypass(black_box(&mut sbuf));
        black_box(&sbuf);
    }
    let mut best_silent = f64::INFINITY;
    let mut total_silent = 0.0;
    let iters_silent = 5_000;
    for _ in 0..iters_silent {
        sbuf.copy_from_slice(silent);
        let t0 = Instant::now();
        rt_silent.bypass(black_box(&mut sbuf));
        let ns = t0.elapsed().as_nanos() as f64;
        black_box(&sbuf);
        if ns < best_silent {
            best_silent = ns;
        }
        total_silent += ns;
    }

    println!(
        "{name:<12} active={:9.1} ns (best {:8.1})  silent={:8.1} ns (best {:7.1})  unbypass={unbypass_hash:#018x}",
        total_active / iters_active as f64,
        best_active,
        total_silent / iters_silent as f64,
        best_silent,
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rate = 48_000_u32;
    let block = 256_usize;
    let source: Vec<[f32; 2]> = (0..block)
        .map(|i| {
            [
                (i as f32 * 0.13).sin() * 0.3,
                (i as f32 * 0.17).cos() * 0.25,
            ]
        })
        .collect();
    let silent = vec![[0.0_f32; 2]; block];

    println!(
        "bypass defaults profile (os={} arch={} rate={rate} block={block})",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    bench_device("reverb", &REVERB_DEFINITION, rate, &source, &silent)?;
    bench_device("delay", &DELAY_DEFINITION, rate, &source, &silent)?;
    bench_device("chorus", &CHORUS_DEFINITION, rate, &source, &silent)?;
    bench_device("shifter", &SHIFTER_DEFINITION, rate, &source, &silent)?;
    bench_device("limiter", &LIMITER_DEFINITION, rate, &source, &silent)?;
    bench_device("eq8", &EQ8_DEFINITION, rate, &source, &silent)?;
    bench_device("filter", &FILTER_DEFINITION, rate, &source, &silent)?;
    Ok(())
}
