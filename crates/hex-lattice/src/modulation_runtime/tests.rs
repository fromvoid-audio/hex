use super::*;
use crate::{ModulationRoute, ModulationSourceId, ModulationTarget, PreparedModulationSource};
use hex_lattice_contract::{
    ModulationOutputId, ParameterAccess, ParameterAutomation, ParameterChangeImpact,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSemantics, ParameterSmoothing, ParameterStepping,
    ParameterValue,
};

fn prepared(second_rate: f64) -> crate::PreparedModulationState {
    let id = ParameterId::from_static(1);
    let target = ModulationTarget {
        descriptor: ParameterDescriptor {
            id,
            label: hex_lattice_contract::ParameterLabel::from_static("test"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        },
        semantics: ParameterSemantics {
            access: ParameterAccess::ReadWrite,
            normalization: ParameterNormalization::Linear,
            stepping: ParameterStepping::Continuous,
            automation: ParameterAutomation::Unsupported,
            modulation: ParameterModulation::Unsupported,
            smoothing: ParameterSmoothing::None,
            change_impact: ParameterChangeImpact::ValueOnly,
        },
        base: ParameterValue::Float(0.5),
    };
    let routes = [
        ModulationRoute {
            source: 0,
            target: id,
            amount: 0.1,
            range: [-1.0, 1.0],
        },
        ModulationRoute {
            source: 1,
            target: id,
            amount: 0.1,
            range: [-1.0, 1.0],
        },
    ];
    let program = PreparedModulation::new(&[target], &routes, 2).unwrap();
    let sources = [
        PreparedModulationSource::free(
            ModulationSourceId::new(1).unwrap(),
            48_000.0,
            12_000.0,
            0.0,
        )
        .unwrap(),
        PreparedModulationSource::free(
            ModulationSourceId::new(2).unwrap(),
            48_000.0,
            second_rate,
            0.0,
        )
        .unwrap(),
    ];
    crate::PreparedModulationState::new(sources.to_vec(), program, 8).unwrap()
}

fn runtime(second_rate: f64) -> ModulationRuntime {
    prepared(second_rate).prepare().unwrap()
}

fn read(runtime: &mut ModulationRuntime, output: &mut [f32]) -> Result<(), Error> {
    runtime.render_chunk(output.len(), None, |block| {
        for (index, value) in output.iter_mut().enumerate() {
            let Some(ParameterValue::Float(v)) = block.value_at(ParameterId::from_static(1), index)
            else {
                return Err(Error::InvalidParameterValue);
            };
            *value = v;
        }
        Ok(())
    })
}

#[test]
fn refusal_and_retry_preserve_both_sources_and_handoff_rates() {
    let mut runtime = runtime(6_000.0);
    runtime.begin();
    let mut first = [0.0; 3];
    read(&mut runtime, &mut first).unwrap();
    assert!((first[0] - 0.5).abs() < 1e-6);
    assert!((first[1] - (0.6 + 0.1 * std::f32::consts::FRAC_1_SQRT_2)).abs() < 1e-6);
    assert!((first[2] - 0.6).abs() < 1e-6);
    assert!(
        runtime
            .render_chunk(1, None, |_| Err(Error::InvalidParameterValue))
            .is_err()
    );
    assert!(runtime.commit().is_err());
    runtime.begin();
    let mut retry = [0.0; 3];
    read(&mut runtime, &mut retry).unwrap();
    assert_eq!(retry, first);
    runtime.commit().unwrap();
    let mut replacement = self::runtime(12_000.0);
    replacement.inherit_committed(&runtime).unwrap();
    replacement.begin();
    let mut after = [0.0; 2];
    read(&mut replacement, &mut after).unwrap();
    assert!((after[0] - (0.4 + 0.1 * std::f32::consts::FRAC_1_SQRT_2)).abs() < 1e-6);
    assert!((after[1] - (0.5 - 0.1 * std::f32::consts::FRAC_1_SQRT_2)).abs() < 1e-6);
}

#[test]
fn two_outputs_of_one_source_keep_distinct_routes_and_committed_phase() {
    let fixture = prepared(6_000.0);
    let first_id = ParameterId::from_static(1);
    let second_id = ParameterId::from_static(2);
    let first = ModulationTarget {
        descriptor: fixture.program().descriptor(first_id).unwrap(),
        semantics: fixture.program().semantics(first_id).unwrap(),
        base: ParameterValue::Float(0.5),
    };
    let second = ModulationTarget {
        descriptor: ParameterDescriptor {
            id: second_id,
            ..first.descriptor
        },
        ..first
    };
    let route = |source, target| ModulationRoute {
        source,
        target,
        amount: 0.25,
        range: [-1.0, 1.0],
    };
    let program = PreparedModulation::new(
        &[first, second],
        &[route(0, first_id), route(1, second_id)],
        2,
    )
    .unwrap();
    let id = ModulationSourceId::new(u64::MAX).unwrap();
    let source = |phase| {
        PreparedModulationSource::free_with_waveform(
            id,
            48_000.0,
            12_000.0,
            phase,
            crate::LfoWaveform::Square,
        )
        .unwrap()
    };
    let right = ModulationOutputId::new(2).unwrap();
    let left_source = source(0.0);
    let right_source = source(0.25).with_output(right);
    assert!(ModulationSourceBank::new(&[left_source, left_source], 8).is_err());
    assert!(ModulationSourceBank::new(&[right_source, left_source], 8).is_err());
    let declaration =
        crate::PreparedModulationState::new(vec![left_source, right_source], program, 8).unwrap();
    let mut runtime = declaration.prepare().unwrap();
    let mut successor = declaration.prepare().unwrap();
    let verify = |runtime: &mut ModulationRuntime, expected: &[[f32; 2]]| {
        runtime
            .render_chunk(expected.len(), None, |block| {
                for (offset, [left, right]) in expected.iter().copied().enumerate() {
                    assert_eq!(
                        block.value_at(first_id, offset),
                        Some(ParameterValue::Float(left))
                    );
                    assert_eq!(
                        block.value_at(second_id, offset),
                        Some(ParameterValue::Float(right))
                    );
                }
                Ok(())
            })
            .unwrap();
    };
    let first = [[0.75, 0.75], [0.75, 0.25], [0.25, 0.25]];
    runtime.begin();
    verify(&mut runtime, &first);
    assert_eq!(runtime.bank.samples(id), Some([1.0, 1.0, -1.0].as_slice()));
    assert_eq!(
        runtime.bank.samples_for_output(id, right),
        Some([1.0, -1.0, -1.0].as_slice())
    );
    let meter = crate::DeviceMeter::default();
    runtime.rollback();
    assert!(runtime.commit_metered(Some(&meter)).is_err());
    assert_eq!(meter.modulation_sample(id, right), None);
    runtime.begin();
    let missing = source(0.0).with_output(ModulationOutputId::new(3).unwrap());
    assert_eq!(runtime.retarget(missing), Err(Error::InvalidId));
    verify(&mut runtime, &first);
    runtime.commit_metered(Some(&meter)).unwrap();
    assert_eq!(meter.modulation_sample(id, right), Some(-1.0));
    // Both samples are -1. Only the committed phase distinguishes the outputs.
    let phase = |output| meter.modulation_reading(id, output).unwrap().position;
    use crate::ModulationPosition::Phase;
    assert_eq!(phase(ModulationOutputId::MAIN), Some(Phase(0.5)));
    assert_eq!(phase(right), Some(Phase(0.75)));
    successor.inherit_committed(&runtime).unwrap();
    successor.begin();
    verify(&mut successor, &[[0.25, 0.75], [0.75, 0.75]]);
    assert_eq!(meter.modulation_sample(id, right), Some(-1.0));
    successor.commit_metered(Some(&meter)).unwrap();
    assert_eq!(meter.modulation_sample(id, right), Some(1.0));
    assert_eq!(phase(ModulationOutputId::MAIN), Some(Phase(0.0)));
    assert_eq!(phase(right), Some(Phase(0.25)));
    successor.begin();
    verify(&mut successor, &[[0.75, 0.25]]);
    successor.rollback();
    assert_eq!(phase(right), Some(Phase(0.25)));
    successor.begin();
    verify(&mut successor, &[[0.75, 0.25]]);
    successor.commit_metered(Some(&meter)).unwrap();
    assert_eq!(
        meter.modulation_sample(id, ModulationOutputId::MAIN),
        Some(1.0)
    );
    assert_eq!(meter.modulation_sample(id, right), Some(-1.0));
}

#[test]
fn two_math_inputs_follow_distinct_upstream_samples_and_reset_as_a_bank() {
    use crate::{LfoWaveform, ModulationMathOperation as Op, SourceModulationParameter};

    let fixture = prepared(6_000.0);
    let id = ParameterId::from_static(1);
    let target = ModulationTarget {
        descriptor: fixture.program().descriptor(id).unwrap(),
        semantics: fixture.program().semantics(id).unwrap(),
        base: ParameterValue::Float(0.5),
    };
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 1,
            target: id,
            amount: 0.25,
            range: [-1.0, 1.0],
        }],
        3,
    )
    .unwrap();
    let stable_id = |value| ModulationSourceId::new(value).unwrap();
    let square = |value, phase| {
        PreparedModulationSource::free_with_waveform(
            stable_id(value),
            48_000.0,
            12_000.0,
            phase,
            LfoWaveform::Square,
        )
        .unwrap()
    };
    let math =
        PreparedModulationSource::math(stable_id(2), 48_000, [0.0, 0.25], Op::Subtract).unwrap();
    let incoming = [
        crate::SourceModulationRoute {
            source: 2,
            target: 1,
            parameter: SourceModulationParameter::MathB,
            amount: 0.125,
            range: [-1.0, 1.0],
        },
        crate::SourceModulationRoute {
            source: 0,
            target: 1,
            parameter: SourceModulationParameter::MathA,
            amount: 0.25,
            range: [-1.0, 1.0],
        },
    ];
    let sources = vec![square(1, 0.0), math, square(3, 0.25)];
    let mut invalid = incoming;
    invalid[0].parameter = SourceModulationParameter::MacroValue;
    assert!(
        crate::PreparedModulationState::with_source_routes(
            sources.clone(),
            program.clone(),
            8,
            &invalid,
        )
        .is_err()
    );
    let declaration =
        crate::PreparedModulationState::with_source_routes(sources, program, 8, &incoming).unwrap();
    let mut runtime = declaration.prepare().unwrap();
    let check = |runtime: &mut ModulationRuntime, expected: &[f32]| {
        runtime
            .render_chunk(expected.len(), None, |block| {
                for (offset, &sample) in expected.iter().enumerate() {
                    assert_eq!(
                        block.value_at(id, offset),
                        Some(ParameterValue::Float(sample))
                    );
                }
                Ok(())
            })
            .unwrap();
    };
    runtime.begin();
    check(&mut runtime, &[0.5, 0.625, 0.375]);
    runtime.rollback();
    runtime.begin();
    check(&mut runtime, &[0.5, 0.625, 0.375]);
    runtime.commit().unwrap();
    let mut next = declaration.prepare().unwrap();
    next.inherit_committed(&runtime).unwrap();
    next.begin();
    check(&mut next, &[0.25, 0.5, 0.625]);
    next.commit().unwrap();
    next.reset_all();
    next.begin();
    check(&mut next, &[0.5, 0.625, 0.375, 0.25]);
    next.commit().unwrap();
}

