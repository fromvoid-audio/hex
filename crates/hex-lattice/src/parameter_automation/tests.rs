use super::*;
use hex_lattice_contract::*;
fn descriptor() -> ParameterDescriptor {
    ParameterDescriptor {
        id: ParameterId::from_static(1),
        label: hex_lattice_contract::ParameterLabel::from_static("value"),
        kind: ParameterKind::Float {
            min: 1.0,
            max: 9.0,
            unit: None,
        },
        default: ParameterValue::Float(1.0),
        presentation: ParameterPresentation::Linear,
    }
}
fn semantics() -> ParameterSemantics {
    ParameterSemantics {
        access: ParameterAccess::ReadWrite,
        normalization: ParameterNormalization::Linear,
        stepping: ParameterStepping::Continuous,
        automation: ParameterAutomation::DeviceArrangementEnvelope,
        modulation: ParameterModulation::Unsupported,
        smoothing: ParameterSmoothing::None,
        change_impact: ParameterChangeImpact::ValueOnly,
    }
}
fn program(
    descriptor: ParameterDescriptor,
    semantics: ParameterSemantics,
) -> PreparedParameterAutomation {
    curve(descriptor, semantics, [0.0, 1.0])
}
fn curve(
    descriptor: ParameterDescriptor,
    semantics: ParameterSemantics,
    values: [f32; 2],
) -> PreparedParameterAutomation {
    PreparedParameterAutomation::new(
        vec![ParameterAutomationLane {
            descriptor,
            semantics,
            points: 0..2,
        }],
        vec![
            ParameterAutomationPoint {
                beat_raw: 10,
                normalized: values[0],
                step: false,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 20,
                normalized: values[1],
                step: true,
                curve_tension_millis: 0,
            },
        ],
    )
    .unwrap()
}
struct Clock;
impl NativeInstrumentClock for Clock {
    fn beat_at_offset(&self, _: usize) -> Option<u64> {
        Some(99999)
    }
    fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
        Some(offset as u64)
    }
}

#[test]
fn straight_and_bent_gain_use_control_travel_in_scalar_and_bulk_reads() {
    let descriptor = ParameterDescriptor {
        kind: ParameterKind::Float {
            min: 0.0,
            max: 56.234_13,
            unit: None,
        },
        presentation: ParameterPresentation::LinearAmplitudeDecibels,
        ..descriptor()
    };
    let [a, b] = [0.0068173343_f32, 0.09009595];
    for (start, end, tension) in [
        (a, b, 0),
        (b, a, 0),
        (a, b, 1),
        (b, a, -1),
        (a, b, 570),
        (b, a, -570),
    ] {
        let program = PreparedParameterAutomation::new(
            vec![ParameterAutomationLane {
                descriptor,
                semantics: semantics(),
                points: 0..2,
            }],
            vec![
                ParameterAutomationPoint {
                    beat_raw: 0,
                    normalized: start,
                    step: false,
                    curve_tension_millis: tension,
                },
                ParameterAutomationPoint {
                    beat_raw: 16,
                    normalized: end,
                    step: true,
                    curve_tension_millis: 0,
                },
            ],
        )
        .unwrap();
        let block = program.block(Some(&Clock), 17);
        let id = descriptor.id;
        let mut normalized = [None; 17];
        let mut values = [None; 17];
        assert!(block.fill_normalized_slice(id, &mut normalized));
        block.fill_values(id, &mut values).unwrap();
        for i in 0..=16 {
            // Both gains are above -18 dB, where equal control distances are equal dB intervals.
            let t = curve_shape(i as f64 / 16.0, tension);
            let expected = f64::from(start) * (f64::from(end) / f64::from(start)).powf(t);
            let actual = block.normalized_value_at(id, i).unwrap();
            assert!(
                (f64::from(actual) - expected).abs() < 1e-7,
                "frame {i}: {actual} vs {expected}"
            );
            assert_eq!(normalized[i], Some(actual));
            assert_eq!(values[i], block.value_at(id, i));
        }
    }
}

#[test]
fn tail_split_control_preflight_accepts_only_unautomated_output_gain() {
    let empty = PreparedParameterAutomation::default();
    assert!(empty.supports_tail_split_controls());
    let mut output = empty.clone();
    output
        .arm_host_gain_input(DeviceAutomationTarget::HostOutputGain)
        .unwrap();
    assert!(output.supports_tail_split_controls());
    let mut external_output = empty.clone();
    external_output
        .prepare_external_host(DeviceAutomationTarget::HostOutputGain)
        .unwrap();
    assert!(external_output.supports_tail_split_controls());
    let mut input = empty.clone();
    input
        .arm_host_gain_input(DeviceAutomationTarget::HostInputGain)
        .unwrap();
    assert!(!input.supports_tail_split_controls());
    let mut external_input = empty.clone();
    external_input
        .prepare_external_host(DeviceAutomationTarget::HostInputGain)
        .unwrap();
    assert!(!external_input.supports_tail_split_controls());
    let mut provider = empty;
    provider
        .arm_provider_input(descriptor(), semantics())
        .unwrap();
    assert!(!provider.supports_tail_split_controls());
    assert!(!program(descriptor(), semantics()).supports_tail_split_controls());
}
#[test]
fn content_origin_linear_increment_discrete_and_absent_laws_are_partition_independent() {
    let id = descriptor().id;
    let continuous = program(descriptor(), semantics());
    let values = continuous.block(Some(&Clock), 32);
    for (offset, value) in [(0, 1.0), (10, 1.0), (15, 5.0), (20, 9.0), (31, 9.0)] {
        assert_eq!(
            values.value_at(id, offset),
            Some(ParameterValue::Float(value))
        );
    }
    assert_eq!(values.value_at(id, 32), None);
    assert_eq!(continuous.block(None, 32).value_at(id, 15), None);
    let stepped = program(
        descriptor(),
        ParameterSemantics {
            stepping: ParameterStepping::Increment(3.0),
            ..semantics()
        },
    );
    assert_eq!(
        stepped.block(Some(&Clock), 32).value_at(id, 15),
        Some(ParameterValue::Float(4.0))
    );
    let logarithmic = program(
        descriptor(),
        ParameterSemantics {
            normalization: ParameterNormalization::PositiveLogarithmic,
            ..semantics()
        },
    );
    // Linear display travel puts the midpoint at 5, even with logarithmic
    // storage. Allow one f32 ULP for the log/exp round trip.
    let Some(ParameterValue::Float(midpoint)) =
        logarithmic.block(Some(&Clock), 32).value_at(id, 15)
    else {
        panic!("missing logarithmic value");
    };
    assert!(midpoint.to_bits().abs_diff(5.0_f32.to_bits()) <= 1);
    let choice = program(
        ParameterDescriptor {
            kind: ParameterKind::Choice {
                labels: &["one", "two", "three"],
            },
            default: ParameterValue::Choice(0),
            ..descriptor()
        },
        ParameterSemantics {
            normalization: ParameterNormalization::Discrete,
            stepping: ParameterStepping::Choice,
            ..semantics()
        },
    );
    assert_eq!(
        choice.block(Some(&Clock), 32).value_at(id, 19),
        Some(ParameterValue::Choice(0))
    );
    assert_eq!(
        choice.block(Some(&Clock), 32).value_at(id, 20),
        Some(ParameterValue::Choice(2))
    );
    let boolean = program(
        ParameterDescriptor {
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            ..descriptor()
        },
        ParameterSemantics {
            normalization: ParameterNormalization::Discrete,
            stepping: ParameterStepping::Boolean,
            ..semantics()
        },
    );
    assert_eq!(
        boolean.block(Some(&Clock), 32).value_at(id, 19),
        Some(ParameterValue::Bool(false))
    );
    assert_eq!(
        boolean.block(Some(&Clock), 32).value_at(id, 20),
        Some(ParameterValue::Bool(true))
    );
    for program in [&continuous, &stepped, &logarithmic, &choice, &boolean] {
        let block = program.block(Some(&Clock), 32);
        let shifted = crate::OffsetAutomation {
            values: &block,
            offset: 7,
        };
        for offset in [0, 3, 8, 13, 20, 2] {
            let mut bulk = [None];
            shifted.values_at(offset, &mut bulk).unwrap();
            assert_eq!(bulk[0], block.value_at(id, offset + 7));
        }
        let mut missing = [Some(ParameterValue::Bool(true))];
        program.block(None, 32).values_at(10, &mut missing).unwrap();
        assert_eq!(missing, [None]);
    }
}
#[test]
fn constructor_refuses_invalid_domains_ranges_and_order_before_processing() {
    let lane = ParameterAutomationLane {
        descriptor: descriptor(),
        semantics: semantics(),
        points: 0..1,
    };
    let point = ParameterAutomationPoint {
        beat_raw: 0,
        normalized: 0.5,
        step: false,
        curve_tension_millis: 0,
    };
    for normalized in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
        assert!(
            PreparedParameterAutomation::new(
                vec![lane.clone()],
                vec![ParameterAutomationPoint {
                    normalized,
                    ..point
                }]
            )
            .is_err()
        );
    }
    assert!(
        PreparedParameterAutomation::new(
            vec![ParameterAutomationLane {
                points: 1..2,
                ..lane.clone()
            }],
            vec![point, point]
        )
        .is_err()
    );
    for points in [
        vec![point, point, point],
        vec![
            ParameterAutomationPoint {
                beat_raw: 1,
                ..point
            },
            point,
        ],
    ] {
        assert!(
            PreparedParameterAutomation::new(
                vec![ParameterAutomationLane {
                    points: 0..points.len(),
                    ..lane.clone()
                }],
                points,
            )
            .is_err()
        );
    }
    assert!(
        PreparedParameterAutomation::new(vec![lane.clone(); MAX_AUTOMATION_LANES + 1], vec![point])
            .is_err()
    );
    assert!(
        PreparedParameterAutomation::new(
            vec![ParameterAutomationLane {
                points: 0..MAX_AUTOMATION_POINTS_PER_LANE + 1,
                ..lane
            }],
            vec![point; MAX_AUTOMATION_POINTS_PER_LANE + 1]
        )
        .is_err()
    );
    let program = program(descriptor(), semantics());
    let (ids, lanes, points) = program.storage_vectors();
    assert_eq!(
        program.storage_bytes(),
        Some(
            ids.capacity() * std::mem::size_of::<ParameterId>()
                + lanes.capacity() * std::mem::size_of::<PreparedParameterAutomationLane>()
                + points.capacity() * std::mem::size_of::<PreparedParameterAutomationPoint>()
        )
    );
}
#[test]
fn both_actual_runtime_twins_must_confirm_factory_parameter_support() {
    use crate::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Factory(AtomicUsize);
    struct Runtime(bool);
    impl PreparedNativeProcessor for Factory {
        fn parameter_automation_descriptor(&self, _: ParameterId) -> Option<ParameterDescriptor> {
            Some(descriptor())
        }
        fn supports_parameter_automation(&self, _: ParameterId) -> bool {
            true
        }
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_runtime_bytes(&self) -> usize {
            std::mem::size_of::<Runtime>()
        }
        fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
            Box::new(Runtime(self.0.fetch_add(1, Ordering::Relaxed) == 0))
        }
    }
    impl NativeProcessorRuntime for Runtime {
        fn supports_parameter_automation(&self, _: ParameterId) -> bool {
            self.0
        }
        fn process_block(&mut self, _: &mut [StereoFrame], _: &dyn DeviceResources) {}
        fn reset(&mut self) {}
        fn can_copy_history_from(&self, _: &dyn NativeProcessorRuntime) -> bool {
            true
        }
        fn copy_history_from(&mut self, _: &dyn NativeProcessorRuntime) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    let prepared = PreparedRuntimeInstance {
        modulation: None,
        automation: program(descriptor(), semantics()),
        meter: Default::default(),
        owner: ProcessorChainOwner::Track(1),
        device_id: 2,
        device_type: DeviceTypeId::from_static("test.parameter-capability"),
        matrix: StereoMatrix::identity(),
        bypassed: false,
        sample_rate: 48_000,
        configuration: None,
        definition: Some(PreparedProcessorFactory::Legacy(Arc::new(Factory(
            AtomicUsize::new(0),
        )))),
    };
    assert!(matches!(
        NativeRuntimeChain::new_prepared(vec![prepared]),
        Err(DeviceContractError::UnsupportedProcessingClass)
    ));
}

