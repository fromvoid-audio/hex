use super::*;
use hex_lattice_contract::{
    ParameterAutomation, ParameterKind, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSmoothing,
};

fn target(id: u32, base: f32) -> ModulationTarget {
    ModulationTarget {
        descriptor: ParameterDescriptor {
            id: ParameterId::from_static(id),
            label: hex_lattice_contract::ParameterLabel::from_static("test"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 10.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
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
        base: ParameterValue::Float(base),
    }
}
#[test]
fn maps_source_range_before_applying_negative_depth() {
    let target = target(1, 8.0);
    let id = target.descriptor.id;
    let routes = [ModulationRoute {
        source: 0,
        target: id,
        amount: -0.4,
        range: [0.0, 1.0],
    }];
    let program = PreparedModulation::new(&[target], &routes, 1).unwrap();
    let input = [-1.0, 0.0, 1.0];
    let samples: [&[f32]; 1] = [&input];
    let block = program.block(None, &samples, input.len()).unwrap();
    for (offset, expected) in [8.0, 6.0, 4.0].into_iter().enumerate() {
        let Some(ParameterValue::Float(value)) = block.value_at(id, offset) else {
            panic!("missing composed parameter");
        };
        assert!((value - expected).abs() < 1e-6);
    }
}

struct Upstream {
    ids: [ParameterId; 1],
}
impl NativeParameterAutomation for Upstream {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, _: ParameterId, offset: usize) -> Option<ParameterValue> {
        (offset == 1).then_some(ParameterValue::Float(8.0))
    }
}
#[test]
fn many_routes_compose_after_automation_and_keep_base_unchanged() {
    let targets = [target(1, 5.0), target(2, 4.0)];
    let routes = [
        ModulationRoute {
            source: 0,
            target: targets[0].descriptor.id,
            amount: 0.5,
            range: [-1.0, 1.0],
        },
        ModulationRoute {
            source: 1,
            target: targets[0].descriptor.id,
            amount: -0.25,
            range: [-1.0, 1.0],
        },
        ModulationRoute {
            source: 0,
            target: targets[1].descriptor.id,
            amount: 0.25,
            range: [-1.0, 1.0],
        },
    ];
    let program = PreparedModulation::new(&targets, &routes, 2).unwrap();
    assert!(program.storage_bytes().unwrap() > 0);
    assert_eq!(
        program.parameter_ids(),
        &[targets[0].descriptor.id, targets[1].descriptor.id]
    );
    assert_eq!(
        program.descriptor(targets[0].descriptor.id),
        Some(targets[0].descriptor)
    );
    assert_eq!(program.descriptor(ParameterId::from_static(3)), None);
    assert_eq!(
        program.semantics(targets[0].descriptor.id),
        Some(targets[0].semantics)
    );
    assert_eq!(program.semantics(ParameterId::from_static(3)), None);
    assert_eq!(program.source_count(), 2);
    let a = [0.0, 1.0, -1.0];
    let b = [0.0, -1.0, 1.0];
    let samples = [&a[..], &b[..]];
    let upstream = Upstream {
        ids: [targets[0].descriptor.id],
    };
    let block = program.block(Some(&upstream), &samples, 3).unwrap();
    for (offset, expected) in [[5.0, 4.0], [10.0, 6.5], [0.0, 1.5]]
        .into_iter()
        .enumerate()
    {
        let mut output = [None; 2];
        block.values_at(offset, &mut output).unwrap();
        for (actual, expected) in output.into_iter().zip(expected) {
            let Some(ParameterValue::Float(actual)) = actual else {
                panic!("expected scalar")
            };
            assert!((actual - expected).abs() < 1e-5);
        }
    }
    assert_eq!(targets[0].base, ParameterValue::Float(5.0));
    assert_eq!(block.value_at(targets[0].descriptor.id, 3), None);
}
#[test]
fn structural_automation_preserves_its_values_beside_a_mapped_scalar() {
    struct StructuralLane([ParameterId; 1]);
    impl NativeParameterAutomation for StructuralLane {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.0
        }

        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            (id == self.0[0] && offset == 1).then_some(ParameterValue::Choice(2))
        }
    }

    let scalar = target(1, 5.0);
    let mut layout = target(2, 0.0);
    layout.descriptor.kind = ParameterKind::Choice {
        labels: &["short", "medium", "long"],
    };
    layout.descriptor.default = ParameterValue::Choice(1);
    layout.base = layout.descriptor.default;
    layout.semantics = ParameterSemantics {
        normalization: ParameterNormalization::Discrete,
        stepping: ParameterStepping::Choice,
        automation: ParameterAutomation::DeviceArrangementEnvelope,
        modulation: ParameterModulation::Unsupported,
        change_impact: ParameterChangeImpact::Structural,
        ..layout.semantics
    };
    let route = ModulationRoute {
        source: 0,
        target: scalar.descriptor.id,
        amount: 0.25,
        range: [-1.0, 1.0],
    };
    let program = PreparedModulation::new(&[scalar, layout], &[route], 1).unwrap();
    let upstream = StructuralLane([layout.descriptor.id]);
    let samples: [&[f32]; 1] = [&[-1.0, 1.0, 0.0]];
    let block = program.block(Some(&upstream), &samples, 3).unwrap();
    for (offset, (gain, choice)) in [(2.5, 1), (7.5, 2), (5.0, 1)].into_iter().enumerate() {
        let mut values = [None; 2];
        block.values_at(offset, &mut values).unwrap();
        assert_eq!(
            values,
            [
                Some(ParameterValue::Float(gain)),
                Some(ParameterValue::Choice(choice))
            ]
        );
    }
    assert!(!block.has_sample_rate_modulation(layout.descriptor.id));
    let invalid = ModulationRoute {
        target: layout.descriptor.id,
        ..route
    };
    assert!(PreparedModulation::new(&[scalar, layout], &[invalid], 1).is_err());
    layout.semantics.modulation = ParameterModulation::SampleRate;
    assert!(PreparedModulation::new(&[scalar, layout], &[route], 1).is_err());
}

