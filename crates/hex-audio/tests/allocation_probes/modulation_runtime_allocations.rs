//! Isolated modulation transaction probe, not native callback integration.
use hex_lattice::{
    ModulationRoute, ModulationRuntime, ModulationSourceBank, ModulationSourceId, ModulationTarget,
    NativeParameterAutomation, PreparedModulation, PreparedModulationSource,
    SourceModulationParameter,
};
use hex_lattice_contract::{
    DeviceContractError, ParameterAccess, ParameterAutomation, ParameterChangeImpact,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSemantics, ParameterSmoothing, ParameterStepping,
    ParameterValue,
};
use std::hint::black_box;

fn gain_target() -> ModulationTarget {
    ModulationTarget {
        descriptor: ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: hex_lattice_contract::ParameterLabel::from_static("gain"),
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
    }
}

#[test]
fn fixed_gain_reach_renders_scalar_and_block_without_allocating_or_freeing() {
    let mut target = gain_target();
    target.descriptor.presentation = ParameterPresentation::LinearAmplitudeDecibels;
    let id = target.descriptor.id;
    let route = ModulationRoute {
        source: 0,
        target: id,
        amount: 5. / hex_lattice::GAIN_DEPTH_DB,
        range: [-1., 1.],
    };
    let program =
        PreparedModulation::with_gain_depths(&[target], &[], &[route], 1, None, None).unwrap();
    let mut values = [None; 128];
    let sources: [&[f32]; 1] = [&[1.; 128]];
    let counts = allocation_counter::measure(|| {
        let block = program.block(None, &sources, 128).unwrap();
        block.fill_target_values(id, &mut values).unwrap();
        assert_eq!(block.value_at(id, 127), values[127]);
    });
    assert!(
        matches!(values[127], Some(ParameterValue::Float(amplitude)) if (amplitude - 0.8891397).abs() < 1e-6)
    );
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
}

fn prepared() -> ModulationRuntime {
    let target = gain_target();
    let id = target.descriptor.id;
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: id,
            amount: 0.1,
            range: [-1.0, 1.0],
        }],
        1,
    )
    .unwrap();
    let source =
        PreparedModulationSource::free(ModulationSourceId::new(1).unwrap(), 48_000.0, 7.0, 0.0)
            .unwrap();
    ModulationRuntime::new(ModulationSourceBank::new(&[source], 128).unwrap(), program).unwrap()
}

