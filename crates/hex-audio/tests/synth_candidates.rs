//! Only load signed modules built by scripts/build_synth_candidates.py.
#![cfg(feature = "allocation-probe")]
use hex_device_packages::InstalledPackageInstrument;
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeInstrumentDefinition,
    NativeInstrumentEvent as Event, TuningTable,
};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceMetadata, ParameterId, ParameterValue};

struct Attack(ParameterId);
impl hex_lattice::NativeParameterAutomation for Attack {
    fn parameter_ids(&self) -> &[ParameterId] {
        std::slice::from_ref(&self.0)
    }
    fn value_at(&self, id: ParameterId, frame: usize) -> Option<ParameterValue> {
        (id == self.0).then_some(ParameterValue::Float(if frame < 111 {
            0.02
        } else {
            0.001
        }))
    }
}

#[test]
#[ignore = "requires locally built synth modules via scripts/build_synth_candidates.py --verify"]
fn signed_synths_match_native_voices() {
    let modules = std::env::var("HEX_SYNTH_MODULES").unwrap();
    assert_eq!(modules.lines().count(), 2);
    for line in modules.lines() {
        let (name, path) = line.split_once('=').unwrap();
        let package = InstalledPackageInstrument::load_on_control(
            std::path::Path::new(path),
            "hex.factory",
            [17; 32],
        )
        .unwrap();
        assert_eq!(
            package.type_id().as_str().unwrap(),
            format!("hex.pkg.{name}.full")
        );
        let registry = hex_devices::native_leaf_instrument_registry().unwrap();
        let stock = registry
            .definition(DeviceTypeId::new(&format!("hex.instrument.{name}")).unwrap())
            .unwrap();
        let base = package.default_state().unwrap();
        let native = stock.default_state().unwrap();
        let descriptors = stock.descriptors_for_state(&native).unwrap();
        assert_eq!(package.descriptors_for_state(&base).unwrap(), descriptors);
        let ctx = DevicePreparationContext {
            sample_rate: 48000,
            tuning: &TuningTable::default(),
            resources: &EMPTY_DEVICE_RESOURCES,
        };
        let prepare = |d: &dyn NativeInstrumentDefinition| {
            d.prepare_instrument(&d.default_state().unwrap(), &ctx)
                .unwrap()
                .prepare_mutable_runtime()
                .unwrap()
                .unwrap()
                .create_runtime()
        };
        let mut reference = prepare(stock);
        let mut rt = prepare(&package);
        let on = [
            Event::NoteOn {
                frame_offset: 17,
                occurrence_id: 1,
                pitch: 61,
                velocity: 99,
            },
            Event::NoteOn {
                frame_offset: 173,
                occurrence_id: 2,
                pitch: 65,
                velocity: 78,
            },
            Event::PitchBend {
                frame_offset: 513,
                value: -1280,
            },
        ];
        let off = [
            Event::ControlChange {
                frame_offset: 0,
                cc: 64,
                value: 127,
            },
            Event::NoteOff {
                frame_offset: 19,
                occurrence_id: 2,
            },
            Event::NoteOff {
                frame_offset: 37,
                occurrence_id: 1,
            },
            Event::ControlChange {
                frame_offset: 58,
                cc: 64,
                value: 0,
            },
        ];
        let attack = Attack(
            descriptors
                .iter()
                .find(|d| d.label.as_str() == "attack")
                .unwrap()
                .id,
        );
        let mut default_audio = Vec::new();
        for (events, len, reset, automated) in [
            (&on[..], 1031, false, false),
            (&off[..], 257, false, false),
            (&[][..], 511, false, false),
            (&[][..], 127, true, false),
            (&on[..], 1031, false, true),
        ] {
            let mut expected = vec![[0.; 2]; len];
            let mut actual = expected.clone();
            if reset {
                reference.reset();
            }
            let render = |voice: &mut dyn hex_lattice::MutableInstrumentRuntime,
                          frames: &mut [[f32; 2]]| {
                voice.preflight_events(events, len, ctx.resources).unwrap();
                if automated {
                    let controls = voice.parameter_automation().unwrap();
                    controls
                        .preflight(events, len, None, &[], &attack, ctx.resources)
                        .unwrap();
                    controls.process(events, frames, None, &[], &attack, ctx.resources);
                } else {
                    voice.process_block(events, frames, ctx.resources);
                }
            };
            render(&mut *reference, &mut expected);
            let stats = allocation_counter::measure(|| {
                if reset {
                    rt.reset();
                }
                render(&mut *rt, &mut actual);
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
            if len == 1031 {
                if automated {
                    assert_ne!(default_audio, expected);
                } else {
                    default_audio.clone_from(&expected);
                }
                assert!(expected.iter().any(|f| f[0] != 0.));
            }
            for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
                assert_eq!(*a, b, "{name} frame {i} of {len}");
            }
        }
    }
}
