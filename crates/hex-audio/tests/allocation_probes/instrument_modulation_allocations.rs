//! Exercise the real instrument runtime pairs with the same borrowed compositor used by effects.
use hex_devices::operator_state::{OPERATOR_METADATA, parameter};
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, LfoWaveform, ModulationRoute,
    ModulationSourceId, ModulationTarget, NativeInstrumentDefinition, NativeInstrumentEvent,
    NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair, PreparedModulation,
    PreparedModulationSource, PreparedModulationState, TuningTable,
};
use hex_lattice_contract::{
    DeviceParameterSnapshot, NativeDeviceMetadata, NativeDeviceState, ParameterModulation,
    ParameterValue, validated_parameter_semantics,
};
use std::hint::black_box;

#[test]
fn vector_levels_follow_sample_routes_and_retry_without_allocating() {
    vector_pair(false);
}

#[test]
fn vector_voice_routes_overlap_and_retry_without_allocating() {
    vector_pair(true);
}

fn vector_pair(per_voice: bool) {
    let context = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &TuningTable::default(),
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let ids = [
        parameter::oscillator_level(1),
        parameter::oscillator_level(2),
    ];
    let patch = |state: &NativeDeviceState, weights: [f32; 2]| {
        let snapshot = DeviceParameterSnapshot::new(&[
            (ids[0], ParameterValue::Float(weights[0])),
            (ids[1], ParameterValue::Float(weights[1])),
        ])
        .unwrap();
        OPERATOR_METADATA
            .patch_parameters(state, &snapshot)
            .unwrap()
    };
    let base = [0.5; 2];
    let state = patch(&OPERATOR_METADATA.default_state().unwrap(), base);
    let factory = OPERATOR_METADATA
        .prepare_instrument(&state, &context)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    for descriptor in OPERATOR_METADATA.descriptors() {
        let metadata =
            validated_parameter_semantics(&OPERATOR_METADATA, &state, descriptor.id).unwrap();
        let prepared = factory.parameter_modulation_semantics(descriptor.id);
        let mapped = metadata.filter(|s| s.modulation == ParameterModulation::SampleRate);
        assert_eq!(prepared, mapped, "{:?}", descriptor.id);
    }
    check_instrument_routes(&OPERATOR_METADATA, &state, factory.as_ref(), ids, per_voice);
    for (id, value) in ids.into_iter().zip(base) {
        assert_eq!(
            OPERATOR_METADATA.read_parameter(&state, id).unwrap(),
            ParameterValue::Float(value)
        );
    }
}

#[test]
fn dyadra_voice_routes_overlap_and_retry_without_allocating() {
    use hex_devices::dyadra::DEFINITION;
    let context = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &TuningTable::default(),
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let state = DEFINITION.default_state().unwrap();
    let factory = DEFINITION
        .prepare_instrument(&state, &context)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let levels = [8, 21].map(hex_lattice_contract::ParameterId::from_static);
    check_instrument_routes(&DEFINITION, &state, factory.as_ref(), levels, true);
}