#[test]
fn bulk_matches_scalar_with_one_clock_query_and_overwrites_every_missing_slot() {
    use std::cell::Cell;
    struct Count(Cell<usize>);
    impl NativeInstrumentClock for Count {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            Some(999)
        }
        fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
            self.0.set(self.0.get() + 1);
            Some(offset as u64)
        }
    }
    let mut points = Vec::new();
    let mut lanes = Vec::new();
    for i in 1..=3 {
        let start = points.len();
        points.extend([
            ParameterAutomationPoint {
                beat_raw: 10,
                normalized: 0.0,
                step: i == 2,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 20,
                normalized: if i == 3 { 0.0 } else { 1.0 },
                step: true,
                curve_tension_millis: 0,
            },
        ]);
        lanes.push(ParameterAutomationLane {
            descriptor: ParameterDescriptor {
                id: ParameterId::new(i).unwrap(),
                ..descriptor()
            },
            semantics: semantics(),
            points: start..points.len(),
        });
    }
    let program = PreparedParameterAutomation::new(lanes, points).unwrap();
    let clock = Count(Cell::new(0));
    let block = program.block(Some(&clock), 32);
    for offset in [0, 10, 15, 20, 31, 12, 0, 19] {
        let mut output = [Some(ParameterValue::Bool(true)); 3];
        let before = clock.0.get();
        block.values_at(offset, &mut output).unwrap();
        assert_eq!(clock.0.get(), before + 1);
        for (value, &id) in output.iter().zip(program.parameter_ids()) {
            assert_eq!(*value, block.value_at(id, offset));
        }
    }
    let mut missing = [Some(ParameterValue::Float(9.0)); 3];
    program.block(None, 32).values_at(0, &mut missing).unwrap();
    assert_eq!(missing, [None; 3]);
    assert!(block.values_at(32, &mut missing).is_err());
    assert!(block.values_at(0, &mut missing[..2]).is_err());
    assert_eq!(
        program.storage_bytes(),
        PreparedParameterAutomation::quoted_storage_bytes(3, 6)
    );
    assert_eq!(
        PreparedParameterAutomation::quoted_construction_overlap_bytes(3, 6),
        Some(
            3 * std::mem::size_of::<ParameterAutomationLane>()
                + 6 * std::mem::size_of::<ParameterAutomationPoint>()
        )
    );
}

fn host_program() -> PreparedParameterAutomation {
    PreparedParameterAutomation::new_with_host(
        Vec::new(),
        vec![
            HostAutomationLane {
                target: DeviceAutomationTarget::HostInputGain,
                points: 0..2,
            },
            HostAutomationLane {
                target: DeviceAutomationTarget::HostOutputGain,
                points: 2..3,
            },
        ],
        vec![
            ParameterAutomationPoint {
                beat_raw: 10,
                normalized: 0.0,
                step: false,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 20,
                normalized: 1.0,
                step: true,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 0,
                normalized: 0.5,
                step: true,
                curve_tension_millis: 0,
            },
        ],
    )
    .unwrap()
}
#[test]
fn host_lanes_are_not_provider_ids_and_use_content_clock_and_exact_physical_storage() {
    let program = host_program();
    assert!(!program.is_empty());
    assert!(program.parameter_ids().is_empty());
    let block = program.block(Some(&Clock), 32);
    for (offset, db) in [(0, -60.0), (10, -60.0), (15, 0.0), (20, 24.0), (31, 24.0)] {
        assert_eq!(
            block.host_gain_at(DeviceAutomationTarget::HostInputGain, offset),
            Some(10.0_f32.powf(db / 20.0))
        );
    }
    assert_eq!(
        block.host_gain_at(DeviceAutomationTarget::HostOutputGain, 15),
        Some(10.0_f32.powf(-18.0 / 20.0))
    );
    assert_eq!(
        block.host_gain_at(DeviceAutomationTarget::HostInputGain, 32),
        None
    );
    assert_eq!(
        program
            .block(None, 32)
            .host_gain_at(DeviceAutomationTarget::HostInputGain, 15),
        None
    );
    assert_eq!(
        program.storage_bytes(),
        PreparedParameterAutomation::quoted_storage_bytes_with_host(0, 2, 3)
    );
    assert!(
        PreparedParameterAutomation::new_with_host(
            Vec::new(),
            vec![HostAutomationLane {
                target: DeviceAutomationTarget::Parameter(ParameterId::from_static(1)),
                points: 0..1
            }],
            vec![ParameterAutomationPoint {
                beat_raw: 0,
                normalized: 0.5,
                step: false,
                curve_tension_millis: 0,
            }]
        )
        .is_err()
    );
}
fn host_chain(bypassed: bool) -> crate::NativeRuntimeChain {
    use crate::*;
    NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
        modulation: None,
        automation: host_program(),
        meter: Default::default(),
        owner: ProcessorChainOwner::Track(1),
        device_id: 1,
        device_type: DeviceTypeId::from_static("test.host"),
        matrix: StereoMatrix::new([[2.0, 0.0], [0.0, 2.0]]).unwrap(),
        bypassed,
        sample_rate: 48_000,
        configuration: Some(std::sync::Arc::new(
            NativeDeviceState::new(DeviceTypeId::from_static("test.host"), 1, vec![])
                .unwrap()
                .with_input_gain_db(-6.0)
                .unwrap()
                .with_output_gain_db(3.0)
                .unwrap(),
        )),
        definition: None,
    }])
    .unwrap()
}
#[test]
fn all_chain_clock_entrypoints_keep_unavailable_host_stage_origins_independent() {
    use crate::{NativeInstrumentClock, foreign::ForeignProcessors, foreign::RefuseForeign};
    let clock: &dyn NativeInstrumentClock = &Clock;
    let sampled_input = HostGain::from_db(-60.0).unwrap().linear();
    let sampled_output = HostGain::from_normalized(0.5).unwrap().linear();
    let base_input = HostGain::from_db(-6.0).unwrap().linear();
    let base_output = HostGain::from_db(3.0).unwrap().linear();
    for (input_clock, output_clock, gain) in [
        (Some(clock), None, sampled_input * base_output),
        (None, Some(clock), base_input * sampled_output),
    ] {
        for api in 0..5 {
            let mut chain = host_chain(false);
            chain.begin_block();
            let mut frame = [[1.0, 0.5]];
            let mut foreign = RefuseForeign;
            let foreign: &mut dyn ForeignProcessors = &mut foreign;
            match api {
                0 => chain.process_range_with_clock(0..1, &mut frame, input_clock, output_clock),
                1 => chain.process_range_observed_with_clock(
                    0..1,
                    &mut frame,
                    0,
                    input_clock,
                    output_clock,
                    &mut |_, _, _, _, _| {},
                ),
                2 => chain.process_range_tapped_with_clock(
                    0..1,
                    &mut frame,
                    0,
                    input_clock,
                    output_clock,
                    &mut |_, _, _, _, _, _| {},
                ),
                3 => chain.process_range_with_foreign(
                    0..1,
                    &mut frame,
                    0,
                    input_clock,
                    output_clock,
                    foreign,
                ),
                _ => chain.process_range_tapped_with_context(
                    0..1,
                    &mut frame,
                    crate::StageProcessContext::new(0, input_clock, output_clock)
                        .with_foreign(foreign),
                    &mut |_, _, _, _, _, _| {},
                ),
            }
            .unwrap();
            for (actual, expected) in frame[0].into_iter().zip([2.0 * gain, gain]) {
                assert!(
                    (actual - expected).abs() < 1e-7,
                    "stage origins crossed in API {api}"
                );
            }
        }
    }
}