#[test]
fn chunk_transactions_do_not_allocate_or_free() {
    let mut runtime = prepared();
    let mut next = prepared();
    let id = ModulationSourceId::new(1).unwrap();
    let rate = PreparedModulationSource::free(id, 48_000.0, 14.0, 0.0).unwrap();
    let counts = allocation_counter::measure(|| {
        for _ in 0..32 {
            runtime.reset(id, 0.0).unwrap();
            runtime.begin();
            runtime.retarget(rate).unwrap();
            runtime
                .render_chunk(128, None, |block| {
                    for index in 0..128 {
                        black_box(block.value_at(ParameterId::from_static(1), index));
                    }
                    Ok(())
                })
                .unwrap();
            runtime.commit().unwrap();
            next.inherit_committed(&runtime).unwrap();
            next.begin();
            assert!(
                next.render_chunk(128, None, |_| Err(
                    DeviceContractError::InvalidParameterValue
                ))
                .is_err()
            );
            next.rollback();
        }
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
}

#[test]
fn math_with_two_incoming_signals_does_not_allocate_or_free() {
    use hex_lattice::ModulationMathOperation;

    let math = PreparedModulationSource::math(
        ModulationSourceId::new(4).unwrap(),
        48_000,
        [0.125, 0.75],
        ModulationMathOperation::Multiply,
    )
    .unwrap();
    probe_routed_composition(
        math,
        &[
            SourceModulationParameter::MathA,
            SourceModulationParameter::MathB,
        ],
    );
}

#[test]
fn mix_with_three_incoming_signals_does_not_allocate_or_free() {
    let mix = PreparedModulationSource::mix(
        ModulationSourceId::new(4).unwrap(),
        48_000,
        [0.125, 0.75],
        0.5,
    )
    .unwrap();
    probe_routed_composition(
        mix,
        &[
            SourceModulationParameter::MixA,
            SourceModulationParameter::MixB,
            SourceModulationParameter::MixBlend,
        ],
    );
}

fn probe_routed_composition(
    composition: PreparedModulationSource,
    parameters: &[SourceModulationParameter],
) {
    use hex_lattice::{PreparedModulationState, SourceModulationRoute};

    let id = |value| ModulationSourceId::new(value).unwrap();
    let mut sources = vec![
        PreparedModulationSource::free(id(1), 48_000.0, 7.0, 0.0).unwrap(),
        PreparedModulationSource::free(id(2), 48_000.0, 11.0, 0.25).unwrap(),
    ];
    if parameters.len() == 3 {
        sources.push(PreparedModulationSource::free(id(3), 48_000.0, 17.0, 0.5).unwrap());
    }
    let composition_index = sources.len();
    sources.push(composition);
    let target = gain_target();
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: composition_index,
            target: target.descriptor.id,
            amount: 0.25,
            range: [-1.0, 1.0],
        }],
        sources.len(),
    )
    .unwrap();
    let incoming: Vec<_> = parameters
        .iter()
        .copied()
        .enumerate()
        .map(|(source, parameter)| SourceModulationRoute {
            source,
            target: composition_index,
            parameter,
            amount: 0.25,
            range: [-1.0, 1.0],
        })
        .collect();
    let prepared =
        PreparedModulationState::with_source_routes(sources, program, 128, &incoming).unwrap();
    let mut runtime = prepared.prepare().unwrap();
    let mut successor = prepared.prepare().unwrap();
    let counts = allocation_counter::measure(|| {
        for _ in 0..8 {
            runtime.begin();
            runtime
                .render_chunk(128, None, |block| {
                    for frame in 0..128 {
                        black_box(block.value_at(target.descriptor.id, frame));
                    }
                    Ok(())
                })
                .unwrap();
            runtime.commit().unwrap();
            successor.inherit_committed(&runtime).unwrap();
            successor.begin();
            successor.render_chunk(128, None, |_| Ok(())).unwrap();
            successor.rollback();
        }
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
}

#[test]
fn curve_pitch_slew_and_note_restart_need_no_callback_allocations() {
    use hex_lattice::{CURVE_POINTS, CurveOptions, CurveUnit, LfoTrigger};
    let source = PreparedModulationSource::curve(
        ModulationSourceId::new(1).unwrap(),
        48_000,
        std::array::from_fn::<_, CURVE_POINTS, _>(|i| i as i8),
        4,
    )
    .unwrap()
    .with_curve_options(
        CurveOptions {
            unit: CurveUnit::Pitch,
            trigger: LfoTrigger::RandomNote,
            smoothing_micros: 2500,
            ..Default::default()
        },
        120.,
        200.,
    )
    .unwrap();
    probe_instrument_event_source(source, false);
}

#[test]
fn steps_read_notes_and_shift_phase_without_allocating_or_freeing() {
    use hex_lattice::{ModulationStepDirection, StepOptions, StepTrigger};
    for trigger in [
        StepTrigger::Restart,
        StepTrigger::Random,
        StepTrigger::Advance,
    ] {
        let source = PreparedModulationSource::steps(
            ModulationSourceId::new(1).unwrap(),
            48_000,
            &[-32767, 0, 32767],
            3,
            ModulationStepDirection::PingPong,
        )
        .unwrap()
        .with_step_options(StepOptions {
            phase_tenths: 925,
            positive: true,
            trigger,
            ..Default::default()
        })
        .unwrap();
        probe_instrument_event_source(source, false);
    }
}

#[test]
fn note_counter_reads_the_borrowed_events_without_allocating_or_freeing() {
    let source = PreparedModulationSource::note_counter(
        ModulationSourceId::new(1).unwrap(),
        48_000,
        16,
        3,
        true,
    )
    .unwrap();
    probe_instrument_event_source(source, false);
}

#[test]
fn note_ramp_reads_the_borrowed_events_without_allocating_or_freeing() {
    let source = PreparedModulationSource::note_ramp(
        ModulationSourceId::new(1).unwrap(),
        48_000,
        33,
        hex_lattice::ModulationRampCurve::EaseIn,
        true,
        true,
    )
    .unwrap();
    probe_instrument_event_source(source, false);
}

#[test]
fn ahd_release_borrows_note_offs_without_allocating_or_freeing() {
    let source = PreparedModulationSource::ahd_on_release(
        ModulationSourceId::new(1).unwrap(),
        48_000,
        [16, 17, 32],
        [
            hex_lattice::ModulationRampCurve::EaseIn,
            hex_lattice::ModulationRampCurve::EaseOut,
        ],
        true,
    )
    .unwrap();
    probe_instrument_event_source(source, true);
}

fn probe_instrument_event_source(source: PreparedModulationSource, release: bool) {
    use hex_lattice::{NativeInstrumentEvent, PreparedModulationState};

    let target = gain_target();
    let id = target.descriptor.id;
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: id,
            amount: 0.25,
            range: [-1.0, 1.0],
        }],
        1,
    )
    .unwrap();
    let declaration = PreparedModulationState::new(vec![source], program, 128).unwrap();
    let mut runtime = declaration.prepare().unwrap();
    let events: [NativeInstrumentEvent; 128] = std::array::from_fn(|offset| {
        let frame_offset = offset / 2;
        let occurrence_id = offset as u64 + 1;
        if release {
            NativeInstrumentEvent::NoteOff {
                frame_offset,
                occurrence_id,
            }
        } else {
            NativeInstrumentEvent::NoteOn {
                frame_offset,
                occurrence_id,
                pitch: 60,
                velocity: 100,
            }
        }
    });
    let counts = allocation_counter::measure(|| {
        runtime.begin();
        runtime
            .render_instrument_chunk(128, None, None, &events, |block| {
                for frame in 0..128 {
                    black_box(block.value_at(id, frame));
                }
                Ok(())
            })
            .unwrap();
        runtime.commit().unwrap();
        runtime.reset_all();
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
}

#[test]
fn beat_delayed_adsr_tracks_held_events_without_allocating_or_freeing() {
    probe_adsr_gate(hex_lattice::AdsrDelay::Beats {
        microbeats: 1000,
        fallback_micro_bpm: 120_000_000,
    });
}

#[test]
fn adsr_and_held_note_gate_render_without_allocating_or_freeing() {
    probe_adsr_gate(hex_lattice::AdsrDelay::Frames(0));
}

fn probe_adsr_gate(delay: hex_lattice::AdsrDelay) {
    use hex_lattice::{NativeInstrumentEvent, PreparedModulationState};
    let source = PreparedModulationSource::adsr(
        ModulationSourceId::new(1).unwrap(),
        48_000,
        [3, 4, 8],
        0.5,
        true,
    )
    .unwrap()
    .with_adsr_delay(delay)
    .unwrap();
    let target = gain_target();
    let id = target.descriptor.id;
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: id,
            amount: 0.25,
            range: [-1.0, 1.0],
        }],
        1,
    )
    .unwrap();
    let declaration = PreparedModulationState::new(vec![source], program, 128).unwrap();
    let mut runtime = declaration.prepare().unwrap();
    let mut successor = declaration.prepare().unwrap();
    let events: [NativeInstrumentEvent; 128] = std::array::from_fn(|offset| {
        let occurrence_id = (offset % 64) as u64 + 1;
        if offset < 64 {
            NativeInstrumentEvent::NoteOn {
                frame_offset: offset,
                occurrence_id,
                pitch: 60,
                velocity: 100,
            }
        } else {
            NativeInstrumentEvent::NoteOff {
                frame_offset: offset,
                occurrence_id,
            }
        }
    });
    // The host admits 64 held occurrences. Reject 128 note-ons, roll back
    // and immediately admit the same event count as 64 on/off pairs.
    let excessive: [NativeInstrumentEvent; 128] =
        std::array::from_fn(|i| NativeInstrumentEvent::NoteOn {
            frame_offset: i / 2,
            occurrence_id: i as u64 + 1,
            pitch: 60,
            velocity: 100,
        });
    let counts = allocation_counter::measure(|| {
        runtime.begin();
        assert_eq!(
            runtime.render_instrument_chunk(128, None, None, &excessive, |_| panic!(
                "overfull gate reached the provider"
            )),
            Err(DeviceContractError::RuntimeBudgetExceeded)
        );
        runtime.rollback();
        runtime.begin();
        runtime
            .render_instrument_chunk(128, None, None, &events, |block| {
                for offset in 0..128 {
                    black_box(block.value_at(id, offset));
                }
                Ok(())
            })
            .unwrap();
        runtime.commit().unwrap();
        successor.inherit_committed(&runtime).unwrap();
        successor.reset_all();
    });
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0),
    );
}