#[test]
fn three_mix_inputs_follow_distinct_samples_across_splits_and_reset() {
    use crate::{LfoWaveform, SourceModulationParameter, SourceModulationRoute};

    let fixture = prepared(6_000.0);
    let id = ParameterId::from_static(1);
    let target = ModulationTarget {
        descriptor: fixture.program().descriptor(id).unwrap(),
        semantics: fixture.program().semantics(id).unwrap(),
        base: ParameterValue::Float(0.5),
    };
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 1,
            target: id,
            amount: 0.25,
            range: [-1.0, 1.0],
        }],
        4,
    )
    .unwrap();
    let stable_id = |value| ModulationSourceId::new(value).unwrap();
    let square = |value, phase| {
        PreparedModulationSource::free_with_waveform(
            stable_id(value),
            48_000.0,
            12_000.0,
            phase,
            LfoWaveform::Square,
        )
        .unwrap()
    };
    let mix = PreparedModulationSource::mix(stable_id(2), 48_000, [-0.25, 0.5], 0.5).unwrap();
    let sources = vec![square(1, 0.0), mix, square(3, 0.25), square(4, 0.5)];
    let incoming = [
        (3, SourceModulationParameter::MixBlend, 0.25),
        (0, SourceModulationParameter::MixA, 0.5),
        (2, SourceModulationParameter::MixB, 0.25),
    ]
    .map(|(source, parameter, amount)| SourceModulationRoute {
        source,
        target: 1,
        parameter,
        amount,
        range: [-1.0, 1.0],
    });
    let mut invalid = incoming;
    invalid[1].parameter = SourceModulationParameter::MathA;
    assert!(
        crate::PreparedModulationState::with_source_routes(
            sources.clone(),
            program.clone(),
            8,
            &invalid,
        )
        .is_err()
    );
    let declaration =
        crate::PreparedModulationState::with_source_routes(sources, program, 8, &incoming).unwrap();
    let mut runtime = declaration.prepare().unwrap();
    let expected = [0.703125, 0.640625, 0.4375, 0.625];
    let check = |runtime: &mut ModulationRuntime, expected: &[f32]| {
        runtime.begin();
        runtime
            .render_chunk(expected.len(), None, |block| {
                for (offset, &sample) in expected.iter().enumerate() {
                    assert_eq!(
                        block.value_at(id, offset),
                        Some(ParameterValue::Float(sample))
                    );
                }
                Ok(())
            })
            .unwrap();
        runtime.commit().unwrap();
    };
    check(&mut runtime, &expected[..3]);
    let mut successor = declaration.prepare().unwrap();
    successor.inherit_committed(&runtime).unwrap();
    check(&mut successor, &expected[3..]);
    check(&mut successor, &expected);
    successor.reset_all();
    check(&mut successor, &expected);
}

