use super::*;
use crate::{
    NativeInstrumentEvent,
    conformance::midi_transpose::{PreparedTransposeMidiProcessor, TransposeOutOfRangePolicy},
    midi_processor::NativeMidiProcessorError,
    midi_processor::NativeMidiProcessorLimits,
    midi_processor::NativeMidiProcessorRuntimePair,
};

fn test_limits() -> NativeMidiProcessorLimits {
    NativeMidiProcessorLimits {
        max_pair_bytes: 256 * 1024,
        max_input_events_per_block: MIDI_RACK_MAX_INPUT_EVENTS,
        max_output_events_per_block: MIDI_RACK_MAX_OUTPUT_EVENTS,
        max_active_occurrences: MIDI_RACK_MAX_ACTIVE_OCCURRENCES,
        max_work_units_per_block: MIDI_RACK_MAX_WORK_UNITS,
    }
}

#[test]
fn midi_rack_codec_validation_depth_2_admission_depth_3_and_cycle_refusal() {
    let default = MidiRackSpec::default();
    let encoded = default.encode_state().unwrap();
    assert_eq!(MidiRackSpec::decode_state(&encoded).unwrap(), default);

    // Duplicate branch_id or device_id refuses explicitly.
    let mut dup_branch = default.clone();
    dup_branch.branches[1].branch_id = dup_branch.branches[0].branch_id;
    assert_eq!(
        dup_branch.encode_state(),
        Err(DeviceContractError::InvalidId)
    );

    let mut dup_dev = default.clone();
    dup_dev.branches[1].device_id = dup_dev.branches[0].device_id;
    assert_eq!(dup_dev.encode_state(), Err(DeviceContractError::InvalidId));

    // Depth-2 nested MIDI Rack with distinct IDs round-trips cleanly.
    let inner = MidiRackSpec {
        rack_id: NonZeroU64::new(2).unwrap(),
        branches: [
            MidiRackBranchSpec {
                branch_id: NonZeroU64::new(21).unwrap(),
                device_id: NonZeroU64::new(201).unwrap(),
                bypassed: false,
                state: None,
            },
            MidiRackBranchSpec {
                branch_id: NonZeroU64::new(22).unwrap(),
                device_id: NonZeroU64::new(202).unwrap(),
                bypassed: false,
                state: None,
            },
        ],
    };
    let inner_encoded = inner.encode_state().unwrap();
    let mut outer = default.clone();
    outer.branches[0].state = Some(inner_encoded.clone());
    let outer_encoded = outer.encode_state().unwrap();
    assert_eq!(MidiRackSpec::decode_state(&outer_encoded).unwrap(), outer);

    // Self-reference / cycle (duplicate rack_id, branch_id, or device_id across levels) refuses.
    let mut cycle_rack = outer.clone();
    cycle_rack.rack_id = inner.rack_id;
    assert_eq!(
        cycle_rack.encode_state(),
        Err(DeviceContractError::InvalidId)
    );
    let mut dup_nested_branch = outer.clone();
    dup_nested_branch.branches[1].branch_id = inner.branches[0].branch_id;
    assert_eq!(
        dup_nested_branch.encode_state(),
        Err(DeviceContractError::InvalidId)
    );
    let mut dup_nested_dev = outer.clone();
    dup_nested_dev.branches[1].device_id = inner.branches[1].device_id;
    assert_eq!(
        dup_nested_dev.encode_state(),
        Err(DeviceContractError::InvalidId)
    );

    // Depth-3 nesting exceeds MIDI_RACK_MAX_DEPTH == 2 and refuses explicitly.
    let mut depth3 = MidiRackSpec {
        rack_id: NonZeroU64::new(9).unwrap(),
        branches: [
            MidiRackBranchSpec {
                branch_id: NonZeroU64::new(91).unwrap(),
                device_id: NonZeroU64::new(901).unwrap(),
                bypassed: false,
                state: Some(outer_encoded),
            },
            MidiRackBranchSpec {
                branch_id: NonZeroU64::new(92).unwrap(),
                device_id: NonZeroU64::new(902).unwrap(),
                bypassed: false,
                state: None,
            },
        ],
    };
    assert_eq!(
        depth3.encode_state(),
        Err(DeviceContractError::UnsupportedProcessingClass)
    );
    // Ensure a valid sibling nested rack in both outer branches (still depth 2) is admitted.
    let inner_b = MidiRackSpec {
        rack_id: NonZeroU64::new(3).unwrap(),
        branches: [
            MidiRackBranchSpec {
                branch_id: NonZeroU64::new(31).unwrap(),
                device_id: NonZeroU64::new(301).unwrap(),
                bypassed: false,
                state: None,
            },
            MidiRackBranchSpec {
                branch_id: NonZeroU64::new(32).unwrap(),
                device_id: NonZeroU64::new(302).unwrap(),
                bypassed: false,
                state: None,
            },
        ],
    };
    depth3.branches[0].state = Some(inner_encoded);
    depth3.branches[1].state = Some(inner_b.encode_state().unwrap());
    assert!(depth3.encode_state().is_ok());

    // Malformed payload refuses explicitly.
    let bad = NativeDeviceState::new(MIDI_RACK_TYPE_ID, 1, vec![0, 1, 2]).unwrap();
    assert_eq!(
        MidiRackSpec::decode_state(&bad),
        Err(DeviceContractError::MalformedState)
    );
}