fn check_instrument_routes(
    definition: &dyn NativeInstrumentDefinition,
    state: &NativeDeviceState,
    factory: &dyn hex_lattice::PreparedMutableInstrumentRuntime,
    ids: [hex_lattice_contract::ParameterId; 2],
    per_voice: bool,
) {
    let declared = ids.map(|id| ModulationTarget {
        descriptor: *factory
            .parameter_automation_descriptors()
            .iter()
            .find(|d| d.id == id)
            .unwrap(),
        semantics: factory.parameter_modulation_semantics(id).unwrap(),
        base: definition.read_parameter(state, id).unwrap(),
    });
    let routes = std::array::from_fn::<_, 2, _>(|index| ModulationRoute {
        source: 0,
        target: ids[index],
        amount: [0.03125, -0.0625][index],
        range: [-1.0, 1.0],
    });
    let modulator = || {
        let source = PreparedModulationSource::free_with_waveform(
            ModulationSourceId::new(1).unwrap(),
            48_000.0,
            12_000.0,
            0.0,
            LfoWaveform::Square,
        )
        .unwrap();
        let source = if per_voice {
            source
                .with_lfo_trigger(hex_lattice::LfoTrigger::RandomNote)
                .unwrap()
                .with_per_voice()
                .unwrap()
        } else {
            source
        };
        let program = PreparedModulation::new(&declared, &routes, 1).unwrap();
        PreparedModulationState::new(vec![source], program, 41)
            .unwrap()
            .prepare()
            .unwrap()
    };
    let mut modulation = modulator();
    let make = || {
        NativeInstrumentRuntimePair::new(
            factory,
            NativeInstrumentRuntimeLimits {
                max_pair_bytes: 2 * 1024 * 1024,
                max_events_per_block: 259,
                max_active_occurrences: 64,
                max_tail_frames: 48_000 * 120,
            },
        )
        .unwrap()
    };
    let mut pair = make();
    let on = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 2,
            pitch: 67,
            velocity: 104,
        },
    ];
    let on = if per_voice { &on[..] } else { &on[..1] };
    let render = |modulation: &mut hex_lattice::ModulationRuntime,
                  pair: &mut NativeInstrumentRuntimePair,
                  events: &[NativeInstrumentEvent],
                  output: &mut [[f32; 2]]| {
        let frames = output.len();
        let mut consume = |values: &dyn hex_lattice::NativeParameterAutomation| {
            pair.process_block_with_clock_and_automation(
                events,
                output,
                None,
                &[],
                values,
                &EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
            Ok(())
        };
        if per_voice {
            modulation.render_instrument_chunk(frames, None, None, events, |values| consume(values))
        } else {
            modulation.render_chunk(frames, None, consume)
        }
        .unwrap();
    };
    // One uninterrupted chunk is the reference for every partition and retry.
    let mut expected = [[0.0; 2]; 41];
    let mut reference = make();
    let mut reference_modulation = modulator();
    reference.begin_block();
    reference_modulation.begin();
    render(&mut reference_modulation, &mut reference, on, &mut expected);
    assert!(expected.iter().any(|f| f[0].abs() > 0.0001));
    let mut output = [[0.0; 2]; 41];
    let counts = allocation_counter::measure(|| {
        for (partitions, commit) in [([3, 17, 41], false), ([5, 27, 41], true)] {
            pair.begin_block();
            modulation.begin();
            let mut start = 0;
            for end in partitions {
                let events = if start == 0 { on } else { &[] };
                let frames = &mut output[start..end];
                render(&mut modulation, &mut pair, events, frames);
                start = end;
            }
            assert_eq!(black_box(output), expected);
            if commit {
                pair.commit_block();
                modulation.commit().unwrap();
            } else {
                pair.rollback_block();
                modulation.rollback();
                output.fill([0.0; 2]);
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

#[test]
fn vector_saved_bank_renders_and_hands_off_through_the_callback_without_allocation() {
    probe_saved_instrument_bank(
        OPERATOR_METADATA.default_state().unwrap(),
        hex_project::DeviceAutomationTarget::Parameter(parameter::oscillator_level(1)),
    );
}

#[test]
fn vector_attack_modulation_survives_callback_handoff_without_allocations() {
    use hex_devices::operator_state::{OPERATOR_METADATA, parameter};
    probe_saved_instrument_bank(
        OPERATOR_METADATA.default_state().unwrap(),
        hex_project::DeviceAutomationTarget::Parameter(parameter::envelope(
            1,
            parameter::EnvelopeField::Attack,
        )),
    );
}

#[test]
fn vector_peak_modulation_survives_callback_handoff_without_allocations() {
    use hex_devices::operator_state::{OPERATOR_METADATA, parameter};
    probe_saved_instrument_bank(
        OPERATOR_METADATA.default_state().unwrap(),
        hex_project::DeviceAutomationTarget::Parameter(parameter::envelope(
            1,
            parameter::EnvelopeField::Peak,
        )),
    );
}

#[test]
fn operator_output_trim_renders_handoffs_and_detaches_without_callback_allocations() {
    probe_saved_instrument_bank(
        hex_devices::operator_state::OPERATOR_METADATA
            .default_state()
            .unwrap(),
        hex_project::DeviceAutomationTarget::HostOutputGain,
    );
}

#[test]
fn vector_non_unity_trim_composes_once_and_restores_the_authored_level() {
    probe_saved_instrument_bank(
        OPERATOR_METADATA
            .default_state()
            .unwrap()
            .with_output_gain_millidb(-6_000)
            .unwrap(),
        hex_project::DeviceAutomationTarget::HostOutputGain,
    );
}

fn probe_saved_instrument_bank(
    state: NativeDeviceState,
    target: hex_project::DeviceAutomationTarget,
) {
    use hex_audio::prepared;
    use hex_devices::SineTable;
    use hex_devices::modulation::lfo::{Rate, Settings, Waveform};
    use hex_engine::{
        PreparedRevision,
        playback::{Playback, PlaybackCommand},
    };
    use hex_lattice_contract::HostGain;
    use hex_project::{
        BeatTime, Command, Created, DeviceModulation, DeviceModulationRoute, Editor,
        ModulationAmount, ModulationDestination, ModulationOutputId, ModulationRange,
        ModulationRouteId, ModulationSourceId, Modulator, Project,
    };
    use std::{collections::BTreeMap, sync::Arc};

    let device_type = state.type_id();
    let base = HostGain::from_millidb(state.output_gain_millidb()).unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "instrument".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state,
            },
        ))
        .unwrap()
    else {
        panic!("track");
    };
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let length = BeatTime::from_quarters(4).unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length,
        }))
        .unwrap()
    else {
        panic!("clip");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: length,
            pitch: 60,
            channel: 0,
            velocity: 110,
        }))
        .unwrap();
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let slot = Modulator {
        input_track: None,
        scale: Default::default(),
        id: source,
        color: Default::default(),
        enabled: true,
        state: Settings {
            rate: Rate::Hertz(12_000.0),
            phase: 0.0,
            waveform: Waveform::Square,
            ..Default::default()
        }
        .encode()
        .unwrap(),
    };
    let mut route = DeviceModulationRoute {
        id: ModulationRouteId::new(next + 1).unwrap(),
        source,
        output: ModulationOutputId::MAIN,
        destination: ModulationDestination::Device {
            device_type,
            target,
            vst3_class: None,
        },
        amount: ModulationAmount::new(0.25).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    };
    let prepare = |project: &Project| {
        let revision = Arc::new(
            PreparedRevision::prepare(project, &BTreeMap::new(), Arc::new(SineTable::new()), None)
                .unwrap(),
        );
        Playback::try_from_prepared_with_session(revision).unwrap()
    };
    let mut reference = prepare(editor.project());
    reference.apply(PlaybackCommand::Play);
    let update = |editor: &mut Editor, route| {
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation {
                    device,
                    modulation: DeviceModulation::new(vec![slot.clone()], vec![route]).unwrap(),
                },
            ))
            .unwrap();
        prepare(editor.project())
    };
    let initial = update(&mut editor, route);
    route.amount = ModulationAmount::new(-0.4).unwrap();
    let changed = update(&mut editor, route);
    let disable_reenable = if base != HostGain::ZERO {
        route.enabled = false;
        let disabled = update(&mut editor, route);
        route.enabled = true;
        Some((disabled, update(&mut editor, route)))
    } else {
        None
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(track)))
        .unwrap();
    let detached = prepare(editor.project());
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    assert!(control.publish(initial).is_ok());
    control.command(PlaybackCommand::Play).unwrap();
    let status = Arc::clone(&control.status);
    let mut frames = [[0.0; 2]; 131];
    let mut render = |depth: Option<f32>, start| {
        let counts = allocation_counter::measure(|| {
            callback.begin_block();
            callback.render(black_box(&mut frames)).unwrap();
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
        assert!(
            status.rejected_revision().is_none(),
            "{:?}",
            status.rejected_revision()
        );
        assert!(frames.iter().flatten().any(|v| v.abs() > 0.0001));
        if let Some(depth) =
            depth.filter(|_| target == hex_project::DeviceAutomationTarget::HostOutputGain)
        {
            let mut dry = [[0.0; 2]; 131];
            reference.render(&mut dry).unwrap();
            if depth == 0.0 {
                assert_eq!(frames, dry);
                return;
            }
            let authored = base.linear();
            for (index, (&actual, &original)) in frames.iter().zip(&dry).enumerate() {
                let signed = if (start + index) % 4 < 2 {
                    depth
                } else {
                    -depth
                };
                let gain = HostGain::from_normalized((base.normalized() + signed).clamp(0.0, 1.0))
                    .unwrap()
                    .linear();
                for (&sample, expected) in actual.iter().zip(original.map(|v| v / authored * gain))
                {
                    assert!(
                        (sample - expected).abs() < 1e-6,
                        "sample {}: {sample} vs {expected}, reference {original:?}",
                        start + index
                    );
                }
            }
        }
    };
    render(Some(0.25), 0);
    assert!(control.publish(changed).is_ok());
    render(Some(-0.4), 131);
    if let Some((disabled, reenabled)) = disable_reenable {
        assert!(control.publish(disabled).is_ok());
        render(Some(0.0), 262);
        assert!(control.reclaim() > 0);
        assert!(control.publish(reenabled).is_ok());
        render(Some(-0.4), 393);
    }
    assert!(control.publish(detached).is_ok());
    render(None, 0);
    assert!(control.status.rejected_revision().is_none());
    assert!(control.reclaim() > 0);
}

#[test]
fn vector_adsr_follows_ordered_note_events_without_callback_allocations() {
    use hex_audio::prepared;
    use hex_devices::SineTable;
    use hex_devices::{
        modulation::adsr,
        operator_state::{OPERATOR_METADATA, OPERATOR_TYPE_ID},
    };
    use hex_engine::{
        PreparedRevision,
        playback::{Playback, PlaybackCommand},
    };
    use hex_lattice_contract::HostGain;
    use hex_project::{
        BeatTime, Command, Created, DeviceAutomationTarget, DeviceModulation,
        DeviceModulationRoute, Editor, ModulationAmount, ModulationDestination, ModulationOutputId,
        ModulationRange, ModulationRouteId, ModulationSourceId, Modulator, Project,
    };
    use std::{collections::BTreeMap, sync::Arc};

    const RATE: u32 = 48_000;
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "vector".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: OPERATOR_METADATA.default_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("vector track");
    };
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("vector midi clip");
    };
    let beat = |frames| BeatTime::from_ratio(frames, 24_000).unwrap();
    for (start, pitch) in [(0, 60), (8, 67)] {
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: beat(start),
                duration: beat(24),
                pitch,
                channel: 0,
                velocity: 127,
            }))
            .unwrap();
    }
    let table = Arc::new(SineTable::new());
    let prepare = |project: &Project| {
        PreparedRevision::prepare(project, &BTreeMap::new(), Arc::clone(&table), None)
    };
    let mut reference =
        Playback::try_from_prepared_with_session(Arc::new(prepare(editor.project()).unwrap()))
            .unwrap();
    reference.apply(PlaybackCommand::Play);
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let (_, revision) = editor
        .execute_prepared(
            Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: DeviceModulation::new(
                    vec![Modulator {
                        input_track: None,
                        scale: Default::default(),
                        id: source,
                        enabled: true,
                        color: Default::default(),
                        state: adsr::Settings {
                            pre_delay: Default::default(),
                            durations_micros: [125; 3],
                            sustain: 0.5,
                            single_trigger: true,
                        }
                        .encode()
                        .unwrap(),
                    }],
                    vec![DeviceModulationRoute {
                        id: ModulationRouteId::new(next + 1).unwrap(),
                        source,
                        output: ModulationOutputId::MAIN,
                        destination: ModulationDestination::Device {
                            device_type: OPERATOR_TYPE_ID,
                            target: DeviceAutomationTarget::HostOutputGain,
                            vst3_class: None,
                        },
                        amount: ModulationAmount::new(12.0 / 84.0).unwrap(),
                        range: ModulationRange::default(),
                        enabled: true,
                    }],
                )
                .unwrap(),
            }),
            prepare,
        )
        .unwrap();
    let observation =
        hex_engine::PreparedPlaybackObservation::prepare_on_control(&revision).unwrap();
    observation.set_render_work_enabled(true);
    observation.set_device_render_work_enabled(true);
    let (mut control, mut callback) = prepared::channel(RATE).unwrap();
    assert!(
        control
            .publish(Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap())
            .is_ok()
    );
    control.command(PlaybackCommand::Play).unwrap();

    let mut actual = [[0.0; 2]; 49];
    let mut original = actual;
    for (block, unmodulated) in actual.chunks_mut(7).zip(original.chunks_mut(7)) {
        reference.render(unmodulated).unwrap();
        let counts = allocation_counter::measure(|| {
            callback.begin_block();
            callback.render(black_box(block)).unwrap();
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
    let owner = observation
        .track_output_meter(track)
        .unwrap()
        .render_work()
        .sample()
        .unwrap();
    let vector = observation
        .device_render_work_meters()
        .find(|entry| entry.device_id == device.value())
        .unwrap();
    assert!(vector.meter.contribution(owner).is_some());
    assert!(
        original[24..38]
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 1e-4)
    );
    for (frame, (actual, original)) in actual.into_iter().zip(original).enumerate() {
        let level = match frame {
            0..=5 => frame as f32 / 6.0,
            6..=11 => 1.0 - (frame - 6) as f32 / 12.0,
            12..=31 => 0.5,
            32..=37 => 0.5 - (frame - 32) as f32 / 12.0,
            _ => 0.0,
        };
        let gain = HostGain::from_db(12.0 * level).unwrap().linear();
        for (sample, expected) in actual.into_iter().zip(original.map(|v| v * gain)) {
            assert!(
                (sample - expected).abs() < 1e-6,
                "frame {frame}: {sample} != {expected}"
            );
        }
    }
    assert!(control.status.rejected_revision().is_none());
}

#[test]
fn vector_operator_modulation_renders_with_zero_callback_allocations() {
    use hex_devices::operator_state::{OPERATOR_METADATA, parameter as op_param};

    let context = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &TuningTable::default(),
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let mut state = OPERATOR_METADATA.default_state().unwrap();
    state = OPERATOR_METADATA
        .patch_parameter(
            &state,
            hex_lattice_contract::ParameterId::from_static(20_001),
            ParameterValue::Bool(true),
        )
        .unwrap();
    state = OPERATOR_METADATA
        .patch_parameter(&state, op_param::ALGORITHM, ParameterValue::Choice(11))
        .unwrap();
    let prepared = OPERATOR_METADATA
        .prepare_instrument(&state, &context)
        .unwrap();
    let mut factory = prepared.prepare_mutable_runtime().unwrap().unwrap();

    let ids = [
        op_param::oscillator_level(1),
        op_param::envelope(1, op_param::EnvelopeField::Attack),
        op_param::fine_offset(1),
        op_param::FILTER_ENV_DECAY,
        op_param::FILTER_FREQUENCY,
    ];
    for id in ids {
        factory.configure_modulation_target(id);
    }
    let declared = ids.map(|id| ModulationTarget {
        descriptor: *factory
            .parameter_automation_descriptors()
            .iter()
            .find(|d| d.id == id)
            .unwrap(),
        semantics: factory.parameter_modulation_semantics(id).unwrap(),
        base: OPERATOR_METADATA.read_parameter(&state, id).unwrap(),
    });
    let routes = ids.map(|target| ModulationRoute {
        source: 0,
        target,
        amount: if target == op_param::fine_offset(1) {
            0.1
        } else {
            0.25
        },
        range: [-1.0, 1.0],
    });
    let source = PreparedModulationSource::free_with_waveform(
        ModulationSourceId::new(1).unwrap(),
        48_000.0,
        5.0,
        0.0,
        LfoWaveform::Sine,
    )
    .unwrap();
    let program = PreparedModulation::new(&declared, &routes, 1).unwrap();
    let mut modulation = PreparedModulationState::new(vec![source], program, 64)
        .unwrap()
        .prepare()
        .unwrap();
    let mut pair = NativeInstrumentRuntimePair::new(
        factory.as_ref(),
        NativeInstrumentRuntimeLimits {
            max_pair_bytes: 2 * 1024 * 1024,
            max_events_per_block: 259,
            max_active_occurrences: 64,
            max_tail_frames: 48_000 * 600,
        },
    )
    .unwrap();
    let events = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 110,
    }];
    let mut out = [[0.0_f32; 2]; 64];

    let counts = allocation_counter::measure(|| {
        pair.begin_block();
        modulation.begin();
        modulation
            .render_chunk(64, None, |view| {
                pair.process_block_with_clock_and_automation(
                    &events,
                    &mut out,
                    None,
                    &[],
                    view,
                    &EMPTY_DEVICE_RESOURCES,
                )
                .unwrap();
                Ok(())
            })
            .unwrap();
        pair.commit_block();
        modulation.commit().unwrap();
    });
    black_box(&out);
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(out.iter().flatten().any(|s| s.abs() > 0.001));
}