#[test]
fn memoryless_host_chain_runs_without_provider_optin_and_freezes_only_committed_trim() {
    let mut chain = host_chain(false);
    assert!(chain.has_stateful_processors());
    chain.begin_block();
    let mut frame = [[1.0, 0.5]; 1];
    chain
        .process_range_with_clock(0..1, &mut frame, Some(&Clock), Some(&Clock))
        .unwrap();
    chain.commit_block();
    let committed = frame[0];
    chain.begin_block();
    let mut speculative = [[1.0, 0.5]; 32];
    chain
        .process_range_with_clock(0..1, &mut speculative, Some(&Clock), Some(&Clock))
        .unwrap();
    chain.rollback_block();
    chain.begin_output_tail();
    chain.begin_block();
    let mut tail = [[1.0, 0.5]; 32];
    chain
        .process_range_with_clock(0..1, &mut tail, Some(&Clock), Some(&Clock))
        .unwrap();
    assert!(tail.iter().all(|f| *f == committed));
    let mut absent = host_chain(false);
    absent.begin_block();
    let mut dry = [[1.0, 0.5]];
    absent.process_block(&mut dry).unwrap();
    assert_eq!(
        dry[0][0],
        2.0 * 10.0_f32.powf(-6.0 / 20.0) * 10.0_f32.powf(3.0 / 20.0)
    );
    let mut bypass = host_chain(true);
    bypass.begin_block();
    let mut dry = [[1.0, 0.5]; 32];
    bypass
        .process_range_with_clock(0..1, &mut dry, Some(&Clock), Some(&Clock))
        .unwrap();
    assert_eq!(dry, [[1.0, 0.5]; 32]);
}

#[test]
fn bypass_transition_preserves_automation_clock_across_internal_chunks() {
    let mut active = host_chain(false);
    let mut wet = [[1.0, 0.5]; 300];
    active.begin_block();
    active
        .process_range_with_clock(0..1, &mut wet, Some(&Clock), Some(&Clock))
        .unwrap();
    active.commit_block();

    let mut old = host_chain(false);
    let mut bypass = host_chain(true);
    assert!(bypass.configuration_matches_range(&old, 0..1));
    bypass.transfer_history_from(&mut old);
    let mut actual = [[1.0, 0.5]; 300];
    bypass.begin_block();
    bypass
        .process_range_with_clock(0..1, &mut actual, Some(&Clock), Some(&Clock))
        .unwrap();
    bypass.commit_block();
    for (index, (actual, wet)) in actual.iter().zip(wet).enumerate() {
        let mix = 1.0 - ((index + 1).min(240) as f32 / 240.0);
        for channel in 0..2 {
            let dry = if channel == 0 { 1.0 } else { 0.5 };
            let expected = dry + (wet[channel] - dry) * mix;
            assert!(
                (actual[channel] - expected).abs() < 1e-5,
                "frame {index} channel {channel}: {actual:?} expected {expected}"
            );
        }
    }
}

#[test]
fn host_gain_uses_exact_integer_law_and_rejects_malformed_prepared_points() {
    let target = DeviceAutomationTarget::HostInputGain;
    let make = |normalized| {
        PreparedParameterAutomation::new_with_host(
            Vec::new(),
            vec![HostAutomationLane {
                target,
                points: 0..1,
            }],
            vec![ParameterAutomationPoint {
                beat_raw: 0,
                normalized,
                step: false,
                curve_tension_millis: 0,
            }],
        )
    };
    for millidb in [-60_000, -6_000, 0, 3_000, 24_000] {
        let gain = HostGain::from_millidb(millidb).unwrap();
        let program = make(gain.normalized()).unwrap();
        assert_eq!(
            program.block(Some(&Clock), 1).host_gain_at(target, 0),
            Some(gain.linear())
        );
    }
    assert_eq!(
        make(HostGain::ZERO.normalized())
            .unwrap()
            .block(Some(&Clock), 1)
            .host_gain_at(target, 0),
        Some(1.0)
    );
    for value in [f32::NAN, f32::INFINITY, -0.001, 1.001] {
        assert!(make(value).is_err());
    }
}

#[test]
fn mixed_cached_host_and_provider_rows_keep_bulk_provider_only_and_quote_all_staging() {
    let program = PreparedParameterAutomation::new_with_host(
        vec![ParameterAutomationLane {
            descriptor: descriptor(),
            semantics: semantics(),
            points: 0..2,
        }],
        vec![
            HostAutomationLane {
                target: DeviceAutomationTarget::HostInputGain,
                points: 2..3,
            },
            HostAutomationLane {
                target: DeviceAutomationTarget::HostOutputGain,
                points: 3..5,
            },
        ],
        vec![
            ParameterAutomationPoint {
                beat_raw: 10,
                normalized: 0.0,
                step: false,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 20,
                normalized: 1.0,
                step: true,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 0,
                normalized: HostGain::from_db(-6.0).unwrap().normalized(),
                step: true,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 10,
                normalized: 0.0,
                step: false,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 20,
                normalized: 1.0,
                step: true,
                curve_tension_millis: 0,
            },
        ],
    )
    .unwrap();
    assert_eq!(program.parameter_ids(), &[descriptor().id]);
    let block = program.block(Some(&Clock), 32);
    let mut provider = [None];
    block.values_at(15, &mut provider).unwrap();
    assert_eq!(provider, [Some(ParameterValue::Float(5.0))]);
    assert_eq!(
        block.host_gain_at(DeviceAutomationTarget::HostInputGain, 15),
        Some(HostGain::from_db(-6.0).unwrap().linear())
    );
    assert_eq!(
        block.host_gain_at(DeviceAutomationTarget::HostOutputGain, 15),
        Some(HostGain::ZERO.linear())
    );
    assert!(block.values_at(15, &mut [None; 3]).is_err());
    program
        .block(None, 32)
        .values_at(15, &mut provider)
        .unwrap();
    assert_eq!(provider, [None]);
    assert_eq!(
        program
            .block(None, 32)
            .host_gain_at(DeviceAutomationTarget::HostInputGain, 15),
        None
    );
    assert_eq!(
        program.storage_bytes(),
        PreparedParameterAutomation::quoted_storage_bytes_with_host(1, 2, 5)
    );
    assert_eq!(
        PreparedParameterAutomation::quoted_construction_overlap_bytes_with_host(1, 2, 5),
        Some(
            std::mem::size_of::<ParameterAutomationLane>()
                + 2 * std::mem::size_of::<HostAutomationLane>()
                + 5 * std::mem::size_of::<ParameterAutomationPoint>()
        )
    );
}

#[test]
fn transient_provider_union_preserves_curves_bulk_clear_and_physical_backing() {
    let mut prepared = host_program();
    let desc = descriptor();
    assert_eq!(
        prepared.provider_input_growth_overlap_bytes(desc.id),
        Some(2 * std::mem::size_of::<PreparedParameterAutomationLane>())
    );
    prepared.arm_provider_input(desc, semantics()).unwrap();
    assert_eq!(
        prepared.input_target(),
        Some(DeviceAutomationTarget::Parameter(desc.id))
    );
    assert_eq!(prepared.parameter_ids(), &[desc.id]);
    assert_eq!(
        prepared.provider_input_growth_overlap_bytes(desc.id),
        Some(0)
    );
    let (_, lanes, points) = prepared.storage_vectors();
    assert_eq!(lanes.len(), 3);
    assert_eq!(points.len(), 3, "arming adds no authored points");
    assert_eq!(
        prepared.storage_bytes(),
        PreparedParameterAutomation::quoted_storage_bytes_with_host(1, 2, 3)
    );
    let input = NativeTransientValue::Parameter {
        id: desc.id,
        value: ParameterValue::Float(7.0),
    };
    let block = prepared.block_with_input(None, 32, Some(input)).unwrap();
    assert!(block.is_live_transient_override(desc.id));
    let mut bulk = [None];
    block.values_at(15, &mut bulk).unwrap();
    assert_eq!(bulk, [Some(ParameterValue::Float(7.0))]);
    assert_eq!(block.value_at(desc.id, 15), bulk[0]);
    assert!(block.values_at(32, &mut bulk).is_err());
    assert!(block.values_at(0, &mut []).is_err());
    let cleared = prepared.block_with_input(Some(&Clock), 32, None).unwrap();
    assert!(!cleared.is_live_transient_override(desc.id));
    cleared.values_at(15, &mut bulk).unwrap();
    assert_eq!(
        bulk,
        [None],
        "clear keeps the armed ID and requests immutable base"
    );
    assert_eq!(
        cleared.host_gain_at(DeviceAutomationTarget::HostInputGain, 15),
        Some(HostGain::ZERO.linear()),
        "inserting a provider fallback preserves host indices"
    );
    assert_eq!(
        cleared.host_gain_at(DeviceAutomationTarget::HostOutputGain, 15),
        Some(HostGain::from_db(-18.0).unwrap().linear())
    );
    let previous = prepared.clone();
    assert!(
        prepared
            .arm_host_gain_input(DeviceAutomationTarget::HostOutputGain)
            .is_err()
    );
    assert_eq!(prepared, previous);
    for value in [
        ParameterValue::Float(f32::NAN),
        ParameterValue::Float(99.0),
        ParameterValue::Bool(true),
    ] {
        assert!(
            prepared
                .block_with_input(
                    None,
                    1,
                    Some(NativeTransientValue::Parameter { id: desc.id, value })
                )
                .is_err()
        );
    }
    let mut readonly = PreparedParameterAutomation::default();
    assert!(
        readonly
            .arm_provider_input(
                desc,
                ParameterSemantics {
                    access: ParameterAccess::ReadOnly,
                    ..semantics()
                }
            )
            .is_err()
    );
    assert_eq!(readonly, PreparedParameterAutomation::default());
}