#[test]
fn note_counter_follows_sample_offsets_and_transaction_custody() {
    use crate::NativeInstrumentExpression;
    use std::num::NonZeroU64;

    let fixture = prepared(6_000.0);
    let id = ParameterId::from_static(1);
    let target = ModulationTarget {
        descriptor: fixture.program().descriptor(id).unwrap(),
        semantics: fixture.program().semantics(id).unwrap(),
        base: ParameterValue::Float(0.5),
    };
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: id,
            amount: 0.5,
            range: [-1.0, 1.0],
        }],
        1,
    )
    .unwrap();
    let counter = PreparedModulationSource::note_counter(
        ModulationSourceId::new(1).unwrap(),
        48_000,
        5,
        2,
        true,
    )
    .unwrap();
    let declaration = crate::PreparedModulationState::new(vec![counter], program, 8).unwrap();
    let mut runtime = declaration.prepare().unwrap();
    let onset = |frame_offset, occurrence_id| NativeInstrumentEvent::NoteOn {
        frame_offset,
        occurrence_id,
        pitch: 60,
        velocity: 100,
    };
    let first = [
        NativeInstrumentEvent::Expression {
            frame_offset: 0,
            expression: NativeInstrumentExpression::ModWheel(64),
        },
        onset(0, 1),
        onset(0, 2),
        NativeInstrumentEvent::NotePressure {
            frame_offset: 1,
            occurrence_id: NonZeroU64::new(1).unwrap(),
            value: 32,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 2,
            occurrence_id: 1,
        },
    ];
    let second = [onset(0, 3), onset(2, 4)];
    let check = |runtime: &mut ModulationRuntime, events, expected: &[f32]| {
        runtime
            .render_instrument_chunk(expected.len(), None, None, events, |block| {
                for (offset, &sample) in expected.iter().enumerate() {
                    assert_eq!(
                        block.value_at(id, offset),
                        Some(ParameterValue::Float(sample))
                    );
                }
                Ok(())
            })
            .unwrap();
    };
    runtime.begin();
    assert!(runtime.render_chunk(3, None, |_| Ok(())).is_err());
    for invalid in [
        &[onset(3, 1)][..],
        &[onset(1, 1), onset(0, 2)],
        &[onset(0, 1); 513],
    ] {
        assert!(
            runtime
                .render_instrument_chunk(3, None, None, invalid, |_| Ok(()))
                .is_err()
        );
    }
    check(&mut runtime, &first, &[1.0; 3]);
    runtime.rollback();
    runtime.begin();
    check(&mut runtime, &first, &[1.0; 3]);
    let meter = crate::DeviceMeter::default();
    runtime.commit_metered(Some(&meter)).unwrap();
    let reading = meter
        .modulation_reading(
            ModulationSourceId::new(1).unwrap(),
            ModulationOutputId::MAIN,
        )
        .unwrap();
    assert_eq!(reading.position, Some(crate::ModulationPosition::Step(4)));
    let mut successor = declaration.prepare().unwrap();
    successor.inherit_committed(&runtime).unwrap();
    successor.begin();
    check(&mut successor, &second, &[0.25, 0.25, 0.75]);
    successor.commit().unwrap();
    successor.reset_all();
    successor.begin();
    check(&mut successor, &[], &[0.0; 2]);
    let combined = [
        first[0],
        first[1],
        first[2],
        first[3],
        first[4],
        onset(3, 3),
        onset(5, 4),
    ];
    check(
        &mut successor,
        &combined,
        &[1.0, 1.0, 1.0, 0.25, 0.25, 0.75],
    );
    successor.commit().unwrap();
}

