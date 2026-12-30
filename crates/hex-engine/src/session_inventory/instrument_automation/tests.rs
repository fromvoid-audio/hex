use super::*;
use hex_lattice::{NativeInstrumentClock, NativeParameterAutomation};
use hex_lattice_contract::{ParameterId, ParameterValue};
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue, BeatTime,
    Command, Created, Editor, Project,
};
fn fixture() -> (Editor, hex_project::DeviceId) {
    let registry = hex_devices::native_instrument_registry().unwrap();
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "source".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: registry
                    .default_state(hex_devices::operator_state::OPERATOR_TYPE_ID)
                    .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    for operator in 1..=4 {
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomation {
                    device,
                    parameter: hex_devices::operator_state::parameter::oscillator_level(operator),
                    points: vec![point(BeatTime::ZERO, 0.0), point(BeatTime::ONE, 1.0)],
                },
            ))
            .unwrap();
    }
    (editor, device)
}
fn point(beat: BeatTime, value: f32) -> AutomationPoint {
    AutomationPoint {
        beat,
        value: AutomationValue::new(value).unwrap(),
        outgoing: AutomationInterpolation::Linear,
    }
}
fn compile(editor: &Editor, id: hex_project::DeviceId) -> Result<Option<Program>, Invalid> {
    let device = editor.project().device(id).unwrap();
    let registry = hex_devices::native_instrument_registry().unwrap();
    let definition = registry.definition(device.state().type_id()).unwrap();
    let tuning = hex_lattice::TuningTable::default();
    let instrument = registry
        .prepare_instrument(
            device.state(),
            &hex_lattice::DevicePreparationContext {
                sample_rate: 48000,
                tuning: &tuning,
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
        )
        .unwrap();
    let factory = instrument.prepare_mutable_runtime().unwrap().unwrap();
    prepare(device, definition, factory.as_ref())
}
struct Clock;
impl NativeInstrumentClock for Clock {
    fn tempo_micro_bpm_at_offset(&self, _: usize) -> Option<u32> {
        Some(120_000_000)
    }
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        Some(offset as u64 * (BeatTime::ONE.raw() / 8))
    }
    fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
        self.beat_at_offset(offset)
    }
}
#[test]
fn four_carrier_program_uses_canonical_mapping_touch_base_and_content_clock() {
    let (mut editor, id) = fixture();
    let carrier = hex_devices::operator_state::parameter::oscillator_level(1);
    // The neutral canonical lane geometry can be compiled independently.
    // Project source-touch admission intentionally stays closed in this PR.
    let mut lanes = editor.project().device(id).unwrap().automation().to_vec();
    lanes[0].touch = vec![hex_project::DeviceAutomationTouchSpan {
        start: BeatTime::from_raw(BeatTime::ONE.raw() / 4),
        end: BeatTime::from_raw(BeatTime::ONE.raw() * 3 / 4),
        steps: vec![hex_project::DeviceAutomationTouchStep {
            beat: BeatTime::from_raw(BeatTime::ONE.raw() / 4),
            value: AutomationValue::new(0.875).unwrap(),
        }],
    }];
    let registry = hex_devices::native_instrument_registry().unwrap();
    let state = editor.project().device(id).unwrap().state();
    let tuning = hex_lattice::TuningTable::default();
    let prepared = registry
        .prepare_instrument(
            state,
            &hex_lattice::DevicePreparationContext {
                sample_rate: 48000,
                tuning: &tuning,
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
        )
        .unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let program = prepare_lanes(
        id,
        state,
        &lanes,
        registry.definition(state.type_id()).unwrap(),
        factory.as_ref(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(program.device, id);
    let block = program.values.block(Some(&Clock), 9);
    assert_eq!(
        block.parameter_ids(),
        &[2, 5, 8, 11].map(ParameterId::from_static)
    );
    assert_eq!(block.value_at(carrier, 0), Some(ParameterValue::Float(0.0)));
    assert_eq!(block.value_at(carrier, 2), Some(ParameterValue::Float(7.0)));
    assert_eq!(block.value_at(carrier, 6), Some(ParameterValue::Float(6.0)));
    assert_eq!(block.value_at(carrier, 8), Some(ParameterValue::Float(8.0)));
    assert_eq!(program.values.block(None, 9).value_at(carrier, 2), None);
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetDeviceAutomationReadSelection {
                device: id,
                target: DeviceAutomationTarget::Parameter(carrier),
                selection: AutomationReadSelection::Base,
            },
        ))
        .unwrap();
    let base = compile(&editor, id).unwrap().unwrap();
    let block = base.values.block(Some(&Clock), 9);
    assert_eq!(block.parameter_ids().len(), 4);
    assert_eq!(block.value_at(carrier, 2), None);
    assert_eq!(
        block.value_at(ParameterId::from_static(5), 2),
        Some(ParameterValue::Float(2.0))
    );
    assert!(crate::project_device_automation_target_supported(
        editor.project(),
        id,
        DeviceAutomationTarget::Parameter(carrier)
    ));
    crate::device_automation::validate_project(editor.project()).unwrap();
}
#[test]
fn retained_storage_fits_quote_and_visits_once_independently_of_inventory_marker() {
    let (editor, id) = fixture();
    let program = compile(&editor, id).unwrap().unwrap();
    let (retained, overlap) = quote(editor.project().device(id).unwrap()).unwrap();
    let actual = program.values.storage_bytes().unwrap();
    assert!(actual <= retained);
    assert!(overlap > retained);
    let mut ledger =
        crate::AudioRootStorageLedger::try_new_on_control(crate::AudioStorageLedgerReservation {
            data_rows: 8,
            handle_rows: 0,
            root_rows: 4,
            max_retained_bytes: 1024 * 1024,
            max_construction_peak_bytes: 1024 * 1024,
        })
        .unwrap();
    let inventory_marker = ();
    assert!(ledger.native_payload_once(&inventory_marker).unwrap());
    program.visit(&mut ledger).unwrap();
    let first = ledger.summary().unwrap();
    assert_eq!(first.data_bytes, actual);
    program.visit(&mut ledger).unwrap();
    assert_eq!(ledger.summary().unwrap(), first);
    assert!(add_budget(usize::MAX, 1).is_err());
    assert!(add_budget(MAX_PROGRAM_BYTES, 1).is_err());
}
#[test]
fn real_factory_grants_refuse_other_parameters_and_host_targets() {
    for target in [
        DeviceAutomationTarget::Parameter(ParameterId::from_static(28)),
        DeviceAutomationTarget::HostOutputGain,
    ] {
        let (mut editor, id) = fixture();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: id,
                    target,
                    points: vec![point(BeatTime::ZERO, 0.5)],
                },
            ))
            .unwrap();
        assert!(compile(&editor, id).is_err());
    }
}