#[test]
fn nested_two_level_midi_rack_preserves_ids_same_offset_order_bypass_saturation_and_budget() {
    // Outer rack hosts TWO nested inner racks (4 parallel leaf transposes total):
    //   Inner A: +4 st, +7 st
    //   Inner B: +7 st (duplicate pitch!), +12 st
    let build_two_level = |inner_a_b1_bypass: bool| {
        let inner_caps = MidiRackCaps {
            max_active_occurrences: MIDI_RACK_MAX_BRANCH_ACTIVE_OCCURRENCES,
            ..MidiRackCaps::default()
        };
        let inner_a = PreparedMidiRack::with_caps(
            NonZeroU64::new(2).unwrap(),
            [NonZeroU64::new(21).unwrap(), NonZeroU64::new(22).unwrap()],
            [false, inner_a_b1_bypass],
            [
                Some(Box::new(
                    PreparedTransposeMidiProcessor::new(4, TransposeOutOfRangePolicy::Refuse)
                        .unwrap(),
                )),
                Some(Box::new(
                    PreparedTransposeMidiProcessor::new(7, TransposeOutOfRangePolicy::Refuse)
                        .unwrap(),
                )),
            ],
            inner_caps,
        )
        .unwrap();
        let inner_b = PreparedMidiRack::with_caps(
            NonZeroU64::new(3).unwrap(),
            [NonZeroU64::new(31).unwrap(), NonZeroU64::new(32).unwrap()],
            [false, false],
            [
                Some(Box::new(
                    PreparedTransposeMidiProcessor::new(7, TransposeOutOfRangePolicy::Refuse)
                        .unwrap(),
                )),
                Some(Box::new(
                    PreparedTransposeMidiProcessor::new(12, TransposeOutOfRangePolicy::Refuse)
                        .unwrap(),
                )),
            ],
            inner_caps,
        )
        .unwrap();
        PreparedMidiRack::new(
            NonZeroU64::new(1).unwrap(),
            [NonZeroU64::new(10).unwrap(), NonZeroU64::new(20).unwrap()],
            [false, false],
            [Some(Box::new(inner_a)), Some(Box::new(inner_b))],
        )
        .unwrap()
    };

    let outer = build_two_level(false);
    // Full 2-level rack (3 racks + 4 leaves per twin) fits within 256 KiB pair budget!
    let mut pair = NativeMidiProcessorRuntimePair::new(&outer, test_limits()).unwrap();
    let mut out_buf = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }; 64];

    // Simultaneous NoteOn at frame 0 -> 4 distinct NoteOns in deterministic branch order:
    // 64 (inner A b0), 67 (inner A b1), 67 (inner B b0), 72 (inner B b1).
    let on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
    }];
    pair.begin_block();
    let n = pair.process_block(&on, 64, &mut out_buf, None).unwrap();
    pair.commit_block();
    assert_eq!(n, 4);
    let pitches: Vec<u8> = out_buf[..n]
        .iter()
        .filter_map(|e| match *e {
            NativeInstrumentEvent::NoteOn { pitch, .. } => Some(pitch),
            _ => None,
        })
        .collect();
    assert_eq!(pitches, vec![64, 67, 67, 72]);
    let mut ids: Vec<u64> = out_buf[..n]
        .iter()
        .filter_map(|e| match *e {
            NativeInstrumentEvent::NoteOn { occurrence_id, .. } => Some(occurrence_id),
            _ => None,
        })
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 4);

    // Saturated terminal delivery: output slice too small for 4 active NoteOffs refuses cleanly
    // without mutating committed active state; full flush afterwards leaves zero stuck notes!
    let mut tiny_buf = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }; 2];
    pair.begin_block();
    assert_eq!(
        pair.flush_active_note_offs(0, 64, &mut tiny_buf),
        Err(NativeMidiProcessorError::OutputEventCapacityExceeded)
    );
    pair.rollback_block();
    assert_eq!(pair.committed_active_occurrences(), 4);

    // Mid-note inner branch bypass via live history inheritance:
    // held note releases all 4 voices; next note emits only 3 (64, 67, 72).
    let outer_inner_bypass = build_two_level(true);
    let mut pair_bypass =
        NativeMidiProcessorRuntimePair::new(&outer_inner_bypass, test_limits()).unwrap();
    pair_bypass.inherit_from(&pair).unwrap();
    let rel_and_new = [
        NativeInstrumentEvent::NoteOff {
            frame_offset: 4,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 4,
            occurrence_id: 2,
            pitch: 60,
            velocity: 95,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 20,
            occurrence_id: 2,
        },
    ];
    pair_bypass.begin_block();
    let n2 = pair_bypass
        .process_block(&rel_and_new, 64, &mut out_buf, None)
        .unwrap();
    pair_bypass.commit_block();
    // Same-offset ordering at frame 4: all 4 NoteOffs precede the 3 NoteOns, then 3 NoteOffs at frame 20.
    assert_eq!(n2, 10);
    assert!(out_buf[..4].iter().all(|e| matches!(
        e,
        NativeInstrumentEvent::NoteOff {
            frame_offset: 4,
            ..
        }
    )));
    let new_pitches: Vec<u8> = out_buf[4..7]
        .iter()
        .filter_map(|e| match *e {
            NativeInstrumentEvent::NoteOn {
                frame_offset: 4,
                pitch,
                ..
            } => Some(pitch),
            _ => None,
        })
        .collect();
    assert_eq!(new_pitches, vec![64, 67, 72]);
    assert!(pair_bypass.committed_is_quiescent());

    // Full flush on original pair with adequate capacity releases all 4 held voices cleanly.
    pair.begin_block();
    let flushed = pair.flush_active_note_offs(0, 64, &mut out_buf).unwrap();
    pair.commit_block();
    assert_eq!(flushed, 4);
    assert!(pair.committed_is_quiescent());
}