#[test]
fn invalid_program_and_sample_blocks_are_rejected() {
    let t = target(1, 5.0);
    assert!(PreparedModulation::new(&[t, t], &[], 0).is_err());
    let mut read_only = t;
    read_only.semantics.access = ParameterAccess::ReadOnly;
    assert!(PreparedModulation::new(&[read_only], &[], 0).is_err());
    let mut structural = t;
    structural.semantics.change_impact = ParameterChangeImpact::Structural;
    assert!(PreparedModulation::new(&[structural], &[], 0).is_err());
    let mut unspecified = t;
    unspecified.semantics.stepping = ParameterStepping::Unspecified;
    assert!(PreparedModulation::new(&[unspecified], &[], 0).is_err());
    assert!(
        PreparedModulation::new(
            &[t],
            &[ModulationRoute {
                source: 0,
                target: t.descriptor.id,
                amount: f32::NAN,
                range: [-1.0, 1.0],
            }],
            1
        )
        .is_err()
    );
    let program = PreparedModulation::new(&[t], &[], 1).unwrap();
    let invalid = [f32::NAN];
    assert!(program.block(None, &[&invalid], 1).is_err());
    assert!(program.block(None, &[&invalid], 2).is_err());
    assert!(program.block(None, &[], 0).is_err());
}

#[test]
fn step_quantization_follows_sum_and_zero_restores_exact_base() {
    let mut t = target(1, 3.1);
    t.semantics.stepping = ParameterStepping::Increment(2.0);
    let route = ModulationRoute {
        source: 0,
        target: t.descriptor.id,
        amount: 0.2,
        range: [-1.0, 1.0],
    };
    let program = PreparedModulation::new(&[t], &[route], 1).unwrap();
    let samples = [0.0, 1.0, -1.0];
    let sources = [&samples[..]];
    let block = program.block(None, &sources, 3).unwrap();
    assert_eq!(block.value_at(t.descriptor.id, 0), Some(t.base));
    assert_eq!(
        block.value_at(t.descriptor.id, 1),
        Some(ParameterValue::Float(6.0))
    );
    assert_eq!(
        block.value_at(t.descriptor.id, 2),
        Some(ParameterValue::Float(2.0))
    );
}

#[test]
fn removed_routes_preserve_selected_automation_and_base() {
    let t = target(1, 3.1);
    let program = PreparedModulation::new(&[t], &[], 0).unwrap();
    let upstream = Upstream {
        ids: [t.descriptor.id],
    };
    let block = program.block(Some(&upstream), &[], 2).unwrap();
    assert_eq!(block.value_at(t.descriptor.id, 0), Some(t.base));
    assert_eq!(
        block.value_at(t.descriptor.id, 1),
        Some(ParameterValue::Float(8.0))
    );
}

