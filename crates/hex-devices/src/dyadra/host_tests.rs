use super::{DEFINITION, TYPE_ID};
use crate::device_view::{NativeDeviceClass, native_device_catalog_for_class};
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES as EMPTY, NativeInstrumentDefinition,
    NativeInstrumentEvent as Event, NativeParameterAutomation, TuningTable,
};
use hex_lattice_contract::{
    DeviceContractError as Error, NativeDeviceMetadata, NativeDeviceState, ParameterId,
    ParameterValue as Value,
};

#[test]
fn catalog_and_strict_current_roundtrip() {
    let catalog = native_device_catalog_for_class(NativeDeviceClass::Instrument).unwrap();
    let entry = catalog.iter().find(|e| e.type_id == TYPE_ID).unwrap();
    assert_eq!(entry.name, "dyadra");
    let state = DEFINITION.default_state().unwrap();
    assert_eq!(DEFINITION.migrate_state(&state).unwrap(), state);
    for (i, d) in entry.parameters.iter().enumerate() {
        assert_eq!(d.id.value() as usize, i + 1);
        assert_eq!(DEFINITION.read_parameter(&state, d.id).unwrap(), d.default);
    }
    let mut payload = state.payload().to_vec();
    payload[4..8].copy_from_slice(&f32::NAN.to_le_bytes());
    for bytes in [payload, vec![0; 4], vec![255; state.payload().len()]] {
        let bad = NativeDeviceState::new(TYPE_ID, DEFINITION.state_version(), bytes).unwrap();
        assert_eq!(DEFINITION.migrate_state(&bad), Err(Error::MalformedState));
    }
    let future = NativeDeviceState::new(
        TYPE_ID,
        DEFINITION.state_version() + 1,
        state.payload().to_vec(),
    )
    .unwrap();
    assert_eq!(
        DEFINITION.migrate_state(&future),
        Err(Error::UnsupportedStateVersion)
    );
}
struct Volume;
const VOLUME: ParameterId = ParameterId::from_static(27);
impl NativeParameterAutomation for Volume {
    fn parameter_ids(&self) -> &[ParameterId] {
        &[VOLUME]
    }
    fn value_at(&self, id: ParameterId, offset: usize) -> Option<Value> {
        (id == VOLUME && offset >= 32).then_some(Value::Float(0.))
    }
}
#[test]
fn gate_automation_and_history_follow_sample_offsets() {
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: TuningTable::neutral(),
        resources: &EMPTY,
    };
    let state = DEFINITION.default_state().unwrap();
    let prepared = DEFINITION.prepare_instrument(&state, &ctx).unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let mut r = factory.create_runtime();
    let mut twin = factory.create_runtime();
    let events = [
        Event::NoteOn {
            frame_offset: 5,
            occurrence_id: 7,
            pitch: 69,
            velocity: 127,
        },
        Event::NoteOff {
            frame_offset: 61,
            occurrence_id: 7,
        },
    ];
    assert!(r.preflight_events(&events, 61, &EMPTY).is_err());
    assert!(r.is_quiescent());
    let mut out = [[0.; 2]; 64];
    let automate = r.parameter_automation().unwrap();
    automate
        .preflight(&events, 64, None, &[], &Volume, &EMPTY)
        .unwrap();
    automate.process(&events, &mut out, None, &[], &Volume, &EMPTY);
    assert_eq!(out[..5], [[0.; 2]; 5]);
    assert!(out[6..32].iter().all(|x| x[0] > 0.));
    assert_eq!(out[32..], [[0.; 2]; 32]);
    assert!(twin.can_copy_history_from(&*r));
    twin.copy_history_from(&*r);
    let mut a = [[0.; 2]; 96];
    let mut b = a;
    r.process_block(&[], &mut a, &EMPTY);
    twin.process_block(&[], &mut b, &EMPTY);
    assert_eq!(a, b);
    assert!(a.iter().any(|x| x[0] != 0.));
    r.reset();
    assert!(r.is_quiescent());
}