#[test]
fn note_ramp_loops_at_the_declared_period_and_preserves_transaction_history() {
    use crate::ModulationRampCurve;

    let fixture = prepared(6_000.0);
    let id = ParameterId::from_static(1);
    let target = ModulationTarget {
        descriptor: fixture.program().descriptor(id).unwrap(),
        semantics: fixture.program().semantics(id).unwrap(),
        base: ParameterValue::Float(0.5),
    };
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: id,
            amount: 0.5,
            range: [-1.0, 1.0],
        }],
        1,
    )
    .unwrap();
    let source = ModulationSourceId::new(1).unwrap();
    for frames in [0, 60 * 48_000 + 1] {
        assert!(
            PreparedModulationSource::note_ramp(
                source,
                48_000,
                frames,
                ModulationRampCurve::Linear,
                false,
                false,
            )
            .is_err()
        );
    }
    let ramp = PreparedModulationSource::note_ramp(
        source,
        48_000,
        4,
        ModulationRampCurve::EaseIn,
        true,
        true,
    )
    .unwrap();
    let declaration = crate::PreparedModulationState::new(vec![ramp], program, 8).unwrap();
    let mut runtime = declaration.prepare().unwrap();
    let onset = |occurrence_id| NativeInstrumentEvent::NoteOn {
        frame_offset: 1,
        occurrence_id,
        pitch: 60,
        velocity: 100,
    };
    let first = [
        onset(1),
        onset(2),
        NativeInstrumentEvent::NoteOff {
            frame_offset: 2,
            occurrence_id: 1,
        },
    ];
    let check = |runtime: &mut ModulationRuntime, events, expected: &[f32]| {
        runtime
            .render_instrument_chunk(expected.len(), None, None, events, |block| {
                for (offset, &sample) in expected.iter().enumerate() {
                    assert_eq!(
                        block.value_at(id, offset),
                        Some(ParameterValue::Float(sample))
                    );
                }
                Ok(())
            })
            .unwrap();
    };
    runtime.begin();
    check(&mut runtime, &first, &[0.5, 1.0, 0.96875, 0.875]);
    runtime.rollback();
    runtime.begin();
    check(&mut runtime, &first, &[0.5, 1.0, 0.96875, 0.875]);
    let meter = crate::DeviceMeter::default();
    runtime.commit_metered(Some(&meter)).unwrap();
    let reading = meter
        .modulation_reading(
            ModulationSourceId::new(1).unwrap(),
            ModulationOutputId::MAIN,
        )
        .unwrap();
    assert_eq!(
        reading.position,
        Some(crate::ModulationPosition::Phase(0.5))
    );
    let mut next = declaration.prepare().unwrap();
    next.inherit_committed(&runtime).unwrap();
    next.begin();
    check(&mut next, &[], &[0.71875, 1.0, 0.96875]);
    next.commit().unwrap();
    next.reset_all();
    next.begin();
    check(&mut next, &[], &[0.5; 2]);
    check(
        &mut next,
        &first,
        &[0.5, 1.0, 0.96875, 0.875, 0.71875, 1.0, 0.96875],
    );
    next.commit().unwrap();
}

