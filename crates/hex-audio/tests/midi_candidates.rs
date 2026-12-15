//! Exercise only locally built, signed modules from build_midi_candidates.py.
#![cfg(feature = "allocation-probe")]
use hex_device_packages::InstalledPackageMidiProcessor;
use hex_lattice::{
    NativeInstrumentClock, NativeInstrumentEvent as Event, NativeParameterAutomation,
    midi_processor::{
        NativeMidiProcessorDefinition, NativeMidiProcessorLimits,
        NativeMidiProcessorRuntimePair as Pair,
    },
};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceMetadata, ParameterId, ParameterValue};

struct Clock(u64);
impl NativeInstrumentClock for Clock {
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        Some(((self.0 + offset as u64) << 32) / 24000)
    }
}
struct Transpose;
impl NativeParameterAutomation for Transpose {
    fn parameter_ids(&self) -> &[ParameterId] {
        const IDS: [ParameterId; 1] = [ParameterId::from_static(1)];
        &IDS
    }
    fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
        (id.value() == 1 && offset >= 10).then_some(ParameterValue::Float(7.))
    }
}
fn pair(d: &dyn NativeMidiProcessorDefinition) -> Pair {
    let factory = d
        .prepare_midi_processor(&d.default_state().unwrap(), 48000)
        .unwrap();
    runtime_pair(factory.as_ref())
}
fn runtime_pair(factory: &dyn hex_lattice::midi_processor::PreparedNativeMidiProcessor) -> Pair {
    Pair::new(
        factory,
        NativeMidiProcessorLimits {
            max_pair_bytes: 256 * 1024,
            max_input_events_per_block: 259,
            max_output_events_per_block: 259,
            max_active_occurrences: 64,
            max_work_units_per_block: 1036,
        },
    )
    .unwrap()
}
#[test]
#[ignore = "requires scripts/build_midi_candidates.py --verify"]
fn signed_processors_match_stock() {
    let modules = std::env::var("HEX_MIDI_MODULES").unwrap();
    let registry = hex_devices::native_midi_processor_registry().unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for line in modules.lines() {
        let (name, path) = line.split_once('=').unwrap();
        assert!(seen.insert(name));
        eprintln!("checking {name}");
        let package = InstalledPackageMidiProcessor::load_on_control(
            std::path::Path::new(path),
            "hex.factory",
            [17; 32],
        )
        .unwrap();
        assert_eq!(
            package.type_id().as_str().unwrap(),
            format!("hex.pkg.midi.{name}")
        );
        let stock = registry
            .definition(DeviceTypeId::new(&format!("hex.midi.{name}")).unwrap())
            .unwrap();
        let state = stock.default_state().unwrap();
        let bank = package
            .descriptors_for_state(&package.default_state().unwrap())
            .unwrap();
        assert_eq!(stock.descriptors().len(), bank.len());
        for (d, actual) in stock.descriptors().iter().zip(&bank) {
            let mut expected = *d;
            expected.default = stock.read_parameter(&state, d.id).unwrap();
            assert_eq!(expected, *actual);
        }
        let mut reference = pair(stock);
        let mut candidate = pair(&package);
        let automation = (name == "pitch").then_some(&Transpose as &dyn NativeParameterAutomation);
        let on = [
            Event::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 62,
                velocity: 72,
            },
            Event::NoteOn {
                frame_offset: 12,
                occurrence_id: 2,
                pitch: 62,
                velocity: 99,
            },
            Event::NotePitchBend {
                frame_offset: 14,
                occurrence_id: 2.try_into().unwrap(),
                cents: 100,
            },
            Event::ControlChange {
                frame_offset: 18,
                cc: 64,
                value: 127,
            },
        ];
        let off = [
            Event::NoteOff {
                frame_offset: 32,
                occurrence_id: 1,
            },
            Event::ControlChange {
                frame_offset: 60,
                cc: 64,
                value: 0,
            },
        ];
        let mut start = 0;
        for (input, flush, commit) in [
            (&on[..], false, false),
            (&on, false, true),
            (&[], false, true),
            (&off, false, true),
            (&[], true, false),
            (&[], true, true),
        ] {
            let clock = Clock(start);
            let run = |p: &mut Pair, out: &mut [Event]| {
                p.begin_block();
                let count = if flush {
                    p.flush_active_note_offs(6, 12000, out)
                } else {
                    p.process_block_with_automation(input, 12000, out, Some(&clock), automation)
                }
                .unwrap();
                if commit {
                    p.commit_block()
                } else {
                    p.rollback_block()
                }
                count
            };
            let mut expected = [on[0]; 259];
            let mut actual = expected;
            let n = run(&mut reference, &mut expected);
            let mut count = 0;
            let stats = allocation_counter::measure(|| {
                count = run(&mut candidate, &mut actual);
            });
            assert_eq!(
                (
                    stats.count_total,
                    stats.bytes_total,
                    stats.count_current,
                    stats.bytes_current
                ),
                (0, 0, 0, 0)
            );
            assert_eq!(&expected[..n], &actual[..count]);
            assert_eq!(
                reference.committed_active_occurrences(),
                candidate.committed_active_occurrences()
            );
            assert_eq!(
                reference.committed_is_quiescent(),
                candidate.committed_is_quiescent()
            );
            if commit {
                start += 12000;
            }
        }
        candidate.reset();
        assert!(candidate.committed_is_quiescent());
        hex_devices::publish_midi_processor_on_control(
            package,
            hex_devices::InstalledPresentation {
                name: name.to_owned(),
                panel: None,
                presets: vec![],
            },
        )
        .unwrap();
    }
    assert_eq!(seen.len(), 8);
    check_rack(registry);
}

