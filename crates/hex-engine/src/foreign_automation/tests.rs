use super::*;
use hex_project::{AutomationReadSelection, AutomationValue, BeatTime, Tempo, TempoPoint};

const CLASS: [u8; 16] = [1; 16];

#[test]
fn instrument_loop_edits_share_a_worker_only_with_a_bounded_wrap_distance() {
    use hex_project::LoopRegion;

    let first = Some(LoopRegion::new(0, 512, true).unwrap());
    let second = Some(LoopRegion::new(0, 256, true).unwrap());
    let offset = Some(LoopRegion::new(64, 512, true).unwrap());
    let short = Some(LoopRegion::new(0, 128, true).unwrap());
    assert_eq!(
        QuantumProfile::for_arrangement_instrument(256, None),
        QuantumProfile::for_arrangement_instrument(256, first)
    );
    assert!(QuantumProfile::keeps_instrument_epoch(256, None, first));
    assert!(QuantumProfile::keeps_instrument_epoch(256, first, second));
    assert!(QuantumProfile::keeps_instrument_epoch(256, first, offset));
    assert!(QuantumProfile::keeps_instrument_epoch(256, offset, None));
    let short_offset = Some(LoopRegion::new(1024, 1279, true).unwrap());
    assert!(!QuantumProfile::keeps_instrument_epoch(
        256,
        offset,
        short_offset
    ));
    assert!(!QuantumProfile::keeps_instrument_epoch(256, first, short));
}

#[test]
fn effect_loop_edits_reuse_a_worker_with_one_wrap_per_quantum() {
    let region =
        |start, end, enabled| Some(hex_project::LoopRegion::new(start, end, enabled).unwrap());
    let later = region(1024, 2048, false);
    let earlier = region(0, 1024, true);
    let short = region(0, 128, true);
    let same_short = region(0, 128, false);
    let overlapping = region(0, 1025, true);
    let later_short = region(1024, 1152, false);
    let different_enabled = region(1024, 2048, true);
    let far_later = region(8192, 9216, true);

    for (before, after) in [
        (None, earlier),
        (later, earlier),
        (later, far_later),
        (different_enabled, earlier),
        (different_enabled, far_later),
        (different_enabled, region(1024, 1536, true)),
        (different_enabled, region(1500, 2500, true)),
        (later, different_enabled),
        (different_enabled, later),
        (different_enabled, region(8192, 9216, false)),
        (later, region(8192, 9216, false)),
        (earlier, None),
        (later, None),
        (same_short, short),
        (short, same_short),
    ] {
        assert!(QuantumProfile::keeps_effect_epoch(Some(256), before, after));
    }
    for (before, after) in [
        (None, short),
        (later, short),
        (later, overlapping),
        (different_enabled, overlapping),
        (later_short, earlier),
        (short, None),
        (later, same_short),
    ] {
        assert!(!QuantumProfile::keeps_effect_epoch(
            Some(256),
            before,
            after
        ));
    }
    assert!(!QuantumProfile::keeps_effect_epoch(None, later, earlier));
}

/// Play every small loop pair with the edit at every position, and count the
/// jumps that one physical quantum can contain.
#[test]
fn retained_effect_loop_edits_never_put_two_wraps_in_one_quantum() {
    const FRAMES: usize = 4;
    const END: u64 = 12;
    let regions = (0..END)
        .flat_map(|start| (start + 1..=END).map(move |end| (start, end)))
        .flat_map(|(start, end)| {
            [true, false]
                .map(|enabled| Some(hex_project::LoopRegion::new(start, end, enabled).unwrap()))
        })
        .chain([None])
        .collect::<Vec<_>>();
    let next = |frame: u64, region: Option<hex_project::LoopRegion>| match region {
        Some(region) if region.enabled() && frame + 1 == region.end() => region.start(),
        _ => frame + 1,
    };
    // Only a region that fits a whole quantum has a one-wrap budget itself.
    let one_wrap = |region: Option<hex_project::LoopRegion>| {
        region.is_none_or(|region| region.end() - region.start() >= FRAMES as u64)
    };
    let mut retained = 0;
    for &before in regions.iter().filter(|region| one_wrap(**region)) {
        for &after in &regions {
            if !QuantumProfile::keeps_effect_epoch(Some(FRAMES as u16), before, after) {
                continue;
            }
            retained += 1;
            for cursor in 0..END {
                for edit in 0..FRAMES {
                    let mut origins = [cursor; 2 * FRAMES];
                    for index in 1..origins.len() {
                        let region = if index <= edit { before } else { after };
                        origins[index] = next(origins[index - 1], region);
                    }
                    for quantum in origins.windows(FRAMES) {
                        let wraps = quantum
                            .windows(2)
                            .filter(|pair| pair[0] + 1 != pair[1])
                            .count();
                        assert!(wraps <= 1, "{before:?} -> {after:?}: {origins:?}");
                    }
                }
            }
        }
    }
    assert!(retained > 0);
}

fn point(beat: BeatTime, value: f32, outgoing: AutomationInterpolation) -> AutomationPoint {
    AutomationPoint {
        beat,
        value: AutomationValue::new(value).unwrap(),
        outgoing,
    }
}

