use allocation_counter::measure;
use hex_lattice::{
    ProcessorChainOwner, audio_rack::AudioRackBranchSpec, audio_rack::AudioRackDeviceSpec,
    audio_rack::AudioRackLimits, audio_rack::AudioRackRuntime, audio_rack::AudioRackSpec,
};
use std::num::NonZeroU64;

const RATE: u32 = 48_000;

fn id(v: u64) -> NonZeroU64 {
    NonZeroU64::new(v).unwrap()
}

#[test]
fn real_two_branch_audio_rack_renders_inherits_drains_and_resets_with_zero_callback_allocations() {
    let registry = hex_devices::native_registry().unwrap();
    let limiter_state = registry
        .default_state(hex_devices::limiter::TYPE_ID)
        .unwrap();
    let utility_state = registry
        .default_state(hex_devices::utility::UTILITY_TYPE_ID)
        .unwrap();
    let eq8_state = registry
        .default_state(hex_devices::eq8::EQ8_TYPE_ID)
        .unwrap();

    let spec_a = AudioRackSpec {
        rack_id: id(77),
        sample_rate: RATE,
        bypassed: false,
        branches: [
            AudioRackBranchSpec {
                branch_id: id(1),
                gain: 0.5,
                muted: false,
                devices: vec![
                    AudioRackDeviceSpec {
                        device_id: id(101),
                        state: limiter_state.clone(),
                        bypassed: false,
                    },
                    AudioRackDeviceSpec {
                        device_id: id(102),
                        state: utility_state.clone(),
                        bypassed: false,
                    },
                ],
            },
            AudioRackBranchSpec {
                branch_id: id(2),
                gain: 0.5,
                muted: false,
                devices: vec![AudioRackDeviceSpec {
                    device_id: id(201),
                    state: eq8_state.clone(),
                    bypassed: false,
                }],
            },
        ],
        macros: Vec::new(),
        variations: Vec::new(),
    };

    // Successor edits Branch 1 (clear) while keeping Branch 0 identical.
    let mut spec_b = spec_a.clone();
    spec_b.branches[1].devices.clear();

    let limits = AudioRackLimits {
        max_block_frames: 256,
        ..AudioRackLimits::default()
    };

    // All control-side preparation & preallocation happen strictly outside callback measurement.
    let mut active = AudioRackRuntime::prepare_on_control(
        ProcessorChainOwner::Track(1),
        &spec_a,
        &registry,
        limits,
    )
    .unwrap();
    let mut successor = AudioRackRuntime::prepare_on_control(
        ProcessorChainOwner::Track(1),
        &spec_b,
        &registry,
        limits,
    )
    .unwrap();

    // Limiter has real lookahead latency; EQ8 branch must receive exact PDC compensation delay.
    let rack_latency = active.rack_latency_frames();
    assert!(rack_latency > 0);
    assert_eq!(active.branch_compensation_delay_frames(0), Some(0));
    assert_eq!(
        active.branch_compensation_delay_frames(1),
        Some(rack_latency)
    );

    let mut block_a = vec![[0.0_f32; 2]; 256];
    let mut block_b = vec![[0.0_f32; 2]; 256];
    let mut drain = vec![[0.0_f32; 2]; 256];
    for (i, frame) in block_a.iter_mut().enumerate() {
        let v = ((i as f32) * 0.05).sin() * 0.25;
        *frame = [v, -v];
    }
    block_b.copy_from_slice(&block_a);

    let mut inherited = [false; 2];
    let info = measure(|| {
        // Normal render + commit.
        active.begin_block();
        active.process_block(&mut block_a).unwrap();
        active.commit_block();

        // Speculative render + rollback.
        active.begin_block();
        active.process_block(&mut block_b).unwrap();
        active.rollback_block();

        // Sibling branch inheritance: Branch 0 inherited, Branch 1 fresh.
        inherited = successor.inherit_compatible_branches_from(&active).unwrap();

        // Drain predecessor retained tail and continue successor.
        active.begin_output_tail();
        active.begin_block();
        active.process_block(&mut drain).unwrap();
        active.commit_block();

        successor.begin_block();
        successor.process_block(&mut block_b).unwrap();
        successor.commit_block();

        // Stop (reset) clears both runtimes cleanly.
        active.reset();
        successor.reset();
    });

    assert_eq!(
        info.count_total, 0,
        "audio rack callback must allocate nothing: {info:?}"
    );
    assert_eq!(
        info.bytes_total, 0,
        "audio rack callback must allocate zero bytes: {info:?}"
    );
    assert_eq!(
        info.count_current, 0,
        "audio rack callback signed-net count must be zero: {info:?}"
    );
    assert_eq!(
        info.bytes_current, 0,
        "audio rack callback signed-net bytes must be zero: {info:?}"
    );

    assert_eq!(inherited, [true, false]);
    assert!(block_a.iter().flatten().all(|s| s.is_finite()));
    assert!(block_a.iter().flatten().any(|s| s.abs() > 1e-3));
    assert!(active.committed_is_quiescent());
    assert!(successor.committed_is_quiescent());

    // Control-side retirement strictly outside callback scope.
    drop(successor);
    drop(active);
}