#[test]
fn sampler_core_parameter_modulation_renders_with_zero_callback_allocations() {
    sampler_callback(false);
}

#[test]
fn sampler_overlapping_voice_modulation_renders_with_zero_callback_allocations() {
    sampler_callback(true);
}

fn sampler_callback(per_voice: bool) {
    use hex_devices::sampler::{
        catalog::{DEFINITION as SAMPLER_DEF, DETUNE, GAIN, PAN, SUSTAIN, TRANSPOSE},
        state::SamplerState,
    };
    use hex_lattice::{
        BorrowedDeviceResources, DeviceResourceIdentity, DeviceResourcePcm, DeviceResourceView,
    };
    use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};

    let slot = DeviceAssetSlot::new(1).unwrap();
    let asset = DeviceAssetKey::new(42).unwrap();
    let pcm: Vec<f32> = (0..128)
        .map(|i| ((i as f32) * 0.15).sin() * 0.5 + 0.1)
        .collect();
    let state = SamplerState::for_source_frames(pcm.len())
        .unwrap()
        .to_native()
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference { slot, asset }])
        .unwrap();
    let view = DeviceResourceView {
        slot,
        identity: DeviceResourceIdentity {
            asset,
            content: [9; 32],
            derivation_version: 1,
            derivation: [8; 32],
        },
        sample_rate: 48_000,
        pcm: DeviceResourcePcm::Mono(&pcm),
    };
    let views = [view];
    let resources = BorrowedDeviceResources(&views);
    let context = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &TuningTable::default(),
        resources: &resources,
    };
    let prepared = SAMPLER_DEF.prepare_instrument(&state, &context).unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();

    let ids = [
        GAIN,
        PAN,
        TRANSPOSE,
        DETUNE,
        if per_voice {
            hex_devices::sampler::catalog::FILTER_CUTOFF
        } else {
            SUSTAIN
        },
    ];
    let declared = ids.map(|id| ModulationTarget {
        descriptor: *factory
            .parameter_automation_descriptors()
            .iter()
            .find(|d| d.id == id)
            .unwrap(),
        semantics: factory.parameter_modulation_semantics(id).unwrap(),
        base: SAMPLER_DEF.read_parameter(&state, id).unwrap(),
    });
    let routes = ids.map(|target| ModulationRoute {
        source: 0,
        target,
        amount: 0.15,
        range: [-1.0, 1.0],
    });
    let source = PreparedModulationSource::free_with_waveform(
        ModulationSourceId::new(1).unwrap(),
        48_000.0,
        8.0,
        0.0,
        LfoWaveform::Sine,
    )
    .unwrap();
    let source = if per_voice {
        source
            .with_lfo_trigger(hex_lattice::LfoTrigger::RandomNote)
            .unwrap()
            .with_per_voice()
            .unwrap()
    } else {
        source
    };
    let program = PreparedModulation::new(&declared, &routes, 1).unwrap();
    let mut modulation = PreparedModulationState::new(vec![source], program, 64)
        .unwrap()
        .prepare()
        .unwrap();
    let mut pair = NativeInstrumentRuntimePair::new(
        factory.as_ref(),
        NativeInstrumentRuntimeLimits {
            max_pair_bytes: 2 * 1024 * 1024,
            max_events_per_block: 1024,
            max_active_occurrences: 32,
            max_tail_frames: 48_000 * 600,
        },
    )
    .unwrap();
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 120,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 17,
            occurrence_id: 2,
            pitch: 62,
            velocity: 115,
        },
    ];
    let events = if per_voice { &events[..] } else { &events[..1] };
    let mut out = [[0.0_f32; 2]; 64];

    let counts = allocation_counter::measure(|| {
        pair.begin_block();
        modulation.begin();
        let mut render = |auto: &dyn hex_lattice::NativeParameterAutomation| {
            pair.process_block_with_clock_and_automation(
                events,
                &mut out,
                None,
                &[],
                auto,
                &resources,
            )
            .unwrap();
            Ok(())
        };
        if per_voice {
            modulation.render_instrument_chunk(64, None, None, events, |auto| render(auto))
        } else {
            modulation.render_chunk(64, None, render)
        }
        .unwrap();
        pair.commit_block();
        modulation.commit().unwrap();
    });
    black_box(&out);
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(out.iter().flatten().any(|s| s.abs() > 0.001));
}