#[test]
fn two_branch_midi_rack_preserves_distinct_ids_duplicate_pitches_bypass_and_refusal() {
    // Branch 0: +4 st, Branch 1: +4 st (identical duplicate pitch outputs!)
    let b0 = PreparedTransposeMidiProcessor::new(4, TransposeOutOfRangePolicy::Refuse).unwrap();
    let b1 = PreparedTransposeMidiProcessor::new(4, TransposeOutOfRangePolicy::Refuse).unwrap();
    let rack = PreparedMidiRack::new(
        NonZeroU64::new(1).unwrap(),
        [NonZeroU64::new(10).unwrap(), NonZeroU64::new(20).unwrap()],
        [false, false],
        [Some(Box::new(b0)), Some(Box::new(b1))],
    )
    .unwrap();
    let mut pair = NativeMidiProcessorRuntimePair::new(&rack, test_limits()).unwrap();
    let mut out_buf = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }; 32];

    // Simultaneous overlapping C4 notes -> 4 NoteOns on pitch 64 with 4 DISTINCT rack IDs!
    let on_batch = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 4,
            occurrence_id: 2,
            pitch: 60,
            velocity: 90,
        },
    ];
    pair.begin_block();
    let n = pair
        .process_block(&on_batch, 64, &mut out_buf, None)
        .unwrap();
    pair.commit_block();
    assert_eq!(n, 4);
    let on_ids: Vec<u64> = out_buf[..n]
        .iter()
        .filter_map(|e| match *e {
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch: 64,
                ..
            } => Some(occurrence_id),
            _ => None,
        })
        .collect();
    assert_eq!(on_ids.len(), 4);
    let mut sorted = on_ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        4,
        "duplicate pitches must carry distinct rack IDs"
    );

    // Toggle branch 1 bypass ON mid-note via live history inheritance:
    // held notes from BOTH branches still release cleanly; new note emits only branch 0!
    let rack_b1_bypass = PreparedMidiRack::new(
        NonZeroU64::new(1).unwrap(),
        [NonZeroU64::new(10).unwrap(), NonZeroU64::new(20).unwrap()],
        [false, true],
        [
            Some(Box::new(
                PreparedTransposeMidiProcessor::new(4, TransposeOutOfRangePolicy::Refuse).unwrap(),
            )),
            Some(Box::new(
                PreparedTransposeMidiProcessor::new(4, TransposeOutOfRangePolicy::Refuse).unwrap(),
            )),
        ],
    )
    .unwrap();
    let mut pair_bypass =
        NativeMidiProcessorRuntimePair::new(&rack_b1_bypass, test_limits()).unwrap();
    pair_bypass.inherit_from(&pair).unwrap();

    let release_and_new = [
        NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 2,
            occurrence_id: 2,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 10,
            occurrence_id: 3,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 20,
            occurrence_id: 3,
        },
    ];
    pair_bypass.begin_block();
    let n2 = pair_bypass
        .process_block(&release_and_new, 64, &mut out_buf, None)
        .unwrap();
    pair_bypass.commit_block();
    // 4 NoteOffs for held notes + 1 NoteOn (branch 0 only) + 1 NoteOff = 6 events!
    assert_eq!(n2, 6);
    assert!(pair_bypass.committed_is_quiescent());

    // Refusal (out-of-range transpose in branch) keeps committed state intact!
    let bad_note = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 99,
        pitch: 126,
        velocity: 100,
    }];
    pair.begin_block();
    assert!(
        pair.process_block(&bad_note, 64, &mut out_buf, None)
            .is_err()
    );
    pair.rollback_block();
    assert_eq!(pair.committed_active_occurrences(), 4);
}