#[test]
fn real_nested_depth_2_audio_rack_renders_inherits_drains_and_resets_with_zero_callback_allocations()
 {
    let registry = hex_devices::native_registry().unwrap();
    let limiter_state = registry
        .default_state(hex_devices::limiter::TYPE_ID)
        .unwrap();
    let utility_state = registry
        .default_state(hex_devices::utility::UTILITY_TYPE_ID)
        .unwrap();
    let eq8_state = registry
        .default_state(hex_devices::eq8::EQ8_TYPE_ID)
        .unwrap();

    // Inner depth-2 Audio Rack: Limiter (real lookahead latency) || EQ8 (zero latency -> compensated).
    let inner_a = AudioRackSpec {
        rack_id: id(88),
        sample_rate: RATE,
        bypassed: false,
        branches: [
            AudioRackBranchSpec {
                branch_id: id(881),
                gain: 0.5,
                muted: false,
                devices: vec![AudioRackDeviceSpec {
                    device_id: id(8101),
                    state: limiter_state.clone(),
                    bypassed: false,
                }],
            },
            AudioRackBranchSpec {
                branch_id: id(882),
                gain: 0.5,
                muted: false,
                devices: vec![AudioRackDeviceSpec {
                    device_id: id(8201),
                    state: eq8_state.clone(),
                    bypassed: false,
                }],
            },
        ],
        macros: Vec::new(),
        variations: Vec::new(),
    };

    let outer_a = AudioRackSpec {
        rack_id: id(77),
        sample_rate: RATE,
        bypassed: false,
        branches: [
            AudioRackBranchSpec {
                branch_id: id(1),
                gain: 0.5,
                muted: false,
                devices: vec![
                    AudioRackDeviceSpec {
                        device_id: id(101),
                        state: inner_a.encode_state().unwrap(),
                        bypassed: false,
                    },
                    AudioRackDeviceSpec {
                        device_id: id(102),
                        state: utility_state.clone(),
                        bypassed: false,
                    },
                ],
            },
            AudioRackBranchSpec {
                branch_id: id(2),
                gain: 0.5,
                muted: false,
                devices: vec![AudioRackDeviceSpec {
                    device_id: id(201),
                    state: eq8_state.clone(),
                    bypassed: false,
                }],
            },
        ],
        macros: Vec::new(),
        variations: Vec::new(),
    };

    // Successor clears inner Branch 1 inside the nested rack while outer Branch 1 stays identical.
    let mut inner_b = inner_a.clone();
    inner_b.branches[1].devices.clear();
    let mut outer_b = outer_a.clone();
    outer_b.branches[0].devices[0].state = inner_b.encode_state().unwrap();

    let limits = AudioRackLimits {
        max_block_frames: 256,
        ..AudioRackLimits::default()
    };

    let mut active = AudioRackRuntime::prepare_on_control(
        ProcessorChainOwner::Track(1),
        &outer_a,
        &registry,
        limits,
    )
    .unwrap();
    let mut successor = AudioRackRuntime::prepare_on_control(
        ProcessorChainOwner::Track(1),
        &outer_b,
        &registry,
        limits,
    )
    .unwrap();

    let rack_latency = active.rack_latency_frames();
    assert!(rack_latency > 0);
    assert_eq!(active.nested_rack_count(), 1);
    assert_eq!(
        active.nested_rack_latency_frames(id(88)),
        Some(rack_latency)
    );
    assert_eq!(active.branch_compensation_delay_frames(0), Some(0));
    assert_eq!(
        active.branch_compensation_delay_frames(1),
        Some(rack_latency)
    );

    let mut block_a = vec![[0.0_f32; 2]; 256];
    let mut block_b = vec![[0.0_f32; 2]; 256];
    let mut drain = vec![[0.0_f32; 2]; 256];
    for (i, frame) in block_a.iter_mut().enumerate() {
        let v = ((i as f32) * 0.05).sin() * 0.25;
        *frame = [v, -v];
    }
    block_b.copy_from_slice(&block_a);

    let mut inherited = [false; 2];
    let info = measure(|| {
        active.begin_block();
        active.process_block(&mut block_a).unwrap();
        active.commit_block();

        active.begin_block();
        active.process_block(&mut block_b).unwrap();
        active.rollback_block();

        inherited = successor.inherit_compatible_branches_from(&active).unwrap();

        active.begin_output_tail();
        active.begin_block();
        active.process_block(&mut drain).unwrap();
        active.commit_block();

        successor.begin_block();
        successor.process_block(&mut block_b).unwrap();
        successor.commit_block();

        active.reset();
        successor.reset();
    });

    assert_eq!(
        info.count_total, 0,
        "nested audio rack callback allocated: {info:?}"
    );
    assert_eq!(
        info.bytes_total, 0,
        "nested audio rack callback allocated bytes: {info:?}"
    );
    assert_eq!(
        info.count_current, 0,
        "nested audio rack callback signed-net count: {info:?}"
    );
    assert_eq!(
        info.bytes_current, 0,
        "nested audio rack callback signed-net bytes: {info:?}"
    );

    assert_eq!(inherited, [false, true]);
    assert!(block_a.iter().flatten().all(|s| s.is_finite()));
    assert!(block_a.iter().flatten().any(|s| s.abs() > 1e-3));
    assert!(active.committed_is_quiescent());
    assert!(successor.committed_is_quiescent());

    drop(successor);
    drop(active);
}

