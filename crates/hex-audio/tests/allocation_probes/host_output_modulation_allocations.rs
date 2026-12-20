//! Prepared native host gain renders and hands off without realtime allocation.
use hex_devices::utility::{UTILITY_DEFINITION, UTILITY_TYPE_ID};
use hex_lattice::{
    HostGainModulationRoute, LfoWaveform, ModulationSourceId, NativeRuntimeChain,
    PreparedModulation, PreparedModulationSource, PreparedModulationState, PreparedRuntimeInstance,
    ProcessorChainOwner, StereoMatrix,
};
use hex_lattice_contract::{HostGain, NativeDeviceMetadata};
use std::{hint::black_box, sync::Arc};

#[test]
fn host_output_modulation_handoff_keeps_phase_without_allocation() {
    probe_host_gain(false);
}

#[test]
fn host_input_modulation_and_follower_tap_do_not_allocate() {
    probe_host_gain(true);
}

fn probe_host_gain(include_input: bool) {
    const RATE: u32 = 48_000;
    const FRAMES: usize = 127;
    const DEPTH: f32 = 0.05;
    let dry = [0.125, -0.25];
    let input_routes = [HostGainModulationRoute {
        source: 1,
        amount: DEPTH,
        range: [-1.0, 1.0],
    }];
    let input_routes = include_input.then_some((HostGain::ZERO, input_routes.as_slice()));
    let program = PreparedModulation::with_host_gains(
        &[],
        &[],
        if include_input { 2 } else { 1 },
        input_routes,
        Some((
            HostGain::ZERO,
            &[HostGainModulationRoute {
                source: 0,
                amount: DEPTH,
                range: [-1.0, 1.0],
            }],
        )),
    )
    .unwrap();
    let source = PreparedModulationSource::free_with_waveform(
        ModulationSourceId::new(1).unwrap(),
        f64::from(RATE),
        12_000.0,
        0.0,
        LfoWaveform::Square,
    )
    .unwrap();
    let mut sources = vec![source];
    if include_input {
        sources.push(
            PreparedModulationSource::envelope_follower(
                ModulationSourceId::new(2).unwrap(),
                RATE,
                0.0,
                0.0,
            )
            .unwrap(),
        );
    }
    let prepared = PreparedRuntimeInstance {
        modulation: Some(PreparedModulationState::new(sources, program, 17).unwrap()),
        automation: Default::default(),
        meter: Default::default(),
        owner: ProcessorChainOwner::Track(1),
        device_id: 1,
        device_type: UTILITY_TYPE_ID,
        matrix: StereoMatrix::identity(),
        bypassed: false,
        sample_rate: RATE,
        configuration: Some(Arc::new(UTILITY_DEFINITION.default_state().unwrap())),
        definition: None,
    };
    let mut first = NativeRuntimeChain::new_prepared(vec![prepared.clone()]).unwrap();
    let mut replacement = NativeRuntimeChain::new_prepared(vec![prepared]).unwrap();
    let mut retried = [dry; FRAMES];
    let mut resumed = [dry; FRAMES];
    let counts = allocation_counter::measure(|| {
        first.begin_block();
        first
            .process_range_with_clock(0..1, black_box(&mut retried), None, None)
            .unwrap();
        first.rollback_block();
        retried.fill(dry);
        first.begin_block();
        first
            .process_range_with_clock(0..1, black_box(&mut retried), None, None)
            .unwrap();
        first.commit_block();
        replacement.inherit_from(&first);
        replacement.transfer_history_from(&mut first);
        replacement.begin_block();
        replacement
            .process_range_with_clock(0..1, black_box(&mut resumed), None, None)
            .unwrap();
        replacement.commit_block();
    });
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
    for (index, frame) in retried.into_iter().chain(resumed).enumerate() {
        let wave = if index % 4 < 2 { 1.0 } else { -1.0 };
        let gain = |signal| {
            let normalized = (f64::from(60.0_f32 / 84.0) + f64::from(DEPTH) * signal) as f32;
            let db = (f64::from(normalized) * 84_000.0 - 60_000.0).round() as f32 / 1000.0;
            10.0_f32.powf(db / 20.0)
        };
        let input = if include_input { gain(0.25) } else { 1.0 };
        assert_eq!(
            frame,
            dry.map(|sample| (sample * input) * gain(wave)),
            "frame {index}",
        );
    }
}

#[test]
fn curve_interpolation_and_rollback_are_allocation_free() {
    struct Clock;
    impl hex_lattice::NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some((offset as u64) << 25)
        }
    }
    let id = ModulationSourceId::new(1).unwrap();
    let mut points = [0; hex_lattice::CURVE_POINTS];
    points[0] = -127;
    points[1] = 127;
    let source = PreparedModulationSource::curve(id, 48000, points, 4).unwrap();
    let mut bank = hex_lattice::ModulationSourceBank::new(&[source], 129).unwrap();
    let counts = allocation_counter::measure(|| {
        bank.begin();
        bank.render_chunk_with_clock(129, Some(&Clock)).unwrap();
        black_box(bank.samples(id));
        bank.rollback();
        bank.begin();
        bank.render_chunk_with_clock(129, Some(&Clock)).unwrap();
        black_box(bank.samples(id));
    });
    assert_eq!(
        (
            counts.count_total,
            counts.count_current,
            counts.bytes_total,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
    let values = bank.samples(id).unwrap();
    assert_eq!(&values[..3], &[-1., 0., 1.]);
    assert_eq!(values[128], -1.);
    bank.commit().unwrap();
}