fn render_model(model: u32, a: f32, b: f32, scale: bool, tuning: &TuningTable) -> Vec<[f32; 2]> {
    let mut state = DEFINITION.default_state().unwrap();
    for (id, value) in [
        (1, Value::Choice(model)),
        (2, Value::Float(a)),
        (3, Value::Float(b)),
        (26, Value::Choice(0)),
        (37, Value::Choice(u32::from(scale))),
    ] {
        state = DEFINITION
            .patch_parameter(&state, ParameterId::from_static(id), value)
            .unwrap();
    }
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning,
        resources: &EMPTY,
    };
    let mut r = DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let mut out = vec![[0.; 2]; 4096];
    r.process_block(
        &[Event::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 127,
        }],
        &mut out,
        &EMPTY,
    );
    assert!(
        out.iter().all(|s| s[0].is_finite() && s[0].abs() <= 0.21),
        "{model}"
    );
    out
}
#[test]
fn every_macro_model_renders_and_responds_to_both_controls() {
    let t = TuningTable::neutral();
    let mut signatures = Vec::new();
    for model in 0..25 {
        let mid = render_model(model, 0.5, 0.5, false, t);
        assert!(mid.iter().any(|x| x[0].abs() > 1.0e-4), "{model} silent");
        for (a, b) in [(0., 0.5), (1., 0.5), (0.5, 0.), (0.5, 1.)] {
            let change: f32 = render_model(model, a, b, false, t)
                .iter()
                .zip(&mid)
                .map(|(x, y)| (x[0] - y[0]).abs())
                .sum();
            assert!(change > 0.01, "{model} unchanged at {a}, {b}");
        }
        assert!(!signatures.contains(&mid), "duplicate {model}");
        signatures.push(mid);
    }
}

#[test]
fn scale_switch_uses_project_intervals_instead_of_fixed_ratios() {
    let neutral = TuningTable::neutral();
    let mut hz = *neutral.frequencies();
    for value in &mut hz[61..] {
        *value *= 1.081;
    }
    let changed = TuningTable::new(hz).unwrap();
    for model in [1, 6, 7, 8, 9, 14, 24] {
        let run = |scale, t| render_model(model, 0.5, 0.8, scale, t);
        assert_eq!(run(false, neutral), run(false, &changed));
        assert!(
            run(true, neutral) != run(true, &changed),
            "model {model} ignores tuning"
        );
    }
}

#[test]
fn v1_migrates_both_original_models_without_reinterpreting_their_controls() {
    // 7afa835d1 layout, with non-default dual detune, octave and mono legato.
    let f = f32::to_bits;
    let words = [
        1,
        f(0.7),
        f(0.4),
        f(-12.),
        0,
        1,
        1,
        f(1.),
        0,
        0,
        f(0.002),
        f(0.1),
        1,
        0,
        f(0.25),
        f(0.5),
        0,
        f(7.),
        1,
        1,
        f(0.5),
        0,
        0,
        f(0.002),
        f(0.1),
        1,
        f(0.2),
        f(1.),
        1,
        0,
        0,
        0,
        0,
        0,
        0,
        1,
    ];
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let old = NativeDeviceState::new(TYPE_ID, 1, bytes.clone())
        .unwrap()
        .with_output_gain_millidb(-5000)
        .unwrap();
    let migrated = DEFINITION.migrate_state(&old).unwrap();
    assert_eq!(migrated.state_version(), DEFINITION.state_version());
    let v2 = [bytes.as_slice(), &[0; 8]].concat();
    assert_eq!(&migrated.payload()[..152], v2);
    let previous = NativeDeviceState::new(TYPE_ID, 2, v2).unwrap();
    assert_eq!(
        DEFINITION.migrate_state(&previous).unwrap().payload(),
        migrated.payload()
    );
    assert_eq!(
        &migrated.payload()[152..],
        &DEFINITION.default_state().unwrap().payload()[152..]
    );
    assert_eq!(migrated.output_gain_millidb(), -5000);
    assert_eq!(DEFINITION.migrate_state(&migrated).unwrap(), migrated);
    let mut invalid = bytes;
    invalid[0] = 2;
    assert_eq!(
        DEFINITION.migrate_state(&NativeDeviceState::new(TYPE_ID, 1, invalid).unwrap()),
        Err(Error::MalformedState)
    );
}