#[test]
fn real_nested_audio_rack_macro_multi_target_renders_and_switches_with_zero_callback_allocations() {
    use hex_lattice::{
        audio_rack::AudioRackMacroMapping, audio_rack::AudioRackMacroPolarity,
        audio_rack::AudioRackMacroPrecedence, audio_rack::AudioRackMacroSpec,
        audio_rack::AudioRackMacroTarget, audio_rack::resolve_rack_macros_on_control,
    };

    let registry = hex_devices::native_registry().unwrap();
    let utility_state = registry
        .default_state(hex_devices::utility::UTILITY_TYPE_ID)
        .unwrap();
    let filter_state = registry
        .default_state(hex_devices::filter::TYPE_ID)
        .unwrap();

    // Depth-2 nested rack hosting TWO real native effects driven by ONE outer rack macro:
    //   1) Nested Utility::GAIN (linear range 0.25..0.75, normal polarity)
    //   2) Nested Filter::CUTOFF (positive logarithmic range 0.15..0.85, inverted polarity)
    let inner = AudioRackSpec {
        rack_id: id(88),
        sample_rate: RATE,
        bypassed: false,
        branches: [
            AudioRackBranchSpec {
                branch_id: id(881),
                gain: 1.0,
                muted: false,
                devices: vec![
                    AudioRackDeviceSpec {
                        device_id: id(8101),
                        state: filter_state.clone(),
                        bypassed: false,
                    },
                    AudioRackDeviceSpec {
                        device_id: id(8102),
                        state: utility_state.clone(),
                        bypassed: false,
                    },
                ],
            },
            AudioRackBranchSpec {
                branch_id: id(882),
                gain: 0.0,
                muted: true,
                devices: Vec::new(),
            },
        ],
        macros: Vec::new(),
        variations: Vec::new(),
    };

    let make_outer = |macro_value: f32| AudioRackSpec {
        rack_id: id(77),
        sample_rate: RATE,
        bypassed: false,
        branches: [
            AudioRackBranchSpec {
                branch_id: id(1),
                gain: 1.0,
                muted: false,
                devices: vec![AudioRackDeviceSpec {
                    device_id: id(101),
                    state: inner.encode_state().unwrap(),
                    bypassed: false,
                }],
            },
            AudioRackBranchSpec {
                branch_id: id(2),
                gain: 0.0,
                muted: true,
                devices: Vec::new(),
            },
        ],
        macros: vec![AudioRackMacroSpec {
            macro_id: id(900),
            value: macro_value,
            bypassed: false,
            mappings: vec![
                AudioRackMacroMapping {
                    target: AudioRackMacroTarget {
                        rack_id: id(88),
                        device_id: id(8102),
                        parameter_id: hex_devices::utility::parameter::GAIN,
                    },
                    min_normalized: 0.25,
                    max_normalized: 0.75,
                    polarity: AudioRackMacroPolarity::Normal,
                    precedence: AudioRackMacroPrecedence::MacroOverridesAuthored,
                    bypassed: false,
                },
                AudioRackMacroMapping {
                    target: AudioRackMacroTarget {
                        rack_id: id(88),
                        device_id: id(8101),
                        parameter_id: hex_devices::filter::parameter::CUTOFF,
                    },
                    min_normalized: 0.15,
                    max_normalized: 0.85,
                    polarity: AudioRackMacroPolarity::Inverted,
                    precedence: AudioRackMacroPrecedence::MacroOverridesAuthored,
                    bypassed: false,
                },
            ],
        }],
        variations: Vec::new(),
    };

    let spec_low = make_outer(0.1);
    let spec_high = make_outer(0.9);
    let (_, ledger_low) = resolve_rack_macros_on_control(&spec_low, &registry, &[]).unwrap();
    let (_, ledger_high) = resolve_rack_macros_on_control(&spec_high, &registry, &[]).unwrap();
    assert_eq!(ledger_low.len(), 2);
    assert_eq!(ledger_high.len(), 2);
    assert_ne!(ledger_low[0].value, ledger_high[0].value);
    assert_ne!(ledger_low[1].value, ledger_high[1].value);

    let limits = AudioRackLimits {
        max_block_frames: 256,
        ..AudioRackLimits::default()
    };
    let mut rt_low = AudioRackRuntime::prepare_on_control(
        ProcessorChainOwner::Track(1),
        &spec_low,
        &registry,
        limits,
    )
    .unwrap();
    let mut rt_high = AudioRackRuntime::prepare_on_control(
        ProcessorChainOwner::Track(1),
        &spec_high,
        &registry,
        limits,
    )
    .unwrap();

    let mut buf_low = vec![[0.0_f32; 2]; 256];
    let mut buf_high = vec![[0.0_f32; 2]; 256];
    for (i, frame) in buf_low.iter_mut().enumerate() {
        let v = ((i as f32) * 0.2).sin() * 0.25 + ((i as f32) * 0.9).sin() * 0.15;
        *frame = [v, -v];
    }
    buf_high.copy_from_slice(&buf_low);

    let info = measure(|| {
        rt_low.begin_block();
        rt_low.process_block(&mut buf_low).unwrap();
        rt_low.commit_block();

        rt_high.begin_block();
        rt_high.process_block(&mut buf_high).unwrap();
        rt_high.commit_block();

        rt_low.reset();
        rt_high.reset();
    });

    assert_eq!(
        info.count_total, 0,
        "macro rack callback allocated: {info:?}"
    );
    assert_eq!(info.bytes_total, 0, "macro rack callback bytes: {info:?}");
    assert_eq!(info.count_current, 0, "macro rack net count: {info:?}");
    assert_eq!(info.bytes_current, 0, "macro rack net bytes: {info:?}");
    assert_ne!(
        buf_low, buf_high,
        "macro sweep must audibly transform nested effects PCM"
    );
    assert!(buf_low.iter().flatten().all(|s| s.is_finite()));
    assert!(buf_high.iter().flatten().all(|s| s.is_finite()));

    drop(rt_high);
    drop(rt_low);
}

