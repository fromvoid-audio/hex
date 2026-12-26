use super::{parameter::*, *};
use hex_lattice::{
    EMPTY_DEVICE_RESOURCES as EMPTY, NativeInstrumentClock, NativeParameterAutomation, OutputTail,
    OwnedProcessorRuntime, PreparedOwnedProcessorRuntime, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError as Error, NativeDeviceMetadata, NativeDeviceState, ParameterId,
    ParameterValue::{self, Choice, Float},
};

fn state(values: &[(ParameterId, ParameterValue)]) -> NativeDeviceState {
    values
        .iter()
        .fold(DEFINITION.default_state().unwrap(), |s, &(id, v)| {
            DEFINITION.patch_parameter(&s, id, v).unwrap()
        })
}

fn runtime(s: &NativeDeviceState, rate: u32) -> Box<dyn OwnedProcessorRuntime> {
    GrainEchoDefinition::prepare_owned(s, rate, &[])
        .unwrap()
        .create_runtime()
        .unwrap()
}

fn render(rt: &mut dyn OwnedProcessorRuntime, frames: &mut [StereoFrame], part: usize) {
    for chunk in frames.chunks_mut(part) {
        rt.begin_block();
        rt.process_block(chunk, &EMPTY);
        rt.commit_block();
    }
}