#[test]
fn same_target_routes_keep_the_authored_summation_order() {
    let target = target(1, 0.0);
    let routes = [0, 1, 2].map(|source| ModulationRoute {
        source,
        target: target.descriptor.id,
        amount: 1.0,
        range: [-1.0, 1.0],
    });
    let program = PreparedModulation::new(&[target], &routes, 3).unwrap();
    let a = [1.0];
    let b = [1.0e-20];
    let c = [-1.0];
    let sources = [&a[..], &b[..], &c[..]];
    let block = program.block(None, &sources, 1).unwrap();
    assert_eq!(block.value_at(target.descriptor.id, 0), Some(target.base));
}

#[test]
fn logarithmic_and_boolean_destinations_convert_after_summing() {
    let mut frequency = target(1, 10.0);
    frequency.descriptor.kind = ParameterKind::Float {
        min: 1.0,
        max: 100.0,
        unit: None,
    };
    frequency.descriptor.default = ParameterValue::Float(1.0);
    frequency.semantics.normalization = ParameterNormalization::PositiveLogarithmic;
    let mut toggle = target(2, 0.0);
    toggle.descriptor.kind = ParameterKind::Bool;
    toggle.descriptor.default = ParameterValue::Bool(false);
    toggle.base = ParameterValue::Bool(false);
    toggle.semantics.normalization = ParameterNormalization::Discrete;
    toggle.semantics.stepping = ParameterStepping::Boolean;
    let routes = [
        ModulationRoute {
            source: 0,
            target: frequency.descriptor.id,
            amount: 0.5,
            range: [-1.0, 1.0],
        },
        ModulationRoute {
            source: 0,
            target: toggle.descriptor.id,
            amount: 0.5,
            range: [-1.0, 1.0],
        },
    ];
    let program = PreparedModulation::new(&[frequency, toggle], &routes, 1).unwrap();
    let samples = [1.0, -1.0];
    let sources = [&samples[..]];
    let block = program.block(None, &sources, 2).unwrap();
    assert_eq!(
        block.value_at(frequency.descriptor.id, 0),
        Some(ParameterValue::Float(100.0))
    );
    assert_eq!(
        block.value_at(frequency.descriptor.id, 1),
        Some(ParameterValue::Float(1.0))
    );
    assert_eq!(
        block.value_at(toggle.descriptor.id, 0),
        Some(ParameterValue::Bool(true))
    );
    assert_eq!(
        block.value_at(toggle.descriptor.id, 1),
        Some(ParameterValue::Bool(false))
    );
}

#[test]
fn fill_values_matches_scalar_sample_on_logarithmic_modulated_lanes() {
    let mut freq = target(10, 100.0);
    freq.descriptor.kind = ParameterKind::Float {
        min: 20.0,
        max: 20_000.0,
        unit: Some("hz"),
    };
    freq.descriptor.default = ParameterValue::Float(100.0);
    freq.semantics.normalization = ParameterNormalization::PositiveLogarithmic;
    freq.semantics.automation = ParameterAutomation::DeviceArrangementEnvelope;
    let id = freq.descriptor.id;

    let auto_program = crate::PreparedParameterAutomation::new(
        vec![crate::ParameterAutomationLane {
            descriptor: freq.descriptor,
            semantics: freq.semantics,
            points: 0..2,
        }],
        vec![
            crate::ParameterAutomationPoint {
                beat_raw: 0,
                normalized: 0.2,
                step: false,
                curve_tension_millis: 0,
            },
            crate::ParameterAutomationPoint {
                beat_raw: 1_000,
                normalized: 0.8,
                step: false,
                curve_tension_millis: 250,
            },
        ],
    )
    .unwrap();

    struct RampClock;
    impl crate::NativeInstrumentClock for RampClock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some((offset as u64) * 16)
        }
        fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some((offset as u64) * 16)
        }
        fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
            Some(offset as u64)
        }
    }

    let frames = 64;
    let auto_block = auto_program.block(Some(&RampClock), frames);
    let routes = [ModulationRoute {
        source: 0,
        target: id,
        amount: 0.15,
        range: [-1.0, 1.0],
    }];
    let mod_program = PreparedModulation::new(&[freq], &routes, 1).unwrap();
    let lfo: Vec<f32> = (0..frames).map(|i| ((i as f32) * 0.2).sin()).collect();
    let sources = [lfo.as_slice()];
    let mod_block = mod_program
        .block(Some(&auto_block), &sources, frames)
        .unwrap();

    let mut chunk_out = vec![None; frames];
    mod_block.fill_values(id, &mut chunk_out).unwrap();
    for (offset, chunk_val) in chunk_out.iter().enumerate() {
        let scalar = mod_block.value_at(id, offset);
        assert_eq!(*chunk_val, scalar, "mismatch at offset {offset}");
    }
}