#[test]
fn sort_native_midi_events_never_inverts_same_frame_note_on_and_off() {
    let mut events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 5,
            occurrence_id: 10,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 5,
            occurrence_id: 10,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 5,
            occurrence_id: 9,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 5,
            occurrence_id: 11,
            pitch: 60,
            velocity: 90,
        },
    ];
    crate::midi_processor::sort_native_midi_events(&mut events);
    assert!(matches!(
        events[0],
        NativeInstrumentEvent::NoteOff {
            frame_offset: 5,
            occurrence_id: 9
        }
    ));
    assert!(matches!(
        events[1],
        NativeInstrumentEvent::NoteOn {
            frame_offset: 5,
            occurrence_id: 10,
            ..
        }
    ));
    assert!(matches!(
        events[2],
        NativeInstrumentEvent::NoteOn {
            frame_offset: 5,
            occurrence_id: 11,
            ..
        }
    ));
    assert!(matches!(
        events[3],
        NativeInstrumentEvent::NoteOff {
            frame_offset: 5,
            occurrence_id: 10
        }
    ));
}

#[test]
fn preflight_enforces_narrowed_child_branch_active_cap() {
    // Rack active cap = 4 -> max_branch_active = 2, while child prepared with default cap 64.
    let rack = PreparedMidiRack::with_caps(
        NonZeroU64::new(1).unwrap(),
        [NonZeroU64::new(10).unwrap(), NonZeroU64::new(20).unwrap()],
        [false, true],
        [
            Some(Box::new(
                PreparedTransposeMidiProcessor::new(0, TransposeOutOfRangePolicy::Refuse).unwrap(),
            )),
            None,
        ],
        MidiRackCaps {
            max_active_occurrences: 4,
            ..MidiRackCaps::default()
        },
    )
    .unwrap();
    let mut pair = NativeMidiProcessorRuntimePair::new(&rack, test_limits()).unwrap();
    let mut out = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }; 16];
    let three_notes = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 1,
            occurrence_id: 2,
            pitch: 64,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 2,
            occurrence_id: 3,
            pitch: 67,
            velocity: 100,
        },
    ];
    pair.begin_block();
    assert_eq!(
        pair.process_block(&three_notes, 64, &mut out, None),
        Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded)
    );
    pair.rollback_block();
    assert!(pair.committed_is_quiescent());
}