#[test]
fn transient_boolean_choice_and_other_provider_lanes_restore_the_current_curve() {
    for (kind, default, value, stepping) in [
        (
            ParameterKind::Bool,
            ParameterValue::Bool(false),
            ParameterValue::Bool(true),
            ParameterStepping::Boolean,
        ),
        (
            ParameterKind::Choice {
                labels: &["one", "two", "three"],
            },
            ParameterValue::Choice(0),
            ParameterValue::Choice(1),
            ParameterStepping::Choice,
        ),
    ] {
        let desc = ParameterDescriptor {
            id: ParameterId::from_static(2),
            kind,
            default,
            ..descriptor()
        };
        let discrete = ParameterSemantics {
            normalization: ParameterNormalization::Discrete,
            stepping,
            ..semantics()
        };
        let mut prepared = PreparedParameterAutomation::new(
            vec![
                ParameterAutomationLane {
                    descriptor: descriptor(),
                    semantics: semantics(),
                    points: 0..2,
                },
                ParameterAutomationLane {
                    descriptor: desc,
                    semantics: discrete,
                    points: 2..4,
                },
            ],
            vec![
                ParameterAutomationPoint {
                    beat_raw: 10,
                    normalized: 0.0,
                    step: false,
                    curve_tension_millis: 0,
                },
                ParameterAutomationPoint {
                    beat_raw: 20,
                    normalized: 1.0,
                    step: true,
                    curve_tension_millis: 0,
                },
                ParameterAutomationPoint {
                    beat_raw: 10,
                    normalized: 0.0,
                    step: false,
                    curve_tension_millis: 0,
                },
                ParameterAutomationPoint {
                    beat_raw: 20,
                    normalized: 1.0,
                    step: true,
                    curve_tension_millis: 0,
                },
            ],
        )
        .unwrap();
        prepared.arm_provider_input(desc, discrete).unwrap();
        assert_eq!(prepared.storage_vectors().2.len(), 4);
        let block = prepared
            .block_with_input(
                Some(&Clock),
                32,
                Some(NativeTransientValue::Parameter { id: desc.id, value }),
            )
            .unwrap();
        let shifted = crate::OffsetAutomation {
            values: &block,
            offset: 7,
        };
        let mut values = [None; 2];
        shifted.values_at(8, &mut values).unwrap();
        assert_eq!(values, [Some(ParameterValue::Float(5.0)), Some(value)]);
        for (index, &id) in shifted.parameter_ids().iter().enumerate() {
            assert_eq!(shifted.value_at(id, 8), values[index]);
        }
        let cleared = prepared.block_with_input(Some(&Clock), 32, None).unwrap();
        cleared.values_at(15, &mut values).unwrap();
        assert_eq!(values, [Some(ParameterValue::Float(5.0)), Some(default)]);
        assert_eq!(
            prepared
                .block_with_input(Some(&Clock), 32, None)
                .unwrap()
                .value_at(desc.id, 20),
            Some(match kind {
                ParameterKind::Bool => ParameterValue::Bool(true),
                _ => ParameterValue::Choice(2),
            })
        );
    }
}

fn process_transient_host(
    chain: &mut crate::NativeRuntimeChain,
    frames: &mut [crate::StereoFrame],
    transient: Option<&mut crate::NativeTransientProcessing>,
    offset: usize,
) -> Result<(), Error> {
    chain.process_range_tapped_with_context(
        0..1,
        frames,
        crate::StageProcessContext::new(offset, None, None).with_transient(transient),
        &mut |_, _, _, _, _, _| {},
    )
}
#[test]
fn transient_host_stages_only_successful_current_processing_and_clear_restores_base() {
    use crate::{
        NativeTransientInput, NativeTransientProcessing, ProcessorChainOwner,
        ProcessorInstanceIdentity,
    };
    let identity = ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(1), 1).unwrap();
    let value = NativeTransientValue::HostOutputGain(HostGain::ZERO);
    let mut context = NativeTransientProcessing::new(NativeTransientInput {
        identity,
        operation: NativeTransientOperation::Set(value),
    });
    let mut chain = host_chain(false);
    chain.entries[0]
        .automation
        .arm_host_gain_input(value.target())
        .unwrap();
    chain.begin_block();
    let mut frame = [[1.0, 0.5]];
    process_transient_host(&mut chain, &mut frame, Some(&mut context), 9).unwrap();
    let input = HostGain::from_db(-6.0).unwrap().linear();
    let base = HostGain::from_db(3.0).unwrap().linear();
    let down = (f64::from(base) + (1.0 - f64::from(base)) / 240.0) as f32;
    assert_eq!(frame, [[2.0 * input * down, input * down]]);
    assert_eq!(
        context.applied,
        Some(crate::NativeTransientApplication {
            identity,
            operation: NativeTransientOperation::Set(value),
            offset: 9
        })
    );
    chain.commit_block();
    chain.begin_block();
    let mut cleared = [[1.0, 0.5]];
    context = NativeTransientProcessing::new(NativeTransientInput {
        identity,
        operation: NativeTransientOperation::Clear(value.target()),
    });
    process_transient_host(&mut chain, &mut cleared, Some(&mut context), 0).unwrap();
    assert_eq!(
        context.applied,
        Some(crate::NativeTransientApplication {
            identity,
            operation: NativeTransientOperation::Clear(value.target()),
            offset: 0
        })
    );
    let up = (f64::from(down) + (f64::from(base) - f64::from(down)) / 240.0) as f32;
    assert_eq!(cleared, [[2.0 * input * up, input * up]]);
    chain.rollback_block();
    chain.begin_output_tail();
    context.applied = None;
    let mut tail = [[1.0, 0.5]];
    process_transient_host(&mut chain, &mut tail, Some(&mut context), 0).unwrap();
    assert_eq!(tail, frame, "retained tail uses committed effective trims");
    assert_eq!(context.applied, None);
    let mut bypass = host_chain(true);
    bypass.entries[0]
        .automation
        .arm_host_gain_input(value.target())
        .unwrap();
    bypass.begin_block();
    let mut dry = [[1.0, 0.5]];
    process_transient_host(&mut bypass, &mut dry, Some(&mut context), 0).unwrap();
    assert_eq!(dry, [[1.0, 0.5]]);
    assert_eq!(context.applied, None);
    let mut empty = [];
    process_transient_host(&mut bypass, &mut empty, Some(&mut context), 0).unwrap();
    assert_eq!(context.applied, None);
    let bad = NativeTransientValue::HostInputGain(HostGain::ZERO);
    context.input.operation = NativeTransientOperation::Set(bad);
    let before = dry;
    assert!(process_transient_host(&mut bypass, &mut dry, Some(&mut context), 0).is_err());
    assert_eq!(dry, before);
    assert_eq!(context.applied, None);
}

mod gain_fixture {
    use super::*;
    use crate::*;
    use std::sync::Arc;
    struct Factory(bool);
    #[derive(Clone, Copy)]
    pub(super) struct Runtime {
        pub(super) effective: f32,
        fail_loud: bool,
    }
    impl PreparedNativeProcessor for Factory {
        fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
            (id == descriptor().id).then_some(descriptor())
        }
        fn supports_parameter_automation(&self, id: ParameterId) -> bool {
            id == descriptor().id
        }
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_runtime_bytes(&self) -> usize {
            std::mem::size_of::<Runtime>()
        }
        fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
            Box::new(Runtime {
                effective: 2.0,
                fail_loud: self.0,
            })
        }
    }
    impl NativeProcessorRuntime for Runtime {
        fn supports_parameter_automation(&self, id: ParameterId) -> bool {
            id == descriptor().id
        }
        fn process_block_with_automation(
            &mut self,
            frames: &mut [StereoFrame],
            _: Option<&dyn NativeInstrumentClock>,
            values: &dyn NativeParameterAutomation,
            resources: &dyn DeviceResources,
        ) -> Result<(), DeviceContractError> {
            for (offset, frame) in frames.iter_mut().enumerate() {
                let mut sampled = [None];
                values.values_at(offset, &mut sampled)?;
                self.effective = match sampled[0] {
                    Some(ParameterValue::Float(value)) => value,
                    None => 2.0,
                    _ => return Err(DeviceContractError::InvalidParameterValue),
                };
                if self.fail_loud && frame[0] > 10.0 {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
                self.process_block(std::slice::from_mut(frame), resources);
            }
            Ok(())
        }
        fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
            for frame in frames {
                for sample in frame {
                    *sample *= self.effective;
                }
            }
        }
        fn reset(&mut self) {
            self.effective = 2.0;
        }
        fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
            previous.as_any().is::<Self>()
        }
        fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
            *self = *previous.as_any().downcast_ref::<Self>().unwrap();
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    pub(super) fn make(
        device_id: u64,
        automation: PreparedParameterAutomation,
        fail_loud: bool,
    ) -> PreparedRuntimeInstance {
        PreparedRuntimeInstance {
            modulation: None,
            automation,
            meter: Default::default(),
            owner: ProcessorChainOwner::Main,
            device_id,
            device_type: DeviceTypeId::from_static("test.transient"),
            matrix: StereoMatrix::identity(),
            bypassed: false,
            sample_rate: 48_000,
            configuration: None,
            definition: Some(PreparedProcessorFactory::Legacy(Arc::new(Factory(
                fail_loud,
            )))),
        }
    }
}

#[test]
fn live_edit_keeps_bulk_and_scalar_parameter_reads_in_sync() {
    let old = curve(descriptor(), semantics(), [0.0; 2]);
    let mut new = curve(descriptor(), semantics(), [1.0; 2]);
    let mut cursor = EditCursor::default();
    cursor.advance(Some(&Clock), 1);
    let edit = new.inherit_edit(&old, cursor, 48_000);
    let mut block = new.block(Some(&Clock), 256);
    block.edit = edit;
    let id = descriptor().id;
    let mut normalized = [None; 256];
    let mut values = [None; 256];
    assert!(block.fill_normalized_slice(id, &mut normalized));
    block.fill_values(id, &mut values).unwrap();
    assert!(!block.constant_block_values(256, &mut [None]).unwrap());
    for (offset, (sample, value)) in normalized.into_iter().zip(values).enumerate() {
        let expected = ((offset + 1) as f32 / 240.0).min(1.0);
        assert!((sample.unwrap() - expected).abs() < 1e-6);
        assert_eq!(value, block.value_at(id, offset));
        let Some(ParameterValue::Float(actual)) = value else {
            panic!("expected gain")
        };
        assert!((actual - (1.0 + expected * 8.0)).abs() < 1e-5);
    }
}