fn lane(id: u32, points: Vec<AutomationPoint>) -> DeviceAutomation {
    DeviceAutomation {
        read_selection: AutomationReadSelection::Authored,
        target: DeviceAutomationTarget::Vst3 { parameter: id },
        vst3_class: Some(CLASS),
        points,
        touch: Vec::new(),
    }
}

fn tempo() -> TempoMap {
    TempoMap::new(
        8000,
        vec![
            TempoPoint::new(BeatTime::ZERO, Tempo::new(120_000_000).unwrap()),
            TempoPoint::new(BeatTime::ONE, Tempo::new(60_000_000).unwrap()),
        ],
    )
    .unwrap()
}

fn render(program: &Program, origins: &[Option<u64>], cuts: &[u16]) -> Vec<ForeignParameterPoint> {
    let mut output = [ForeignParameterPoint::default(); MAX_POINTS];
    let count = program.render_quantum(origins, cuts, &mut output).unwrap();
    assert!(count <= program.point_budget());
    output[..count].to_vec()
}

#[test]
fn linear_effect_programs_admit_in_flight_loop_wraps_when_the_budget_allows() {
    let tempo = tempo();
    let enabled = hex_project::LoopRegion::new(1024, 1536, true).unwrap();
    let disabled = hex_project::LoopRegion::new(1024, 1536, false).unwrap();
    let capabilities = std::array::from_fn::<_, 7, _>(|id| ParameterCapability {
        id: id as u32,
        steps: 0,
        normalized_base_bits: 0,
    });
    let lanes = capabilities.map(|parameter| {
        lane(
            parameter.id,
            vec![
                point(BeatTime::ZERO, 0.25, AutomationInterpolation::Linear),
                point(BeatTime::ONE, 0.75, AutomationInterpolation::Step),
            ],
        )
    });
    let source = hex_lattice::foreign::ForeignAutomationSource {
        binding: hex_lattice_contract::ForeignProcessorBinding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        },
        revision: std::num::NonZeroU64::MIN,
        class: CLASS,
        sample_rate: tempo.sample_rate(),
        quantum_frames: 256,
        dense_parameters: &[],
        unpersisted_parameters: &[],
        parameters: &capabilities,
    };
    let prepare = |count, region| {
        Program::prepare_arrangement_source(
            &lanes[..count],
            hex_lattice::foreign::ForeignAutomationSource {
                parameters: &capabilities[..count],
                ..source
            },
            &tempo,
            region,
            false,
        )
    };
    let old = prepare(1, Some(enabled)).unwrap().unwrap();
    // Disabling can leave a wrap in delayed audio. Enabling can introduce a
    // wrap while an old linear program still owns the partial worker quantum.
    let origins = std::array::from_fn::<_, 256, _>(|frame| {
        Some(if frame < 64 {
            1472 + frame as u64
        } else {
            1024 + (frame - 64) as u64
        })
    });
    let cuts = [16, 32, 48, 80, 96, 112, 128];
    let points = render(&old, &origins, &cuts);
    assert_eq!(points.len(), 18);
    assert!(points[8].normalized < points[7].normalized);

    let wrapped = prepare(7, Some(enabled)).unwrap().unwrap();
    assert_eq!(render(&wrapped, &origins, &cuts).len(), 7 * 18);
    let linear = std::array::from_fn::<_, 256, _>(|frame| Some(1472 + frame as u64));
    for region in [None, Some(disabled)] {
        let linear_program = prepare(1, region).unwrap().unwrap();
        assert_eq!(render(&linear_program, &origins, &cuts), points);
        let dense_linear = prepare(7, region).unwrap().unwrap();
        assert_eq!(render(&dense_linear, &linear, &cuts).len(), 112);
    }
}

#[test]
fn projects_the_ramp_at_each_tempo_boundary_then_chases_after_wrap() {
    use AutomationInterpolation::{Linear, Step};
    let lane = lane(
        0,
        vec![
            point(BeatTime::ZERO, 0.25, Linear),
            point(BeatTime::from_quarters(2).unwrap(), 0.75, Step),
        ],
    );
    let capability = ParameterCapability {
        id: 0,
        steps: 0,
        normalized_base_bits: 0,
    };
    let program = Program::prepare(
        &[lane],
        CLASS,
        &[capability],
        &tempo(),
        QuantumProfile::arbitrary(8, 2),
    )
    .unwrap()
    .unwrap();

    let origins = [3997, 3998, 3999, 4000, 4001, 4002, 0, 1].map(Some);
    let output = render(&program, &origins, &[]);
    let expected = [
        (0, 0.5 - 3.0 * 0.25 / 4000.0),
        (3, 0.5),
        (5, 0.5 + 2.0 * 0.25 / 8000.0),
        (6, 0.25),
        (7, 0.25 + 0.25 / 4000.0),
    ];
    assert_eq!(output.len(), expected.len());
    for (point, (frame, value)) in output.iter().zip(expected) {
        assert_eq!((point.frame, point.id), (frame, 0));
        assert!((point.normalized - value).abs() < 1e-12);
    }
}