#[test]
fn shared_contributors_compile_only_the_receiver_and_unbound_tracks_compile_nothing() {
    let (mut editor, id) = fixture();
    let first = editor.project().tracks()[0].id();
    let source = editor.project().track(first).unwrap().source_id().unwrap();
    let Created::Track(second) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "contributor".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: second,
                source: Some(source),
            },
        ))
        .unwrap();
    let registry = hex_devices::native_instrument_registry().unwrap();
    let tuning = hex_lattice::TuningTable::default();
    let factory = registry
        .prepare_instrument(
            editor.project().device(id).unwrap().state(),
            &hex_lattice::DevicePreparationContext {
                sample_rate: 48000,
                tuning: &tuning,
                resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let mut bytes = 0;
    let mut programs = Vec::new();
    for track in editor.project().tracks() {
        if let Some(program) = prepare_for_receiver(
            editor.project(),
            track,
            Some(factory.as_ref()),
            &registry,
            None,
            &[],
            &mut bytes,
        )
        .unwrap()
        {
            programs.push(program);
        }
    }
    assert_eq!(programs.len(), 1);
    assert_eq!(programs[0].device, id);
    assert_eq!(bytes, programs[0].values.storage_bytes().unwrap());
    for track in [first, second] {
        editor
            .execute(Command::from(
                hex_project::LinkedSourceEdit::BindTrackSource {
                    track,
                    source: None,
                },
            ))
            .unwrap();
    }
    assert!(
        editor.project().native_source(source).is_some(),
        "disconnected canonical source remains retained"
    );
    let mut bytes = 0;
    for track in editor.project().tracks() {
        assert!(
            prepare_for_receiver(
                editor.project(),
                track,
                Some(factory.as_ref()),
                &registry,
                None,
                &[],
                &mut bytes
            )
            .unwrap()
            .is_none()
        );
    }
    assert_eq!(bytes, 0);
}

#[test]
fn program_visitor_requires_one_root_and_four_data_rows_including_empty_touch() {
    let (editor, id) = fixture();
    let program = compile(&editor, id).unwrap().unwrap();
    assert_eq!(program.values.touch_storage().capacity(), 0);
    for (roots, rows, accepted) in [(1, 4, true), (0, 4, false), (1, 3, false)] {
        let mut ledger = crate::AudioRootStorageLedger::try_new_on_control(
            crate::AudioStorageLedgerReservation {
                data_rows: rows,
                handle_rows: 0,
                root_rows: roots,
                max_retained_bytes: 1_000_000,
                max_construction_peak_bytes: 1_000_000,
            },
        )
        .unwrap();
        assert_eq!(program.visit(&mut ledger).is_ok(), accepted);
        if accepted {
            let first = ledger.summary().unwrap();
            program.visit(&mut ledger).unwrap();
            assert_eq!(ledger.summary().unwrap(), first);
        }
    }
}
#[test]
fn ordinary_construction_quote_counts_shared_receiving_program_once() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let (mut editor, device) = fixture();
            let receiver = editor.project().tracks()[0].id();
            let source = editor
                .project()
                .track(receiver)
                .unwrap()
                .source_id()
                .unwrap();
            let expected = construction_bytes(editor.project(), None).unwrap();
            let full = crate::PreparedRevision::device_handoff_metadata_construction_bytes(
                editor.project(),
            )
            .unwrap();
            let prepare = |editor: &Editor| {
                crate::PreparedRevision::prepare(
                    editor.project(),
                    &std::collections::BTreeMap::new(),
                    std::sync::Arc::new(hex_devices::SineTable::new()),
                    None,
                )
                .unwrap()
            };
            let revision = prepare(&editor);
            assert!(revision.session().instrument_automation_storage_bytes() > 0);
            assert!(revision.session().instrument_automation_storage_bytes() <= expected);
            let Created::Track(contributor) = editor
                .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                    name: "contributor".into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            editor
                .execute(Command::from(
                    hex_project::LinkedSourceEdit::BindTrackSource {
                        track: contributor,
                        source: Some(source),
                    },
                ))
                .unwrap();
            assert_eq!(
                construction_bytes(editor.project(), None).unwrap(),
                expected
            );
            let shared = prepare(&editor);
            assert_eq!(
                shared.session().instrument_automation_storage_bytes(),
                revision.session().instrument_automation_storage_bytes()
            );
            assert!(
                shared
                    .session()
                    .instrument_automation(receiver, device)
                    .is_some()
            );
            assert!(
                shared
                    .session()
                    .instrument_automation(contributor, device)
                    .is_none()
            );
            // The existing predecessor evidence quote is unchanged when only curves
            // disappear. Native construction contributes exactly its separate peak.
            let (mut plain, id) = fixture();
            for operator in 1..=4 {
                plain
                    .execute(Command::from(
                        hex_project::AutomationCommand::ReplaceDeviceAutomation {
                            device: id,
                            parameter: hex_devices::operator_state::parameter::oscillator_level(
                                operator,
                            ),
                            points: vec![],
                        },
                    ))
                    .unwrap();
            }
            assert!(
                crate::AudioCandidateReservationQuote::for_project(plain.project(), 0).is_err(),
                "ordinary allowance does not widen closed Vector admission"
            );
            let without = crate::PreparedRevision::device_handoff_metadata_construction_bytes(
                plain.project(),
            )
            .unwrap();
            assert_eq!(full.checked_sub(without), Some(expected));
            let limits = reservation();
            assert_eq!(limits.root_rows, hex_project::MAX_TRACKS);
            assert_eq!(limits.data_rows, hex_project::MAX_TRACKS * 5);
            assert_eq!(limits.handle_rows, 0);
            assert!(expected <= limits.max_construction_peak_bytes);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn native_quote_does_not_charge_opaque_foreign_source_programs() {
    let (mut editor, device) = fixture();
    for operator in 1..=4 {
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomation {
                    device,
                    parameter: hex_devices::operator_state::parameter::oscillator_level(operator),
                    points: vec![],
                },
            ))
            .unwrap();
    }
    // Unknown foreign payloads remain generic project state. The foreign owner
    // separately validates/quotes them; native quotation must not reinterpret it.
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: hex_lattice_contract::NativeDeviceState::new(
                    hex_lattice_contract::VST3_DEVICE_TYPE_ID,
                    1,
                    vec![1],
                )
                .unwrap(),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: ParameterId::from_static(2),
                points: vec![point(BeatTime::ZERO, 0.5)],
            },
        ))
        .unwrap();
    assert_eq!(construction_bytes(editor.project(), None).unwrap(), 0);
}