#[test]
fn ahd_release_keeps_its_envelope_across_graph_transactions() {
    use crate::ModulationRampCurve::Linear;

    let fixture = prepared(6_000.0);
    let id = ParameterId::from_static(1);
    let target = ModulationTarget {
        descriptor: fixture.program().descriptor(id).unwrap(),
        semantics: fixture.program().semantics(id).unwrap(),
        base: ParameterValue::Float(0.5),
    };
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: id,
            amount: 0.5,
            range: [-1.0, 1.0],
        }],
        1,
    )
    .unwrap();
    let source = ModulationSourceId::new(1).unwrap();
    for durations in [[0; 3], [60 * 48_000 + 1, 1, 0]] {
        assert!(
            PreparedModulationSource::ahd_on_release(source, 48_000, durations, [Linear; 2], true)
                .is_err()
        );
    }
    let ahd =
        PreparedModulationSource::ahd_on_release(source, 48_000, [2, 1, 2], [Linear; 2], true)
            .unwrap();
    let declaration = crate::PreparedModulationState::new(vec![ahd], program, 8).unwrap();
    let mut runtime = declaration.prepare().unwrap();
    let first = [NativeInstrumentEvent::NoteOff {
        frame_offset: 1,
        occurrence_id: 1,
    }];
    let check = |runtime: &mut ModulationRuntime, events, expected: &[f32]| {
        runtime
            .render_instrument_chunk(expected.len(), None, None, events, |block| {
                for (offset, &sample) in expected.iter().enumerate() {
                    assert_eq!(
                        block.value_at(id, offset),
                        Some(ParameterValue::Float(sample))
                    );
                }
                Ok(())
            })
            .unwrap();
    };
    runtime.begin();
    check(&mut runtime, &first, &[0.5, 0.5, 0.75]);
    runtime.rollback();
    runtime.begin();
    check(&mut runtime, &first, &[0.5, 0.5, 0.75]);
    let meter = crate::DeviceMeter::default();
    runtime.commit_metered(Some(&meter)).unwrap();
    let reading = meter
        .modulation_reading(
            ModulationSourceId::new(1).unwrap(),
            ModulationOutputId::MAIN,
        )
        .unwrap();
    assert_eq!(
        reading.position,
        Some(crate::ModulationPosition::Attack(0.5))
    );
    let mut next = declaration.prepare().unwrap();
    next.inherit_committed(&runtime).unwrap();
    next.begin();
    check(&mut next, &[], &[1.0, 1.0, 0.75, 0.5]);
    next.commit().unwrap();
    next.reset_all();
    next.begin();
    check(&mut next, &[], &[0.5; 2]);
    check(&mut next, &first, &[0.5, 0.5, 0.75, 1.0, 1.0, 0.75, 0.5]);
    next.commit().unwrap();
}