#[test]
fn gain_depth_tracks_dial_travel_and_preserves_automation_units() {
    let mut gain = target(1, 1.0);
    gain.descriptor.presentation = ParameterPresentation::LinearAmplitudeDecibels;
    let id = gain.descriptor.id;
    let route = ModulationRoute {
        source: 0,
        target: id,
        amount: 0.1,
        range: [-1.0, 1.0],
    };
    let program = PreparedModulation::new(&[gain], &[route], 1).unwrap();
    let samples: [&[f32]; 1] = [&[-1.0, 0.0, 1.0]];
    let block = program.block(None, &samples, 3).unwrap();
    let mut chunk = [None; 3];
    block.fill_target_values(id, &mut chunk).unwrap();
    // Above -18 dB the top 75% of travel spans 38 dB for a +20 dB maximum.
    for (i, sign) in [-1.0, 0.0, 1.0].into_iter().enumerate() {
        let expected = 10.0_f32.powf(sign * 0.1 * 38.0 / 0.75 / 20.0);
        let Some(ParameterValue::Float(actual)) = chunk[i] else {
            panic!("missing gain")
        };
        assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
        assert_eq!(block.value_at(id, i), chunk[i]);
        assert!((block.normalized_value_at(id, i).unwrap() * 10.0 - expected).abs() < 1e-6);
    }
    let upstream = Upstream { ids: [id] };
    let samples: [&[f32]; 1] = [&[0.0, 1.0, 0.0]];
    let block = program.block(Some(&upstream), &samples, 3).unwrap();
    assert_eq!(block.value_at(id, 1), Some(ParameterValue::Float(10.0)));
    assert_eq!(block.value_at(id, 0), Some(gain.base));
}

#[test]
fn gain_travel_reaches_silence_and_both_decibel_knees() {
    let mut gain = target(1, 0.0);
    gain.descriptor.presentation = ParameterPresentation::LinearAmplitudeDecibels;
    gain.semantics.modulation = ParameterModulation::SampleRate;
    let id = gain.descriptor.id;
    let route = ModulationRoute {
        source: 0,
        target: id,
        amount: 1.0,
        range: [-1.0, 1.0],
    };
    let program = PreparedModulation::new(&[gain], &[route], 1).unwrap();
    let samples: [&[f32]; 1] = [&[-1.0, 0.025, 0.05, 0.125, 0.25, 1.0]];
    let block = program.block(None, &samples, samples[0].len()).unwrap();
    let amplitude = |db: f32| 10.0_f32.powf(db / 20.0);
    for (i, expected) in [
        0.0,
        amplitude(-72.0) / 2.0,
        amplitude(-72.0),
        amplitude(-51.75),
        amplitude(-18.0),
        10.0,
    ]
    .into_iter()
    .enumerate()
    {
        let Some(ParameterValue::Float(actual)) = block.value_at(id, i) else {
            panic!("missing gain")
        };
        assert!(
            (actual - expected).abs() <= 1e-6 * expected,
            "{actual} != {expected}"
        );
    }
}

/// A malformed observation must never move a control or contaminate a sum.
#[test]
fn signed_contributions_bound_the_signal_and_isolate_nonfinite_observations() {
    let identity = RangeContribution::prepare(0.25, [-1., 1.]).unwrap();
    let reversed = RangeContribution::prepare(-0.75, [1., -1.]).unwrap();
    let legacy = RangeContribution::prepare(0.5, [0., 1.]).unwrap();
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for mapping in [identity, reversed, legacy] {
            assert_eq!(mapping.sample(invalid), 0.);
        }
    }
    assert_eq!(identity.sample(1.2), 0.25);
    assert_eq!(reversed.sample(-3.), -0.75);
    assert_eq!(legacy.sample(0.), 0.25, "saved offset remains explicit");
    assert_eq!(identity.sample(0.), 0.);
}

