//! What the two shapes share: the state codec, parameter ranges and routing.
use super::split::{PARAMETERS as SPLIT_PARAMETERS, PreparedSplit};
use super::*;
use crate::inline_owned::InlinePreparedProcessor;
use hex_lattice::{
    EMPTY_DEVICE_RESOURCES, NativeParameterAutomation, NativeProcessorRuntime, StereoFrame,
};
use hex_lattice_contract::{
    NativeDeviceMetadata, NativeDeviceState, ParameterId, ParameterKind, ParameterValue,
};

const RATE: u32 = 48_000;

fn patched(values: &[(ParameterId, ParameterValue)]) -> NativeDeviceState {
    values.iter().fold(
        EQ_THREE_DEFINITION.default_state().unwrap(),
        |state, &(id, value)| {
            EQ_THREE_DEFINITION
                .patch_parameter(&state, id, value)
                .unwrap()
        },
    )
}

fn runtime(state: &NativeDeviceState, parameters: &[ParameterId]) -> EqThreeRuntime {
    EqThreeDefinition::prepare_owned(state, RATE, parameters)
        .unwrap()
        .create_inline_runtime()
}

fn sine(hz: f32, frames: usize) -> Vec<StereoFrame> {
    (0..frames)
        .map(|i| [(std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin() * 0.5; 2])
        .collect()
}

fn level_db(state: &NativeDeviceState, hz: f32) -> f32 {
    let input = sine(hz, 48_000);
    let mut output = input.clone();
    runtime(state, &[]).process_block(&mut output, &EMPTY_DEVICE_RESOURCES);
    let energy = |frames: &[StereoFrame]| frames[24_000..].iter().map(|f| f[0] * f[0]).sum::<f32>();
    10.0 * (energy(&output) / energy(&input)).log10()
}

/// A state as EQ Three saved it.
fn version_1(slope: u32) -> NativeDeviceState {
    let words = [
        (-7.5_f32).to_bits(),
        3.25_f32.to_bits(),
        6.0_f32.to_bits(),
        0,
        0,
        1,
        180.0_f32.to_bits(),
        3_300.0_f32.to_bits(),
        slope,
    ];
    let bytes = words.into_iter().flat_map(u32::to_le_bytes).collect();
    NativeDeviceState::new(EQ_THREE_TYPE_ID, 1, bytes).unwrap()
}

#[test]
fn a_saved_eq_three_opens_as_the_split_shape_and_sounds_identical() {
    for slope in [0, 1] {
        let saved = version_1(slope);
        let opened = EQ_THREE_DEFINITION.migrate_state(&saved).unwrap();
        assert_eq!(opened.state_version(), EQ_THREE_STATE_VERSION);
        let read = |id| EQ_THREE_DEFINITION.read_parameter(&opened, id).unwrap();
        assert_eq!(read(parameter::SHAPE), ParameterValue::Choice(SPLIT));
        assert_eq!(read(parameter::LOW), ParameterValue::Float(-7.5));
        assert_eq!(read(parameter::KILL_HIGH), ParameterValue::Bool(true));
        assert_eq!(read(parameter::SLOPE), ParameterValue::Choice(slope));
        assert_eq!(read(parameter::HIGH_PASS), ParameterValue::Bool(false));

        // The crossover alone is what EQ Three was.
        let settings = settings::decode(&saved).unwrap().split();
        let mut alone = PreparedSplit::new(settings, RATE, [false; SPLIT_PARAMETERS])
            .unwrap()
            .create_runtime();
        let mut expected = sine(700.0, 2_048);
        let mut actual = expected.clone();
        alone.process_frames(&mut expected, false);
        runtime(&opened, &[]).process_block(&mut actual, &EMPTY_DEVICE_RESOURCES);
        assert_eq!(actual, expected);
    }
}

#[test]
fn malformed_and_newer_states_are_refused() {
    let state = |version, bytes| NativeDeviceState::new(EQ_THREE_TYPE_ID, version, bytes).unwrap();
    let good = EQ_THREE_DEFINITION.default_state().unwrap();
    for refused in [
        state(3, good.payload().to_vec()),
        state(1, good.payload().to_vec()),
        state(2, version_1(0).payload().to_vec()),
        state(2, vec![0; 4]),
    ] {
        assert!(settings::decode(&refused).is_err());
    }
    // Bad switch values, an unknown slope, an unknown shape and a level that is
    // outside the range of the stored shape.
    for (word, value) in [
        (3, 2),
        (8, 2),
        (9, 2),
        (10, 2),
        (0, (-40.0_f32).to_bits()),
        (12, f32::NAN.to_bits()),
    ] {
        let mut bytes = good.payload().to_vec();
        bytes[word * 4..word * 4 + 4].copy_from_slice(&value.to_le_bytes());
        assert!(settings::decode(&state(2, bytes)).is_err(), "word {word}");
    }
}

#[test]
fn changing_the_shape_changes_the_level_range_and_keeps_everything_else() {
    let low_range = |state: &NativeDeviceState| {
        let descriptors = EQ_THREE_DEFINITION.descriptors_for_state(state).unwrap();
        match descriptors[0].kind {
            ParameterKind::Float { min, max, .. } => (min, max),
            _ => panic!("low is a level"),
        }
    };
    let gentle = patched(&[
        (parameter::LOW, ParameterValue::Float(12.0)),
        (parameter::MID, ParameterValue::Float(-4.0)),
        (parameter::MID_FREQ, ParameterValue::Float(700.0)),
    ]);
    assert_eq!(low_range(&gentle), (-15.0, 15.0));
    let shape = |state: &NativeDeviceState, shape| {
        EQ_THREE_DEFINITION
            .patch_parameter(state, parameter::SHAPE, ParameterValue::Choice(shape))
            .unwrap()
    };
    let split = shape(&gentle, SPLIT);
    assert_eq!(low_range(&split), (-60.0, 6.0));
    let read = |state, id| EQ_THREE_DEFINITION.read_parameter(state, id).unwrap();
    assert_eq!(read(&split, parameter::LOW), ParameterValue::Float(6.0));
    assert_eq!(read(&split, parameter::MID), ParameterValue::Float(-4.0));
    assert_eq!(
        read(&split, parameter::MID_FREQ),
        ParameterValue::Float(700.0)
    );
    let silent = EQ_THREE_DEFINITION
        .patch_parameter(&split, parameter::HIGH, ParameterValue::Float(-60.0))
        .unwrap();
    assert_eq!(
        read(&shape(&silent, GENTLE), parameter::HIGH),
        ParameterValue::Float(-15.0)
    );
}

#[test]
fn the_high_pass_and_output_level_work_in_both_shapes() {
    for shape in [GENTLE, SPLIT] {
        let state = patched(&[
            (parameter::SHAPE, ParameterValue::Choice(shape)),
            (parameter::HIGH_PASS, ParameterValue::Bool(true)),
            (parameter::OUTPUT_GAIN, ParameterValue::Float(-6.0)),
        ]);
        assert!((level_db(&state, 1_000.0) + 6.0).abs() < 0.1, "{shape}");
        assert!(level_db(&state, 30.0) < -20.0, "{shape}");
    }
}

#[test]
fn switching_the_high_pass_off_in_the_split_shape_glides_and_then_stops_its_filters() {
    let on = patched(&[
        (parameter::SHAPE, ParameterValue::Choice(SPLIT)),
        (parameter::HIGH_PASS, ParameterValue::Bool(true)),
    ]);
    let off = EQ_THREE_DEFINITION
        .patch_parameter(&on, parameter::HIGH_PASS, ParameterValue::Bool(false))
        .unwrap();
    let mut before = runtime(&on, &[]);
    let mut input = sine(60.0, 9_600);
    before.process_block(&mut input[..4_800], &EMPTY_DEVICE_RESOURCES);
    let mut after = runtime(&off, &[]);
    assert!(after.can_copy_history_from(&before));
    after.copy_history_from(&before);
    after.process_block(&mut input[4_800..], &EMPTY_DEVICE_RESOURCES);
    let steepest = input[4_000..]
        .windows(2)
        .map(|pair| (pair[1][0] - pair[0][0]).abs())
        .fold(0.0, f32::max);
    assert!(steepest < 0.02, "jump of {steepest}");
    let mut silence = vec![[0.0; 2]; 24_001];
    after.process_block(&mut silence, &EMPTY_DEVICE_RESOURCES);
    assert!(after.is_quiescent());

    let gentle = patched(&[]);
    assert!(!runtime(&gentle, &[]).can_copy_history_from(&before));
}

struct Ramps {
    ids: Vec<ParameterId>,
    offset: usize,
}

impl NativeParameterAutomation for Ramps {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
        let position = (offset + self.offset) as f32 / 256.0;
        Some(match id {
            parameter::HIGH_PASS | parameter::KILL_MID => ParameterValue::Bool(position > 0.5),
            parameter::MID_FREQ => ParameterValue::Float(300.0 + 900.0 * position),
            _ => ParameterValue::Float(-6.0 * position),
        })
    }
}