#[test]
fn bypassed_branch_does_not_leak_pending_empty_input_work() {
    use crate::midi_processor::{
        MidiProcessorOutput, MutableMidiProcessorRuntime, PreparedNativeMidiProcessor,
    };
    struct PendingCcRuntime;
    impl MutableMidiProcessorRuntime for PendingCcRuntime {
        fn preflight_block(
            &self,
            _: &[NativeInstrumentEvent],
            frame_count: usize,
            output_capacity: usize,
            _: Option<&dyn crate::NativeInstrumentClock>,
        ) -> Result<usize, NativeMidiProcessorError> {
            if frame_count == 0 {
                return Err(NativeMidiProcessorError::InvalidInputEventBatch);
            }
            if output_capacity == 0 {
                return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
            }
            Ok(1)
        }
        fn process_block(
            &mut self,
            _: &[NativeInstrumentEvent],
            _: usize,
            output: &mut MidiProcessorOutput<'_>,
            _: Option<&dyn crate::NativeInstrumentClock>,
        ) {
            let _ = output.charge_work(1);
            let _ = output.push(NativeInstrumentEvent::ControlChange {
                frame_offset: 0,
                cc: 1,
                value: 64,
            });
        }
        fn preflight_flush_active_note_offs(
            &self,
            _: usize,
            _: usize,
            _: usize,
        ) -> Result<usize, NativeMidiProcessorError> {
            Ok(0)
        }
        fn flush_active_note_offs(&mut self, _: usize, _: &mut MidiProcessorOutput<'_>) {}
        fn active_occurrence_count(&self) -> usize {
            0
        }
        fn is_quiescent(&self) -> bool {
            true
        }
        fn has_pending_empty_input_work(&self) -> bool {
            true
        }
        fn reset(&mut self) {}
        fn can_copy_history_from(&self, _: &dyn MutableMidiProcessorRuntime) -> bool {
            true
        }
        fn copy_history_from(&mut self, _: &dyn MutableMidiProcessorRuntime) {}
        fn fixed_storage_bytes(&self) -> usize {
            std::mem::size_of::<Self>()
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    struct PendingCcFactory;
    impl PreparedNativeMidiProcessor for PendingCcFactory {
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_twin_bytes(&self) -> usize {
            std::mem::size_of::<PendingCcRuntime>()
        }
        fn max_input_events_per_block(&self) -> usize {
            16
        }
        fn max_output_events_per_block(&self) -> usize {
            16
        }
        fn max_active_occurrences(&self) -> usize {
            16
        }
        fn max_work_units_per_block(&self) -> usize {
            64
        }
        fn create_runtime(
            &self,
        ) -> Result<Box<dyn MutableMidiProcessorRuntime>, NativeMidiProcessorError> {
            Ok(Box::new(PendingCcRuntime))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    let rack = PreparedMidiRack::with_caps(
        NonZeroU64::new(9).unwrap(),
        [NonZeroU64::new(91).unwrap(), NonZeroU64::new(92).unwrap()],
        [true, true],
        [Some(Box::new(PendingCcFactory)), None],
        MidiRackCaps::default(),
    )
    .unwrap();
    let mut rt = rack.create_runtime().unwrap();
    assert!(!rt.has_pending_empty_input_work());
    assert_eq!(rt.preflight_block(&[], 64, 16, None), Ok(0));
    let mut buf = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }; 16];
    let mut out = MidiProcessorOutput::new(&mut buf, 16, 64);
    rt.process_block(&[], 64, &mut out, None);
    assert_eq!(out.len(), 0);
}

#[test]
fn midi_rack_branch_bypass_automation_and_semantics() {
    use crate::NativeParameterAutomation;
    use hex_lattice_contract::{
        DeviceContractError, NativeDeviceMetadata, ParameterAccess, ParameterAutomation,
        ParameterId, ParameterValue,
    };

    struct BranchBypassStepAutomation {
        ids: [ParameterId; 2],
        split_offset: usize,
    }

    impl NativeParameterAutomation for BranchBypassStepAutomation {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }

        fn value_at(&self, parameter: ParameterId, sample_offset: usize) -> Option<ParameterValue> {
            if parameter == PARAM_MIDI_RACK_BRANCH_1_BYPASS {
                // Active before split_offset, bypassed from split_offset onward.
                Some(ParameterValue::Bool(sample_offset >= self.split_offset))
            } else if parameter == PARAM_MIDI_RACK_BRANCH_2_BYPASS {
                // Bypassed before split_offset, active from split_offset onward.
                Some(ParameterValue::Bool(sample_offset < self.split_offset))
            } else {
                None
            }
        }
    }

    let empty = crate::midi_processor::NativeMidiProcessorRegistry::new(&[]).unwrap();
    let def = MidiRackDefinition::new(empty).unwrap();
    let state = def.default_state().unwrap();
    for id in [
        PARAM_MIDI_RACK_BRANCH_1_BYPASS,
        PARAM_MIDI_RACK_BRANCH_2_BYPASS,
    ] {
        let semantics = def
            .parameter_semantics_for_state(&state, id)
            .unwrap()
            .expect("branch bypass semantics must be declared");
        assert_eq!(semantics.access, ParameterAccess::ReadWrite);
        assert_eq!(
            semantics.automation,
            ParameterAutomation::DeviceArrangementEnvelope
        );
    }
    assert_eq!(
        def.parameter_semantics_for_state(&state, ParameterId::from_static(999)),
        Err(DeviceContractError::UnknownParameter)
    );

    // Branch 0: +5 st, Branch 1: +12 st, both statically unbypassed.
    let b0 = PreparedTransposeMidiProcessor::new(5, TransposeOutOfRangePolicy::Refuse).unwrap();
    let b1 = PreparedTransposeMidiProcessor::new(12, TransposeOutOfRangePolicy::Refuse).unwrap();
    let rack = PreparedMidiRack::new(
        NonZeroU64::new(1).unwrap(),
        [NonZeroU64::new(10).unwrap(), NonZeroU64::new(20).unwrap()],
        [false, false],
        [Some(Box::new(b0)), Some(Box::new(b1))],
    )
    .unwrap();
    let mut pair = NativeMidiProcessorRuntimePair::new(&rack, test_limits()).unwrap();
    let mut out_buf = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }; 32];
    let automation = BranchBypassStepAutomation {
        ids: [
            PARAM_MIDI_RACK_BRANCH_1_BYPASS,
            PARAM_MIDI_RACK_BRANCH_2_BYPASS,
        ],
        split_offset: 16,
    };

    // Note 1 at offset 4 (only branch 0 active -> +5 = 65);
    // Note 2 at offset 20 (only branch 1 active -> +12 = 72);
    // Both released cleanly at offsets 32 and 40.
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 4,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 20,
            occurrence_id: 2,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 32,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 40,
            occurrence_id: 2,
        },
    ];
    pair.begin_block();
    let n = pair
        .process_block_with_automation(&events, 64, &mut out_buf, None, Some(&automation))
        .unwrap();
    pair.commit_block();
    assert_eq!(n, 4);
    let note_ons: Vec<(usize, u8)> = out_buf[..n]
        .iter()
        .filter_map(|e| match *e {
            NativeInstrumentEvent::NoteOn {
                frame_offset,
                pitch,
                ..
            } => Some((frame_offset, pitch)),
            _ => None,
        })
        .collect();
    assert_eq!(note_ons, vec![(4, 65), (20, 72)]);
    assert!(pair.committed_is_quiescent());
}