#[test]
fn steps_stay_adjacent_and_each_sdk_slice_gets_a_chase() {
    use AutomationInterpolation::{Linear, Step};
    let lanes = [
        lane(
            0,
            vec![
                point(BeatTime::ZERO, 0.25, Step),
                point(BeatTime::ONE, 0.75, Step),
            ],
        ),
        lane(
            7,
            vec![
                point(BeatTime::ZERO, 0.26, Linear),
                point(BeatTime::ONE, 0.9, Linear),
            ],
        ),
    ];
    let capabilities = [
        ParameterCapability {
            id: 0,
            steps: 0,
            normalized_base_bits: 0,
        },
        ParameterCapability {
            id: 7,
            steps: 4,
            normalized_base_bits: 0,
        },
    ];
    let program = Program::prepare(
        &lanes,
        CLASS,
        &capabilities,
        &tempo(),
        QuantumProfile::arbitrary(8, 2),
    )
    .unwrap()
    .unwrap();

    let origins = [
        None,
        Some(3998),
        Some(3999),
        Some(4000),
        None,
        Some(4001),
        Some(4002),
        None,
    ];
    let points = render(&program, &origins, &[1, 5]);
    assert_eq!(
        points
            .iter()
            .map(|p| (p.frame, p.id, p.normalized))
            .collect::<Vec<_>>(),
        [
            (1, 0, 0.25),
            (1, 7, 0.25),
            (2, 0, 0.25),
            (2, 7, 0.25),
            (3, 0, 0.75),
            (3, 7, 1.0),
            (5, 0, 0.75),
            (5, 7, 1.0),
            (6, 0, 0.75),
            (6, 7, 1.0),
        ]
    );
    let mut rejected = [ForeignParameterPoint::default(); MAX_POINTS];
    assert!(
        program
            .render_quantum(&origins, &[], &mut rejected)
            .is_err()
    );
    assert!(
        rejected
            .iter()
            .all(|point| *point == ForeignParameterPoint::default())
    );
}

#[test]
fn coincident_frames_keep_the_later_point_and_one_point_holds_across_its_origin() {
    use AutomationInterpolation::Step;
    let lanes = [
        lane(
            0,
            vec![
                point(BeatTime::ZERO, 0.25, Step),
                point(BeatTime::from_ratio(1, 1_000_000).unwrap(), 0.75, Step),
            ],
        ),
        lane(
            7,
            vec![point(BeatTime::from_ratio(1, 4000).unwrap(), 0.5, Step)],
        ),
    ];
    let capabilities = [
        ParameterCapability {
            id: 0,
            steps: 0,
            normalized_base_bits: 0,
        },
        ParameterCapability {
            id: 7,
            steps: 0,
            normalized_base_bits: 0,
        },
    ];
    let program = Program::prepare(
        &lanes,
        CLASS,
        &capabilities,
        &tempo(),
        QuantumProfile::arbitrary(8, 1),
    )
    .unwrap()
    .unwrap();
    assert_eq!(program.point_budget(), 2);
    let points = render(&program, &[0, 1, 2, 3, 4, 5, 6, 7].map(Some), &[]);
    assert_eq!(
        points
            .iter()
            .map(|p| (p.frame, p.id, p.normalized))
            .collect::<Vec<_>>(),
        [(0, 0, 0.75), (0, 7, 0.5)]
    );
}

#[test]
fn refuses_dense_or_mismatched_programs_and_checks_admitted_runs() {
    use AutomationInterpolation::Step;
    let full_lanes = MAX_POINTS / 8;
    let lanes: Vec<_> = (0..=full_lanes as u32)
        .map(|id| {
            lane(
                id,
                vec![
                    point(BeatTime::ZERO, 0.25, Step),
                    point(BeatTime::from_ratio(1, 2000).unwrap(), 0.75, Step),
                ],
            )
        })
        .collect();
    let full_targets = full_lanes + MAX_POINTS % 8;
    let capabilities: Vec<_> = (0..=full_targets as u32)
        .map(|id| ParameterCapability {
            id,
            steps: 0,
            normalized_base_bits: 0,
        })
        .collect();
    let profile = QuantumProfile::arbitrary(8, 2);
    assert_eq!(
        Program::prepare(&lanes, CLASS, &capabilities, &tempo(), profile).unwrap_err(),
        Invalid("vst3 automation exceeds the per-quantum point limit")
    );
    assert!(Program::prepare(&lanes[..1], [2; 16], &capabilities, &tempo(), profile).is_err());
    assert!(Program::prepare(&lanes[..1], CLASS, &capabilities[1..], &tempo(), profile).is_err());
    // The next armed parameter still needs its canonical base even
    // when its authored lane is absent; it cannot evade the shared budget.
    assert!(
        Program::prepare(
            &lanes[..full_lanes],
            CLASS,
            &capabilities,
            &tempo(),
            profile
        )
        .is_err()
    );

    let program = Program::prepare(
        &lanes[..full_lanes],
        CLASS,
        &capabilities[..full_targets],
        &tempo(),
        profile,
    )
    .unwrap()
    .unwrap();
    assert_eq!(program.point_budget(), MAX_POINTS);
    let full = [0, 1, 2, 3, 0, 1, 2, 3].map(Some);
    assert_eq!(render(&program, &full, &[]).len(), MAX_POINTS);
    let too_many_runs = [0, 1, 2, 0, 1, 0, 1, 2].map(Some);
    assert!(
        program
            .render_quantum(
                &too_many_runs,
                &[],
                &mut [ForeignParameterPoint::default(); MAX_POINTS]
            )
            .is_err()
    );
}