#[test]
fn live_curve_release_smooths_only_the_edit_and_restarts_from_committed_audio() {
    use crate::NativeRuntimeChain;
    let chain = |value| {
        let lane = curve(descriptor(), semantics(), [value; 2]);
        NativeRuntimeChain::new_prepared(vec![gain_fixture::make(1, lane, false)]).unwrap()
    };
    let render = |chain: &mut NativeRuntimeChain, n, commit| {
        let mut audio = vec![[1.0; 2]; n];
        chain.begin_block();
        chain
            .process_range_with_clock(0..1, &mut audio, Some(&Clock), None)
            .unwrap();
        if commit {
            chain.commit_block();
        } else {
            chain.rollback_block();
        }
        audio
    };
    let mut old = chain(0.0);
    assert_eq!(render(&mut old, 16, true), [[1.0; 2]; 16]);
    let mut edited = chain(1.0);
    edited.transfer_history_from(&mut old);
    let preview = render(&mut edited, 64, false);
    let start = render(&mut edited, 64, true);
    assert_eq!(start, preview);
    assert!(start[0][0] < 1.05, "first edited sample {:?}", start[0]);
    assert!(start[63][0] > 2.0);
    let mut continued = chain(1.0);
    continued.inherit_from(&edited);
    let mut rest = render(&mut continued, 17, true);
    rest.extend(render(&mut continued, 159, true));
    assert_eq!(rest.last(), Some(&[9.0; 2]));
    assert!((rest[0][0] - start[63][0]).abs() < 0.05);
    let mut reversed = chain(0.0);
    reversed.inherit_from(&edited);
    let end = render(&mut reversed, 256, true);
    assert!((end[0][0] - start[63][0]).abs() < 0.05);
    assert!(
        end.windows(2)
            .all(|pair| (pair[1][0] - pair[0][0]).abs() < 0.05)
    );
    assert_eq!(end[240], [1.0; 2]);
}

#[test]
fn armed_provider_clear_is_processed_and_late_refusal_discards_observation() {
    use crate::*;
    use gain_fixture::{Runtime, make};
    let mut armed = PreparedParameterAutomation::default();
    armed.arm_provider_input(descriptor(), semantics()).unwrap();
    // This provider supports warm bypass and continues to receive parameter
    // changes while its audio output stays dry.
    let mut bypassed = make(1, armed.clone(), false);
    bypassed.bypassed = true;
    let mut warm = NativeRuntimeChain::new_prepared(vec![bypassed]).unwrap();
    let mut chain = NativeRuntimeChain::new_prepared(vec![
        make(1, armed, false),
        make(2, program(descriptor(), semantics()), true),
    ])
    .unwrap();
    let identity = ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, 1).unwrap();
    let mut context = NativeTransientProcessing::new(NativeTransientInput {
        identity,
        operation: NativeTransientOperation::Set(NativeTransientValue::Parameter {
            id: descriptor().id,
            value: ParameterValue::Float(5.0),
        }),
    });
    let process = |chain: &mut NativeRuntimeChain,
                   frames: &mut [StereoFrame],
                   context: Option<&mut NativeTransientProcessing>| {
        chain.process_range_tapped_with_context(
            0..2,
            frames,
            crate::StageProcessContext::new(4, None, None).with_transient(context),
            &mut |_, _, _, _, _, _| {},
        )
    };
    for (operation, expected) in [
        (context.input.operation, 5.0),
        (
            NativeTransientOperation::Clear(DeviceAutomationTarget::Parameter(descriptor().id)),
            2.0,
        ),
    ] {
        let mut observation = NativeTransientProcessing::new(NativeTransientInput {
            identity,
            operation,
        });
        assert!(warm.validate_transient_input(observation.input).unwrap());
        warm.begin_block();
        let mut dry = [[0.25, -0.5]; 2];
        warm.process_range_tapped_with_context(
            0..1,
            &mut dry,
            StageProcessContext::new(4, None, None).with_transient(Some(&mut observation)),
            &mut |_, _, _, _, _, _| {},
        )
        .unwrap();
        assert_eq!(dry, [[0.25, -0.5]; 2]);
        assert_eq!(
            observation.applied,
            Some(NativeTransientApplication {
                identity,
                operation,
                offset: 4
            })
        );
        warm.commit_block();
        let entry = warm.storage_view().entries().next().unwrap();
        assert_eq!(
            entry.runtime_pair::<Runtime>().unwrap().0.effective,
            expected
        );
    }
    chain.begin_block();
    let mut loud = [[5.0; 2]];
    assert!(process(&mut chain, &mut loud, Some(&mut context)).is_err());
    assert_eq!(
        context.applied, None,
        "later entry refusal discards earlier speculative application"
    );
    chain.rollback_block();
    chain.begin_block();
    let mut frame = [[1.0; 2]];
    process(&mut chain, &mut frame, Some(&mut context)).unwrap();
    assert_eq!(frame, [[10.0; 2]]);
    assert_eq!(context.applied.unwrap().offset, 4);
    chain.commit_block();
    chain.begin_block();
    let clear = NativeTransientOperation::Clear(DeviceAutomationTarget::Parameter(descriptor().id));
    context = NativeTransientProcessing::new(NativeTransientInput {
        identity,
        operation: clear,
    });
    let mut restored = [[1.0; 2]];
    process(&mut chain, &mut restored, Some(&mut context)).unwrap();
    assert_eq!(restored, [[4.0; 2]]);
    assert_eq!(
        context.applied,
        Some(NativeTransientApplication {
            identity,
            operation: clear,
            offset: 4
        })
    );
    chain.commit_block();
    chain.begin_block();
    let mut unmonitored = [[1.0; 2]];
    process(&mut chain, &mut unmonitored, None).unwrap();
    assert_eq!(
        unmonitored, restored,
        "fallback remains delivered after the terminal monitor leaves"
    );
}

struct External<'a> {
    targets: &'a [DeviceAutomationTarget],
    values: &'a [Option<NormalizedAutomationValue>],
}
impl ExternalParameterAutomation for External<'_> {
    fn frames(&self) -> usize {
        self.values.len()
    }
    fn targets(&self) -> &[DeviceAutomationTarget] {
        self.targets
    }
    fn value_at(
        &self,
        target: DeviceAutomationTarget,
        offset: usize,
    ) -> Option<NormalizedAutomationValue> {
        if self.targets.contains(&target) {
            self.values.get(offset).copied().flatten()
        } else {
            None
        }
    }
}
#[test]
fn external_samples_share_mapping_and_live_authored_base_precedence() {
    let id = descriptor().id;
    let target = DeviceAutomationTarget::Parameter(id);
    let values = [Some(NormalizedAutomationValue::new(0.5).unwrap()), None];
    let external = External {
        targets: &[target],
        values: &values,
    };
    let mut prepared = program(
        descriptor(),
        ParameterSemantics {
            normalization: ParameterNormalization::PositiveLogarithmic,
            ..semantics()
        },
    );
    let block = prepared
        .block_with_external(Some(&Clock), 2, None, &external)
        .unwrap();
    assert_eq!(block.value_at(id, 0), Some(ParameterValue::Float(3.0)));
    assert_eq!(block.value_at(id, 1), Some(ParameterValue::Float(1.0)));
    let mut bulk = [None];
    block.values_at(0, &mut bulk).unwrap();
    assert_eq!(bulk[0], block.value_at(id, 0));
    prepared
        .arm_provider_input(
            descriptor(),
            ParameterSemantics {
                normalization: ParameterNormalization::PositiveLogarithmic,
                ..semantics()
            },
        )
        .unwrap();
    let live = NativeTransientValue::Parameter {
        id,
        value: ParameterValue::Float(7.0),
    };
    assert_eq!(
        prepared
            .block_with_external(None, 2, Some(live), &external)
            .unwrap()
            .value_at(id, 0),
        Some(ParameterValue::Float(7.0))
    );
    let clear = prepared
        .block_with_external(None, 2, None, &external)
        .unwrap();
    assert_eq!(clear.value_at(id, 0), Some(ParameterValue::Float(3.0)));
    assert_eq!(clear.value_at(id, 1), None);
    assert!(NormalizedAutomationValue::new(f32::NAN).is_err());
    assert!(NormalizedAutomationValue::new(f32::INFINITY).is_err());
    assert!(NormalizedAutomationValue::new(-0.01).is_err());
    assert!(NormalizedAutomationValue::new(1.01).is_err());
    assert!(
        prepared
            .block_with_external(None, 3, None, &external)
            .is_err()
    );
}
#[test]
fn external_only_provider_and_host_slots_do_not_arm_live_input() {
    let mut prepared = PreparedParameterAutomation::new(Vec::new(), Vec::new()).unwrap();
    prepared
        .prepare_external_host(DeviceAutomationTarget::HostOutputGain)
        .unwrap();
    prepared
        .prepare_external_provider(descriptor(), semantics())
        .unwrap();
    prepared
        .prepare_external_host(DeviceAutomationTarget::HostInputGain)
        .unwrap();
    assert_eq!(prepared.input_target(), None);
    let targets = [
        DeviceAutomationTarget::Parameter(descriptor().id),
        DeviceAutomationTarget::HostInputGain,
        DeviceAutomationTarget::HostOutputGain,
    ];
    // Target declaration follows the actual enum's stable order.
    let mut targets = targets;
    targets.sort_unstable();
    let values = [Some(NormalizedAutomationValue::new(0.0).unwrap()), None];
    let external = External {
        targets: &targets,
        values: &values,
    };
    let block = prepared
        .block_with_external(None, 2, None, &external)
        .unwrap();
    assert_eq!(
        block.value_at(descriptor().id, 0),
        Some(ParameterValue::Float(1.0))
    );
    assert_eq!(
        block.host_gain_at(DeviceAutomationTarget::HostInputGain, 0),
        Some(HostGain::from_db(-60.0).unwrap().linear())
    );
    assert_eq!(
        block.host_gain_at(DeviceAutomationTarget::HostOutputGain, 0),
        Some(HostGain::from_db(-60.0).unwrap().linear())
    );
    assert_eq!(
        block.host_gain_at(DeviceAutomationTarget::HostInputGain, 1),
        None
    );
    let bad = External {
        targets: &[targets[0], targets[0]],
        values: &values,
    };
    assert!(prepared.block_with_external(None, 2, None, &bad).is_err());
}