#[test]
fn real_nested_audio_rack_macro_variation_recall_allocates_nothing_on_callback() {
    use hex_lattice::{
        audio_rack::AudioRackEdit, audio_rack::AudioRackHistory, audio_rack::AudioRackMacroMapping,
        audio_rack::AudioRackMacroPolarity, audio_rack::AudioRackMacroPrecedence,
        audio_rack::AudioRackMacroSpec, audio_rack::AudioRackMacroTarget,
    };

    let registry = hex_devices::native_registry().unwrap();
    let utility_state = registry
        .default_state(hex_devices::utility::UTILITY_TYPE_ID)
        .unwrap();
    let filter_state = registry
        .default_state(hex_devices::filter::TYPE_ID)
        .unwrap();

    let inner = AudioRackSpec {
        rack_id: id(88),
        sample_rate: RATE,
        bypassed: false,
        branches: [
            AudioRackBranchSpec {
                branch_id: id(881),
                gain: 1.0,
                muted: false,
                devices: vec![
                    AudioRackDeviceSpec {
                        device_id: id(8101),
                        state: filter_state,
                        bypassed: false,
                    },
                    AudioRackDeviceSpec {
                        device_id: id(8102),
                        state: utility_state,
                        bypassed: false,
                    },
                ],
            },
            AudioRackBranchSpec {
                branch_id: id(882),
                gain: 0.0,
                muted: true,
                devices: Vec::new(),
            },
        ],
        macros: Vec::new(),
        variations: Vec::new(),
    };
    let outer = AudioRackSpec {
        rack_id: id(77),
        sample_rate: RATE,
        bypassed: false,
        branches: [
            AudioRackBranchSpec {
                branch_id: id(1),
                gain: 1.0,
                muted: false,
                devices: vec![AudioRackDeviceSpec {
                    device_id: id(101),
                    state: inner.encode_state().unwrap(),
                    bypassed: false,
                }],
            },
            AudioRackBranchSpec {
                branch_id: id(2),
                gain: 0.0,
                muted: true,
                devices: Vec::new(),
            },
        ],
        macros: vec![AudioRackMacroSpec {
            macro_id: id(900),
            value: 0.15,
            bypassed: false,
            mappings: vec![
                AudioRackMacroMapping {
                    target: AudioRackMacroTarget {
                        rack_id: id(88),
                        device_id: id(8102),
                        parameter_id: hex_devices::utility::parameter::GAIN,
                    },
                    min_normalized: 0.25,
                    max_normalized: 0.75,
                    polarity: AudioRackMacroPolarity::Normal,
                    precedence: AudioRackMacroPrecedence::MacroOverridesAuthored,
                    bypassed: false,
                },
                AudioRackMacroMapping {
                    target: AudioRackMacroTarget {
                        rack_id: id(88),
                        device_id: id(8101),
                        parameter_id: hex_devices::filter::parameter::CUTOFF,
                    },
                    min_normalized: 0.15,
                    max_normalized: 0.85,
                    polarity: AudioRackMacroPolarity::Inverted,
                    precedence: AudioRackMacroPrecedence::MacroOverridesAuthored,
                    bypassed: false,
                },
            ],
        }],
        variations: Vec::new(),
    };

    let limits = AudioRackLimits {
        max_block_frames: 256,
        ..AudioRackLimits::default()
    };
    let mut history = AudioRackHistory::new(outer, limits).unwrap();
    history
        .apply(AudioRackEdit::SaveMacroVariation {
            variation_id: id(1),
            name: "dark".into(),
        })
        .unwrap();
    history
        .apply(AudioRackEdit::SetMacroValue {
            macro_id: id(900),
            value: 0.85,
        })
        .unwrap();
    history
        .apply(AudioRackEdit::SaveMacroVariation {
            variation_id: id(2),
            name: "bright".into(),
        })
        .unwrap();

    // Prepare runtime at "bright", then recall "dark" on control and prepare successor.
    let mut rt_bright = AudioRackRuntime::prepare_on_control(
        ProcessorChainOwner::Track(1),
        history.current(),
        &registry,
        limits,
    )
    .unwrap();
    history
        .recall_variation_on_control(id(1), &registry)
        .unwrap();
    let mut rt_dark = AudioRackRuntime::prepare_on_control(
        ProcessorChainOwner::Track(1),
        history.current(),
        &registry,
        limits,
    )
    .unwrap();

    let mut buf_bright = vec![[0.0_f32; 2]; 256];
    let mut buf_dark = vec![[0.0_f32; 2]; 256];
    for (i, frame) in buf_bright.iter_mut().enumerate() {
        let v = ((i as f32) * 0.2).sin() * 0.25 + ((i as f32) * 0.9).sin() * 0.15;
        *frame = [v, -v];
    }
    buf_dark.copy_from_slice(&buf_bright);

    let info = measure(|| {
        rt_bright.begin_block();
        rt_bright.process_block(&mut buf_bright).unwrap();
        rt_bright.commit_block();

        rt_dark.begin_block();
        rt_dark.process_block(&mut buf_dark).unwrap();
        rt_dark.commit_block();

        rt_bright.reset();
        rt_dark.reset();
    });

    assert_eq!(
        info.count_total, 0,
        "variation recall callback allocated: {info:?}"
    );
    assert_eq!(
        info.bytes_total, 0,
        "variation recall callback bytes: {info:?}"
    );
    assert_eq!(
        info.count_current, 0,
        "variation recall net count: {info:?}"
    );
    assert_eq!(
        info.bytes_current, 0,
        "variation recall net bytes: {info:?}"
    );
    assert_ne!(buf_bright, buf_dark);

    drop(rt_dark);
    drop(rt_bright);
}