#[test]
fn base_and_cleared_targets_restore_exact_sdk_values_beside_a_reading_ramp() {
    let precise = f64::from_bits(0x3fe0000000000001);
    let capabilities = [
        ParameterCapability {
            id: 0,
            steps: 0,
            normalized_base_bits: precise.to_bits(),
        },
        ParameterCapability {
            id: 7,
            steps: 0,
            normalized_base_bits: 0.625f64.to_bits(),
        },
    ];
    let mut base = lane(
        0,
        vec![point(BeatTime::ZERO, 0.25, AutomationInterpolation::Step)],
    );
    base.read_selection = AutomationReadSelection::Base;
    let reading = lane(
        7,
        vec![
            point(BeatTime::ZERO, 0.25, AutomationInterpolation::Linear),
            point(
                BeatTime::from_quarters(2).unwrap(),
                0.75,
                AutomationInterpolation::Step,
            ),
        ],
    );
    let profile = QuantumProfile::arbitrary(8, 4);
    let program = Program::prepare(&[base, reading], CLASS, &capabilities, &tempo(), profile)
        .unwrap()
        .unwrap();
    let origins = [
        Some(3999),
        Some(4000),
        None,
        Some(0),
        Some(1),
        Some(80),
        Some(81),
        Some(82),
    ];
    let points = render(&program, &origins, &[1, 3]);
    assert!(points.iter().any(|point| point.id == 0));
    assert!(
        points
            .iter()
            .filter(|point| point.id == 0)
            .all(|point| point.normalized.to_bits() == precise.to_bits())
    );
    assert!(
        points
            .iter()
            .any(|point| point.id == 7 && point.normalized != 0.625)
    );
    let cleared = Program::prepare(&[], CLASS, &capabilities, &tempo(), profile)
        .unwrap()
        .unwrap();
    let points = render(&cleared, &origins, &[1, 3]);
    assert!(!points.is_empty());
    for point in points {
        let expected = if point.id == 0 { precise } else { 0.625 };
        assert_eq!(point.normalized.to_bits(), expected.to_bits());
    }
    for invalid in [f64::NAN, f64::INFINITY, -0.25, 1.25] {
        let invalid = [ParameterCapability {
            normalized_base_bits: invalid.to_bits(),
            ..capabilities[0]
        }];
        assert!(Program::prepare(&[], CLASS, &invalid, &tempo(), profile).is_err());
    }
}

#[test]
fn canonical_base_metadata_is_reserved_without_any_authored_lane() {
    let mut editor = hex_project::Editor::new(hex_project::Project::new(8000).unwrap(), 8).unwrap();
    editor
        .execute(hex_project::Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_lattice_contract::NativeDeviceState::new(
                    hex_lattice_contract::VST3_DEVICE_TYPE_ID,
                    1,
                    vec![1],
                )
                .unwrap(),
            },
        ))
        .unwrap();
    let (bytes, rows) = candidate::quote_ordinary(editor.project()).unwrap();
    let capabilities = (0..MAX_POINTS as u32)
        .map(|id| ParameterCapability {
            id,
            steps: 0,
            normalized_base_bits: 0.5f64.to_bits(),
        })
        .collect::<Vec<_>>();
    let program = Program::prepare(
        &[],
        CLASS,
        &capabilities[..16],
        &tempo(),
        QuantumProfile::arbitrary(8, 2),
    )
    .unwrap()
    .unwrap();
    assert_eq!(rows, 1);
    assert!(bytes >= std::mem::size_of::<Program>() + program.backing_bytes().unwrap());
}

#[test]
fn bound_program_requires_the_source_rate_and_preserves_the_worker_revision() {
    let lane = lane(
        0,
        vec![point(BeatTime::ZERO, 0.25, AutomationInterpolation::Step)],
    );
    let binding = hex_lattice_contract::ForeignProcessorBinding {
        root: 1,
        instance: 2,
        graph: 3,
        epoch: 4,
    };
    let capabilities = [ParameterCapability {
        id: 0,
        steps: 0,
        normalized_base_bits: 0,
    }];
    let revision = std::num::NonZeroU64::new(7).unwrap();
    let source = hex_lattice::foreign::ForeignAutomationSource {
        binding,
        revision,
        class: CLASS,
        sample_rate: 8000,
        quantum_frames: 8,
        dense_parameters: &[],
        unpersisted_parameters: &[],
        parameters: &capabilities,
    };
    let tempo = tempo();
    let wrong_rate = hex_lattice::foreign::ForeignAutomationSource {
        sample_rate: 48_000,
        ..source
    };
    assert!(BoundProgram::prepare(std::slice::from_ref(&lane), wrong_rate, &tempo, 1).is_err());
    let program = BoundProgram::prepare(&[lane], source, &tempo, 1)
        .unwrap()
        .unwrap();
    assert_eq!(program.borrow().binding, binding);
    assert_eq!(program.borrow().revision, revision);
}