#[test]
fn external_groups_apply_multiple_targets_and_processors_once() {
    use crate::{
        NativeExternalAutomation, NativeExternalAutomationSet, NativeRuntimeChain,
        PreparedRuntimeInstance, ProcessorChainOwner, ProcessorInstanceIdentity,
    };
    struct Windows<'a>([NativeExternalAutomation<'a>; 2]);
    impl NativeExternalAutomationSet for Windows<'_> {
        fn window(
            &self,
            identity: ProcessorInstanceIdentity,
        ) -> Option<NativeExternalAutomation<'_>> {
            self.0
                .iter()
                .copied()
                .find(|window| window.identity == identity)
        }
    }
    let owner = ProcessorChainOwner::Track(1);
    let first = ProcessorInstanceIdentity::new(owner, 1).unwrap();
    let second = ProcessorInstanceIdentity::new(owner, 2).unwrap();
    let mut first_targets = [
        DeviceAutomationTarget::HostInputGain,
        DeviceAutomationTarget::HostOutputGain,
    ];
    first_targets.sort_unstable();
    let second_targets = [DeviceAutomationTarget::HostInputGain];
    let first_values = [Some(NormalizedAutomationValue::new(0.0).unwrap()), None];
    let second_values = [
        Some(NormalizedAutomationValue::new(1.0).unwrap()),
        Some(NormalizedAutomationValue::new(0.5).unwrap()),
    ];
    let first_external = External {
        targets: &first_targets,
        values: &first_values,
    };
    let second_external = External {
        targets: &second_targets,
        values: &second_values,
    };
    let windows = Windows([
        NativeExternalAutomation {
            identity: first,
            frame_offset: 0,
            values: &first_external,
        },
        NativeExternalAutomation {
            identity: second,
            frame_offset: 0,
            values: &second_external,
        },
    ]);
    let instance = |id, targets: &[DeviceAutomationTarget]| {
        let mut automation = PreparedParameterAutomation::default();
        for &target in targets {
            automation.prepare_external_host(target).unwrap();
        }
        PreparedRuntimeInstance {
            modulation: None,
            automation,
            meter: std::sync::Arc::new(crate::DeviceMeter::default()),
            owner,
            device_id: id,
            device_type: DeviceTypeId::from_static("test.host"),
            matrix: crate::StereoMatrix::identity(),
            bypassed: false,
            sample_rate: 48_000,
            configuration: Some(std::sync::Arc::new(
                NativeDeviceState::new(DeviceTypeId::from_static("test.host"), 1, vec![]).unwrap(),
            )),
            definition: None,
        }
    };
    let mut chain = NativeRuntimeChain::new_prepared(vec![
        instance(1, &first_targets),
        instance(2, &second_targets),
    ])
    .unwrap();
    chain.begin_block();
    let mut output = [[1.0; 2]; 2];
    chain
        .process_range_tapped_with_context(
            0..2,
            &mut output,
            crate::StageProcessContext::new(0, None, None).with_external(Some(&windows)),
            &mut |_, _, _, _, _, _| {},
        )
        .unwrap();
    let low = HostGain::from_normalized(0.0).unwrap().linear();
    let high = HostGain::from_normalized(1.0).unwrap().linear();
    let middle = HostGain::from_normalized(0.5).unwrap().linear();
    assert!((output[0][0] - low * low * high).abs() < 1e-7);
    assert!((output[1][0] - middle).abs() < 1e-6);
    chain.commit_block();

    let mut duplicate = NativeRuntimeChain::new_prepared(vec![
        instance(1, &first_targets),
        instance(1, &first_targets),
    ])
    .unwrap();
    duplicate.begin_block();
    let mut untouched = [[1.0; 2]; 2];
    assert!(
        duplicate
            .process_range_tapped_with_context(
                0..2,
                &mut untouched,
                crate::StageProcessContext::new(0, None, None).with_external(Some(&windows)),
                &mut |_, _, _, _, _, _| {},
            )
            .is_err()
    );
    assert_eq!(untouched, [[1.0; 2]; 2]);
}

#[test]
fn foreign_history_updates_preserve_native_and_host_envelopes_and_reject_key_aliases() {
    struct Foreign;
    impl crate::foreign::ForeignAutomationProgram for Foreign {
        fn render_quantum(
            &self,
            _: &[Option<u64>],
            _: &[u16],
            _: &mut [ForeignParameterPoint],
        ) -> Result<usize, DeviceContractError> {
            Ok(0)
        }
    }
    let binding = ForeignProcessorBinding {
        root: 1,
        instance: 2,
        graph: 3,
        epoch: 4,
    };
    let make = |key| {
        crate::foreign::PreparedForeignAutomation::new(
            binding,
            std::num::NonZeroU64::new(key).unwrap(),
            Foreign,
            0,
        )
        .unwrap()
    };
    let previous = PreparedParameterAutomation::for_foreign(make(1));
    let mut current = program(descriptor(), semantics());
    current
        .prepare_external_host(DeviceAutomationTarget::HostOutputGain)
        .unwrap();
    current.foreign = Some(make(2));
    let before = current
        .block(Some(&Clock), 32)
        .value_at(ParameterId::from_static(1), 15);
    current
        .retain_foreign_history_on_control(&previous, None)
        .unwrap();
    assert_eq!(
        current
            .block(Some(&Clock), 32)
            .value_at(ParameterId::from_static(1), 15),
        before
    );
    assert!(current.has_host_target(DeviceAutomationTarget::HostOutputGain));
    assert!(
        current
            .foreign()
            .unwrap()
            .borrow()
            .contains_revision(std::num::NonZeroU64::new(1).unwrap())
    );
    let mut same_metadata = current.clone();
    same_metadata.foreign = previous.foreign.clone();
    assert!(current.shares_foreign_program_history_with(&same_metadata, binding));
    assert!(!current.shares_foreign_program_history_with(
        &same_metadata,
        ForeignProcessorBinding {
            epoch: 5,
            ..binding
        }
    ));
    same_metadata.points[0].point.beat_raw += 1;
    assert!(!current.shares_foreign_program_history_with(&same_metadata, binding));
    same_metadata.points = current.points.clone();
    same_metadata
        .prepare_external_host(DeviceAutomationTarget::HostInputGain)
        .unwrap();
    assert!(!current.shares_foreign_program_history_with(&same_metadata, binding));
    let same_owner = current.clone();
    current
        .retain_foreign_history_on_control(&same_owner, None)
        .unwrap();
    let ambiguous = PreparedParameterAutomation::for_foreign(make(2));
    let storage = current.foreign().unwrap().storage_bytes();
    assert!(
        current
            .retain_foreign_history_on_control(&ambiguous, None)
            .is_err()
    );
    assert_eq!(current.foreign().unwrap().storage_bytes(), storage);
    assert!(current.has_host_target(DeviceAutomationTarget::HostOutputGain));
}

#[test]
fn host_gain_reads_preserve_unrounded_frames_and_existing_linear_precedence() {
    let target = DeviceAutomationTarget::HostOutputGain;
    let left = 0.123_456_7_f32;
    let right = 0.872_346_9_f32;
    let touch = 0.654_321_1_f32;
    let external_value = 0.456_789_1_f32;
    let mut prepared = PreparedParameterAutomation::new_with_host_and_touch(
        Vec::new(),
        vec![HostAutomationLane {
            target,
            points: 0..2,
        }],
        vec![
            ParameterAutomationPoint {
                beat_raw: 2,
                normalized: left,
                step: false,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 6,
                normalized: right,
                step: true,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 5,
                normalized: touch,
                step: true,
                curve_tension_millis: 0,
            },
        ],
        vec![ParameterAutomationTouchSpan {
            target,
            start_beat: 5,
            end_beat: 6,
            points: 2..3,
        }],
    )
    .unwrap();
    prepared.arm_host_gain_input(target).unwrap();

    let samples = [
        None,
        Some(NormalizedAutomationValue::new(external_value).unwrap()),
        None,
        None,
        None,
        None,
        None,
    ];
    let external = External {
        targets: &[target],
        values: &samples,
    };
    let block = prepared
        .block_with_external(Some(&Clock), samples.len(), None, &external)
        .unwrap();
    let expected = |block: &ParameterAutomationBlock<'_>, frame, normalized: f32| {
        assert_eq!(
            block.host_gain_normalized_at(target, frame).unwrap().get(),
            normalized
        );
        let millidb = (84_000.0 * f64::from(normalized) - 60_000.0).round();
        let db = millidb as f32 / 1000.0;
        assert_eq!(
            block.host_gain_at(target, frame),
            Some(10.0_f32.powf(db / 20.0))
        );
    };
    expected(&block, 0, left);
    expected(&block, 1, external_value);
    // The negative and positive halves cover 60 and 24 dB respectively.
    // Prepared positions retain single precision without rounding to millidB.
    let start = (f64::from(left) * 84.0 / 120.0) as f32;
    let end = (1.0 - (1.0 - f64::from(right)) * 84.0 / 48.0) as f32;
    let midpoint = (f64::from(start) + f64::from(end)) * 0.5;
    expected(&block, 4, (midpoint * 120.0 / 84.0) as f32);
    expected(&block, 5, touch);
    expected(&block, 6, right);
    assert_eq!(block.host_gain_normalized_at(target, 7), None);
    assert_eq!(
        prepared.block(None, 1).host_gain_normalized_at(target, 0),
        None
    );

    let held = HostGain::from_millidb(-4_321).unwrap();
    let with_held = prepared
        .block_with_external(
            Some(&Clock),
            samples.len(),
            Some(NativeTransientValue::HostOutputGain(held)),
            &external,
        )
        .unwrap();
    expected(&with_held, 1, held.normalized());
    expected(&with_held, 5, held.normalized());
}