#[test]
fn note_snapshots_render_and_glide_without_allocating_or_freeing() {
    assert_snapshot_render(&[(60, i16::MAX), (64, -i16::MAX / 2), (67, i16::MAX / 2)]);
    let full: Vec<_> = (0u8..=127)
        .map(|p| (p, (i16::from(p) - 64) * 500))
        .collect();
    assert_snapshot_render(&full);
}

fn assert_snapshot_render(entries: &[(u8, i16)]) {
    use hex_lattice::{NativeInstrumentEvent, PreparedModulationState};

    let source = PreparedModulationSource::note_snapshots(
        ModulationSourceId::new(1).unwrap(),
        48_000,
        16,
        entries,
    )
    .unwrap();
    let target = gain_target();
    let id = target.descriptor.id;
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: id,
            amount: 1.0,
            range: [-1.0, 1.0],
        }],
        1,
    )
    .unwrap();
    let declaration = PreparedModulationState::new(vec![source], program, 128).unwrap();
    let mut runtime = declaration.prepare().unwrap();
    let mut successor = declaration.prepare().unwrap();
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 4,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 8,
            occurrence_id: 2,
            pitch: 62, // unmapped in the sparse keyboard
            velocity: 90,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 12,
            occurrence_id: 3,
            pitch: 64, // mid-glide retarget
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 64,
            occurrence_id: 4,
            pitch: 67,
            velocity: 100,
        },
    ];
    let counts = allocation_counter::measure(|| {
        runtime.begin();
        runtime
            .render_instrument_chunk(128, None, None, &events, |block| {
                for offset in 0..128 {
                    black_box(block.value_at(id, offset));
                }
                Ok(())
            })
            .unwrap();
        runtime.commit().unwrap();
        successor.inherit_committed(&runtime).unwrap();
        successor.reset_all();
    });
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0),
    );
}

#[test]
fn utility_graph_modulation_transactions_do_not_allocate_or_free() {
    probe_utility_graph(None, false);
}

#[test]
fn utility_graph_with_lfo_rate_modulation_does_not_allocate_or_free() {
    probe_utility_graph(Some(SourceModulationParameter::FreeLfoRate), false);
}

#[test]
fn utility_graph_with_tempo_lfo_rate_modulation_does_not_allocate_or_free() {
    probe_utility_graph(Some(SourceModulationParameter::TempoLfoRate), false);
}

#[test]
fn utility_graph_with_bipolar_audio_rate_modulation_does_not_allocate_or_free() {
    probe_utility_graph(None, true);
}

#[test]
fn utility_graph_with_steps_replays_exact_pcm_without_allocating_or_freeing() {
    probe_utility_steps(false);
}

#[test]
fn utility_graph_with_transport_steps_replays_exact_pcm_without_allocating_or_freeing() {
    probe_utility_steps(true);
}