#[test]
fn tuning_compares_recompiled_effect_curves_without_granting_program_identity() {
    use hex_lattice::{PreparedParameterAutomation, foreign::PreparedForeignAutomation};
    use hex_project::{DeviceAutomationTouchSpan, DeviceAutomationTouchStep};

    let compile = |instance, revision, level, touch| {
        let mut lane = lane(
            0,
            vec![point(BeatTime::ZERO, level, AutomationInterpolation::Step)],
        );
        lane.touch.push(DeviceAutomationTouchSpan {
            start: BeatTime::ONE,
            end: BeatTime::from_quarters(2).unwrap(),
            steps: vec![DeviceAutomationTouchStep {
                beat: BeatTime::ONE,
                value: AutomationValue::new(touch).unwrap(),
            }],
        });
        let program = Program::prepare(
            &[lane],
            CLASS,
            &[ParameterCapability {
                id: 0,
                steps: 0,
                normalized_base_bits: 0,
            }],
            &tempo(),
            QuantumProfile::arbitrary(8, 1),
        )
        .unwrap()
        .unwrap();
        let bytes = program.backing_bytes().unwrap();
        let effect = PreparedForeignAutomation::new(
            ForeignProcessorBinding {
                root: 1,
                instance,
                graph: 3,
                epoch: 4,
            },
            std::num::NonZeroU64::new(revision).unwrap(),
            program,
            bytes,
        )
        .unwrap();
        PreparedParameterAutomation::for_foreign(effect)
    };
    let original = compile(2, 1, 0.25, 0.75);
    let next = compile(2, 2, 0.25, 0.75);
    assert_ne!(original, next);
    assert!(original.same_curves_on_control(&next));
    assert!(!original.same_curves_on_control(&compile(2, 3, 0.26, 0.75)));
    assert!(!original.same_curves_on_control(&compile(2, 4, 0.25, 0.76)));
    assert!(!original.same_curves_on_control(&compile(3, 5, 0.25, 0.75)));
    assert!(!original.same_curves_on_control(&PreparedParameterAutomation::default()));
}

#[test]
fn revision_program_storage_accounts_for_the_table_and_each_lane_backing() {
    let program = Program::prepare(
        &[lane(
            0,
            vec![point(BeatTime::ZERO, 0.25, AutomationInterpolation::Step)],
        )],
        CLASS,
        &[ParameterCapability {
            id: 0,
            steps: 0,
            normalized_base_bits: 0,
        }],
        &tempo(),
        QuantumProfile::arbitrary(8, 1),
    )
    .unwrap()
    .unwrap();
    let programs = Programs(vec![BoundProgram {
        program,
        binding: ForeignProcessorBinding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        },
        sample_rate: 8000,
        revision: std::num::NonZeroU64::MIN,
    }]);
    let expected = programs.0.capacity() * std::mem::size_of::<BoundProgram>()
        + programs.0[0].program.backing_bytes().unwrap();
    let mut ledger =
        crate::AudioRootStorageLedger::try_new_on_control(crate::AudioStorageLedgerReservation {
            data_rows: 3,
            handle_rows: 0,
            root_rows: 0,
            max_retained_bytes: usize::MAX,
            max_construction_peak_bytes: usize::MAX,
        })
        .unwrap();
    ledger
        .mutate(|ledger| programs.visit_storage(ledger))
        .unwrap();
    let summary = ledger.summary().unwrap();
    assert_eq!(summary.data_allocations, 3);
    assert_eq!(summary.data_bytes, expected);
}

#[test]
fn canonical_vst3_touch_only_admission_quotes_backing_and_requires_exact_source_metadata() {
    use hex_project::{DeviceAutomationTouchSpan, DeviceAutomationTouchStep};
    let mut lane = lane(0, Vec::new());
    lane.touch = vec![DeviceAutomationTouchSpan {
        start: BeatTime::ONE,
        end: BeatTime::from_quarters(2).unwrap(),
        steps: vec![DeviceAutomationTouchStep {
            beat: BeatTime::ONE,
            value: AutomationValue::new(0.75).unwrap(),
        }],
    }];
    let lanes = [lane];
    let map = tempo();
    let profile = QuantumProfile::arbitrary(8, 1);
    let capabilities = [ParameterCapability {
        id: 0,
        steps: 0,
        normalized_base_bits: (1.0_f64 / 3.0).to_bits(),
    }];
    let prepared = Program::prepare(&lanes, CLASS, &capabilities, &map, profile)
        .unwrap()
        .unwrap();
    assert!(Program::prepare(&lanes, [2; 16], &capabilities, &map, profile).is_err());
    assert!(Program::prepare(&lanes, CLASS, &[], &map, profile).is_err());
    let overlay = prepared.lanes[0].overlay.as_ref().unwrap();
    assert!(
        super::touch::Overlay::reservation_bytes(&lanes[0].touch, 1).unwrap()
            >= overlay.backing_bytes().unwrap()
    );
    for (origin, expected) in [
        (3996, 1.0 / 3.0),
        (4000, 0.75),
        (11996, 0.75),
        (12000, 1.0 / 3.0),
    ] {
        let output = render(
            &prepared,
            &(origin..origin + 8).map(Some).collect::<Vec<_>>(),
            &[],
        );
        assert_eq!(output[0].normalized, expected);
    }
}