#[test]
fn native_automation_ramps_to_the_incoming_point_and_jumps_at_the_shared_beat() {
    let descriptor = descriptor();
    let program = PreparedParameterAutomation::new(
        vec![ParameterAutomationLane {
            descriptor,
            semantics: semantics(),
            points: 0..4,
        }],
        [(0, 0.0), (20, 1.0), (20, 0.25), (40, 0.75)]
            .map(|(beat_raw, normalized)| ParameterAutomationPoint {
                beat_raw,
                normalized,
                step: false,
                curve_tension_millis: 0,
            })
            .to_vec(),
    )
    .unwrap();
    let block = program.block(Some(&Clock), 42);
    for (offset, expected) in [(10, 5.0), (20, 3.0), (30, 5.0)] {
        assert_eq!(
            block.value_at(descriptor.id, offset),
            Some(ParameterValue::Float(expected))
        );
    }
}

#[test]
fn constant_block_values_and_large_fill_values_match_per_sample_oracle() {
    struct RangedClock {
        start: u64,
        step: u64,
    }
    impl NativeInstrumentClock for RangedClock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            self.arrangement_beat_at_offset(offset)
        }
        fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some(self.start + self.step * offset as u64)
        }
        fn arrangement_beat_range(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
            if len == 0 {
                return None;
            }
            Some((
                self.start + self.step * first_offset as u64,
                self.start + self.step * (first_offset + len - 1) as u64,
            ))
        }
    }

    let d1 = descriptor();
    let d2 = ParameterDescriptor {
        id: ParameterId::from_static(2),
        ..d1
    };
    let program = PreparedParameterAutomation::new(
        vec![
            ParameterAutomationLane {
                descriptor: d1,
                semantics: semantics(),
                points: 0..1,
            },
            ParameterAutomationLane {
                descriptor: d2,
                semantics: semantics(),
                points: 1..4,
            },
        ],
        vec![
            ParameterAutomationPoint {
                beat_raw: 0,
                normalized: 0.25,
                step: true,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 100,
                normalized: 0.0,
                step: false,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 200,
                normalized: 1.0,
                step: true,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 300,
                normalized: 0.5,
                step: true,
                curve_tension_millis: 0,
            },
        ],
    )
    .unwrap();

    // Absent clock: uniform None for every lane.
    let mut out = [Some(ParameterValue::Float(99.0)); 2];
    assert_eq!(
        program
            .block(None, 128)
            .constant_block_values(128, &mut out),
        Ok(true)
    );
    assert_eq!(out, [None, None]);

    // Wrong output slice length refuses.
    let mut short = [None; 1];
    assert!(
        program
            .block(None, 128)
            .constant_block_values(128, &mut short)
            .is_err()
    );

    // Before first point (beats 0..64): both lanes constant and match values_at.
    let before = RangedClock { start: 0, step: 1 };
    let block_before = program.block(Some(&before), 64);
    assert_eq!(block_before.constant_block_values(64, &mut out), Ok(true));
    let mut oracle = [None; 2];
    for offset in 0..64 {
        block_before.values_at(offset, &mut oracle).unwrap();
        assert_eq!(out, oracle);
    }

    // Active ramp (beats 100..292): must return Ok(false) and fill_values (> 64 frames) matches value_at.
    let ramping = RangedClock {
        start: 100,
        step: 1,
    };
    let block_ramp = program.block(Some(&ramping), 192);
    assert_eq!(block_ramp.constant_block_values(192, &mut out), Ok(false));
    let mut flags = [false; 2];
    block_ramp
        .classify_block_lanes(192, &mut out, &mut flags)
        .unwrap();
    assert_eq!(flags, [true, false]);
    assert_eq!(out[0], block_ramp.value_at(d1.id, 0));
    let mut filled = vec![None; 192];
    block_ramp.fill_values(d2.id, &mut filled).unwrap();
    for (offset, &actual) in filled.iter().enumerate() {
        assert_eq!(actual, block_ramp.value_at(d2.id, offset));
    }
    // Single-segment ramp (beats 110..190): exercises single-segment fast path in fill_values.
    let single_seg = RangedClock {
        start: 110,
        step: 1,
    };
    let block_single = program.block(Some(&single_seg), 80);
    let mut seg_filled = vec![None; 80];
    block_single.fill_values(d2.id, &mut seg_filled).unwrap();
    for (offset, &actual) in seg_filled.iter().enumerate() {
        assert_eq!(actual, block_single.value_at(d2.id, offset));
    }

    // Step plateau (beats 200..264) and past-end plateau (beats 350..414): constant.
    for start in [200, 350] {
        let plateau = RangedClock { start, step: 1 };
        let block = program.block(Some(&plateau), 64);
        assert_eq!(block.constant_block_values(64, &mut out), Ok(true));
        for offset in 0..64 {
            block.values_at(offset, &mut oracle).unwrap();
            assert_eq!(out, oracle);
        }
    }

    // Stopped clock (min_beat == max_beat) inside a ramp is still block-constant.
    let stopped = RangedClock {
        start: 150,
        step: 0,
    };
    let block_stopped = program.block(Some(&stopped), 64);
    assert_eq!(block_stopped.constant_block_values(64, &mut out), Ok(true));
    block_stopped.values_at(0, &mut oracle).unwrap();
    assert_eq!(out, oracle);
}

#[test]
fn curve_shape_produces_symmetric_inflection_free_c_curves() {
    assert_eq!(super::curve_shape(0.5, 0), 0.5);
    assert_eq!(super::curve_shape(f64::NAN, 500), 0.0);
    assert_eq!(super::curve_shape(f64::INFINITY, 500), 1.0);
    // Out-of-range raw tension clamps cleanly without dividing by zero.
    assert!(super::curve_shape(0.5, i16::MAX).is_finite());
    assert!(super::curve_shape(0.5, i16::MIN).is_finite());
    assert_eq!(
        super::curve_shape(0.5, 2_000),
        super::curve_shape(0.5, 1_000)
    );
    assert_eq!(
        super::curve_shape(0.5, -2_000),
        super::curve_shape(0.5, -1_000)
    );

    for tension in [250_i16, 600, 1_000] {
        let steps = 32;
        let pos: Vec<f64> = (0..=steps)
            .map(|i| super::curve_shape(i as f64 / steps as f64, tension))
            .collect();
        let neg: Vec<f64> = (0..=steps)
            .map(|i| super::curve_shape(i as f64 / steps as f64, -tension))
            .collect();
        for i in 0..=steps {
            assert!((neg[i] - (1.0 - pos[steps - i])).abs() < 1e-12);
        }
        for w in pos.windows(3) {
            assert!(w[2] - 2.0 * w[1] + w[0] > 0.0);
        }
        for w in neg.windows(3) {
            assert!(w[2] - 2.0 * w[1] + w[0] < 0.0);
        }
    }
}

#[test]
fn unarmed_host_bypass_transient_is_rejected_and_armed_host_bypass_applies() {
    use crate::{
        NativeRuntimeChain, NativeTransientBatch, NativeTransientInput, NativeTransientOperation,
        NativeTransientValue, PreparedRuntimeInstance, ProcessorChainOwner,
        ProcessorInstanceIdentity, StageProcessContext, StereoMatrix,
    };
    use hex_lattice_contract::DeviceTypeId;

    let identity = ProcessorInstanceIdentity {
        owner: ProcessorChainOwner::Track(1),
        device_id: 11,
    };
    let unarmed_program = PreparedParameterAutomation::default();
    assert!(!unarmed_program.has_host_bypass());
    assert!(!unarmed_program.supports_transient_input(DeviceAutomationTarget::HostBypass));

    let unarmed_chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
        modulation: None,
        automation: unarmed_program,
        meter: Default::default(),
        owner: identity.owner,
        device_id: identity.device_id,
        device_type: DeviceTypeId::from_static("test.host_bypass.unarmed"),
        matrix: StereoMatrix::new([[2.0, 0.0], [0.0, 2.0]]).unwrap(),
        bypassed: false,
        sample_rate: 48_000,
        configuration: None,
        definition: None,
    }])
    .unwrap();
    let op = NativeTransientOperation::Set(NativeTransientValue::HostBypass(true));
    assert_eq!(
        unarmed_chain.validate_transient_input(NativeTransientInput {
            identity,
            operation: op,
        }),
        Err(Error::InvalidDescriptor)
    );
    let batch = NativeTransientBatch::single(identity, op);
    assert_eq!(
        unarmed_chain.validate_transient_batch(batch),
        Err(Error::InvalidDescriptor)
    );

    // Armed HostBypass validates Ok(true) and actually bypasses processing.
    let mut armed_program = PreparedParameterAutomation::default();
    armed_program
        .arm_host_gain_input(DeviceAutomationTarget::HostBypass)
        .unwrap();
    assert!(armed_program.has_host_bypass());
    assert!(armed_program.supports_transient_input(DeviceAutomationTarget::HostBypass));

    let mut armed_chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
        modulation: None,
        automation: armed_program,
        meter: Default::default(),
        owner: identity.owner,
        device_id: identity.device_id,
        device_type: DeviceTypeId::from_static("test.host_bypass.armed"),
        matrix: StereoMatrix::new([[2.0, 0.0], [0.0, 2.0]]).unwrap(),
        bypassed: false,
        sample_rate: 48_000,
        configuration: None,
        definition: None,
    }])
    .unwrap();
    assert_eq!(armed_chain.validate_transient_batch(batch), Ok(true));
    armed_chain.begin_block();
    let mut frames = [[0.25, -0.25]; 8];
    armed_chain
        .process_range_tapped_with_context(
            0..1,
            &mut frames,
            StageProcessContext::new(0, None, None).with_transient_batch(Some(&batch)),
            &mut |_, _, _, _, _, _| {},
        )
        .unwrap();
    armed_chain.commit_block();
    assert_eq!(
        frames,
        [[0.25, -0.25]; 8],
        "armed HostBypass(true) transient batch must bypass the 2x matrix"
    );
}