#[test]
fn wavetable_voice_modulation_preserves_a_stolen_tail_and_retries_without_allocating() {
    use hex_devices::wavetable::{A_PAN, RELEASE, VOICE_LIMIT, WAVETABLE_DEFINITION};
    use hex_lattice::{LfoTrigger, ModulationRuntime};
    let def = &WAVETABLE_DEFINITION;
    let state = def
        .patch_parameter(
            &def.default_state().unwrap(),
            VOICE_LIMIT,
            ParameterValue::Float(1.),
        )
        .unwrap();
    let state = def
        .patch_parameter(&state, RELEASE, ParameterValue::Float(0.1))
        .unwrap();
    let factory = def
        .prepare_instrument(
            &state,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &TuningTable::default(),
                resources: &EMPTY_DEVICE_RESOURCES,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let target = ModulationTarget {
        descriptor: *factory
            .parameter_automation_descriptors()
            .iter()
            .find(|d| d.id == A_PAN)
            .unwrap(),
        semantics: factory.parameter_modulation_semantics(A_PAN).unwrap(),
        base: def.read_parameter(&state, A_PAN).unwrap(),
    };
    let route = ModulationRoute {
        source: 0,
        target: A_PAN,
        amount: 0.3,
        range: [-1., 1.],
    };
    let source =
        PreparedModulationSource::free(ModulationSourceId::new(1).unwrap(), 48_000., 750., 0.)
            .unwrap()
            .with_lfo_trigger(LfoTrigger::Note)
            .unwrap()
            .with_per_voice()
            .unwrap();
    let program = PreparedModulationState::new(
        vec![source],
        PreparedModulation::new(&[target], &[route], 1).unwrap(),
        96,
    )
    .unwrap();
    let prepare = || {
        let pair = NativeInstrumentRuntimePair::new(
            factory.as_ref(),
            NativeInstrumentRuntimeLimits {
                max_pair_bytes: 2 * 1024 * 1024,
                max_events_per_block: 1024,
                max_active_occurrences: 64,
                max_tail_frames: 48_000 * 600,
            },
        )
        .unwrap();
        (pair, program.prepare().unwrap())
    };
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 57,
            velocity: 111,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 12,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 19,
            occurrence_id: 2,
            pitch: 64,
            velocity: 81,
        },
    ];
    let render = |(pair, modulation): &mut (NativeInstrumentRuntimePair, ModulationRuntime),
                  events: &[NativeInstrumentEvent]| {
        let mut out = [[0.; 2]; 96];
        pair.begin_block();
        modulation.begin();
        modulation
            .render_instrument_chunk(96, None, None, events, |values| {
                pair.process_block_with_clock_and_automation(
                    events,
                    &mut out,
                    None,
                    &[],
                    values,
                    &EMPTY_DEVICE_RESOURCES,
                )
                .unwrap();
                Ok(())
            })
            .unwrap();
        out
    };
    let a = render(&mut prepare(), &events[..2]);
    let b = render(&mut prepare(), &events[2..]);
    let mut both = prepare();
    let counts = allocation_counter::measure(|| {
        let first = render(&mut both, &events);
        both.0.rollback_block();
        both.1.rollback();
        let retry = render(&mut both, &events);
        both.0.commit_block();
        both.1.commit().unwrap();
        assert_eq!(first, retry);
        for i in 0usize..96 {
            let fade = (1. - i.saturating_sub(19) as f32 / 48.).max(0.);
            for side in 0..2 {
                let expected = a[i][side] * fade + b[i][side];
                assert!((retry[i][side] - expected).abs() < 2e-6);
            }
        }
    });
    assert!(a[30..60].iter().any(|f| f[0].abs() > 1e-4));
    assert!(b[30..60].iter().any(|f| f[1].abs() > 1e-4));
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