#[test]
fn shaped_amplitude_reaches_silence_while_key_is_held() {
    let mut state = DEFINITION.default_state().unwrap();
    for (id, value) in [
        (26, Value::Choice(0)),
        (39, Value::Float(0.001)),
        (40, Value::Float(0.)),
    ] {
        state = DEFINITION
            .patch_parameter(&state, ParameterId::from_static(id), value)
            .unwrap();
    }
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: TuningTable::neutral(),
        resources: &EMPTY,
    };
    let mut r = DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let mut out = [[0.; 2]; 256];
    r.process_block(
        &[Event::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 127,
        }],
        &mut out,
        &EMPTY,
    );
    assert!(out[..96].iter().any(|f| f[0].abs() > 0.001));
    assert!(out[144..].iter().all(|f| *f == [0.; 2]));
}

#[test]
fn linked_contours_edit_from_either_side_then_detach() {
    let mut state = DEFINITION.default_state().unwrap();
    for (id, value) in [
        (39, Value::Float(0.13)),
        (113, Value::Choice(1)),
        (86, Value::Float(0.75)),
        (113, Value::Choice(0)),
        (39, Value::Float(0.2)),
    ] {
        state = DEFINITION
            .patch_parameter(&state, ParameterId::from_static(id), value)
            .unwrap();
    }
    for (id, value) in [(39, 0.2), (76, 0.13), (49, 0.75), (86, 0.75)] {
        assert_eq!(
            DEFINITION
                .read_parameter(&state, ParameterId::from_static(id))
                .unwrap(),
            Value::Float(value)
        );
    }
}

#[test]
fn filters_are_independent_and_bypass_preserves_v3_sound() {
    let base = DEFINITION.default_state().unwrap();
    let v3 = NativeDeviceState::new(TYPE_ID, 3, base.payload()[..452].to_vec()).unwrap();
    assert_eq!(DEFINITION.migrate_state(&v3).unwrap(), base);
    let render = |changes: &[(u32, Value)]| {
        let mut state = base.clone();
        for &(id, value) in changes {
            state = DEFINITION
                .patch_parameter(&state, ParameterId::from_static(id), value)
                .unwrap();
        }
        let ctx = DevicePreparationContext {
            sample_rate: 48000,
            tuning: TuningTable::neutral(),
            resources: &EMPTY,
        };
        let mut r = DEFINITION
            .prepare_instrument(&state, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime();
        let mut out = [[0.; 2]; 512];
        r.process_block(
            &[Event::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 72,
                velocity: 127,
            }],
            &mut out,
            &EMPTY,
        );
        out
    };
    let dry = render(&[]);
    let a = render(&[(114, Value::Choice(1))]);
    let b = render(&[(120, Value::Choice(1))]);
    assert_ne!(dry, a);
    assert_ne!(dry, b);
    assert_ne!(a, b);
    assert_eq!(
        dry,
        render(&[(115, Value::Choice(16)), (121, Value::Choice(15))])
    );
}

#[test]
fn note_expression_targets_only_one_occurrence() {
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: TuningTable::neutral(),
        resources: &EMPTY,
    };
    let state = DEFINITION.default_state().unwrap();
    let factory = DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let render = |ids: &[u64], bend: bool| {
        let mut r = factory.create_runtime();
        let mut events = ids
            .iter()
            .map(|&id| Event::NoteOn {
                frame_offset: 0,
                occurrence_id: id,
                pitch: 57 + id as u8 * 5,
                velocity: 100,
            })
            .collect::<Vec<_>>();
        if bend {
            let occurrence_id = 1.try_into().unwrap();
            events.extend([
                Event::NotePitchBend {
                    frame_offset: 32,
                    occurrence_id,
                    cents: 700,
                },
                Event::NoteTimbre {
                    frame_offset: 33,
                    occurrence_id,
                    value: 100,
                },
                Event::NotePressure {
                    frame_offset: 34,
                    occurrence_id,
                    value: 127,
                },
            ]);
        }
        let mut frames = [[0.; 2]; 256];
        r.preflight_events(&events, frames.len(), &EMPTY).unwrap();
        r.process_block(&events, &mut frames, &EMPTY);
        frames
    };
    let both = render(&[1, 2], true);
    let unchanged = render(&[1, 2], false);
    assert_eq!(&both[..32], &unchanged[..32]);
    assert_ne!(&both[32..], &unchanged[32..]);
    let one = render(&[1], true);
    let two = render(&[2], false);
    for ((mix, x), y) in both.iter().zip(one).zip(two) {
        assert!((mix[0] - x[0] - y[0]).abs() < 1e-6);
    }
}