#[test]
fn saved_level_routes_compose_with_authored_curves_and_keep_phase_at_live_handoff() {
    use crate::{LaunchQuantization, PreparedRevision, SessionPlayback, SessionPlaybackCommand};
    use hex_devices::{
        modulation::lfo::{Rate, Settings, Waveform},
        operator_state::{OPERATOR_METADATA, OPERATOR_TYPE_ID, parameter},
    };
    use hex_lattice_contract::ParameterValue;
    use hex_project::{
        AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, Command, Created,
        DeviceModulation, DeviceModulationRoute, ModulationAmount, ModulationDestination,
        ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
    };
    use std::{collections::BTreeMap, sync::Arc};

    const RATE: u32 = 48_000;
    const HANDOFF: usize = 11;
    const FRAMES: usize = 137;
    // Two independent carriers, so either level scales only its own signal.
    let ids = [
        parameter::oscillator_level(1),
        parameter::oscillator_level(2),
    ];
    let (automation, route_scale) = (0.03125, 0.25);
    let with_levels = |values: [f32; 2]| {
        [
            (parameter::modulation(2, 1), 0.0),
            (parameter::modulation(3, 2), 0.0),
            (parameter::modulation(4, 3), 0.0),
            (parameter::carrier(1), 1.0),
            (parameter::carrier(2), 1.0),
            (ids[0], values[0]),
            (ids[1], values[1]),
        ]
        .into_iter()
        .fold(
            OPERATOR_METADATA.default_state().unwrap(),
            |state, (id, value)| {
                OPERATOR_METADATA
                    .patch_parameter(&state, id, ParameterValue::Float(value))
                    .unwrap()
            },
        )
    };
    let original = with_levels([0.5; 2]);
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(RATE).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "carrier fixture".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: original.clone(),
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
    let length = BeatTime::from_quarters(1).unwrap();
    let Created::Clip(arrangement) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length,
        }))
        .unwrap()
    else {
        panic!("arrangement clip");
    };
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "a".into(),
        }))
        .unwrap()
    else {
        panic!("scene");
    };
    let Created::SessionClip(session) = editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "session clip".into(),
                source_length: length,
            },
        ))
        .unwrap()
    else {
        panic!("session clip");
    };
    for clip in [arrangement, session] {
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: length,
                pitch: 60,
                channel: 0,
                velocity: 127,
            }))
            .unwrap();
    }
    // The lane holds a level of 0.25.
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: ids[1],
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(automation).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                }],
            },
        ))
        .unwrap();

    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let slot = Modulator {
        input_track: None,
        scale: Default::default(),
        id: source,
        enabled: true,
        color: Default::default(),
        state: Settings {
            rate: Rate::Hertz(12_000.0),
            phase: 0.0,
            waveform: Waveform::Square,
            ..Default::default()
        }
        .encode()
        .unwrap(),
    };
    let routes = std::array::from_fn::<_, 2, _>(|index| DeviceModulationRoute {
        id: ModulationRouteId::new(next + index as u64 + 1).unwrap(),
        source,
        output: ModulationOutputId::MAIN,
        destination: ModulationDestination::Device {
            device_type: OPERATOR_TYPE_ID,
            target: DeviceAutomationTarget::Parameter(ids[index]),
            vst3_class: None,
        },
        amount: ModulationAmount::new([0.125, -0.125][index] * route_scale).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    });
    let edit = |routes: [DeviceModulationRoute; 2]| {
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(vec![slot.clone()], routes.to_vec()).unwrap(),
        })
    };
    let table = Arc::new(crate::SineTable::new());
    let prepare = |project: &hex_project::Project| {
        PreparedRevision::prepare(project, &BTreeMap::new(), Arc::clone(&table), None).map(Arc::new)
    };
    editor.execute_prepared(edit(routes), prepare).unwrap();
    let old = prepare(editor.project()).unwrap();
    let mut edited = routes;
    edited[0].amount = ModulationAmount::new(0.25 * route_scale).unwrap();
    editor.execute_prepared(edit(edited), prepare).unwrap();
    let new = prepare(editor.project()).unwrap();
    let prepared = new.session().instrument_modulation(track).unwrap();
    assert_eq!(prepared.program().parameter_ids(), &ids);
    assert_eq!(editor.project().device(device).unwrap().state(), &original);

    let mut ungranted = edited;
    ungranted[0].destination = ModulationDestination::Device {
        device_type: OPERATOR_TYPE_ID,
        target: DeviceAutomationTarget::Parameter(parameter::oscillator_phase(1)),
        vst3_class: None,
    };
    let authored = editor.project().clone();
    assert!(editor.execute_prepared(edit(ungranted), prepare).is_err());
    assert_eq!(*editor.project(), authored);

    let source_id = editor.project().track(track).unwrap().source_id().unwrap();
    editor
        .execute_prepared(
            Command::from(hex_project::DeviceCommand::RemoveInstrument { track }),
            prepare,
        )
        .unwrap();
    let detached = editor.project();
    assert!(detached.track(track).unwrap().instrument().is_none());
    assert_eq!(
        detached.device(device).unwrap().modulation(),
        authored.device(device).unwrap().modulation(),
    );
    assert!(
        prepare(detached)
            .unwrap()
            .session()
            .instrument_modulation(track)
            .is_none()
    );
    editor
        .execute_prepared(
            Command::from(hex_project::LinkedSourceEdit::BindTrackSource {
                track,
                source: Some(source_id),
            }),
            prepare,
        )
        .unwrap();
    assert_eq!(*editor.project(), authored);

    let play = |revision: &Arc<PreparedRevision>| {
        let mut playback = SessionPlayback::new(Arc::clone(revision)).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback
    };
    let whole = |revision| {
        let mut pcm = [[0.0; 2]; FRAMES];
        play(revision).render(&mut pcm).unwrap();
        pcm
    };
    let (before, after) = (whole(&old), whole(&new));
    assert!(before.iter().any(|frame| frame[0].abs() > 1e-3));
    assert_ne!(before, after);

    // An unchanged revision continues every phase exactly; the edited one
    // takes over at the handoff without touching what already played.
    for (next, unchanged) in [(&old, true), (&new, false)] {
        let mut previous = play(&old);
        let mut current = SessionPlayback::new(Arc::clone(next)).unwrap();
        let mut actual = [[0.0; 2]; FRAMES];
        previous.render(&mut actual[..HANDOFF]).unwrap();
        current.try_inherit_state_live_from(&mut previous).unwrap();
        for block in actual[HANDOFF..].chunks_mut(17) {
            current.render(block).unwrap();
        }
        assert_eq!(actual[..HANDOFF], before[..HANDOFF]);
        assert_eq!(actual == before, unchanged);

        assert_eq!(
            current.apply(SessionPlaybackCommand::Seek(0)),
            Err(crate::SessionPlaybackError::MutableInstrumentActive),
        );
        let preroll = current
            .prepare_arrangement_preroll(0, 0, true, &std::sync::atomic::AtomicBool::new(false))
            .unwrap();
        let mut seek = crate::playback::Playback::from_arrangement_preroll(preroll).unwrap();
        let mut restarted = [[0.0; 2]; 31];
        seek.render(&mut restarted).unwrap();
        assert_eq!(restarted, if unchanged { before } else { after }[..31]);
    }

    // Session uses the same receiver bank and Arrangement-content controls.
    let mut console = SessionPlayback::new(old).unwrap();
    console
        .apply(SessionPlaybackCommand::LaunchClip {
            clip: session,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    console.apply(SessionPlaybackCommand::Play).unwrap();
    let mut actual = [[0.0; 2]; FRAMES];
    for block in actual.chunks_mut(29) {
        console.render(block).unwrap();
    }
    assert_eq!(actual, before);
}

const NOTE_EVENT_SECOND_ONSET: usize = 16;

#[test]
fn saved_note_counter_changes_a_real_output_trim_at_each_onset_sample() {
    use hex_devices::modulation::note_counter;
    let settings = note_counter::Settings {
        steps: 3,
        increment: 1,
        bipolar: false,
    };
    check_saved_note_event_source(settings.encode().unwrap(), 120, &[0.5, 1.0], |frame| {
        usize::from(frame >= NOTE_EVENT_SECOND_ONSET)
    });
}

#[test]
fn saved_ramp_restarts_a_real_output_trim_on_the_onset_and_holds_its_endpoint() {
    use hex_devices::modulation::ramp;
    let settings = ramp::Settings {
        duration_micros: 125,
        ..ramp::Settings::default()
    };
    let steps: [f32; 7] = std::array::from_fn(|step| step as f32 * (1.0 / 6.0));
    check_saved_note_event_source(settings.encode().unwrap(), 120, &steps, |frame| {
        let age = if frame >= NOTE_EVENT_SECOND_ONSET {
            frame - NOTE_EVENT_SECOND_ONSET
        } else {
            frame
        };
        age.min(6)
    });
}

#[test]
fn saved_ahd_release_drives_a_real_output_trim_from_each_note_off() {
    use hex_devices::modulation::ahd_release;
    const NOTE_LENGTH: usize = 8;
    let settings = ahd_release::Settings {
        durations_micros: [0, 125, 125],
        ..ahd_release::Settings::default()
    };
    let levels = [0.0, 1.0, 5.0 / 6.0, 4.0 / 6.0, 0.5, 2.0 / 6.0, 1.0 / 6.0];
    check_saved_note_event_source(settings.encode().unwrap(), NOTE_LENGTH, &levels, |frame| {
        let elapsed = if frame >= NOTE_EVENT_SECOND_ONSET + NOTE_LENGTH {
            frame - (NOTE_EVENT_SECOND_ONSET + NOTE_LENGTH)
        } else if frame >= NOTE_LENGTH {
            frame - NOTE_LENGTH
        } else {
            return 0;
        };
        match elapsed {
            0..=5 => 1,
            6..=11 => elapsed - 5,
            _ => 0,
        }
    });
}

#[test]
fn saved_adsr_holds_a_real_output_trim_until_the_last_note_off() {
    use hex_devices::modulation::adsr;
    const NOTE_LENGTH: usize = 24;
    let settings = adsr::Settings {
        pre_delay: Default::default(),
        durations_micros: [125; 3],
        sustain: 0.5,
        single_trigger: true,
    };
    let levels: [f32; 19] = std::array::from_fn(|index| match index {
        0..=5 => index as f32 / 6.0,
        6..=11 => 1.0 - 0.5 * (index - 6) as f32 / 6.0,
        12 => 0.5,
        _ => 0.5 * (1.0 - (index - 13) as f32 / 6.0),
    });
    check_saved_note_event_source(settings.encode().unwrap(), NOTE_LENGTH, &levels, |frame| {
        let final_off = NOTE_EVENT_SECOND_ONSET + NOTE_LENGTH;
        match frame {
            0..=11 => frame,
            frame if frame < final_off => 12,
            frame if frame < final_off + 6 => 13 + frame - final_off,
            _ => 0,
        }
    });
}

#[test]
fn saved_adsr_predelay_waits_six_frames_before_modulating_vector() {
    use hex_devices::modulation::adsr;
    let base = adsr::Settings {
        durations_micros: [0; 3],
        sustain: 1.,
        single_trigger: true,
        ..Default::default()
    }
    .encode()
    .unwrap();
    // Extended ADSR adds its time unit and pre-delay after the legacy settings.
    let mut payload = base.payload().to_vec();
    payload.push(0);
    payload.extend_from_slice(&125_u32.to_le_bytes());
    let state = hex_lattice_contract::NativeDeviceState::new(adsr::TYPE_ID, 2, payload).unwrap();
    check_saved_note_event_source(state, 24, &[0., 1.], |frame| {
        usize::from((6..NOTE_EVENT_SECOND_ONSET + 24).contains(&frame))
    });
}

fn check_saved_note_event_source(
    settings: hex_lattice_contract::NativeDeviceState,
    note_length: usize,
    levels: &[f32],
    select: impl Fn(usize) -> usize,
) {
    use crate::{PreparedRevision, SessionPlayback, SessionPlaybackCommand};
    use hex_devices::{
        operator_state::{OPERATOR_METADATA, OPERATOR_TYPE_ID},
        utility::UTILITY_DEFINITION,
    };
    use hex_project::{
        DeviceModulation, DeviceModulationRoute, ModulationAmount, ModulationDestination,
        ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
    };
    use std::{collections::BTreeMap, sync::Arc};

    const RATE: u32 = 48_000;
    const SECOND: usize = NOTE_EVENT_SECOND_ONSET;
    let authored = OPERATOR_METADATA.default_state().unwrap();
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "note event vector".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: authored.clone(),
            },
        ))
        .unwrap()
    else {
        panic!("Vector track");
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
        panic!("MIDI clip");
    };
    let beat = |frame| BeatTime::from_ratio(frame as u64, 24_000).unwrap();
    for (frame, pitch) in [(0, 60), (SECOND, 64)] {
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: beat(frame),
                duration: beat(note_length),
                pitch,
                channel: 0,
                velocity: 127,
            }))
            .unwrap();
    }
    let Created::Device(effect) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: UTILITY_DEFINITION.default_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("Utility effect");
    };
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let slot = Modulator {
        input_track: None,
        scale: Default::default(),
        id: source,
        enabled: true,
        color: Default::default(),
        state: settings,
    };
    let table = Arc::new(crate::SineTable::new());
    let prepare = |project: &Project| {
        PreparedRevision::prepare(project, &BTreeMap::new(), Arc::clone(&table), None).map(Arc::new)
    };
    let before = editor.project().clone();
    assert!(
        editor
            .execute_prepared(
                Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
                    device: effect,
                    modulation: DeviceModulation::new(vec![slot.clone()], vec![]).unwrap(),
                }),
                prepare,
            )
            .is_err()
    );
    assert_eq!(*editor.project(), before);
    // The trim scales the whole signal, so an unmodulated render is the oracle.
    let mut plain = [[0.0; 2]; 52];
    let mut playback = SessionPlayback::new(prepare(&before).unwrap()).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    playback.render(&mut plain).unwrap();
    assert!(plain.iter().any(|frame| frame[0].abs() > 1e-3));
    let route = DeviceModulationRoute {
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
    };
    let (_, revision) = editor
        .execute_prepared(
            Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: DeviceModulation::new(vec![slot], vec![route]).unwrap(),
            }),
            prepare,
        )
        .unwrap();
    assert_eq!(editor.project().device(device).unwrap().state(), &authored);

    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 52];
    for block in output.chunks_mut(11) {
        playback.render(block).unwrap();
    }
    for (frame, actual) in output.into_iter().enumerate() {
        let millidb = (levels[select(frame)] * 12_000.0).round() as i32;
        let gain = hex_lattice_contract::HostGain::from_millidb(millidb)
            .unwrap()
            .linear();
        let expected = plain[frame].map(|sample| sample * gain);
        for (actual, expected) in actual.into_iter().zip(expected) {
            let tolerance = 1e-6;
            assert!(
                (actual - expected).abs() <= tolerance,
                "onset frame {frame}: {actual} vs {expected}"
            );
        }
    }
}