fn probe_utility_steps(transport: bool) {
    use hex_devices::utility::{
        MAX_UTILITY_GAIN, UTILITY_DEFINITION, UTILITY_TYPE_ID, UtilityDefinition, parameter::GAIN,
    };
    use hex_lattice::{
        ModulationStepDirection, NativeRuntimeChain, PreparedModulationState,
        PreparedNativeProcessor, PreparedProcessorFactory, PreparedRuntimeInstance,
        ProcessorChainOwner, StereoMatrix,
    };
    use hex_lattice_contract::NativeDeviceMetadata;
    use std::sync::Arc;

    let state = UTILITY_DEFINITION.default_state().unwrap();
    let factory = UtilityDefinition::prepare_owned_automated_filter(&state, 48_000).unwrap();
    let target = ModulationTarget {
        descriptor: *UTILITY_DEFINITION
            .descriptors()
            .iter()
            .find(|d| d.id == GAIN)
            .unwrap(),
        semantics: factory.parameter_modulation_semantics(GAIN).unwrap(),
        base: UTILITY_DEFINITION.read_parameter(&state, GAIN).unwrap(),
    };
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: GAIN,
            amount: 1.0,
            range: [-1.0, 1.0],
        }],
        1,
    )
    .unwrap();
    const BEATS_PER_STEP: u64 = 1 << 30;
    struct ArrangementClock(usize);
    impl hex_lattice::NativeInstrumentClock for ArrangementClock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some((self.0 + offset) as u64 * BEATS_PER_STEP / 5)
        }
    }
    let id = ModulationSourceId::new(1).unwrap();
    let pattern = &[-32767, 32767];
    let steps = if transport {
        PreparedModulationSource::transport_steps(
            id,
            48_000,
            pattern,
            BEATS_PER_STEP,
            ModulationStepDirection::Forward,
        )
    } else {
        PreparedModulationSource::steps(id, 48_000, pattern, 5, ModulationStepDirection::Forward)
    }
    .unwrap();
    let prepared = PreparedRuntimeInstance {
        modulation: Some(PreparedModulationState::new(vec![steps], program, 7).unwrap()),
        automation: Default::default(),
        meter: Default::default(),
        owner: ProcessorChainOwner::Track(1),
        device_id: 1,
        device_type: UTILITY_TYPE_ID,
        matrix: StereoMatrix::identity(),
        bypassed: false,
        sample_rate: 48_000,
        configuration: Some(Arc::new(state)),
        definition: Some(PreparedProcessorFactory::Legacy(Arc::new(factory))),
    };
    let mut chain = NativeRuntimeChain::new_prepared(vec![prepared]).unwrap();
    let input = [0.03125, -0.03125];
    let expected: [[f32; 2]; 16] = std::array::from_fn(|frame| {
        if (frame / 5).is_multiple_of(2) {
            [0.0; 2]
        } else {
            input.map(|sample| sample * MAX_UTILITY_GAIN)
        }
    });
    let counts = allocation_counter::measure(|| {
        for commit in [false, true] {
            let mut frames = [input; 16];
            chain.begin_block();
            for range in [0..9, 9..16] {
                let clock = ArrangementClock(range.start);
                let clock = transport.then_some(&clock as &dyn hex_lattice::NativeInstrumentClock);
                chain
                    .process_range_with_clock(0..1, black_box(&mut frames[range]), clock, clock)
                    .unwrap();
            }
            assert_eq!(frames, expected);
            if commit {
                chain.commit_block();
            } else {
                chain.rollback_block();
            }
        }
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
}

fn probe_utility_graph(rate_route: Option<SourceModulationParameter>, audio_rate: bool) {
    let id = ModulationSourceId::new(2).unwrap();
    let input = if audio_rate {
        PreparedModulationSource::audio_rate(id, 48_000)
    } else {
        PreparedModulationSource::envelope_follower(id, 48_000, 0.005, 0.05)
    }
    .unwrap();
    probe_modulated_utility(rate_route, input, if audio_rate { -0.05 } else { -0.1 });
}

#[test]
fn routed_audio_modulation_follows_chunk_boundaries_without_touching_main_or_allocating() {
    use hex_devices::utility::{UTILITY_DEFINITION, UTILITY_TYPE_ID, UtilityDefinition, parameter};
    use hex_lattice::{
        ModulationInputs, NativeRuntimeChain, PreparedModulationState, PreparedNativeProcessor,
        PreparedProcessorFactory, PreparedRuntimeInstance, ProcessorChainOwner,
        StageProcessContext, StereoMatrix,
    };
    use hex_lattice_contract::NativeDeviceMetadata;
    use std::sync::Arc;
    let state = UTILITY_DEFINITION.default_state().unwrap();
    let definition = UtilityDefinition::prepare_owned_automated_filter(&state, 48_000).unwrap();
    let id = parameter::GAIN;
    let source = ModulationSourceId::new(1).unwrap();
    let target = ModulationTarget {
        descriptor: *UTILITY_DEFINITION
            .descriptors()
            .iter()
            .find(|d| d.id == id)
            .unwrap(),
        semantics: definition.parameter_modulation_semantics(id).unwrap(),
        base: UTILITY_DEFINITION.read_parameter(&state, id).unwrap(),
    };
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: id,
            amount: 0.01,
            range: [-1., 1.],
        }],
        1,
    )
    .unwrap();
    let modulation = PreparedModulationState::with_source_routes(
        vec![PreparedModulationSource::audio_rate(source, 48_000).unwrap()],
        program,
        17,
        &[],
    )
    .unwrap();
    let mut chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
        modulation: Some(modulation),
        automation: Default::default(),
        meter: Default::default(),
        owner: ProcessorChainOwner::Track(1),
        device_id: 1,
        device_type: UTILITY_TYPE_ID,
        matrix: StereoMatrix::identity(),
        bypassed: false,
        sample_rate: 48_000,
        configuration: Some(Arc::new(state)),
        definition: Some(PreparedProcessorFactory::Legacy(Arc::new(definition))),
    }])
    .unwrap();
    let key: [[_; 2]; 49] = std::array::from_fn(|i| [i as f32 / 32. - 0.75; 2]);
    let dry = [0.125, -0.25];
    let mut frames = [dry; 47];
    let counts = allocation_counter::measure(|| {
        let lanes = [(source, &key[..])];
        let tracks = ModulationInputs::new(&lanes).unwrap();
        chain.begin_block();
        let process = |chain: &mut NativeRuntimeChain, frames: &mut [[f32; 2]], inputs| {
            chain.process_range_tapped_with_context(
                0..1,
                frames,
                StageProcessContext::new(37, None, None).with_modulation_inputs(inputs),
                &mut |_, _, _, _, _, _| {},
            )
        };
        assert!(process(&mut chain, &mut frames, tracks).is_err());
        assert_eq!(frames, [dry; 47]);
        chain.rollback_block();
        chain.begin_block();
        process(&mut chain, &mut frames, tracks.window(1..48).unwrap()).unwrap();
        chain.commit_block();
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
    // Utility's top three quarters of gain travel span 53 dB.
    for (frame, key) in frames.iter().zip(&key[1..48]) {
        let ratio = 10.0_f32.powf(0.01 * key[0] * 53. / 0.75 / 20.);
        for (sample, base) in frame.iter().zip(dry) {
            assert!((sample - base * ratio).abs() < 1e-6);
        }
    }
}

#[test]
fn shaped_audio_modulation_filters_and_rms_do_not_allocate() {
    let id = ModulationSourceId::new(2).unwrap();
    let tap =
        PreparedModulationSource::audio_rate_with_input(id, 48_000, 1.5, Some(300), true).unwrap();
    let rms = PreparedModulationSource::envelope_follower_with_input(
        id,
        48_000,
        0.005,
        0.05,
        2.,
        hex_dsp::EnvelopeAveraging::Rms,
    )
    .unwrap();
    for input in [tap, rms] {
        probe_modulated_utility(None, input, -0.05);
    }
}

fn probe_modulated_utility(
    rate_route: Option<SourceModulationParameter>,
    input: PreparedModulationSource,
    right: f32,
) {
    use hex_devices::{
        modulation::macro_four,
        utility::{UTILITY_DEFINITION, UTILITY_TYPE_ID, UtilityDefinition, parameter},
    };
    use hex_lattice::PreparedNativeProcessor;
    use hex_lattice::{
        LfoWaveform, NativeRuntimeChain, PreparedModulationState, PreparedProcessorFactory,
        PreparedRuntimeInstance, ProcessorChainOwner, SourceModulationRoute, StereoMatrix,
    };
    use hex_lattice_contract::NativeDeviceMetadata;
    use std::sync::Arc;
    let build = |waveform| {
        let state = UTILITY_DEFINITION.default_state().unwrap();
        let id = parameter::GAIN;
        let definition = UtilityDefinition::prepare_owned_automated_filter(&state, 48_000).unwrap();
        let target = ModulationTarget {
            descriptor: *UTILITY_DEFINITION
                .descriptors()
                .iter()
                .find(|d| d.id == id)
                .unwrap(),
            semantics: definition.parameter_modulation_semantics(id).unwrap(),
            base: UTILITY_DEFINITION.read_parameter(&state, id).unwrap(),
        };
        let program = PreparedModulation::new(
            &[target],
            &[0, 1, 2, 3, 4, 5].map(|source| ModulationRoute {
                source,
                target: id,
                amount: 0.01,
                range: [-1.0, 1.0],
            }),
            6,
        )
        .unwrap();
        let oscillator = ModulationSourceId::new(1).unwrap();
        let source = if rate_route == Some(SourceModulationParameter::FreeLfoRate) {
            PreparedModulationSource::free_with_waveform(
                oscillator, 48_000.0, 12_000.0, 0.0, waveform,
            )
        } else {
            PreparedModulationSource::tempo_with_waveform(
                oscillator, 48_000.0, 120.0, 4.0, 0.0, waveform,
            )
        }
        .unwrap();

        let settings = macro_four::Settings {
            values: [0.0, 0.25, 0.5, 0.75],
        };
        let macro_id = ModulationSourceId::new(3).unwrap();
        let sources = vec![source, input]
            .into_iter()
            .chain(macro_four::VALUE_PARAMETERS.map(|parameter| {
                let output = macro_four::output_for_parameter(parameter).unwrap();
                settings.prepare(macro_id, 48_000, output).unwrap()
            }))
            .collect();
        let mut source_routes = vec![SourceModulationRoute {
            source: 0,
            target: 5,
            parameter: SourceModulationParameter::MacroValue,
            amount: 0.2,
            range: [0.0, 1.0],
        }];
        if let Some(parameter) = rate_route {
            source_routes.push(SourceModulationRoute {
                source: 1,
                target: 0,
                parameter,
                amount: 0.2,
                range: [-1.0, 1.0],
            });
        }
        let prepared = PreparedRuntimeInstance {
            modulation: Some(
                PreparedModulationState::with_source_routes(sources, program, 17, &source_routes)
                    .unwrap(),
            ),
            automation: Default::default(),
            meter: Default::default(),
            owner: ProcessorChainOwner::Track(1),
            device_id: 1,
            device_type: UTILITY_TYPE_ID,
            matrix: StereoMatrix::identity(),
            bypassed: false,
            sample_rate: 48_000,
            configuration: Some(Arc::new(state)),
            definition: Some(PreparedProcessorFactory::Legacy(Arc::new(definition))),
        };
        let chain = NativeRuntimeChain::new_prepared(vec![prepared.clone()]).unwrap();
        (prepared, chain)
    };
    let (prepared, mut first) = build(LfoWaveform::Sine);
    let (_, mut second) = build(LfoWaveform::Square);
    let mut frames = [[0.1, right]; 128];
    struct Tempo;
    impl hex_lattice::NativeInstrumentClock for Tempo {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
            Some(if offset.is_multiple_of(2) {
                120_000_000
            } else {
                180_000_000
            })
        }
    }
    let counts = allocation_counter::measure(|| {
        for _ in 0..8 {
            assert!(
                first
                    .storage_view()
                    .entries()
                    .all(|entry| entry.matches_prepared_runtime_storage(&prepared))
            );
            first.begin_block();
            first
                .process_range_with_clock(0..1, black_box(&mut frames), Some(&Tempo), Some(&Tempo))
                .unwrap();
            first.rollback_block();
            first.begin_block();
            first
                .process_range_with_clock(0..1, black_box(&mut frames), Some(&Tempo), Some(&Tempo))
                .unwrap();
            first.commit_block();
            second.inherit_from(&first);
            second.transfer_history_from(&mut first);
            second.begin_block();
            second
                .process_range_with_clock(0..1, black_box(&mut frames), Some(&Tempo), Some(&Tempo))
                .unwrap();
            second.rollback_block();
            second.reset();
        }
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
}

#[test]
fn foreign_dense_chunk_transactions_do_not_allocate_or_free() {
    use hex_lattice::{ForeignModulationRoute, foreign::PreparedForeignModulation};

    let source =
        PreparedModulationSource::free(ModulationSourceId::new(1).unwrap(), 48_000.0, 7.0, 0.0)
            .unwrap();
    let mut runtime = PreparedForeignModulation::new(
        0,
        0.500_000_000_000_000_1,
        vec![source],
        &[ForeignModulationRoute {
            source: 0,
            amount: 0.25,
            range: [-1.0, 1.0],
        }],
        &[],
        256,
    )
    .unwrap()
    .prepare(48_000)
    .unwrap();
    let mut pcm = [[0.25, -0.25]; 256];
    let mut normalized = [0.0; 256];
    let counts = allocation_counter::measure(|| {
        runtime.begin();
        runtime
            .render_chunk(
                &mut pcm[..93],
                None,
                &mut normalized[..93],
                |_, id, values| {
                    black_box((id, values));
                    Ok(())
                },
            )
            .unwrap();
        runtime
            .render_chunk(
                &mut pcm[93..],
                None,
                &mut normalized[93..],
                |_, id, values| {
                    black_box((id, values));
                    Ok(())
                },
            )
            .unwrap();
        runtime.commit().unwrap();
        runtime.begin();
        assert_eq!(
            runtime.render_chunk(&mut pcm, None, &mut normalized, |_, _, _| {
                Err(DeviceContractError::ForeignProcessingUnavailable)
            }),
            Err(DeviceContractError::ForeignProcessingUnavailable)
        );
        runtime.rollback();
    });
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current,
        ),
        (0, 0, 0, 0)
    );
}