fn check_rack(before: hex_lattice::midi_processor::NativeMidiProcessorRegistry<'_>) {
    use hex_lattice::midi_rack::MidiRackSpec;
    use hex_project::{Command, Created, DeviceCommand, Editor, MidiCommand, Project};
    let current = hex_devices::native_midi_processor_registry().unwrap();
    let pitch = DeviceTypeId::new("hex.pkg.midi.pitch").unwrap();
    let child = current
        .patch_parameter(
            &current.default_state(pitch).unwrap(),
            ParameterId::new(1).unwrap(),
            ParameterValue::Float(7.),
        )
        .unwrap();
    let mut rack = MidiRackSpec::default();
    rack.branches[0].state = Some(child);
    rack.branches[1].state = Some(
        current
            .default_state(DeviceTypeId::new("hex.pkg.midi.arpeggiator").unwrap())
            .unwrap(),
    );
    let state = rack.encode_state().unwrap();
    assert_eq!(
        before.migrate_state(&state).unwrap_err(),
        hex_lattice_contract::DeviceContractError::WrongDeviceType
    );
    assert_eq!(current.migrate_state(&state).unwrap(), state);
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(MidiCommand::AddMidiTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("missing track")
    };
    editor
        .execute(Command::from(DeviceCommand::InsertMidiProcessor {
            track,
            state,
        }))
        .unwrap();
    assert!(editor.undo());
    assert!(editor.redo());
    let reopened = hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap();
    let restored = reopened
        .track(track)
        .unwrap()
        .midi_processor()
        .unwrap()
        .state();
    assert_eq!(MidiRackSpec::decode_state(restored).unwrap(), rack);
    let factory = current.prepare_midi_processor(restored, 48000).unwrap();
    let mut pair = runtime_pair(factory.as_ref());
    let input = [Event::NoteOn {
        frame_offset: 2,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
    }];
    let mut out = [input[0]; 259];
    let stats = allocation_counter::measure(|| {
        for commit in [false, true] {
            pair.begin_block();
            let count = pair
                .process_block(&input, 128, &mut out, Some(&Clock(0)))
                .unwrap();
            assert!(out[..count].iter().any(|e| matches!(
                e,
                Event::NoteOn {
                    frame_offset: 2,
                    pitch: 67,
                    ..
                }
            )));
            if commit {
                pair.commit_block()
            } else {
                pair.rollback_block()
            }
        }
        pair.begin_block();
        assert!(pair.flush_active_note_offs(10, 128, &mut out).unwrap() > 0);
        pair.commit_block();
    });
    assert!(pair.committed_is_quiescent());
    assert_eq!(
        (
            stats.count_total,
            stats.bytes_total,
            stats.count_current,
            stats.bytes_current
        ),
        (0, 0, 0, 0)
    );
}