#[test]
fn failure_in_second_rack_twin_refuses_the_whole_pair() {
    use crate::midi_processor::{MutableMidiProcessorRuntime, PreparedNativeMidiProcessor};
    use std::sync::atomic::{AtomicBool, Ordering};
    struct FailSecond(PreparedTransposeMidiProcessor, AtomicBool);
    impl PreparedNativeMidiProcessor for FailSecond {
        fn runtime_version(&self) -> u32 {
            self.0.runtime_version()
        }
        fn declared_twin_bytes(&self) -> usize {
            self.0.declared_twin_bytes()
        }
        fn max_input_events_per_block(&self) -> usize {
            self.0.max_input_events_per_block()
        }
        fn max_output_events_per_block(&self) -> usize {
            self.0.max_output_events_per_block()
        }
        fn max_active_occurrences(&self) -> usize {
            self.0.max_active_occurrences()
        }
        fn max_work_units_per_block(&self) -> usize {
            self.0.max_work_units_per_block()
        }
        fn create_runtime(
            &self,
        ) -> Result<Box<dyn MutableMidiProcessorRuntime>, NativeMidiProcessorError> {
            if self.1.swap(true, Ordering::Relaxed) {
                return Err(NativeMidiProcessorError::RuntimeCreationFailed);
            }
            self.0.create_runtime()
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    let processor =
        PreparedTransposeMidiProcessor::new(4, TransposeOutOfRangePolicy::Refuse).unwrap();
    let rack = PreparedMidiRack::with_caps(
        NonZeroU64::new(9).unwrap(),
        [NonZeroU64::new(91).unwrap(), NonZeroU64::new(92).unwrap()],
        [false, false],
        [
            None,
            Some(Box::new(FailSecond(processor, AtomicBool::new(false)))),
        ],
        MidiRackCaps::default(),
    )
    .unwrap();
    assert!(matches!(
        NativeMidiProcessorRuntimePair::new(&rack, test_limits()),
        Err(NativeMidiProcessorError::RuntimeCreationFailed)
    ));
}