#[test]
fn foreign_effect_graph_delivers_dense_values_without_allocating_or_freeing() {
    probe_foreign_input(false);
}

#[test]
fn routed_audio_modulation_reaches_split_foreign_effects_without_allocating() {
    probe_foreign_input(true);
}

fn probe_foreign_input(routed: bool) {
    use hex_lattice::{
        ForeignModulationRoute, NativeInstrumentClock, NativeRuntimeChain,
        PreparedProcessorFactory, PreparedRuntimeInstance, ProcessorChainOwner, StereoFrame,
        StereoMatrix, foreign::ForeignModulationSamples, foreign::ForeignProcessorNode,
        foreign::ForeignProcessors, foreign::PreparedForeignModulation,
        foreign::PreparedForeignProcessor,
    };
    use hex_lattice_contract::{DeviceTypeId, ForeignProcessorBinding, NativeDeviceState};

    #[derive(Default)]
    struct Endpoint(usize, bool);
    impl ForeignProcessors for Endpoint {
        fn process_segment(
            &mut self,
            _: ForeignProcessorNode<'_>,
            _: usize,
            _: &mut [StereoFrame],
            _: Option<&dyn NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            Err(DeviceContractError::ForeignProcessingUnavailable)
        }
        fn process_segment_with_modulation(
            &mut self,
            _: ForeignProcessorNode<'_>,
            offset: usize,
            frames: &mut [StereoFrame],
            lane: ForeignModulationSamples<'_>,
            _: Option<&dyn NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            assert_eq!(offset, self.0);
            assert_eq!(lane.id, 0);
            assert_eq!(lane.normalized.len(), frames.len());
            if self.1 {
                for (i, &sample) in lane.normalized.iter().enumerate() {
                    let signal = (offset + i) as f64 / 128. - 1.;
                    assert_eq!(sample, 0.5 + signal * 0.25);
                    assert_eq!(frames[i], [0.25, -0.25]);
                }
            }
            self.0 += frames.len();
            black_box(lane.normalized);
            Ok(())
        }
        fn reject_callback(&mut self) {}
    }

    let binding = ForeignProcessorBinding {
        root: 1,
        instance: 17,
        graph: 2,
        epoch: 3,
    };
    let kind = DeviceTypeId::from_static("test.foreign");
    let id = ModulationSourceId::new(1).unwrap();
    let source = if routed {
        PreparedModulationSource::audio_rate(id, 48_000)
    } else {
        PreparedModulationSource::free(id, 48_000., 7., 0.)
    }
    .unwrap();
    let modulation = PreparedForeignModulation::new(
        0,
        0.5,
        vec![source],
        &[ForeignModulationRoute {
            source: 0,
            amount: 0.25,
            range: [-1.0, 1.0],
        }],
        &[],
        64,
    )
    .unwrap()
    .into_effect_modulation(binding)
    .unwrap();
    let mut chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
        modulation: Some(modulation),
        automation: Default::default(),
        meter: Default::default(),
        owner: ProcessorChainOwner::Main,
        device_id: 17,
        device_type: kind,
        matrix: StereoMatrix::identity(),
        bypassed: false,
        sample_rate: 48_000,
        configuration: Some(std::sync::Arc::new(
            NativeDeviceState::new(kind, 1, vec![]).unwrap(),
        )),
        definition: Some(PreparedProcessorFactory::Foreign(
            PreparedForeignProcessor::new(256, 0, 512)
                .unwrap()
                .with_binding(binding)
                .unwrap(),
        )),
    }])
    .unwrap();
    let mut endpoint = Endpoint(0, routed);
    let key: [[f32; 2]; 256] = std::array::from_fn(|i| [i as f32 / 128. - 1.; 2]);
    let mut pcm = [[0.25, -0.25]; 256];
    let counts = allocation_counter::measure(|| {
        chain.begin_block();
        if routed {
            let bindings = [(id, &key[..])];
            let signals = hex_lattice::ModulationInputs::new(&bindings).unwrap();
            let context = hex_lattice::StageProcessContext::new(0, None, None)
                .with_modulation_inputs(signals)
                .with_foreign(&mut endpoint);
            chain
                .process_range_tapped_with_context(
                    0..1,
                    &mut pcm,
                    context,
                    &mut |_, _, _, _, _, _| {},
                )
                .unwrap();
        } else {
            chain
                .process_range_with_foreign(0..1, &mut pcm, 0, None, None, &mut endpoint)
                .unwrap();
        }
        chain.commit_block();
        assert_eq!(endpoint.0, 256);
        endpoint.0 = 0;
        endpoint.1 = false;
        chain.begin_output_tail();
        chain.begin_block();
        chain
            .process_range_with_foreign(0..1, &mut pcm, 0, None, None, &mut endpoint)
            .unwrap();
        chain.rollback_block();
    });
    assert_eq!(endpoint.0, 256);
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
}