#[test]
fn matrix_roundtrips_and_cross_layer_changes_audio() {
    use super::matrix::Matrix;
    let base = DEFINITION.default_state().unwrap();
    let v4 = NativeDeviceState::new(TYPE_ID, 4, base.payload()[..500].to_vec()).unwrap();
    assert_eq!(DEFINITION.migrate_state(&v4).unwrap(), base);
    let mut old = v4.payload().to_vec();
    old[20..24].copy_from_slice(&0u32.to_le_bytes());
    let drone = DEFINITION
        .migrate_state(&NativeDeviceState::new(TYPE_ID, 4, old).unwrap())
        .unwrap();
    assert_eq!(
        DEFINITION
            .read_parameter(&drone, ParameterId::from_static(136))
            .unwrap(),
        Value::Float(69.)
    );
    assert!(size_of::<super::runtime::Factory>() <= 4096);
    let mut m = Matrix::read(&base).unwrap();
    assert!(m.set(0, 23, 14, 1.));
    assert!(!m.set(2, 23, 14, 0.));
    assert!(!m.set(0, 23, 14, f64::NAN));
    m.copy_to_other(0);
    assert_eq!(m.depth(1, 23, 14), Some(1.));
    m.clear(1);
    let state = m.write(&base).unwrap();
    assert_eq!(Matrix::read(&state).unwrap().depth(0, 23, 14), Some(1.));
    let state = DEFINITION
        .patch_parameter(&state, ParameterId::from_static(26), Value::Choice(0))
        .unwrap();
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: TuningTable::neutral(),
        resources: &EMPTY,
    };
    let mut r = DEFINITION
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime();
    let mut frames = [[0.; 2]; 512];
    r.process_block(
        &[Event::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 127,
        }],
        &mut frames,
        &EMPTY,
    );
    assert!(frames[100..].iter().all(|f| f[0] == 0.));
    assert!(frames[100..].iter().any(|f| f[1].abs() > 0.05));
    let mut bad = base.payload().to_vec();
    let len = bad.len();
    bad[len - 2..].copy_from_slice(&10001i16.to_le_bytes());
    assert_eq!(
        DEFINITION.migrate_state(
            &NativeDeviceState::new(TYPE_ID, DEFINITION.state_version(), bad).unwrap()
        ),
        Err(Error::MalformedState)
    );
}

#[test]
fn live_controls_only_sample_varying_lanes_and_preserve_fallback() {
    use super::device::{AUTOMATED, PARAMETERS};
    use std::cell::Cell;
    struct Controls {
        ids: [ParameterId; AUTOMATED],
        classify: bool,
        varying: bool,
        reads: Cell<usize>,
    }
    impl NativeParameterAutomation for Controls {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<Value> {
            self.reads.set(self.reads.get() + 1);
            if id == VOLUME && self.varying {
                return (32..80).contains(&offset).then_some(Value::Float(0.));
            }
            (id == ParameterId::from_static(8)).then_some(Value::Float(0.37))
        }
        fn classify_block_lanes(
            &self,
            _: usize,
            output: &mut [Option<Value>],
            flags: &mut [bool],
        ) -> Result<(), Error> {
            for ((id, slot), flag) in self.ids.iter().zip(output).zip(flags) {
                *flag = self.classify && !(*id == VOLUME && self.varying);
                if *flag {
                    *slot = self.value_at(*id, 0);
                }
            }
            Ok(())
        }
    }
    let ctx = DevicePreparationContext {
        sample_rate: 44_100,
        tuning: TuningTable::neutral(),
        resources: &EMPTY,
    };
    let prepared = DEFINITION
        .prepare_instrument(&DEFINITION.default_state().unwrap(), &ctx)
        .unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let run = |classify: bool, varying: bool| {
        let controls = Controls {
            ids: PARAMETERS.map(|d| d.id),
            classify,
            varying,
            reads: Cell::new(0),
        };
        let mut runtime = factory.create_runtime();
        let mut out = [[0.; 2]; 128];
        let mut targets = [None; AUTOMATED];
        let events = [Event::NoteOn {
            frame_offset: 4,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        }];
        let automation = runtime.parameter_automation().unwrap();
        automation
            .preflight(&events, 128, None, &[], &controls, &EMPTY)
            .unwrap();
        automation.process(&events, &mut out, None, &[], &controls, &EMPTY);
        automation.copy_targets(&mut targets).unwrap();
        (out, targets, controls.reads.get())
    };
    for varying in [false, true] {
        let (expected, targets, _) = run(false, varying);
        let (actual, final_targets, reads) = run(true, varying);
        assert_eq!(expected, actual);
        assert_eq!(targets, final_targets);
        assert!(actual[80..].iter().any(|frame| frame[0] != 0.));
        assert!(
            reads <= AUTOMATED + if varying { 128 } else { 0 },
            "{reads} parameter reads"
        );
    }
}