#[test]
fn adsr_tracks_overlapping_notes_and_transactional_gate_history() {
    let fixture = prepared(6_000.0);
    let id = ParameterId::from_static(1);
    let target = ModulationTarget {
        descriptor: fixture.program().descriptor(id).unwrap(),
        semantics: fixture.program().semantics(id).unwrap(),
        base: ParameterValue::Float(0.5),
    };
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: id,
            amount: 0.5,
            range: [-1.0, 1.0],
        }],
        1,
    )
    .unwrap();
    let stable_id = ModulationSourceId::new(1).unwrap();
    assert!(PreparedModulationSource::adsr(stable_id, 48_000, [0; 3], f32::NAN, false).is_err());
    let on = |frame_offset, occurrence_id| NativeInstrumentEvent::NoteOn {
        frame_offset,
        occurrence_id,
        pitch: 60,
        velocity: 100,
    };
    let off = |frame_offset, occurrence_id| NativeInstrumentEvent::NoteOff {
        frame_offset,
        occurrence_id,
    };
    let check =
        |runtime: &mut ModulationRuntime, events: &[NativeInstrumentEvent], expected: &[f32]| {
            runtime
                .render_instrument_chunk(expected.len(), None, None, events, |block| {
                    for (offset, &sample) in expected.iter().enumerate() {
                        assert_eq!(
                            block.value_at(id, offset),
                            Some(ParameterValue::Float(sample))
                        );
                    }
                    Ok(())
                })
                .unwrap();
        };
    for (single, expected) in [
        (true, [0.5, 0.75, 1.0, 0.875, 0.75, 0.75, 0.75, 0.625, 0.5]),
        (false, [0.5, 0.75, 1.0, 1.0, 1.0, 1.0, 1.0, 0.75, 0.5]),
    ] {
        let adsr = PreparedModulationSource::adsr(stable_id, 48_000, [2; 3], 0.5, single).unwrap();
        let declaration =
            crate::PreparedModulationState::new(vec![adsr], program.clone(), 16).unwrap();
        let mut runtime = declaration.prepare().unwrap();
        assert!(
            runtime.heap_storage_bytes().unwrap()
                <= declaration.quoted_runtime_heap_bytes().unwrap()
        );
        runtime.begin();
        check(&mut runtime, &[on(0, 1), on(3, 2)], &expected[..4]);
        runtime.rollback();
        runtime.begin();
        check(&mut runtime, &[on(0, 1), on(3, 2)], &expected[..4]);
        let meter = crate::DeviceMeter::default();
        runtime.commit_metered(Some(&meter)).unwrap();
        let reading = meter
            .modulation_reading(
                ModulationSourceId::new(1).unwrap(),
                ModulationOutputId::MAIN,
            )
            .unwrap();
        assert_eq!(
            reading.position,
            Some(if single {
                crate::ModulationPosition::Decay(0.5)
            } else {
                crate::ModulationPosition::Attack(0.)
            })
        );
        let mut next = declaration.prepare().unwrap();
        next.inherit_committed(&runtime).unwrap();
        next.begin();
        check(&mut next, &[off(1, 1), off(2, 2)], &expected[4..]);
        next.commit().unwrap();
        next.reset_all();
        next.begin();
        check(&mut next, &[off(0, 1)], &[0.5; 2]);
        check(
            &mut next,
            &[on(0, 1), on(3, 2), off(5, 1), off(6, 2)],
            &expected,
        );
        next.commit().unwrap();
    }
}

#[test]
fn oversized_chunks_and_mismatched_inventory_are_refused() {
    let mut current = runtime(6_000.0);
    assert_eq!(current.chunk_frames(), 8);
    current.begin();
    assert!(current.render_chunk(9, None, |_| Ok(())).is_err());
    let mut output = [0.0; 1];
    read(&mut current, &mut output).unwrap();
    assert_eq!(output[0], 0.5);
    let second = ModulationSourceId::new(2).unwrap();
    let faster = PreparedModulationSource::free(second, 48_000.0, 12_000.0, 0.0).unwrap();
    current.retarget(faster).unwrap();
    read(&mut current, &mut output).unwrap();
    assert!((output[0] - (0.6 + 0.1 * std::f32::consts::FRAC_1_SQRT_2)).abs() < 1e-6);
    current.rollback();
    current
        .reset(ModulationSourceId::new(1).unwrap(), 0.25)
        .unwrap();
    current.begin();
    read(&mut current, &mut output).unwrap();
    assert!((output[0] - 0.6).abs() < 1e-6);
    let empty = ModulationSourceBank::new(&[], 8).unwrap();
    let two_sources = PreparedModulation::new(&[], &[], 2).unwrap();
    assert!(ModulationRuntime::new(empty, two_sources).is_err());
}