#[test]
fn multi_target_and_note_driven_foreign_modulation_allocate_nothing_on_callback() {
    use hex_lattice::{
        ForeignTargetModulationRoute, NativeInstrumentClock, NativeInstrumentEvent,
        NativeRuntimeChain, PreparedProcessorFactory, PreparedRuntimeInstance, ProcessorChainOwner,
        StereoFrame, StereoMatrix, foreign::ForeignModulationSamples,
        foreign::ForeignModulationTarget, foreign::ForeignNote, foreign::ForeignProcessorNode,
        foreign::ForeignProcessors, foreign::MAX_FOREIGN_MODULATION_TARGETS,
        foreign::PreparedForeignModulation, foreign::PreparedForeignProcessor,
    };
    use hex_lattice_contract::{DeviceTypeId, ForeignProcessorBinding, NativeDeviceState};

    #[derive(Default)]
    struct MultiEndpoint(usize);
    impl ForeignProcessors for MultiEndpoint {
        fn process_segment(
            &mut self,
            _: ForeignProcessorNode<'_>,
            _: usize,
            _: &mut [StereoFrame],
            _: Option<&dyn NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            Err(DeviceContractError::ForeignProcessingUnavailable)
        }
        fn process_segment_with_modulations(
            &mut self,
            _: ForeignProcessorNode<'_>,
            offset: usize,
            frames: &mut [StereoFrame],
            lanes: &[ForeignModulationSamples<'_>],
            _: &[ForeignNote],
            _: Option<&dyn NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            assert_eq!(offset, self.0);
            assert_eq!(lanes.len(), MAX_FOREIGN_MODULATION_TARGETS);
            for (index, lane) in lanes.iter().enumerate() {
                assert_eq!(lane.id, index as u32 * 2);
                assert_eq!(lane.normalized.len(), frames.len());
                black_box(lane.normalized);
            }
            self.0 += frames.len();
            Ok(())
        }
        fn reject_callback(&mut self) {}
    }

    let targets: Vec<_> = (0..MAX_FOREIGN_MODULATION_TARGETS as u32)
        .map(|i| ForeignModulationTarget {
            raw_id: i * 2,
            normalized_base: 0.5,
        })
        .collect();
    let routes: Vec<_> = targets
        .iter()
        .map(|t| ForeignTargetModulationRoute {
            target: t.raw_id,
            source: 0,
            amount: 0.25,
            range: [-1.0, 1.0],
        })
        .collect();
    let binding = ForeignProcessorBinding {
        root: 1,
        instance: 21,
        graph: 2,
        epoch: 3,
    };
    let kind = DeviceTypeId::from_static("test.foreign.multi");
    let modulation = PreparedForeignModulation::new_multi(
        &targets,
        &routes,
        vec![
            PreparedModulationSource::free(ModulationSourceId::new(1).unwrap(), 48_000.0, 7.0, 0.0)
                .unwrap(),
        ],
        &[],
        64,
        false,
    )
    .unwrap()
    .into_effect_modulation(binding)
    .unwrap();
    let mut chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
        modulation: Some(modulation),
        automation: Default::default(),
        meter: Default::default(),
        owner: ProcessorChainOwner::Main,
        device_id: 21,
        device_type: kind,
        matrix: StereoMatrix::identity(),
        bypassed: false,
        sample_rate: 48_000,
        configuration: Some(std::sync::Arc::new(
            NativeDeviceState::new(kind, 1, vec![]).unwrap(),
        )),
        definition: Some(PreparedProcessorFactory::Foreign(
            PreparedForeignProcessor::new(256, 0, 512)
                .unwrap()
                .with_binding(binding)
                .unwrap(),
        )),
    }])
    .unwrap();

    let inst_targets = [
        ForeignModulationTarget {
            raw_id: 1,
            normalized_base: 0.25,
        },
        ForeignModulationTarget {
            raw_id: 2,
            normalized_base: 0.75,
        },
    ];
    let inst_routes = [
        ForeignTargetModulationRoute {
            target: 1,
            source: 0,
            amount: 0.5,
            range: [0.0, 1.0],
        },
        ForeignTargetModulationRoute {
            target: 2,
            source: 0,
            amount: -0.5,
            range: [0.0, 1.0],
        },
    ];
    let mut inst_runtime = PreparedForeignModulation::new_multi(
        &inst_targets,
        &inst_routes,
        vec![
            PreparedModulationSource::note_counter(
                ModulationSourceId::new(1).unwrap(),
                48_000,
                4,
                1,
                true,
            )
            .unwrap(),
        ],
        &[],
        64,
        true,
    )
    .unwrap()
    .prepare(48_000)
    .unwrap();

    let mut endpoint = MultiEndpoint::default();
    let mut pcm = [[0.25, -0.25]; 256];
    let mut inst_pcm = [[0.0; 2]; 64];
    let notes = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        pitch: 60,
        velocity: 100,
        occurrence_id: 1,
    }];
    let counts = allocation_counter::measure(|| {
        chain.begin_block();
        chain
            .process_range_with_foreign(0..1, &mut pcm, 0, None, None, &mut endpoint)
            .unwrap();
        chain.commit_block();
        inst_runtime.begin();
        inst_runtime
            .render_chunk_multi(&mut inst_pcm, Some(&notes), None, |_, lanes| {
                assert_eq!(lanes.len(), 2);
                black_box(lanes);
                Ok(())
            })
            .unwrap();
        inst_runtime.commit().unwrap();
    });
    assert_eq!(endpoint.0, 256);
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
}