#[test]
fn nested_container_blend_and_rollback_allocate_nothing() {
    use hex_lattice::{
        NativeRuntimeChain, PreparedProcessorFactory, PreparedRuntimeInstance, StereoMatrix,
    };
    use std::sync::Arc;
    let instance = |device_id, matrix, definition| PreparedRuntimeInstance {
        owner: ProcessorChainOwner::Track(1),
        device_id,
        device_type: hex_devices::container::TYPE_ID,
        sample_rate: RATE,
        configuration: None,
        automation: Default::default(),
        modulation: None,
        meter: Default::default(),
        matrix,
        bypassed: false,
        definition,
    };
    let parent = |id, count| {
        instance(
            id,
            StereoMatrix::identity(),
            Some(PreparedProcessorFactory::Owned(Arc::new(
                hex_lattice::container::PreparedContainer::new(50.0, count).unwrap(),
            ))),
        )
    };
    let mut chain = NativeRuntimeChain::new_prepared(vec![
        parent(1, 2),
        parent(2, 1),
        instance(
            3,
            StereoMatrix::new([[0.5, 0.0], [0.0, 0.5]]).unwrap(),
            None,
        ),
    ])
    .unwrap();
    let mut frames = [[1.0, -1.0]; 128];
    let info = measure(|| {
        chain.begin_block();
        chain.process_block(&mut frames).unwrap();
        chain.rollback_block();
        frames.fill([1.0, -1.0]);
        chain.begin_block();
        chain.process_block(&mut frames).unwrap();
        chain.commit_block();
    });
    assert_eq!(frames, [[0.875, -0.875]; 128]);
    assert_eq!((info.count_total, info.bytes_total), (0, 0));
    assert_eq!((info.count_current, info.bytes_current), (0, 0));
}