#[test]
fn effective_host_bypass_gates_output_gain_staging_and_transient_receipts() {
    use crate::{
        NativeRuntimeChain, NativeTransientBatch, NativeTransientInput, NativeTransientOperation,
        NativeTransientProcessing, NativeTransientValue, PreparedRuntimeInstance,
        ProcessorChainOwner, ProcessorInstanceIdentity, StageProcessContext, StereoMatrix,
    };

    let identity = ProcessorInstanceIdentity {
        owner: ProcessorChainOwner::Main,
        device_id: 71,
    };
    let mut program = PreparedParameterAutomation::default();
    program
        .prepare_external_host(DeviceAutomationTarget::HostBypass)
        .unwrap();
    program.arm_all_prepared_inputs().unwrap();
    let gain_half = HostGain::from_millidb(-6021).unwrap();

    // Case 1: static `bypassed: true`, but transient batch un-bypasses (`HostBypass(false)`)
    // AND sets `HostOutputGain(-6.021 dB)` -> gain ramp must stage and attenuate output!
    let mut chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
        modulation: None,
        automation: program,
        meter: Default::default(),
        owner: identity.owner,
        device_id: identity.device_id,
        device_type: DeviceTypeId::from_static("test.host_bypass.effective_gain"),
        matrix: StereoMatrix::identity(),
        bypassed: true,
        sample_rate: 48_000,
        configuration: None,
        definition: None,
    }])
    .unwrap();
    let mut batch = NativeTransientBatch::single(
        identity,
        NativeTransientOperation::Set(NativeTransientValue::HostBypass(false)),
    );
    batch
        .try_push(NativeTransientOperation::Set(
            NativeTransientValue::HostOutputGain(gain_half),
        ))
        .unwrap();
    let mut frames = [[1.0, -1.0]; 300];
    chain.begin_block();
    chain
        .process_range_tapped_with_context(
            0..1,
            &mut frames,
            StageProcessContext::new(0, None, None).with_transient_batch(Some(&batch)),
            &mut |_, _, _, _, _, _| {},
        )
        .unwrap();
    chain.commit_block();
    assert!(
        (frames[299][0] - gain_half.linear()).abs() < 1e-3,
        "un-bypassed batch must stage HostOutputGain ramp, got {}",
        frames[299][0]
    );

    // Case 2: static `bypassed: false`, but `HostBypass` automation bypasses the device ->
    // a `HostOutputGain` single transient input must NOT emit an applied receipt!
    let mut bypassed_program = PreparedParameterAutomation::new_with_host(
        vec![],
        vec![HostAutomationLane {
            target: DeviceAutomationTarget::HostBypass,
            points: 0..1,
        }],
        vec![ParameterAutomationPoint {
            beat_raw: 0,
            normalized: 1.0,
            step: true,
            curve_tension_millis: 0,
        }],
    )
    .unwrap();
    bypassed_program
        .arm_host_gain_input(DeviceAutomationTarget::HostOutputGain)
        .unwrap();
    let kind = DeviceTypeId::from_static("test.host_bypass.automated_receipt");
    let mut bypassed_chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
        modulation: None,
        automation: bypassed_program,
        meter: Default::default(),
        owner: identity.owner,
        device_id: identity.device_id,
        device_type: kind,
        matrix: StereoMatrix::identity(),
        bypassed: false,
        sample_rate: 48_000,
        configuration: Some(std::sync::Arc::new(
            NativeDeviceState::new(kind, 1, vec![]).unwrap(),
        )),
        definition: None,
    }])
    .unwrap();
    let mut receipt = NativeTransientProcessing::new(NativeTransientInput {
        identity,
        operation: NativeTransientOperation::Set(NativeTransientValue::HostOutputGain(gain_half)),
    });
    let mut dry_frames = [[1.0, -1.0]; 32];
    bypassed_chain.begin_block();
    bypassed_chain
        .process_range_tapped_with_context(
            0..1,
            &mut dry_frames,
            StageProcessContext::new(0, Some(&Clock), None).with_transient(Some(&mut receipt)),
            &mut |_, _, _, _, _, _| {},
        )
        .unwrap();
    bypassed_chain.commit_block();
    assert_eq!(
        receipt.applied, None,
        "automated HostBypass(true) must suppress HostOutputGain transient receipt"
    );
    assert_eq!(dry_frames, [[1.0, -1.0]; 32]);
}

#[test]
fn host_gain_constant_and_cursor_match_host_gain_at_bit_for_bit() {
    struct StepClock(u64);
    impl NativeInstrumentClock for StepClock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some(self.0 + offset as u64)
        }
        fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some(self.0 + offset as u64)
        }
        fn arrangement_beat_range(&self, start: usize, frames: usize) -> Option<(u64, u64)> {
            if frames == 0 {
                return None;
            }
            Some((self.0 + start as u64, self.0 + (start + frames - 1) as u64))
        }
    }

    let prepared = PreparedParameterAutomation::new_with_host(
        Vec::new(),
        vec![HostAutomationLane {
            target: DeviceAutomationTarget::HostOutputGain,
            points: 0..3,
        }],
        vec![
            ParameterAutomationPoint {
                beat_raw: 0,
                normalized: 0.25,
                step: false,
                curve_tension_millis: 500,
            },
            ParameterAutomationPoint {
                beat_raw: 64,
                normalized: 0.75,
                step: false,
                curve_tension_millis: 0,
            },
            ParameterAutomationPoint {
                beat_raw: 128,
                normalized: 0.75,
                step: false,
                curve_tension_millis: 0,
            },
        ],
    )
    .unwrap();

    // Ramping segment [0..64): not constant, cursor matches scalar host_gain_at bit-exact.
    let ramp_clock = StepClock(0);
    let ramp_block = prepared.block(Some(&ramp_clock), 64);
    assert_eq!(
        ramp_block.host_gain_constant_in_block(DeviceAutomationTarget::HostOutputGain, 1.0),
        None
    );
    let mut cursor = ramp_block.host_gain_cursor(DeviceAutomationTarget::HostOutputGain, 1.0);
    for offset in 0..64 {
        assert_eq!(
            cursor.next_linear(offset).to_bits(),
            ramp_block
                .host_gain_at(DeviceAutomationTarget::HostOutputGain, offset)
                .unwrap_or(1.0)
                .to_bits(),
            "cursor/scalar mismatch at offset {offset}"
        );
    }

    // Flat segment [64..128): constant fast path returns exact scalar value.
    let flat_clock = StepClock(64);
    let flat_block = prepared.block(Some(&flat_clock), 64);
    let expected = flat_block
        .host_gain_at(DeviceAutomationTarget::HostOutputGain, 0)
        .unwrap();
    assert_eq!(
        flat_block.host_gain_constant_in_block(DeviceAutomationTarget::HostOutputGain, 1.0),
        Some(expected)
    );
}

fn render_curve(chain: &mut crate::NativeRuntimeChain, frames: usize) -> Vec<[f32; 2]> {
    let mut audio = vec![[1.0; 2]; frames];
    chain.begin_block();
    chain
        .process_range_with_clock(0..1, &mut audio, Some(&Clock), None)
        .unwrap();
    chain.commit_block();
    audio
}

#[test]
fn previewing_a_point_in_place_matches_a_full_curve_handoff_and_cancel() {
    use crate::{NativeRuntimeChain, ProcessorChainOwner, ProcessorInstanceIdentity};
    let chain = |values| {
        NativeRuntimeChain::new_prepared(vec![gain_fixture::make(
            1,
            curve(descriptor(), semantics(), values),
            false,
        )])
        .unwrap()
    };
    let mut live = chain([0.0, 0.0]);
    let mut reference = chain([0.0, 0.0]);
    assert_eq!(
        render_curve(&mut live, 64),
        render_curve(&mut reference, 64)
    );
    let identity = ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, 1).unwrap();
    let patch = |beat_raw, value| {
        CurvePreview::from_points(
            identity,
            descriptor().id,
            2,
            1,
            [ParameterAutomationPoint {
                beat_raw,
                normalized: value,
                step: true,
                curve_tension_millis: 0,
            }]
            .into_iter(),
        )
        .unwrap()
    };
    let original = live.exchange_curve_preview(patch(20, 1.0)).unwrap();
    for (value, frames) in [(1.0, 64), (0.4, 32), (0.0, 256)] {
        if value == 0.4 {
            live.exchange_curve_preview(patch(20, value)).unwrap();
        }
        if value == 0.0 {
            live.exchange_curve_preview(original).unwrap();
        }
        let mut next = chain([0.0, value]);
        next.transfer_history_from(&mut reference);
        assert_eq!(
            render_curve(&mut live, frames),
            render_curve(&mut next, frames)
        );
        reference = next;
    }
    let invalid = patch(9, 1.0);
    assert!(live.exchange_curve_preview(invalid).is_err());
    assert_eq!(render_curve(&mut live, 32), [[1.0; 2]; 32]);
}

#[test]
fn bending_a_segment_preserves_its_endpoints_and_cancel_restores_the_linear_curve() {
    use crate::{NativeRuntimeChain, ProcessorChainOwner, ProcessorInstanceIdentity};
    let mut chain = NativeRuntimeChain::new_prepared(vec![gain_fixture::make(
        1,
        program(descriptor(), semantics()),
        false,
    )])
    .unwrap();
    let linear = render_curve(&mut chain, 21);
    let bend = CurvePreview::from_points(
        ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, 1).unwrap(),
        descriptor().id,
        2,
        0,
        [ParameterAutomationPoint {
            beat_raw: 10,
            normalized: 0.0,
            step: false,
            curve_tension_millis: 500,
        }]
        .into_iter(),
    )
    .unwrap();
    let original = chain.exchange_curve_preview(bend).unwrap();
    let curved = render_curve(&mut chain, 21);
    assert_eq!(curved[10], linear[10]);
    assert_eq!(curved[20], linear[20]);
    assert_ne!(curved[15], linear[15]);
    chain.exchange_curve_preview(original).unwrap();
    assert_eq!(render_curve(&mut chain, 21), linear);
}