#[test]
fn constant_instrument_bases_share_one_point_each_across_discontinuities() {
    let capabilities = (0..MAX_POINTS as u32)
        .map(|id| ParameterCapability {
            id,
            steps: 0,
            normalized_base_bits: (f64::from(id) / MAX_TARGETS as f64).to_bits(),
        })
        .collect::<Vec<_>>();
    let profile = QuantumProfile::for_arrangement_instrument(256, None);
    for width in [4, MAX_TARGETS] {
        let program = Program::prepare(&[], CLASS, &capabilities[..width], &tempo(), profile)
            .unwrap()
            .unwrap();
        assert_eq!(program.point_budget(), width);
        let mut origins = (0..256).map(|frame| Some(frame as u64)).collect::<Vec<_>>();
        // Silence before first delivery, an origin wrap, and a silent gap.
        origins[..8].fill(None);
        origins[80..128]
            .iter_mut()
            .for_each(|frame| *frame = frame.map(|n| n - 80));
        origins[128..144].fill(None);
        let output = render(&program, &origins, &[8, 32, 64, 128, 144, 192]);
        assert_eq!(output.len(), width);
        for (point, capability) in output.iter().zip(&capabilities) {
            assert_eq!((point.frame, point.id), (8, capability.id));
            assert_eq!(point.normalized.to_bits(), capability.normalized_base_bits);
        }
        assert!(render(&program, &[None; 256], &[]).is_empty());
    }
}

#[test]
fn fourth_sparse_vst3_lane_keeps_all_slice_endpoints_at_44100() {
    use AutomationInterpolation::{Linear, Step};
    let tempo = TempoMap::new(
        44_100,
        vec![TempoPoint::new(
            BeatTime::ZERO,
            Tempo::new(120_000_000).unwrap(),
        )],
    )
    .unwrap();
    let ids = [86, 91, 97, 148];
    let lanes = ids.map(|id| {
        lane(
            id,
            vec![
                point(BeatTime::ZERO, 0.25, Linear),
                point(BeatTime::ONE, 0.75, Step),
            ],
        )
    });
    let capabilities = ids.map(|id| ParameterCapability {
        id,
        steps: 0,
        normalized_base_bits: 0.25f64.to_bits(),
    });
    let program = Program::prepare(
        &lanes,
        CLASS,
        &capabilities,
        &tempo,
        QuantumProfile::for_arrangement_instrument(256, None),
    )
    .unwrap()
    .unwrap();
    let cuts = [32, 64, 96, 128, 160, 192, 224];
    let origins = std::array::from_fn::<_, 256, _>(|i| Some((1000 + (i + 16) % 256) as u64));
    let points = render(&program, &origins, &cuts);
    assert_eq!(points.len(), 72);
    let end = tempo.beat_to_frame(BeatTime::ONE).unwrap() as f64;
    for point in points {
        assert!(ids.contains(&point.id));
        let origin = origins[usize::from(point.frame)].unwrap() as f64;
        assert!((point.normalized - (0.25 + 0.5 * origin / end)).abs() < 1e-12);
    }
}

#[test]
fn sparse_authored_curves_share_the_instrument_quantum_without_losing_samples() {
    use AutomationInterpolation::{Linear, Step};
    let beat = |quarters| BeatTime::from_quarters(quarters).unwrap();
    let lanes = [
        lane(
            94,
            vec![point(beat(0), 0.25, Linear), point(beat(2), 0.75, Step)],
        ),
        lane(
            148,
            vec![
                point(beat(0), 0.75, Linear),
                point(beat(1), 0.5, Linear),
                point(beat(3), 0.25, Step),
            ],
        ),
    ];
    let capabilities = [94, 148, 200].map(|id| ParameterCapability {
        id,
        steps: 0,
        normalized_base_bits: 0.625f64.to_bits(),
    });
    let program = Program::prepare(
        &lanes,
        CLASS,
        &capabilities,
        &tempo(),
        QuantumProfile::for_arrangement_instrument(256, None),
    )
    .unwrap()
    .unwrap();

    let mut origins = [None; 256];
    // Visit the same pair of corners in each of nine runs. Include a wrap
    // within one SDK slice, a silent gap and independent SDK slice starts.
    let cuts = [32, 62, 92, 122, 152, 182, 212];
    for (start, width) in [(0, 17), (17, 15)]
        .into_iter()
        .chain(cuts.map(|cut| (usize::from(cut), 27)))
    {
        for (offset, origin) in origins[start..start + width].iter_mut().enumerate() {
            *origin = Some(3994 + offset as u64);
        }
    }
    let output = render(&program, &origins, &cuts);
    assert_eq!(output.iter().filter(|point| point.id == 200).count(), 1);
    for (offset, origin) in origins.iter().enumerate() {
        let Some(origin) = origin else { continue };
        let slice = cuts.partition_point(|&cut| usize::from(cut) <= offset);
        let start = slice.checked_sub(1).map_or(0, |i| usize::from(cuts[i]));
        let end = cuts.get(slice).map_or(256, |&cut| usize::from(cut));
        for (id, expected) in if *origin < 4000 {
            let distance = (4000 - origin) as f64;
            [
                (94, 0.5 - distance * 0.25 / 4000.0),
                (148, 0.5 + distance * 0.25 / 4000.0),
            ]
        } else {
            let distance = (origin - 4000) as f64;
            [
                (94, 0.5 + distance * 0.25 / 8000.0),
                (148, 0.5 - distance * 0.25 / 16000.0),
            ]
        } {
            let mut points = output
                .iter()
                .filter(|point| point.id == id && (start..end).contains(&usize::from(point.frame)));
            let left = points
                .clone()
                .take_while(|point| usize::from(point.frame) <= offset)
                .last()
                .unwrap();
            let right = points.find(|point| usize::from(point.frame) > offset);
            let actual = right.map_or(left.normalized, |right| {
                let ratio =
                    (offset - usize::from(left.frame)) as f64 / f64::from(right.frame - left.frame);
                left.normalized + ratio * (right.normalized - left.normalized)
            });
            assert!(
                (actual - expected).abs() < 1e-12,
                "parameter {id} at frame {offset}"
            );
        }
    }
}