#[test]
fn dyadra_voice_controls_match_isolated_notes_in_both_stacked_layers() {
    use crate::voice_modulation_tests::assert_independent_notes;
    let mut patch = DEFINITION.default_state().unwrap();
    // Two strands per voice. Both layers use a running filter.
    for (id, value) in [
        (35, Value::Choice(1)),
        (2, Value::Float(0.9)),
        (15, Value::Float(0.9)),
        (114, Value::Choice(1)),
        (120, Value::Choice(1)),
    ] {
        patch = DEFINITION
            .patch_parameter(&patch, ParameterId::from_static(id), value)
            .unwrap();
    }
    for id in [
        8, 21, 9, 22, 4, 17, 5, 18, 2, 15, 3, 16, 10, 23, 116, 122, 117, 123, 118, 124,
    ] {
        assert_independent_notes(&DEFINITION, &patch, ParameterId::from_static(id));
    }
}

#[test]
fn dyadra_voice_controls_reset_on_legato_without_waking_a_disabled_layer_or_losing_bend() {
    const FINE: ParameterId = ParameterId::from_static(5);
    const LEVEL_B: ParameterId = ParameterId::from_static(21);
    struct PerNote(std::cell::Cell<usize>);
    impl NativeParameterAutomation for PerNote {
        fn parameter_ids(&self) -> &[ParameterId] {
            &[FINE, LEVEL_B]
        }
        fn value_at(&self, _: ParameterId, _: usize) -> Option<Value> {
            None
        }
        fn has_voice_modulation(&self) -> bool {
            true
        }
        fn voice_value_at(
            &self,
            id: ParameterId,
            offset: usize,
            voice: hex_lattice::ModulationVoice,
        ) -> Option<Value> {
            let (occurrence, start) = if offset < 31 { (1, 0) } else { (2, 31) };
            assert_eq!(voice.occurrence_id, occurrence);
            assert_eq!(voice.age_frames, (offset - start) as u64);
            self.0.set(self.0.get() + 1);
            Some(Value::Float(if id == FINE { 25. } else { 1. }))
        }
    }
    let mut patch = DEFINITION.default_state().unwrap();
    for (id, value) in [(26, 0), (34, 0), (35, 2), (36, 1)] {
        patch = DEFINITION
            .patch_parameter(&patch, ParameterId::from_static(id), Value::Choice(value))
            .unwrap();
    }
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: TuningTable::neutral(),
        resources: &EMPTY,
    };
    let make = |patch| {
        DEFINITION
            .prepare_instrument(patch, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime()
    };
    let mut subject = make(&patch);
    let mut reference = make(
        &DEFINITION
            .patch_parameter(&patch, FINE, Value::Float(25.))
            .unwrap(),
    );
    let events = [
        Event::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 57,
            velocity: 115,
        },
        Event::PitchBend {
            frame_offset: 7,
            value: 4096,
        },
        Event::NoteOn {
            frame_offset: 31,
            occurrence_id: 2,
            pitch: 69,
            velocity: 100,
        },
        Event::NotePitchBend {
            frame_offset: 42,
            occurrence_id: std::num::NonZeroU64::new(2).unwrap(),
            cents: 150,
        },
    ];
    let mut actual = [[0.; 2]; 96];
    let mut expected = actual;
    let controls = PerNote(std::cell::Cell::new(0));
    let lane = subject.parameter_automation().unwrap();
    lane.preflight(&events, actual.len(), None, &[], &controls, &EMPTY)
        .unwrap();
    lane.process(&events, &mut actual, None, &[], &controls, &EMPTY);
    reference.process_block(&events, &mut expected, &EMPTY);
    assert_eq!(controls.0.get(), 2 * actual.len());
    assert!(expected[42..].iter().any(|f| f[0].abs() > 1e-4));
    assert_eq!(actual, expected);
}