#[test]
fn exposed_chunk_limit_allows_a_long_segment_without_phase_gaps() {
    let mut current = runtime(6_000.0);
    let mut output = [0.0; 19];
    let limit = current.chunk_frames();
    current.begin();
    for chunk in output.chunks_mut(limit) {
        read(&mut current, chunk).unwrap();
    }
    current.commit().unwrap();
    for (frame, actual) in output.into_iter().enumerate() {
        let phase = frame as f32 * std::f32::consts::TAU;
        let expected = 0.5 + 0.1 * ((phase / 4.0).sin() + (phase / 8.0).sin());
        assert!((actual - expected).abs() < 1e-6);
    }
}
#[test]
fn one_prepared_declaration_builds_independent_source_transactions() {
    let prepared = prepared(6_000.0);
    let mut first = prepared.prepare().unwrap();
    let mut second = prepared.prepare().unwrap();
    assert!(prepared.storage_bytes().unwrap() > std::mem::size_of_val(&prepared));
    assert_eq!(
        prepared.program().parameter_ids(),
        &[ParameterId::from_static(1)]
    );
    first.begin();
    let mut advanced = [0.0; 3];
    read(&mut first, &mut advanced).unwrap();
    first.commit().unwrap();
    second.begin();
    let mut fresh = [0.0; 3];
    read(&mut second, &mut fresh).unwrap();
    assert_eq!(advanced, fresh);
    assert!(
        crate::PreparedModulationState::new(
            Vec::new(),
            PreparedModulation::new(&[], &[], 1).unwrap(),
            8
        )
        .is_err()
    );
    let retained_capacity = crate::prepared_modulation::MAX_PREPARED_MODULATION_BYTES
        / std::mem::size_of::<PreparedModulationSource>()
        + 1;
    let empty_with_capacity = Vec::with_capacity(retained_capacity);
    assert!(
        crate::PreparedModulationState::new(
            empty_with_capacity,
            PreparedModulation::new(&[], &[], 0).unwrap(),
            8
        )
        .is_err()
    );
}

#[test]
fn overlapping_note_routes_compose_before_clipping_without_changing_shared_reads() {
    struct Base([ParameterId; 1]);
    impl NativeParameterAutomation for Base {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.0
        }
        fn value_at(&self, _: ParameterId, offset: usize) -> Option<ParameterValue> {
            (offset == 1).then_some(ParameterValue::Float(0.9))
        }
    }

    let id = ParameterId::from_static(1);
    let fixture = prepared(6000.);
    let target = ModulationTarget {
        descriptor: fixture.program().descriptor(id).unwrap(),
        semantics: fixture.program().semantics(id).unwrap(),
        base: ParameterValue::Float(0.5),
    };
    let route = |source, amount| ModulationRoute {
        source,
        target: id,
        amount,
        range: [-1., 1.],
    };
    let program = PreparedModulation::new(&[target], &[route(0, -0.5), route(1, 0.5)], 2).unwrap();
    let oscillator =
        PreparedModulationSource::free(ModulationSourceId::new(1).unwrap(), 48_000., 12_000., 0.)
            .unwrap()
            .with_lfo_trigger(crate::LfoTrigger::Note)
            .unwrap()
            .with_per_voice()
            .unwrap();
    let constant =
        PreparedModulationSource::macro_value(ModulationSourceId::new(2).unwrap(), 48_000, 0.5)
            .unwrap();
    let mut runtime = crate::PreparedModulationState::new(vec![oscillator, constant], program, 8)
        .unwrap()
        .prepare()
        .unwrap();
    let on = |frame_offset, occurrence_id| NativeInstrumentEvent::NoteOn {
        frame_offset,
        occurrence_id,
        pitch: 60,
        velocity: 127,
    };
    let events = [on(0, 3), on(1, 4)];
    let render = |runtime: &mut ModulationRuntime| {
        runtime.begin();
        runtime
            .render_instrument_chunk(4, Some(&Base([id])), None, &events, |block| {
                assert!(block.has_voice_modulation());
                let at = |occurrence_id, age_frames| {
                    let Some(ParameterValue::Float(value)) = block.voice_value_at(
                        id,
                        1,
                        crate::ModulationVoice {
                            occurrence_id,
                            age_frames,
                            clock: Default::default(),
                        },
                    ) else {
                        panic!("missing parameter");
                    };
                    value
                };
                assert_eq!(at(4, 0), 1.);
                assert!((at(3, 1) - 0.65).abs() < 1e-6, "older note {}", at(3, 1));
                assert_eq!(block.value_at(id, 1), Some(ParameterValue::Float(1.)));
                Ok(())
            })
            .unwrap();
    };
    render(&mut runtime);
    runtime.rollback();
    render(&mut runtime);
    runtime.commit().unwrap();
}