#[test]
fn state_is_strict_and_free_time_survives_grid_changes() {
    let saved = state(&[(GRID, Choice(0)), (TIME, Float(45.25)), (PITCH, Float(-7.))]);
    assert!(DEFINITION.parameter_enabled(&saved, TIME).unwrap());
    let synced = DEFINITION.patch_parameter(&saved, GRID, Choice(3)).unwrap();
    assert!(!DEFINITION.parameter_enabled(&synced, TIME).unwrap());
    assert_eq!(
        DEFINITION.read_parameter(&synced, TIME).unwrap(),
        Float(45.25)
    );
    assert_eq!(DEFINITION.migrate_state(&synced).unwrap(), synced);
    assert_eq!(saved.payload().len(), 40);
    for (offset, word) in [(0, 10), (4, f32::NAN.to_bits()), (32, 1f32.to_bits())] {
        let mut payload = saved.payload().to_vec();
        payload[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
        let bad = NativeDeviceState::new(TYPE_ID, 1, payload).unwrap();
        assert_eq!(DEFINITION.migrate_state(&bad), Err(Error::MalformedState));
    }
    for (version, len, error) in [
        (1, 39, Error::MalformedState),
        (2, 40, Error::UnsupportedStateVersion),
    ] {
        let bad = NativeDeviceState::new(TYPE_ID, version, vec![0; len]).unwrap();
        assert_eq!(DEFINITION.migrate_state(&bad), Err(error));
    }
    for (rate, ids) in [
        (0, &[][..]),
        (192_001, &[]),
        (48000, &[PITCH, PITCH]),
        (48000, &[MIX, GRID]),
    ] {
        assert!(GrainEchoDefinition::prepare_owned(&saved, rate, ids).is_err());
    }
}

struct Clock(u32);
impl NativeInstrumentClock for Clock {
    fn beat_at_offset(&self, _: usize) -> Option<u64> {
        None
    }
    fn tempo_micro_bpm_at_offset(&self, _: usize) -> Option<u32> {
        Some(self.0)
    }
}

#[test]
fn synchronized_taps_use_the_host_clock_then_hold_the_last_tempo() {
    for (grid, tempo, expected) in [
        (6, 120, 2000),
        (6, 80, 3000),
        (5, 100, 1600),
        (7, 120, 3000),
        (9, 10, 24000),
    ] {
        let s = state(&[
            (GRID, Choice(grid)),
            (ANCHOR, Float(1.)),
            (MIX, Float(1.)),
            (FEEDBACK, Float(0.)),
        ]);
        let mut rt = runtime(&s, 8000);
        let mut signal = vec![[0.; 2]; expected + 250];
        signal[0] = [0.25, -0.5];
        rt.begin_block();
        rt.process_block_with_clock(&mut signal[..1], Some(&Clock(tempo * 1_000_000)), &EMPTY);
        rt.commit_block();
        render(&mut *rt, &mut signal[1..], 73);
        assert_eq!(signal[expected], [0.25, -0.5]);
        assert!(
            signal
                .iter()
                .enumerate()
                .all(|(i, f)| i == expected || f[0].abs() < 1e-6)
        );
    }
}

fn tone(len: usize) -> Vec<StereoFrame> {
    (0..len)
        .map(|i| [(std::f64::consts::TAU * i as f64 / 80.).sin() as f32 * 0.3; 2])
        .collect()
}

#[test]
fn transposition_changes_the_frequency_inside_each_grain_and_preserves_stereo() {
    // At 8 kHz the 40 ms hop spans exactly four cycles of the input.
    for (pitch, cycles) in [(-12., 50), (0., 100), (12., 200), (24., 400)] {
        let s = state(&[
            (SIZE, Float(80.)),
            (PITCH, Float(pitch)),
            (SCATTER, Float(0.)),
            (DRIFT, Float(0.)),
            (SPREAD, Float(0.)),
            (ANCHOR, Float(0.)),
            (MIX, Float(1.)),
            (FEEDBACK, Float(0.)),
        ]);
        let mut signal = tone(12_001);
        let mut rt = runtime(&s, 8000);
        render(&mut *rt, &mut signal, 37);
        let actual = signal[4000..]
            .windows(2)
            .filter(|w| w[0][0] <= 0. && w[1][0] > 0.)
            .count();
        assert!(
            actual.abs_diff(cycles) <= 1,
            "pitch {pitch} produced {actual} cycles"
        );
        assert!(signal.iter().all(|f| f[0] == f[1]));
        assert!(signal[4000..].iter().any(|f| f[0] > 0.28));
    }
}

#[test]
fn scatter_drift_spread_and_size_each_change_the_wet_result() {
    let render_wet = |id, value| {
        let s = state(&[(MIX, Float(1.)), (ANCHOR, Float(0.)), (id, Float(value))]);
        let mut signal = tone(8000);
        render(&mut *runtime(&s, 8000), &mut signal, 63);
        signal
    };
    let default = render_wet(PITCH, 0.);
    assert!(default.iter().any(|f| (f[0] - f[1]).abs() > 0.01));
    assert!(render_wet(SPREAD, 0.).iter().all(|f| f[0] == f[1]));
    for (id, v) in [(SCATTER, 0.), (DRIFT, 0.), (SIZE, 16.)] {
        let changed = render_wet(id, v);
        assert!(
            changed
                .iter()
                .zip(&default)
                .any(|(a, b)| (a[0] - b[0]).abs() > 0.01)
        );
    }
}

#[test]
fn wrapped_history_random_draws_and_in_flight_grains_survive_rollback_and_transfer() {
    let s = state(&[(PITCH, Float(7.)), (FEEDBACK, Float(0.86))]);
    let mut rt = runtime(&s, 8000);
    let mut reference = runtime(&s, 8000);
    let mut input = tone(35213);
    let mut expected = input.clone();
    render(&mut *rt, &mut input, 257);
    render(&mut *reference, &mut expected, 1);
    assert_eq!(input, expected);
    rt.begin_block();
    rt.process_block(&mut tone(37001), &EMPTY);
    rt.rollback_block();
    let mut next = runtime(&s, 8000);
    next.transfer_history_from(&mut *rt);
    assert!(rt.committed_is_quiescent());
    let mut copy = runtime(&s, 8000);
    copy.inherit_from(&*next);
    let mut actual = vec![[0.; 2]; 8000];
    let mut copied = actual.clone();
    let mut continuation = actual.clone();
    render(&mut *next, &mut actual, 64);
    render(&mut *copy, &mut copied, 11);
    render(&mut *reference, &mut continuation, 8000);
    assert_eq!(actual, continuation);
    assert_eq!(copied, continuation);
    assert!(actual.iter().flatten().any(|v| v.abs() > 0.01));
    next.reset();
    let mut silent = [[0.; 2]; 4096];
    render(&mut *next, &mut silent, 128);
    assert_eq!(silent, [[0.; 2]; 4096]);
}

#[test]
fn extreme_grains_are_finite_and_retire_at_the_declared_tail() {
    let s = state(&[
        (GRID, Choice(0)),
        (TIME, Float(1.)),
        (SIZE, Float(160.)),
        (PITCH, Float(24.)),
        (DRIFT, Float(12.)),
        (FEEDBACK, Float(0.95)),
        (MIX, Float(1.)),
    ]);
    let prepared = GrainEchoDefinition::prepare_owned(&s, 8000, &[]).unwrap();
    let OutputTail::Finite { max_tail_frames } = prepared.output_tail() else {
        panic!("finite tail")
    };
    let mut rt = prepared.create_runtime().unwrap();
    assert_eq!(
        rt.fixed_storage_pair_bytes(),
        Some(prepared.declared_pair_bytes())
    );
    let mut loud = [[f32::NAN, f32::INFINITY], [f32::MAX, -f32::MAX]];
    render(&mut *rt, &mut loud, 2);
    assert!(!rt.committed_is_quiescent());
    let mut tail = vec![[0.; 2]; max_tail_frames as usize];
    render(&mut *rt, &mut tail, 257);
    assert!(
        tail.iter()
            .chain(&loud)
            .flatten()
            .all(|v| v.is_finite() && v.abs() <= 2.)
    );
    assert_eq!(tail.last(), Some(&[0.; 2]));
    assert!(rt.committed_is_quiescent());
}

struct MixLane;
impl NativeParameterAutomation for MixLane {
    fn parameter_ids(&self) -> &[ParameterId] {
        &[MIX]
    }
    fn value_at(&self, _: ParameterId, offset: usize) -> Option<ParameterValue> {
        (32..128).contains(&offset).then_some(Float(1.))
    }
}

#[test]
fn mix_automation_returns_to_dry_and_bypass_keeps_recording() {
    let s = state(&[(MIX, Float(0.)), (ANCHOR, Float(1.))]);
    let mut rt = GrainEchoDefinition::prepare_owned(&s, 8000, &[MIX])
        .unwrap()
        .create_runtime()
        .unwrap();
    let mut frames = [[0.5; 2]; 256];
    rt.begin_block();
    rt.process_block_with_automation(&mut frames, None, &MixLane, &EMPTY)
        .unwrap();
    rt.commit_block();
    assert_eq!(frames[..32], [[0.5; 2]; 32]);
    assert_eq!(frames[72..128], [[0.; 2]; 56]);
    assert_eq!(frames[168..], [[0.5; 2]; 88]);
    let wet = state(&[(MIX, Float(1.)), (ANCHOR, Float(1.))]);
    let mut rt = runtime(&wet, 8000);
    let mut pass = [[0.5, -0.25]; 50];
    rt.begin_block();
    rt.process_bypassed_block_with_clock(&mut pass, None, &EMPTY);
    rt.commit_block();
    assert_eq!(pass, [[0.5, -0.25]; 50]);
    let mut after = [[0.; 2]; 2000];
    render(&mut *rt, &mut after, 17);
    assert_eq!(after[1950..], pass);
}

#[test]
fn octave_up_does_not_turn_alternating_samples_into_a_dc_offset() {
    // At 2x, reading every other sample alone would keep just one polarity.
    let s = state(&[
        (PITCH, Float(12.)),
        (SCATTER, Float(0.)),
        (DRIFT, Float(0.)),
        (SPREAD, Float(0.)),
        (ANCHOR, Float(0.)),
        (MIX, Float(1.)),
        (FEEDBACK, Float(0.)),
    ]);
    let mut frames: Vec<_> = (0..4096)
        .map(|i| if i % 2 == 0 { [0.5; 2] } else { [-0.5; 2] })
        .collect();
    render(&mut *runtime(&s, 8000), &mut frames, 127);
    assert!(frames[3000..].iter().flatten().all(|v| v.abs() < 1e-6));
}

#[test]
fn tempo_edits_retime_the_echo_without_reading_the_map_for_every_frame() {
    struct TempoChange(std::cell::Cell<usize>);
    impl NativeInstrumentClock for TempoChange {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
            self.0.set(self.0.get() + 1);
            Some(if offset < 400 {
                120_000_000
            } else {
                80_000_000
            })
        }
    }
    let clock = TempoChange(std::cell::Cell::new(0));
    let state = state(&[(ANCHOR, Float(1.)), (MIX, Float(1.)), (FEEDBACK, Float(0.))]);
    let mut rt = runtime(&state, 8000);
    let mut signal = [[0.; 2]; 4096];
    signal[0] = [0.5, -0.5];
    rt.begin_block();
    rt.process_block_with_clock(&mut signal, Some(&clock), &EMPTY);
    rt.commit_block();
    assert_eq!(signal[2000], [0.; 2]);
    assert_eq!(signal[3000], [0.5, -0.5]);
    // The default 48 ms grain has one launch per 192 frames at 8 kHz.
    assert!(clock.0.get() <= signal.len().div_ceil(192));
}