#[test]
fn one_source_moves_gain_frequency_and_a_linear_target_in_their_own_units() {
    let mut frequency = target(2, 400.);
    frequency.descriptor.kind = ParameterKind::Float {
        min: 100.,
        max: 1600.,
        unit: Some("hz"),
    };
    frequency.descriptor.default = frequency.base;
    frequency.semantics.normalization = ParameterNormalization::PositiveLogarithmic;
    frequency.descriptor.presentation = ParameterPresentation::Logarithmic;
    let linear = target(1, 5.);
    let targets = [linear, frequency];
    let routes = targets.map(|t| ModulationRoute {
        source: 0,
        target: t.descriptor.id,
        amount: 0.25,
        range: [-1., 1.],
    });
    let gain = HostGain::from_db(-20.).unwrap();
    let trims = [HostGainModulationRoute {
        source: 0,
        amount: 10. / (HostGain::MAX_DB - HostGain::MIN_DB),
        range: [-1., 1.],
    }];
    let prepared =
        PreparedModulation::with_host_gains(&targets, &routes, 1, None, Some((gain, &trims)))
            .unwrap();
    let input = [-1., 0., 0.2222, 1., 0., 1.];
    let sources = [input.as_slice()];
    let block = prepared.block(None, &sources, input.len()).unwrap();
    for (i, sample) in input.into_iter().enumerate() {
        let db = block.instrument_output_gain_at(i).unwrap().millidb();
        assert_eq!(db, [-30000, -20000, -17778, -10000, -20000, -10000][i]);
        for (t, expected) in [
            (linear, 5. + 2.5 * sample),
            (frequency, 400. * sample.exp2()),
        ] {
            let Some(ParameterValue::Float(actual)) = block.value_at(t.descriptor.id, i) else {
                panic!("target")
            };
            assert!((actual - expected).abs() < expected * 1e-6);
        }
    }
    assert_eq!(prepared.host_output_gain_base(), Some(gain));
}

#[test]
fn fixed_db_reach_is_relative_across_the_gain_taper() {
    for base_db in [-20.0_f32, -4.0, -76.0, 19.0, f32::NEG_INFINITY] {
        let mut gain = target(1, 10.0_f32.powf(base_db / 20.0));
        gain.descriptor.presentation = ParameterPresentation::LinearAmplitudeDecibels;
        let id = gain.descriptor.id;
        let route = ModulationRoute {
            source: 0,
            target: id,
            amount: 10.0 * 0.5 / (HostGain::MAX_DB - HostGain::MIN_DB),
            range: [-1.0, 1.0],
        };
        let program =
            PreparedModulation::with_gain_depths(&[gain], &[], &[route], 1, None, None).unwrap();
        let samples: [&[f32]; 1] = [&[-1.0, 0.0, 1.0]];
        let block = program.block(None, &samples, 3).unwrap();
        let mut chunk = [None; 3];
        block.fill_target_values(id, &mut chunk).unwrap();
        for (i, sign) in [-1.0, 0.0, 1.0].into_iter().enumerate() {
            let expected = 10.0_f32.powf((base_db + sign * 5.0) / 20.0).min(10.);
            let Some(ParameterValue::Float(actual)) = chunk[i] else {
                panic!("missing gain")
            };
            assert!(
                (actual - expected).abs() <= expected * 2e-6,
                "base {base_db} dB, {actual} != {expected}"
            );
            assert_eq!(block.value_at(id, i), chunk[i]);
            assert!((block.normalized_value_at(id, i).unwrap() * 10.0 - actual).abs() < 1e-6);
        }
    }
}

#[test]
fn fixed_db_reach_composes_with_legacy_dial_routes_only_on_amplitudes() {
    let mut gain = target(1, 1.);
    let id = gain.descriptor.id;
    let legacy = ModulationRoute {
        source: 0,
        target: id,
        amount: -0.125,
        range: [-1., 1.],
    };
    let fixed = ModulationRoute {
        amount: 10. / GAIN_DEPTH_DB,
        ..legacy
    };
    assert!(PreparedModulation::with_gain_depths(&[gain], &[], &[fixed], 1, None, None).is_err());
    gain.descriptor.presentation = ParameterPresentation::LinearAmplitudeDecibels;
    let old = PreparedModulation::new(&[gain], &[legacy], 1).unwrap();
    let mixed =
        PreparedModulation::with_gain_depths(&[gain], &[legacy], &[fixed], 1, None, None).unwrap();
    let sources: [&[f32]; 1] = [&[1.]];
    let old = old
        .block(None, &sources, 1)
        .unwrap()
        .normalized_value_at(id, 0)
        .unwrap();
    let mixed = mixed
        .block(None, &sources, 1)
        .unwrap()
        .normalized_value_at(id, 0)
        .unwrap();
    assert!((20. * (mixed / old).log10() - 10.).abs() < 1e-5);
    assert_eq!(apply_gain_depth(0., 512.), 0.);
    assert!(apply_gain_depth(1., 512.).is_finite());
}