#[test]
fn voice_time_integrates_tempo_and_fallback_while_random_holds_each_occurrence() {
    use crate::{LfoTrigger, ModulationVoice, RandomTrigger, VoiceModulationClock};
    let tempo =
        PreparedModulationSource::tempo(ModulationSourceId::new(1).unwrap(), 48_000., 60., 1., 0.)
            .unwrap()
            .with_lfo_trigger(LfoTrigger::Note)
            .unwrap()
            .with_per_voice()
            .unwrap();
    let random =
        PreparedModulationSource::random_hold(ModulationSourceId::new(2).unwrap(), 48_000, 13, 0.)
            .unwrap()
            .with_random_shape(0., true, RandomTrigger::Note)
            .unwrap()
            .with_per_voice()
            .unwrap();
    let mut runtime =
        crate::PreparedModulationState::new(vec![tempo, random], prepared(1.).program().clone(), 8)
            .unwrap()
            .prepare()
            .unwrap();
    let id = ParameterId::from_static(1);
    let mut clock = VoiceModulationClock::default();
    for tempo in [Some(120_000_000), Some(60_000_000), None] {
        for _ in 0..3000 {
            clock.advance(tempo);
        }
    }
    let old = ModulationVoice {
        occurrence_id: 7,
        age_frames: 9000,
        clock,
    };
    let new = ModulationVoice {
        occurrence_id: 8,
        age_frames: 0,
        clock: Default::default(),
    };
    let random_value = |occurrence| {
        let mut reference = hex_dsp::RandomHold::new(13, 48_000, 0.).unwrap();
        reference.shape(0., true).unwrap();
        reference.note_on(occurrence);
        reference.next_sample()
    };
    assert_ne!(random_value(7), random_value(8));
    let on = |occurrence_id| NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id,
        pitch: 60,
        velocity: 127,
    };
    for (events, voice, expected) in [
        (
            &[on(7)][..],
            ModulationVoice {
                occurrence_id: 7,
                ..new
            },
            0.5 + 0.1 * random_value(7),
        ),
        (&[on(8)][..], new, 0.5 + 0.1 * random_value(8)),
        (&[][..], old, 0.6 + 0.1 * random_value(7)),
    ] {
        runtime.begin();
        runtime
            .render_instrument_chunk(1, None, None, events, |block| {
                let Some(ParameterValue::Float(actual)) = block.voice_value_at(id, 0, voice) else {
                    panic!("missing voice")
                };
                assert!((actual - expected).abs() < 1e-6);
                assert_eq!(block.voice_value_at(id, 1, voice), None);
                assert_eq!(
                    block.voice_value_at(
                        id,
                        0,
                        ModulationVoice {
                            age_frames: 0,
                            ..old
                        }
                    ),
                    None
                );
                Ok(())
            })
            .unwrap();
        runtime.commit().unwrap();
    }
}

#[test]
fn only_note_oscillators_without_shared_rate_routes_support_voice_mode() {
    use crate::{LfoTrigger, SourceModulationParameter, SourceModulationRoute};
    let first = ModulationSourceId::new(1).unwrap();
    let second = ModulationSourceId::new(2).unwrap();
    let lfo = PreparedModulationSource::free(first, 48_000., 9., 0.).unwrap();
    assert!(lfo.with_per_voice().is_err());
    let local = lfo
        .with_lfo_trigger(LfoTrigger::RandomNote)
        .unwrap()
        .with_per_voice()
        .unwrap();
    assert!(local.with_lfo_trigger(LfoTrigger::Song).is_err());
    let shared = PreparedModulationSource::free(second, 48_000., 7., 0.).unwrap();
    let route = |source, target| SourceModulationRoute {
        source,
        target,
        amount: 0.2,
        range: [-1., 1.],
        parameter: SourceModulationParameter::FreeLfoRate,
    };
    for link in [route(0, 1), route(1, 0)] {
        assert!(
            crate::PreparedModulationState::with_source_routes(
                vec![local, shared],
                prepared(1.).program().clone(),
                8,
                &[link],
            )
            .is_err()
        );
        assert!(
            crate::PreparedModulationState::with_source_routes(
                vec![lfo, shared],
                prepared(1.).program().clone(),
                8,
                &[link],
            )
            .is_ok()
        );
    }
    let mut bank = ModulationSourceBank::new(&[local], 8).unwrap();
    bank.begin();
    assert!(bank.retarget(lfo).is_err());
}