#[test]
fn each_shape_follows_its_own_automation_and_ignores_the_other() {
    let ids = vec![
        parameter::LOW,
        parameter::KILL_MID,
        parameter::HIGH_PASS,
        parameter::MID_FREQ,
        parameter::OUTPUT_GAIN,
    ];
    for (shape, idle) in [(GENTLE, parameter::KILL_MID), (SPLIT, parameter::MID_FREQ)] {
        let state = patched(&[
            (parameter::MID, ParameterValue::Float(5.0)),
            (parameter::SHAPE, ParameterValue::Choice(shape)),
        ]);
        let render = |ids: &[ParameterId], block: usize| {
            let mut runtime = runtime(&state, ids);
            let mut frames = sine(900.0, 256);
            for (index, chunk) in frames.chunks_mut(block).enumerate() {
                let lanes = Ramps {
                    ids: ids.to_vec(),
                    offset: index * block,
                };
                runtime
                    .process_block_with_automation(chunk, None, &lanes, &EMPTY_DEVICE_RESOURCES)
                    .unwrap();
            }
            frames
        };
        let whole = render(&ids, 256);
        assert_eq!(whole, render(&ids, 1), "{shape}");
        for &id in &ids {
            let mut fewer = ids.clone();
            fewer.retain(|&other| other != id);
            assert_eq!(whole == render(&fewer, 256), id == idle, "{shape} {id:?}");
        }
    }
    let shape = parameter::SHAPE;
    assert!(EqThreeDefinition::prepare_owned(&patched(&[]), RATE, &[shape]).is_err());
}

#[test]
fn panels_show_only_the_controls_of_the_shape() {
    let shown = |shape| {
        EQ_THREE_DEFINITION
            .descriptors()
            .iter()
            .filter(|descriptor| parameter_acts_in_shape(descriptor.id, shape))
            .count()
    };
    assert_eq!((shown(GENTLE), shown(SPLIT)), (7, 12));
}