#[test]
fn a_dense_raw_id_has_no_sparse_base_and_refuses_an_active_envelope() {
    let capabilities = [
        ParameterCapability {
            id: 0,
            steps: 0,
            normalized_base_bits: 0.25_f64.to_bits(),
        },
        ParameterCapability {
            id: 7,
            steps: 0,
            normalized_base_bits: 0.375_f64.to_bits(),
        },
    ];
    let source = hex_lattice::foreign::ForeignAutomationSource {
        binding: ForeignProcessorBinding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        },
        revision: std::num::NonZeroU64::MIN,
        class: CLASS,
        sample_rate: 8_000,
        quantum_frames: 8,
        dense_parameters: &[0],
        unpersisted_parameters: &[],
        parameters: &capabilities,
    };
    let tempo = tempo();
    let profile = QuantumProfile::arbitrary(8, 1);
    let program = Program::prepare_source(&[], source, &tempo, profile)
        .unwrap()
        .unwrap();
    let mut output = [ForeignParameterPoint::default(); 8];
    let used = hex_lattice::foreign::ForeignAutomationProgram::render_quantum(
        &program,
        &std::array::from_fn::<_, 8, _>(|frame| Some(frame as u64)),
        &[],
        &mut output,
    )
    .unwrap();
    assert_eq!(
        &output[..used],
        &[ForeignParameterPoint {
            frame: 0,
            id: 7,
            normalized: 0.375
        }]
    );
    let mapped_envelope = lane(
        0,
        vec![point(BeatTime::ZERO, 0.25, AutomationInterpolation::Step)],
    );
    assert!(Program::prepare_source(&[mapped_envelope], source, &tempo, profile).is_err());
    let wrong = hex_lattice::foreign::ForeignAutomationSource {
        dense_parameters: &[2],
        ..source
    };
    assert!(Program::prepare_source(&[], wrong, &tempo, profile).is_err());
}

#[test]
fn unpersisted_parameters_omit_static_bases_while_keeping_revisions_and_authored_lanes() {
    let capabilities = [
        ParameterCapability {
            id: 0,
            steps: 0,
            normalized_base_bits: 0.5_f64.to_bits(),
        },
        ParameterCapability {
            id: 1,
            steps: 0,
            normalized_base_bits: 0.0_f64.to_bits(),
        },
    ];
    let revision = std::num::NonZeroU64::new(9).unwrap();
    let binding = ForeignProcessorBinding {
        root: 1,
        instance: 2,
        graph: 3,
        epoch: 4,
    };
    let source = hex_lattice::foreign::ForeignAutomationSource {
        binding,
        revision,
        class: CLASS,
        sample_rate: 8_000,
        quantum_frames: 8,
        dense_parameters: &[],
        unpersisted_parameters: &[1],
        parameters: &capabilities,
    };
    let tempo = tempo();
    let profile = QuantumProfile::arbitrary(8, 1);
    let origins = std::array::from_fn::<_, 8, _>(|frame| Some(frame as u64));

    // Persisted id=0 still emits its static base; unpersisted id=1 emits nothing.
    let mixed = Program::prepare_source(&[], source, &tempo, profile)
        .unwrap()
        .unwrap();
    assert_eq!(mixed.point_budget(), 1);
    assert_eq!(
        render(&mixed, &origins, &[]),
        vec![ForeignParameterPoint {
            frame: 0,
            id: 0,
            normalized: 0.5,
        }]
    );

    // When all armed targets are unpersisted and unlaned, BoundProgram still returns
    // Some(program) carrying `source.revision` with zero emitted points so hold release completes.
    let all_unpersisted = hex_lattice::foreign::ForeignAutomationSource {
        unpersisted_parameters: &[1],
        parameters: &capabilities[1..],
        ..source
    };
    let bound = BoundProgram::prepare(&[], all_unpersisted, &tempo, 1)
        .unwrap()
        .unwrap();
    assert_eq!(bound.borrow().revision, revision);
    assert_eq!(bound.program.point_budget(), 0);
    let mut output = [ForeignParameterPoint::default(); 8];
    let used = hex_lattice::foreign::ForeignAutomationProgram::render_quantum(
        &bound.program,
        &origins,
        &[],
        &mut output,
    )
    .unwrap();
    assert_eq!(used, 0);

    // An active reading automation lane on an unpersisted parameter still drives it.
    let active_lane = lane(
        1,
        vec![point(BeatTime::ZERO, 0.75, AutomationInterpolation::Step)],
    );
    let automated = Program::prepare_source(
        std::slice::from_ref(&active_lane),
        all_unpersisted,
        &tempo,
        profile,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        render(&automated, &origins, &[]),
        vec![ForeignParameterPoint {
            frame: 0,
            id: 1,
            normalized: 0.75,
        }]
    );

    // Switching that lane to Base read selection omits the reset static base.
    let mut overridden = active_lane;
    overridden.read_selection = hex_project::AutomationReadSelection::Base;
    let manual = Program::prepare_source(&[overridden], all_unpersisted, &tempo, profile)
        .unwrap()
        .unwrap();
    assert!(render(&manual, &origins, &[]).is_empty());

    // Invalid unpersisted slices (unsorted, duplicate, unknown ID) are refused.
    for invalid in [&[1, 0][..], &[1, 1][..], &[9][..]] {
        let bad = hex_lattice::foreign::ForeignAutomationSource {
            unpersisted_parameters: invalid,
            ..source
        };
        assert!(Program::prepare_source(&[], bad, &tempo, profile).is_err());
    }
}