#[test]
fn button_modulation_handoff_and_reversals_do_not_allocate() {
    let id = ModulationSourceId::new(1).unwrap();
    let off = PreparedModulationSource::button(id, 48_000, false, 32).unwrap();
    let on = PreparedModulationSource::button(id, 48_000, true, 32).unwrap();
    let previous = ModulationSourceBank::new(&[off], 32).unwrap();
    let mut next = ModulationSourceBank::new(&[on], 32).unwrap();
    let counts = allocation_counter::measure(|| {
        next.inherit_committed(black_box(&previous)).unwrap();
        next.begin();
        next.render_chunk(16).unwrap();
        assert_eq!(next.samples(id).unwrap()[15], 0.5);
        next.commit().unwrap();
        next.begin();
        next.retarget(off).unwrap();
        next.render_chunk(16).unwrap();
        assert_eq!(next.samples(id).unwrap()[15], 0.25);
        next.rollback();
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
}

#[test]
fn instrument_voice_reads_do_not_allocate_or_free() {
    use hex_lattice::{LfoTrigger, ModulationVoice, NativeInstrumentEvent, RandomTrigger};
    let target = gain_target();
    let id = target.descriptor.id;
    let route = |source| ModulationRoute {
        source,
        target: id,
        amount: 0.2,
        range: [-1., 1.],
    };
    let program = PreparedModulation::new(&[target], &[route(0), route(1)], 2).unwrap();
    let oscillator = PreparedModulationSource::tempo(
        ModulationSourceId::new(1).unwrap(),
        48_000.,
        120.,
        0.5,
        0.,
    )
    .unwrap()
    .with_lfo_trigger(LfoTrigger::RandomNote)
    .unwrap()
    .with_per_voice()
    .unwrap();
    let random =
        PreparedModulationSource::random_hold(ModulationSourceId::new(2).unwrap(), 48_000, 7, 18.)
            .unwrap()
            .with_random_shape(0.8, true, RandomTrigger::Note)
            .unwrap()
            .with_per_voice()
            .unwrap();
    let mut runtime = ModulationRuntime::new(
        ModulationSourceBank::new(&[oscillator, random], 128).unwrap(),
        program,
    )
    .unwrap();
    let events: [_; 16] = std::array::from_fn(|i| NativeInstrumentEvent::NoteOn {
        frame_offset: i,
        occurrence_id: i as u64 + 1,
        pitch: 60,
        velocity: 127,
    });
    let counts = allocation_counter::measure(|| {
        runtime.begin();
        runtime
            .render_instrument_chunk(128, None, None, &events, |values| {
                assert!(values.has_voice_modulation());
                for (index, event) in events.iter().enumerate() {
                    let mut voice = ModulationVoice {
                        occurrence_id: index as u64 + 1,
                        age_frames: 0,
                        clock: Default::default(),
                    };
                    for offset in event.frame_offset()..128 {
                        black_box(values.voice_value_at(id, offset, voice).unwrap());
                        voice.age_frames += 1;
                        voice.clock.advance(Some(120_000_000));
                    }
                }
                Ok(())
            })
            .unwrap();
        runtime.commit().unwrap();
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
}
