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
    Pair::new(
        factory.as_ref(),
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
    }
    assert_eq!(seen.len(), 8);
}