#[test]
fn vst3_shared_beat_emits_the_incoming_ramp_then_the_jump() {
    use AutomationInterpolation::Linear;
    let tempo = tempo();
    let lane = lane(
        0,
        vec![
            point(BeatTime::ZERO, 0.0, Linear),
            point(BeatTime::ONE, 1.0, Linear),
            point(BeatTime::ONE, 0.25, Linear),
            point(BeatTime::from_quarters(2).unwrap(), 0.75, Linear),
        ],
    );
    let capability = ParameterCapability {
        id: 0,
        steps: 0,
        normalized_base_bits: 0,
    };
    let program = Program::prepare(
        &[lane],
        CLASS,
        &[capability],
        &tempo,
        QuantumProfile::arbitrary(6, 2),
    )
    .unwrap()
    .unwrap();
    let output = render(
        &program,
        &[3997, 3998, 3999, 4000, 4001, 4002].map(Some),
        &[],
    );
    for (point, (frame, value)) in output.iter().zip([
        (0, 3997.0 / 4000.0),
        (2, 3999.0 / 4000.0),
        (3, 0.25),
        (5, 0.25 + 1.0 / 8000.0),
    ]) {
        assert_eq!(point.frame, frame);
        assert!((point.normalized - value).abs() < 1e-12);
    }
    assert_eq!(output.len(), 4);
}

#[test]
fn vst3_lane_drag_matches_recompilation_and_leaves_the_authored_program_untouched() {
    use hex_lattice::foreign::ForeignAutomationProgram;
    let map = tempo();
    let prepare = |points| {
        Program::prepare(
            &[lane(0, points)],
            CLASS,
            &[ParameterCapability {
                id: 0,
                steps: 0,
                normalized_base_bits: 0,
            }],
            &map,
            QuantumProfile::arbitrary(8, 2),
        )
        .unwrap()
        .unwrap()
    };
    let points = (0..20)
        .map(|i| {
            point(
                BeatTime::from_quarters(i).unwrap(),
                0.25,
                AutomationInterpolation::Linear,
            )
        })
        .collect::<Vec<_>>();
    let original = prepare(points.clone());
    let origins = std::array::from_fn::<_, 8, _>(|i| Some(75997 + i as u64));
    let before = render(&original, &origins, &[]);
    let mut changed = points;
    changed[10].value = AutomationValue::new(0.9).unwrap();
    changed[10].beat = BeatTime::from_ratio(80001, 8000).unwrap();
    changed[9].outgoing =
        AutomationInterpolation::Curve(hex_project::CurveTension::from_millis(650).unwrap());
    let compiled = prepare(changed);
    let curve = original.prepare_curve(0, &compiled.lanes[0].knots).unwrap();
    let mut actual = [ForeignParameterPoint::default(); MAX_POINTS];
    let count = original
        .render_curve(&curve, &origins, &[], &mut actual)
        .unwrap();
    assert_eq!(&actual[..count], render(&compiled, &origins, &[]));
    assert_ne!(&actual[..count], before);
    assert_eq!(render(&original, &origins, &[]), before);
    assert!(
        original
            .prepare_curve(8, &compiled.lanes[0].knots)
            .is_none()
    );
}

#[test]
fn vst3_lane_drag_refuses_structural_discrete_and_over_budget_edits() {
    use hex_lattice::foreign::ForeignAutomationProgram;
    let map = tempo();
    let points = vec![
        point(BeatTime::ZERO, 0.25, AutomationInterpolation::Linear),
        point(BeatTime::ONE, 0.75, AutomationInterpolation::Linear),
    ];
    let prepare = |steps| {
        Program::prepare(
            &[lane(0, points.clone())],
            CLASS,
            &[ParameterCapability {
                id: 0,
                steps,
                normalized_base_bits: 0,
            }],
            &map,
            QuantumProfile::arbitrary(8, 1),
        )
        .unwrap()
        .unwrap()
    };
    let original = prepare(0);
    let mut knots = original.lanes[0].knots.clone();
    assert!(original.prepare_curve(0, &knots[..1]).is_none());
    assert!(prepare(4).prepare_curve(0, &knots).is_none());
    // Moving the second corner inside the same quantum needs another slot.
    knots[1].frame = 4;
    assert!(original.prepare_curve(0, &knots).is_none());
}

mod sparse_lanes;
