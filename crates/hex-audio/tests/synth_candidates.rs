//! Only load signed modules built by scripts/build_synth_candidates.py.
#![cfg(feature = "allocation-probe")]
use hex_device_packages::InstalledPackageInstrument;
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeInstrumentDefinition,
    NativeInstrumentEvent as Event, TuningTable,
};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceMetadata, ParameterId, ParameterValue};

struct Step {
    id: ParameterId,
    modulated: bool,
}
impl Step {
    fn plain(id: ParameterId) -> Self {
        Self {
            id,
            modulated: false,
        }
    }
}
impl hex_lattice::NativeParameterAutomation for Step {
    fn parameter_ids(&self) -> &[ParameterId] {
        std::slice::from_ref(&self.id)
    }
    fn has_sample_rate_modulation(&self, id: ParameterId) -> bool {
        self.modulated && id == self.id
    }
    fn value_at(&self, id: ParameterId, frame: usize) -> Option<ParameterValue> {
        (id == self.id).then_some(ParameterValue::Float(if frame < 111 {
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
    assert_eq!(modules.lines().count(), 7);
    let mut hz = *TuningTable::neutral().frequencies();
    for (pitch, frequency) in hz.iter_mut().enumerate() {
        *frequency *= 1.0 + ((pitch % 11) as f64 + 1.) * 0.001;
    }
    compare_synths(&modules, TuningTable::neutral());
    compare_synths(&modules, &TuningTable::new(hz).unwrap());
    compare_drum_pad(&modules);
}

fn compare_synths(modules: &str, tuning: &TuningTable) {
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
            if name == "sampler" {
                "hex.pkg.sampler.modes".to_owned()
            } else {
                format!("hex.pkg.{name}.full")
            }
        );
        let registry = hex_devices::native_leaf_instrument_registry().unwrap();
        let stock = registry
            .definition(DeviceTypeId::new(&format!("hex.instrument.{name}")).unwrap())
            .unwrap();
        let package = if matches!(name, "subtractive" | "wavetable" | "multisample") {
            assert!(!package.supports_modulation_bank(&package.default_state().unwrap()));
            package.with_static_modulation(stock).unwrap()
        } else if name == "fm4" {
            package
                .with_control_model(&hex_devices::fm4::device::FM4_DEFINITION)
                .unwrap()
        } else {
            package
        };
        let base = package.default_state().unwrap();
        let native = stock.default_state().unwrap();
        if name == "sampler" {
            let bank = package.descriptors_for_state(&base).unwrap();
            assert_eq!(bank.len(), 56);
            assert!(
                bank[..18]
                    .iter()
                    .map(|d| d.id)
                    .eq(stock.descriptors().iter().map(|d| d.id))
            );
            compare_sampled(name, stock, &package, tuning);
            continue;
        }
        for sample_rate in [44_100, 48_000, 96_000] {
            let ctx = DevicePreparationContext {
                sample_rate,
                tuning,
                resources: &EMPTY_DEVICE_RESOURCES,
            };
            let factory = package
                .prepare_instrument(&base, &ctx)
                .unwrap()
                .prepare_mutable_runtime()
                .unwrap()
                .unwrap();
            let reference = stock.prepare_instrument(&native, &ctx).unwrap();
            let voice = if name == "operator" {
                reference.prepare_mutable_continuation_runtime()
            } else {
                reference.prepare_mutable_runtime()
            }
            .unwrap();
            if let Some(voice) = voice {
                assert_eq!(
                    factory.max_events_per_block(),
                    voice.max_events_per_block().min(259),
                    "{name}"
                );
                assert_eq!(
                    factory.supports_occurrence_gain(),
                    voice.supports_occurrence_gain(),
                    "{name}"
                );
                assert_eq!(
                    factory.supports_active_occurrence_ids(),
                    voice.supports_active_occurrence_ids(),
                    "{name}"
                );
                assert_eq!(
                    factory.max_active_occurrences(),
                    voice.max_active_occurrences(),
                    "{name}"
                );
                assert_eq!(
                    factory.steals_releasing_voices(),
                    voice.steals_releasing_voices(),
                    "{name}"
                );
                assert_eq!(
                    factory.max_release_tail_frames(),
                    voice.max_release_tail_frames(),
                    "{name} at {sample_rate} Hz"
                );
            }
            if matches!(name, "subtractive" | "wavetable" | "multisample") {
                assert!(package.supports_modulation_bank(&base));
                for d in factory.parameter_automation_descriptors() {
                    assert_eq!(
                        factory.parameter_modulation_semantics(d.id),
                        stock.parameter_semantics_for_state(&native, d.id).unwrap()
                    );
                }
            }
            let limits = hex_lattice::NativeInstrumentRuntimeLimits {
                max_pair_bytes: 2 * 1024 * 1024,
                max_events_per_block: 259,
                max_active_occurrences: 64,
                max_tail_frames: u64::from(sample_rate) * 600,
            };
            let result = hex_lattice::NativeInstrumentRuntimePair::new(factory.as_ref(), limits);
            assert!(
                result.is_ok(),
                "{name} admission at {sample_rate} Hz: {:?}",
                result.err()
            );
        }
        if name == "multisample" {
            compare_multisample(stock, &package, tuning);
            continue;
        }
        let mut descriptors = stock.descriptors_for_state(&native).unwrap();
        if name == "operator" {
            assert_eq!(descriptors.len(), 518);
            for d in &mut descriptors {
                d.default = stock.read_parameter(&native, d.id).unwrap();
                assert_eq!(package.read_parameter(&base, d.id).unwrap(), d.default);
            }
            assert_eq!(package.descriptors_for_state(&base).unwrap(), descriptors);
            let package = package
                .with_control_model(&hex_devices::operator_state::OPERATOR_METADATA)
                .unwrap();
            compare_operator(stock, &package, tuning);
            continue;
        }
        assert_eq!(package.descriptors_for_state(&base).unwrap(), descriptors);
        if name == "wavetable" {
            compare_sampled(name, stock, &package, tuning);
            continue;
        }
        if name == "sine" {
            compare_analytic_sine(stock, &package, tuning);
            continue;
        }
        let ctx = DevicePreparationContext {
            sample_rate: 48000,
            tuning,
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
        let mut on = vec![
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
            Event::NoteOn {
                frame_offset: 191,
                occurrence_id: 3,
                pitch: 61,
                velocity: 37,
            },
            Event::NotePressure {
                frame_offset: 211,
                occurrence_id: 3_u64.try_into().unwrap(),
                value: 83,
            },
            Event::NotePitchBend {
                frame_offset: 271,
                occurrence_id: 3_u64.try_into().unwrap(),
                cents: -421,
            },
            Event::NoteTimbre {
                frame_offset: 318,
                occurrence_id: 1_u64.try_into().unwrap(),
                value: 74,
            },
            Event::NoteOff {
                frame_offset: 431,
                occurrence_id: 3,
            },
            Event::PitchBend {
                frame_offset: 513,
                value: -1280,
            },
        ];
        assert_eq!(
            rt.supports_note_pressure(),
            reference.supports_note_pressure(),
            "{name}"
        );
        if !reference.supports_note_pressure() {
            on.retain(|event| !matches!(event, Event::NotePressure { .. }));
        }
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
        let attack = Step::plain(
            descriptors
                .iter()
                .find(|d| d.label.as_str() == "attack")
                .unwrap()
                .id,
        );
        if name == "fm4" {
            use hex_devices::fm4::device::parameter::{carrier, modulation};
            let id = carrier(1);
            compare_fm4_pressure(stock, &package, &ctx);
            let routed = package
                .patch_parameter(&base, modulation(1, 2), ParameterValue::Float(0.5))
                .unwrap();
            let factory = package
                .prepare_instrument(&routed, &ctx)
                .unwrap()
                .prepare_mutable_runtime()
                .unwrap()
                .unwrap();
            assert!(factory.parameter_modulation_semantics(id).is_some());
            assert!(
                factory
                    .parameter_modulation_semantics(modulation(1, 2))
                    .is_some()
            );
            assert!(
                factory
                    .parameter_modulation_semantics(modulation(2, 1))
                    .is_none()
            );
            let mut render = |modulated| {
                compare_block(
                    name,
                    (&mut *reference, &mut *rt),
                    &on,
                    1031,
                    true,
                    Some(&Step { id, modulated }),
                    &EMPTY_DEVICE_RESOURCES,
                )
            };
            let smoothed = render(false);
            let direct = render(true);
            assert_ne!(smoothed, direct);
            assert_eq!(render(false), smoothed);
            reference.reset();
            rt.reset();
        }
        if name == "fm4" {
            let mut dense = vec![Event::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 72,
                velocity: 121,
            }];
            dense.extend((0..258).map(|i| Event::NotePitchBend {
                frame_offset: 0,
                occurrence_id: 1_u64.try_into().unwrap(),
                cents: i - 125,
            }));
            compare_block(
                name,
                (&mut *reference, &mut *rt),
                &dense,
                731,
                true,
                None,
                &EMPTY_DEVICE_RESOURCES,
            );
            dense.push(Event::NoteOff {
                frame_offset: 1,
                occurrence_id: 1,
            });
            assert!(
                rt.preflight_events(&dense, 731, &EMPTY_DEVICE_RESOURCES)
                    .is_err()
            );
            let chord: Vec<_> = (0..32_u64)
                .map(|id| Event::NoteOn {
                    frame_offset: id as usize,
                    occurrence_id: (1_u64 << 40) + id,
                    pitch: 60,
                    velocity: 15,
                })
                .collect();
            compare_block(
                name,
                (&mut *reference, &mut *rt),
                &chord,
                511,
                true,
                None,
                &EMPTY_DEVICE_RESOURCES,
            );
            let mut short = [0; 31];
            assert!(rt.active_occurrence_ids(&mut short).is_err());
            handoff(&mut rt, prepare(&package));
            let off = [Event::NoteOff {
                frame_offset: 1,
                occurrence_id: (1_u64 << 40) + 22,
            }];
            compare_block(
                name,
                (&mut *reference, &mut *rt),
                &off,
                129,
                false,
                None,
                &EMPTY_DEVICE_RESOURCES,
            );
            reference.reset();
            rt.reset();
            assert_eq!(rt.active_occurrence_ids(&mut short), Ok(0));
        }
        let mut default_audio = Vec::new();
        for (events, len, reset, automated) in [
            (&on[..], 1031, false, false),
            (&off[..], 257, false, false),
            (&[][..], 511, false, false),
            (&[][..], 127, true, false),
            (&on[..], 1031, false, true),
        ] {
            handoff(&mut rt, prepare(&package));
            let expected = compare_block(
                name,
                (&mut *reference, &mut *rt),
                events,
                len,
                reset,
                automated.then_some(&attack),
                &EMPTY_DEVICE_RESOURCES,
            );
            if len == 1031 {
                if automated {
                    assert_ne!(default_audio, expected);
                } else {
                    default_audio.clone_from(&expected);
                }
                assert!(expected.iter().any(|f| f[0] != 0.));
            }
        }
    }
}

fn compare_fm4_pressure(
    stock: &dyn NativeInstrumentDefinition,
    package: &InstalledPackageInstrument,
    ctx: &DevicePreparationContext<'_>,
) {
    let id = hex_devices::fm4::device::parameter::carrier(1);
    let native = stock.default_state().unwrap();
    let d = *stock.descriptors().iter().find(|d| d.id == id).unwrap();
    let semantics = stock
        .parameter_semantics_for_state(&native, id)
        .unwrap()
        .unwrap();
    let pressure =
        hex_lattice::PreparedPressureRoute::new(d, semantics, -0.75, [0.125, 0.875]).unwrap();
    let source = hex_lattice_contract::ModulationSourceId::new(8).unwrap();
    let mut plain = Vec::new();
    for route in [None, Some(pressure)] {
        let prepare = |definition: &dyn NativeInstrumentDefinition| {
            let state = definition.default_state().unwrap();
            definition
                .prepare_instrument(&state, ctx)
                .unwrap()
                .prepare_mutable_note_pressure(source, route)
                .unwrap()
        };
        let original = prepare(stock);
        let signed = prepare(package);
        assert!(signed.supports_note_pressure());
        let mut a = original.create_runtime();
        let mut b = signed.create_runtime();
        let events = [
            Event::NoteOn {
                frame_offset: 11,
                occurrence_id: 1,
                pitch: 60,
                velocity: 113,
            },
            Event::NoteOn {
                frame_offset: 35,
                occurrence_id: 2,
                pitch: 60,
                velocity: 100,
            },
            Event::NotePressure {
                frame_offset: 301,
                occurrence_id: 2_u64.try_into().unwrap(),
                value: 91,
            },
            Event::NoteOff {
                frame_offset: 741,
                occurrence_id: 1,
            },
        ];
        let actual = compare_block(
            "fm4 pressure",
            (&mut *a, &mut *b),
            &events,
            1031,
            false,
            None,
            &EMPTY_DEVICE_RESOURCES,
        );
        if route.is_some() {
            assert_ne!(actual, plain);
        } else {
            plain = actual;
        }
        handoff(&mut b, signed.create_runtime());
        compare_block(
            "fm4 pressure",
            (&mut *a, &mut *b),
            &[],
            117,
            false,
            None,
            &EMPTY_DEVICE_RESOURCES,
        );
    }
}

fn compare_drum_pad(modules: &str) {
    use hex_devices::drum_rack_drop::{
        build_pad_instrument_state, default_drum_rack_with_empty_pads, is_supported_pad_instrument,
    };
    use hex_lattice::drum_rack::DRUM_RACK_TYPE_ID;
    use hex_project::{Command, Created, DeviceCommand, Editor, MidiCommand, Project};
    use std::num::NonZeroU64;
    let before = hex_devices::native_instrument_registry().unwrap();
    let old_leaves = hex_devices::native_leaf_instrument_registry().unwrap();
    let id = DeviceTypeId::new("hex.pkg.fm4.full").unwrap();
    assert!(!is_supported_pad_instrument(id));
    for name in ["fm4", "sampler"] {
        let path = modules
            .lines()
            .find_map(|line| {
                let (key, path) = line.split_once('=')?;
                (key == name).then_some(path)
            })
            .unwrap();
        let package = InstalledPackageInstrument::load_on_control(
            std::path::Path::new(path),
            "hex.factory",
            [17; 32],
        )
        .unwrap();
        hex_devices::publish_instrument_on_control(
            package,
            hex_devices::InstalledPresentation {
                name: name.into(),
                panel: None,
                presets: vec![],
            },
        )
        .unwrap();
    }
    assert!(old_leaves.definition(id).is_none());
    assert!(is_supported_pad_instrument(id));
    assert!(!is_supported_pad_instrument(DRUM_RACK_TYPE_ID));
    let rack = default_drum_rack_with_empty_pads(NonZeroU64::MIN, 36, 1).unwrap();
    let pad = |ty| build_pad_instrument_state(&rack, NonZeroU64::MIN, ty, None).unwrap();
    let stock = pad(DeviceTypeId::new("hex.instrument.fm4").unwrap());
    let installed = pad(id);
    assert!(before.migrate_state(&installed).is_err());
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(MidiCommand::AddMidiTrack {
            name: "drums".into(),
        }))
        .unwrap()
    else {
        panic!("missing track")
    };
    editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track,
            state: installed.clone(),
        }))
        .unwrap();
    assert!(editor.undo());
    assert!(editor.redo());
    let reopened = hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap();
    let restored = reopened.track(track).unwrap().instrument().unwrap().state();
    assert_eq!(&installed, restored);
    let registry = hex_devices::native_instrument_registry().unwrap();
    let prepare = |state: &hex_lattice_contract::NativeDeviceState| {
        registry
            .prepare_instrument(
                state,
                &DevicePreparationContext {
                    sample_rate: 48000,
                    tuning: &TuningTable::default(),
                    resources: &EMPTY_DEVICE_RESOURCES,
                },
            )
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap()
            .create_runtime()
    };
    let mut reference = prepare(&stock);
    let mut actual = prepare(restored);
    let events = [
        Event::NoteOn {
            frame_offset: 3,
            occurrence_id: 1,
            pitch: 36,
            velocity: 100,
        },
        Event::NoteOff {
            frame_offset: 227,
            occurrence_id: 1,
        },
    ];
    let out = compare_block(
        "fm4 pad",
        (&mut *reference, &mut *actual),
        &events,
        512,
        true,
        None,
        &EMPTY_DEVICE_RESOURCES,
    );
    assert!(out.iter().any(|f| f[0] != 0.));
    check_sample_pad(&rack, &events);
}

fn check_sample_pad(rack: &hex_lattice_contract::NativeDeviceState, events: &[Event]) {
    use hex_lattice::{
        BorrowedDeviceResources, DeviceResourceIdentity, DeviceResourcePcm, DeviceResourceView,
    };
    use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};
    let registry = hex_devices::native_instrument_registry().unwrap();
    let child = registry
        .default_state(DeviceTypeId::new("hex.pkg.sampler.modes").unwrap())
        .unwrap()
        .with_asset_references(vec![DeviceAssetReference {
            slot: DeviceAssetSlot::new(1).unwrap(),
            asset: DeviceAssetKey::new(77).unwrap(),
        }])
        .unwrap();
    let state = hex_devices::drum_rack_drop::replace_pad(
        rack,
        std::num::NonZeroU64::MIN,
        Some(child),
        None,
    )
    .unwrap();
    let binding = state.asset_references()[0];
    let views = [DeviceResourceView {
        slot: binding.slot,
        identity: DeviceResourceIdentity {
            asset: binding.asset,
            content: [3; 32],
            derivation_version: 1,
            derivation: [4; 32],
        },
        sample_rate: 32000,
        pcm: DeviceResourcePcm::Mono(&[0.4; 2048]),
    }];
    let resources = BorrowedDeviceResources(&views);
    let factory = registry
        .prepare_instrument(
            &state,
            &DevicePreparationContext {
                sample_rate: 48000,
                tuning: &TuningTable::default(),
                resources: &resources,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    assert!(
        factory
            .create_runtime_with_resources(&EMPTY_DEVICE_RESOURCES)
            .is_err()
    );
    let mut pad = factory.create_runtime_with_resources(&resources).unwrap();
    let mut frames = [[0.; 2]; 512];
    let stats = allocation_counter::measure(|| {
        pad.preflight_events(events, frames.len(), &resources)
            .unwrap();
        pad.process_block(events, &mut frames, &resources);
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
    assert!(frames.iter().any(|f| f[0] != 0.));
}

fn compare_analytic_sine(
    stock: &dyn NativeInstrumentDefinition,
    package: &InstalledPackageInstrument,
    tuning: &TuningTable,
) {
    for sample_rate in [44100, 48000, 96000] {
        let ctx = DevicePreparationContext {
            sample_rate,
            tuning,
            resources: &EMPTY_DEVICE_RESOURCES,
        };
        let native = stock
            .prepare_instrument(&stock.default_state().unwrap(), &ctx)
            .unwrap();
        let a = native.prepare_note(57, 127).unwrap();
        let b = native.prepare_note(72, 59).unwrap();
        let overlap = native.prepare_note(57, 48).unwrap();
        let factory = package
            .prepare_instrument(&package.default_state().unwrap(), &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap();
        assert!(factory.supports_occurrence_gain());
        let mut rt = factory.create_runtime();
        assert_eq!(rt.fixed_storage_bytes(), factory.declared_twin_bytes());
        let notes = [
            Event::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 57,
                velocity: 127,
            },
            Event::NoteOn {
                frame_offset: 123,
                occurrence_id: 2,
                pitch: 72,
                velocity: 59,
            },
            Event::NoteOn {
                frame_offset: 160,
                occurrence_id: 3,
                pitch: 57,
                velocity: 48,
            },
            Event::NoteOff {
                frame_offset: 211,
                occurrence_id: 3,
            },
            Event::NoteOff {
                frame_offset: 357,
                occurrence_id: 1,
            },
            Event::NoteOff {
                frame_offset: 576,
                occurrence_id: 2,
            },
        ];
        let mut offset = 0;
        for len in [701, 257, 513, 4093] {
            handoff(&mut rt, factory.create_runtime());
            let events = if offset == 0 { &notes[..] } else { &[] };
            let mut out = vec![[0.; 2]; len];
            rt.preflight_events(events, len, ctx.resources).unwrap();
            let gain = hex_lattice::NativeInstrumentOccurrenceGain::new(1, 0.7, 1.4, 701, 0)
                .unwrap()
                .with_attenuation(0.25, 1., 800, 20)
                .unwrap();
            let gains = if offset == 0 {
                std::slice::from_ref(&gain)
            } else {
                &[]
            };
            if offset == 0 {
                assert!(rt.preflight_occurrence_gains(&[], gains).is_err());
            }
            rt.preflight_occurrence_gains(events, gains).unwrap();
            let stats = allocation_counter::measure(|| {
                rt.process_block_with_clock_and_occurrence_gains(
                    events,
                    &mut out,
                    None,
                    gains,
                    ctx.resources,
                )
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
            for frame in out {
                let mut expected = a.sample(offset, 357, ctx.resources)[0];
                if offset < 701 {
                    expected = (f64::from(expected) * gain.value_at_offset(offset)) as f32;
                }
                if offset >= 123 {
                    expected += b.sample(offset - 123, 453, ctx.resources)[0];
                }
                if offset >= 160 {
                    expected += overlap.sample(offset - 160, 51, ctx.resources)[0];
                }
                assert_eq!(frame, [expected; 2], "{sample_rate} at {offset}");
                offset += 1;
            }
        }
        let mut active = [[0.; 2]; 701];
        rt.process_block(&notes, &mut active, ctx.resources);
        assert!(active[700][0] != 0.);
        rt.reset();
        let mut silent = [[0.; 2]; 79];
        rt.process_block(&[], &mut silent, ctx.resources);
        assert_eq!(silent, [[0.; 2]; 79]);

        // Identity 129 and its zero gain both cross the legacy prefixes.
        let mut dense = Vec::new();
        let mut gains = Vec::new();
        for occurrence_id in 1..=129 {
            dense.push(Event::NoteOn {
                frame_offset: 0,
                occurrence_id,
                pitch: 57,
                velocity: 127,
            });
            if occurrence_id != 129 {
                dense.push(Event::NoteOff {
                    frame_offset: 0,
                    occurrence_id,
                });
            }
            gains.push(
                hex_lattice::NativeInstrumentOccurrenceGain::new(occurrence_id, 0., 0., 79, 0)
                    .unwrap(),
            );
        }
        rt.preflight_events(&dense, 79, ctx.resources).unwrap();
        rt.preflight_occurrence_gains(&dense, &gains).unwrap();
        rt.process_block_with_clock_and_occurrence_gains(
            &dense,
            &mut silent,
            None,
            &gains,
            ctx.resources,
        );
        assert_eq!(silent, [[0.; 2]; 79]);
        let mut ids = [0; 64];
        let count = rt.active_occurrence_ids(&mut ids).unwrap();
        assert_eq!(ids[..count].last(), Some(&129));
        rt.process_block(&[], &mut silent, ctx.resources);
        assert!(silent.iter().any(|frame| frame[0] != 0.));
    }
}

fn compare_synced_operator(
    stock: &dyn NativeInstrumentDefinition,
    package: &InstalledPackageInstrument,
    ctx: &DevicePreparationContext<'_>,
) {
    struct Clock(u64);
    impl hex_lattice::NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            let frame = offset as u64;
            Some(frame.min(380) * self.0 + frame.saturating_sub(380) * 295_279)
        }
        fn transport_is_running(&self) -> Option<bool> {
            Some(true)
        }
    }
    struct MissingEnd;
    impl hex_lattice::NativeInstrumentClock for MissingEnd {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            (offset < 1031).then_some(offset as u64)
        }
    }
    let prepare = |d: &dyn NativeInstrumentDefinition| {
        let mut state = d.default_state().unwrap();
        for (id, value) in [
            (82, ParameterValue::Bool(true)),
            (84, ParameterValue::Bool(true)),
            (87, ParameterValue::Float(100.)),
        ] {
            state = d
                .patch_parameter(&state, ParameterId::new(id).unwrap(), value)
                .unwrap();
        }
        d.prepare_instrument(&state, ctx).unwrap()
    };
    let native = prepare(stock)
        .prepare_mutable_continuation_runtime()
        .unwrap()
        .unwrap();
    let signed = prepare(package).prepare_mutable_runtime().unwrap().unwrap();
    let events = [
        Event::NoteOn {
            frame_offset: 17,
            occurrence_id: 1,
            pitch: 56,
            velocity: 113,
        },
        Event::NotePitchBend {
            frame_offset: 317,
            occurrence_id: 1_u64.try_into().unwrap(),
            cents: 320,
        },
        Event::NoteTimbre {
            frame_offset: 533,
            occurrence_id: 1_u64.try_into().unwrap(),
            value: 97,
        },
        Event::NoteOff {
            frame_offset: 1003,
            occurrence_id: 1,
        },
    ];
    let render = |factory: &dyn hex_lattice::PreparedMutableInstrumentRuntime,
                  clock: &Clock,
                  automated: bool| {
        let mut runtime = factory.create_runtime();
        let mut frames = vec![[0.; 2]; 1031];
        assert!(
            runtime
                .preflight_clock(None, frames.len(), ctx.resources)
                .is_err()
        );
        assert!(
            runtime
                .preflight_clock(Some(&MissingEnd), frames.len(), ctx.resources)
                .is_err()
        );
        let stats = allocation_counter::measure(|| {
            runtime
                .preflight_clock(Some(clock), frames.len(), ctx.resources)
                .unwrap();
            runtime
                .preflight_events(&events, frames.len(), ctx.resources)
                .unwrap();
            if automated {
                let step = Step::plain(ParameterId::new(2).unwrap());
                let automation = runtime.parameter_automation().unwrap();
                automation
                    .preflight(
                        &events,
                        frames.len(),
                        Some(clock),
                        &[],
                        &step,
                        ctx.resources,
                    )
                    .unwrap();
                automation.process(&events, &mut frames, Some(clock), &[], &step, ctx.resources);
            } else {
                runtime.process_block_with_clock(&events, &mut frames, Some(clock), ctx.resources);
            }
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
        frames
    };
    for automated in [false, true] {
        let clock = Clock(178_957);
        let reference = render(&*native, &clock, automated);
        assert_ne!(reference, render(&*native, &Clock(90_000), automated));
        let actual = render(&*signed, &clock, automated);
        for (index, (a, b)) in reference.iter().zip(actual).enumerate() {
            assert_eq!(*a, b, "synced operator at frame {index}");
        }
    }
}

fn compare_operator(
    stock: &dyn NativeInstrumentDefinition,
    package: &InstalledPackageInstrument,
    tuning: &TuningTable,
) {
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    use hex_devices::operator_state::parameter::{GLOBAL_MODE, PAN};
    for mode in [0, 1] {
        let patch = |d: &dyn NativeInstrumentDefinition| {
            d.patch_parameter(
                &d.default_state().unwrap(),
                GLOBAL_MODE,
                ParameterValue::Choice(mode),
            )
            .unwrap()
        };
        let signed = patch(package);
        let native = patch(stock);
        assert_eq!(package.supports_modulation_bank(&signed), mode == 1);
        assert_eq!(
            package.parameter_enabled(&signed, PAN),
            stock.parameter_enabled(&native, PAN)
        );
    }
    compare_synced_operator(stock, package, &ctx);
    let mut defaults = Vec::new();
    for edit in [false, true] {
        let prepare = |d: &dyn NativeInstrumentDefinition| {
            let mut state = d.default_state().unwrap();
            if edit {
                state = d
                    .patch_parameter(
                        &state,
                        ParameterId::new(3).unwrap(),
                        ParameterValue::Float(0.73),
                    )
                    .unwrap();
            }
            d.prepare_instrument(&state, &ctx).unwrap()
        };
        let native = prepare(stock)
            .prepare_mutable_continuation_runtime()
            .unwrap()
            .unwrap();
        let installed = prepare(package).prepare_mutable_runtime().unwrap().unwrap();
        let live = native.parameter_automation_descriptors();
        assert_eq!(live.len(), 33);
        assert_eq!(installed.parameter_automation_descriptors(), live);
        let mut rt = installed.create_runtime();
        let controls = rt.parameter_automation().unwrap();
        for d in live {
            assert_eq!(
                controls.parameter_modulation_semantics(d.id),
                installed.parameter_modulation_semantics(d.id)
            );
            assert_eq!(
                installed.parameter_modulation_semantics(d.id),
                native.parameter_modulation_semantics(d.id),
                "{:?}",
                d.id
            );
        }
        let mut reference = native.create_runtime();
        if edit {
            let default = package
                .prepare_instrument(&package.default_state().unwrap(), &ctx)
                .unwrap()
                .prepare_mutable_runtime()
                .unwrap()
                .unwrap()
                .create_runtime();
            assert!(!rt.can_copy_history_from(default.as_ref()));
        }
        let on = [Event::NoteOn {
            frame_offset: 13,
            occurrence_id: 1,
            pitch: 56,
            velocity: 115,
        }];
        let off = [Event::NoteOff {
            frame_offset: 17,
            occurrence_id: 1,
        }];
        for (events, len, reset) in [
            (&on[..], 1031, false),
            (&off[..], 257, false),
            (&[][..], 511, false),
            (&[][..], 129, true),
            (&on[..], 809, false),
        ] {
            handoff(&mut rt, installed.create_runtime());
            let step = Step::plain(ParameterId::new(2).unwrap());
            let expected = compare_block(
                "operator",
                (&mut *reference, &mut *rt),
                events,
                len,
                reset,
                (len == 809).then_some(&step),
                &EMPTY_DEVICE_RESOURCES,
            );
            if len == 1031 {
                assert!(expected.iter().any(|f| f[0] != 0.));
                if edit {
                    assert_ne!(expected, defaults);
                } else {
                    defaults.clone_from(&expected);
                }
            }
        }
    }
}

fn compare_sampled(
    name: &str,
    stock: &dyn NativeInstrumentDefinition,
    package: &InstalledPackageInstrument,
    tuning: &TuningTable,
) {
    use hex_devices::wavetable::{
        GAIN, INTERPOLATION, RELEASE, TABLE_POSITION, VOICE_LIMIT, WavetableState,
    };
    use hex_lattice::{
        BorrowedDeviceResources, DeviceResourceIdentity, DeviceResourcePcm, DeviceResourceView,
    };
    use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};

    let binding = DeviceAssetReference {
        slot: DeviceAssetSlot::new(1).unwrap(),
        asset: DeviceAssetKey::new(7).unwrap(),
    };
    let mono: Vec<f32> = (0..512)
        .map(|i| (i as f32 * if i < 256 { 0.024 } else { 0.073 }).sin())
        .collect();
    let stereo: Vec<_> = mono.iter().map(|&s| [s, -s * 0.75]).collect();
    let on = [
        Event::NoteOn {
            frame_offset: 17,
            occurrence_id: 1,
            pitch: 61,
            velocity: 99,
        },
        Event::NotePitchBend {
            frame_offset: 81,
            occurrence_id: 1_u64.try_into().unwrap(),
            cents: 115,
        },
        Event::PitchBend {
            frame_offset: 513,
            value: 1280,
        },
    ];
    let off = [Event::NoteOff {
        frame_offset: 9,
        occurrence_id: 1,
    }];
    let mut empty = package
        .prepare_instrument(
            &package.default_state().unwrap(),
            &DevicePreparationContext {
                sample_rate: 48000,
                tuning,
                resources: &EMPTY_DEVICE_RESOURCES,
            },
        )
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap()
        .create_runtime_with_resources(&EMPTY_DEVICE_RESOURCES)
        .unwrap();
    let mut silent = [[0.; 2]; 64];
    empty
        .preflight_events(&on[..1], silent.len(), &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    empty
        .preflight_clock(None, silent.len(), &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    empty.process_block(&on[..1], &mut silent, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(silent, [[0.; 2]; 64]);

    for pcm in [
        DeviceResourcePcm::Mono(&mono),
        DeviceResourcePcm::Stereo(&stereo),
    ] {
        let view = DeviceResourceView {
            slot: binding.slot,
            identity: DeviceResourceIdentity {
                asset: binding.asset,
                content: [3; 32],
                derivation_version: 1,
                derivation: [4; 32],
            },
            sample_rate: 32000,
            pcm,
        };
        let views = [view];
        let resources = BorrowedDeviceResources(&views);
        for sample_rate in [44100, 48000, 96000] {
            let ctx = DevicePreparationContext {
                sample_rate,
                tuning,
                resources: &resources,
            };
            let mut installed = package
                .default_state()
                .unwrap()
                .with_asset_references(vec![binding])
                .unwrap();
            assert!(
                package
                    .prepare_instrument(
                        &installed,
                        &DevicePreparationContext {
                            resources: &EMPTY_DEVICE_RESOURCES,
                            ..ctx
                        }
                    )
                    .is_err()
            );
            let prepare =
                |def: &dyn NativeInstrumentDefinition,
                 state: &hex_lattice_contract::NativeDeviceState| {
                    def.prepare_instrument(state, &ctx)
                        .unwrap()
                        .prepare_mutable_runtime()
                        .unwrap()
                        .unwrap()
                };
            let native = if name == "sampler" {
                use hex_devices::sampler::{
                    catalog as params,
                    control::{
                        SamplerParameter, SamplerSliceEdit, patch_sampler_parameter_on_control,
                        patch_sampler_slices_on_control,
                    },
                    state::SamplerState,
                };
                let mut native = SamplerState::for_source_frames(mono.len())
                    .unwrap()
                    .to_native()
                    .unwrap()
                    .with_asset_references(vec![binding])
                    .unwrap();
                for mode in [1, 2] {
                    for trigger in [false, true] {
                        let mut candidate = installed.clone();
                        for (id, value) in [
                            (53, ParameterValue::Choice(mode)),
                            (54, ParameterValue::Bool(trigger)),
                            (55, ParameterValue::Float(60.)),
                            (56, ParameterValue::Float(4.)),
                        ] {
                            candidate = package
                                .patch_parameter(&candidate, ParameterId::new(id).unwrap(), value)
                                .unwrap();
                        }
                        let mut authored = patch_sampler_parameter_on_control(
                            SamplerParameter::Mode,
                            &native,
                            f64::from(mode),
                        )
                        .unwrap();
                        authored = patch_sampler_parameter_on_control(
                            SamplerParameter::Gate,
                            &authored,
                            f64::from(u8::from(trigger)),
                        )
                        .unwrap();
                        if mode == 2 {
                            authored = patch_sampler_slices_on_control(
                                SamplerSliceEdit::Replace {
                                    starts: if trigger {
                                        vec![0, 91, 272, 401]
                                    } else {
                                        vec![0, 128, 256, 384]
                                    },
                                    base_note: Some(60),
                                },
                                &authored,
                            )
                            .unwrap();
                            let invalid = package
                                .patch_parameter(
                                    &candidate,
                                    ParameterId::new(55).unwrap(),
                                    ParameterValue::Float(126.),
                                )
                                .unwrap();
                            assert!(package.prepare_instrument(&invalid, &ctx).is_err());
                            if trigger {
                                let mut setup = authored.state_version().to_le_bytes().to_vec();
                                setup.extend_from_slice(authored.payload());
                                candidate =
                                    package.with_preparation_state(&candidate, &setup).unwrap();
                                let truncated = package
                                    .with_preparation_state(&candidate, &setup[..5])
                                    .unwrap();
                                assert!(package.prepare_instrument(&truncated, &ctx).is_err());
                            }
                        }
                        let a = prepare(stock, &authored);
                        let b = prepare(package, &candidate);
                        assert_eq!(a.max_release_tail_frames(), b.max_release_tail_frames());
                        let mut reference = a.create_runtime_with_resources(&resources).unwrap();
                        let mut rt = b.create_runtime_with_resources(&resources).unwrap();
                        for reset in [false, true] {
                            let output = compare_block(
                                name,
                                (&mut *reference, &mut *rt),
                                &[
                                    on[0],
                                    Event::NoteOff {
                                        frame_offset: 42,
                                        occurrence_id: 1,
                                    },
                                ],
                                511,
                                reset,
                                None,
                                &resources,
                            );
                            assert!(output[17..42].iter().any(|f| f[0] != 0.));
                        }
                    }
                }
                let defaults = package
                    .prepare_instrument(&installed, &ctx)
                    .unwrap()
                    .prepare_mutable_runtime()
                    .unwrap()
                    .unwrap();
                let mut sample = defaults.create_runtime_with_resources(&resources).unwrap();
                let mut output = [[0.; 2]; 128];
                sample
                    .preflight_events(&on[..1], output.len(), &resources)
                    .unwrap();
                sample.process_block(&on[..1], &mut output, &resources);
                assert!(output.iter().any(|frame| frame[0] != 0.));
                for (id, p, value) in [
                    (19, SamplerParameter::Reverse, ParameterValue::Bool(true)),
                    (
                        20,
                        SamplerParameter::LoopEnabled,
                        ParameterValue::Bool(true),
                    ),
                    (37, SamplerParameter::FilterMode, ParameterValue::Choice(1)),
                ] {
                    native = patch_sampler_parameter_on_control(p, &native, 1.).unwrap();
                    installed = package
                        .patch_parameter(&installed, ParameterId::new(id).unwrap(), value)
                        .unwrap();
                }
                for (id, value) in [
                    (params::GAIN, 0.7),
                    (params::SAMPLE_START, 0.125),
                    (params::RELEASE, 0.004),
                    (params::FILTER_CUTOFF, 2400.),
                ] {
                    native = stock
                        .patch_parameter(&native, id, ParameterValue::Float(value))
                        .unwrap();
                    installed = package
                        .patch_parameter(&installed, id, ParameterValue::Float(value))
                        .unwrap();
                }
                native
            } else {
                let frame_size = match sample_rate {
                    44100 => 128,
                    96000 => 512,
                    _ => 256,
                };
                let mut native = WavetableState {
                    frame_size,
                    source: hex_devices::wavetable::WavetableSource::Asset(binding.slot),
                    ..WavetableState::empty()
                }
                .to_native_with_asset(binding)
                .unwrap();
                if frame_size != 256 {
                    let mut setup = native.state_version().to_le_bytes().to_vec();
                    setup.extend_from_slice(native.payload());
                    installed = package.with_preparation_state(&installed, &setup).unwrap();
                    for bad in [&setup[1..], &setup[..setup.len() - 1]] {
                        let invalid = package.with_preparation_state(&installed, bad).unwrap();
                        assert!(package.prepare_instrument(&invalid, &ctx).is_err());
                    }
                    let mut legacy = setup[..32].to_vec();
                    legacy[..4].copy_from_slice(&1_u32.to_le_bytes());
                    legacy[4..8].copy_from_slice(b"HWT1");
                    let prior = package.with_preparation_state(&installed, &legacy).unwrap();
                    package.prepare_instrument(&prior, &ctx).unwrap();
                    legacy[..4].copy_from_slice(&2_u32.to_le_bytes());
                    legacy[4..8].copy_from_slice(b"HWT2");
                    let prior = package.with_preparation_state(&installed, &legacy).unwrap();
                    package.prepare_instrument(&prior, &ctx).unwrap();
                    setup[0] += 1;
                    let newer = package.with_preparation_state(&installed, &setup).unwrap();
                    assert!(package.prepare_instrument(&newer, &ctx).is_err());
                }
                let malformed = [DeviceResourceView {
                    pcm: DeviceResourcePcm::Mono(&mono[..511]),
                    ..view
                }];
                assert!(
                    package
                        .prepare_instrument(
                            &installed,
                            &DevicePreparationContext {
                                resources: &BorrowedDeviceResources(&malformed),
                                ..ctx
                            }
                        )
                        .is_err()
                );
                for (id, value) in [
                    (TABLE_POSITION, ParameterValue::Float(0.625)),
                    (GAIN, ParameterValue::Float(0.7)),
                    (INTERPOLATION, ParameterValue::Choice(0)),
                    (RELEASE, ParameterValue::Float(0.004)),
                    (VOICE_LIMIT, ParameterValue::Float(8.)),
                    (hex_devices::wavetable::B_LEVEL, ParameterValue::Float(0.7)),
                    (hex_devices::wavetable::B_WARP, ParameterValue::Choice(3)),
                    (hex_devices::wavetable::UNISON, ParameterValue::Choice(2)),
                    (
                        hex_devices::wavetable::STACK_COUNT,
                        ParameterValue::Choice(2),
                    ),
                    (
                        hex_devices::wavetable::VOICE_MODE,
                        ParameterValue::Choice(1),
                    ),
                    (
                        hex_devices::wavetable::LFOS[1][2],
                        ParameterValue::Choice(3),
                    ),
                    (
                        hex_devices::wavetable::ROUTES[7][0],
                        ParameterValue::Choice(5),
                    ),
                    (
                        hex_devices::wavetable::ROUTES[7][1],
                        ParameterValue::Choice(4),
                    ),
                    (
                        hex_devices::wavetable::ROUTES[7][2],
                        ParameterValue::Float(0.35),
                    ),
                    (
                        hex_devices::wavetable::SCAN_DEPTH,
                        ParameterValue::Float(-0.3),
                    ),
                    (
                        hex_devices::wavetable::FILTER_DEPTH,
                        ParameterValue::Float(0.35),
                    ),
                    (hex_devices::wavetable::F1_MODE, ParameterValue::Choice(3)),
                    (
                        hex_devices::wavetable::F1_CUTOFF,
                        ParameterValue::Float(1200.),
                    ),
                    (hex_devices::wavetable::B_AMOUNT, ParameterValue::Float(0.5)),
                    (hex_devices::wavetable::B_FINE, ParameterValue::Float(-12.)),
                    (
                        hex_devices::wavetable::SUB_LEVEL,
                        ParameterValue::Float(0.35),
                    ),
                ] {
                    native = stock.patch_parameter(&native, id, value).unwrap();
                    installed = package.patch_parameter(&installed, id, value).unwrap();
                }
                native
            };
            let a = prepare(stock, &native);
            let b = prepare(package, &installed);
            assert_eq!(a.max_release_tail_frames(), b.max_release_tail_frames());
            let mut reference = a.create_runtime_with_resources(&resources).unwrap();
            let mut rt = b.create_runtime_with_resources(&resources).unwrap();
            for (events, len, reset) in [
                (&on[..], 1031, false),
                (&off[..], 511, false),
                (&[][..], 129, false),
                (&on[..], 1031, true),
            ] {
                handoff(
                    &mut rt,
                    b.create_runtime_with_resources(&resources).unwrap(),
                );
                let output = compare_block(
                    name,
                    (&mut *reference, &mut *rt),
                    events,
                    len,
                    reset,
                    (name == "sampler" && reset)
                        .then_some(&Step::plain(hex_devices::sampler::catalog::GAIN)),
                    &resources,
                );
                if events.is_empty() {
                    assert!(output.iter().all(|f| *f == [0.; 2]));
                } else {
                    assert!(output.iter().any(|f| f[0] != 0.));
                }
            }
        }
    }
}

fn compare_multisample(
    stock: &dyn NativeInstrumentDefinition,
    package: &InstalledPackageInstrument,
    tuning: &TuningTable,
) {
    use hex_devices::multisample::{KeyZoneSpec, ZoneOverlapPolicy, instrument::MultisampleState};
    use hex_lattice::{
        BorrowedDeviceResources, DeviceResourceIdentity, DeviceResourcePcm, DeviceResourceView,
    };
    use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};
    let mono = vec![0.25; 4096];
    let stereo = vec![[-0.1, 0.2]; 4096];
    let views = [
        DeviceResourcePcm::Mono(&mono),
        DeviceResourcePcm::Stereo(&stereo),
    ]
    .into_iter()
    .chain(std::iter::repeat_n(DeviceResourcePcm::Mono(&mono), 7))
    .enumerate()
    .map(|(i, pcm)| DeviceResourceView {
        slot: DeviceAssetSlot::new(1 + i as u32).unwrap(),
        identity: DeviceResourceIdentity {
            asset: DeviceAssetKey::new(7 + i as u64).unwrap(),
            content: [3 + i as u8; 32],
            derivation_version: 1,
            derivation: [4; 32],
        },
        sample_rate: if i == 0 { 32000 } else { 44100 },
        pcm,
    })
    .collect::<Vec<_>>();
    let bindings = views
        .iter()
        .map(|v| DeviceAssetReference {
            slot: v.slot,
            asset: v.identity.asset,
        })
        .collect::<Vec<_>>();
    let base = package.default_state().unwrap();
    let bank = package.descriptors_for_state(&base).unwrap();
    assert_eq!(bank.len(), 579);
    assert_eq!(&bank[..3], stock.descriptors());
    let first = KeyZoneSpec {
        slot: bindings[0].slot,
        low_key: 0,
        high_key: 127,
        low_velocity: 1,
        high_velocity: 127,
        root_key: 60,
        detune_cents: 0.,
        gain: 1.,
        release_seconds: 0.05,
    };
    for count in [1, 2, 9] {
        let resources = BorrowedDeviceResources(&views[..count]);
        let mut installed = base
            .clone()
            .with_asset_references(bindings[..count].to_vec())
            .unwrap();
        let mut map = MultisampleState::empty();
        map.zones.push(first);
        if count >= 2 {
            map.overlap_policy = ZoneOverlapPolicy::LayerAll;
            map.zones[0].high_key = 63;
            map.zones[0].release_seconds = 0.004;
            map.zones.push(KeyZoneSpec {
                slot: bindings[1].slot,
                low_key: 60,
                low_velocity: 70,
                root_key: 66,
                gain: 0.75,
                release_seconds: 0.006,
                ..first
            });
            // Slot nine must contribute to the rendered sample, even though
            // the first SDK header once advertised only eight resource views.
            for (i, binding) in bindings.iter().enumerate().take(count).skip(2) {
                let key = if i == 8 { 67 } else { i as u8 };
                map.zones.push(KeyZoneSpec {
                    slot: binding.slot,
                    low_key: key,
                    high_key: key,
                    ..first
                });
                let slot_parameter = 4 + 9 * i as u32;
                for (id, value) in [
                    (slot_parameter, (i + 1) as f32),
                    (slot_parameter + 1, key as f32),
                    (slot_parameter + 2, key as f32),
                ] {
                    installed = package
                        .patch_parameter(
                            &installed,
                            ParameterId::new(id).unwrap(),
                            ParameterValue::Float(value),
                        )
                        .unwrap();
                }
            }
            // The final zone shares slot one and layers with both earlier zones.
            map.zones.push(KeyZoneSpec {
                low_key: 61,
                high_key: 61,
                gain: 0.4,
                release_seconds: 0.003,
                ..first
            });
            installed = package
                .patch_parameter(
                    &installed,
                    ParameterId::new(2).unwrap(),
                    ParameterValue::Choice(2),
                )
                .unwrap();
            for (id, v) in [
                (6, 63.),
                (12, 0.004),
                (13, 2.),
                (14, 60.),
                (16, 70.),
                (18, 66.),
                (20, 0.75),
                (21, 0.006),
                (571, 1.),
                (572, 61.),
                (573, 61.),
                (578, 0.4),
                (579, 0.003),
            ] {
                installed = package
                    .patch_parameter(
                        &installed,
                        ParameterId::new(id).unwrap(),
                        ParameterValue::Float(v),
                    )
                    .unwrap();
            }
        }
        let native = map
            .to_native_with_assets(bindings[..count].to_vec())
            .unwrap();
        for sample_rate in [44100, 48000, 96000] {
            let ctx = DevicePreparationContext {
                sample_rate,
                tuning,
                resources: &resources,
            };
            if count >= 2 {
                let missing = installed
                    .clone()
                    .with_asset_references(bindings[..1].to_vec())
                    .unwrap();
                assert!(
                    package
                        .prepare_instrument(
                            &missing,
                            &DevicePreparationContext {
                                resources: &BorrowedDeviceResources(&views[..1]),
                                ..ctx
                            }
                        )
                        .is_err()
                );
            }
            let prepare =
                |def: &dyn NativeInstrumentDefinition,
                 state: &hex_lattice_contract::NativeDeviceState| {
                    def.prepare_instrument(state, &ctx)
                        .unwrap()
                        .prepare_mutable_runtime()
                        .unwrap()
                        .unwrap()
                };
            let a = prepare(stock, &native);
            let b = prepare(package, &installed);
            assert_eq!(a.max_release_tail_frames(), b.max_release_tail_frames());
            let mut reference = a.create_runtime_with_resources(&resources).unwrap();
            let mut rt = b.create_runtime_with_resources(&resources).unwrap();
            for (pitch, velocity) in [(60, 50), (61, 90), (67, 99)] {
                let on = [
                    Event::NoteOn {
                        frame_offset: 13,
                        occurrence_id: 1,
                        pitch,
                        velocity,
                    },
                    Event::NotePitchBend {
                        frame_offset: 81,
                        occurrence_id: 1_u64.try_into().unwrap(),
                        cents: 115,
                    },
                    Event::PitchBend {
                        frame_offset: 333,
                        value: 1024,
                    },
                ];
                let out = compare_block(
                    "multisample",
                    (&mut *reference, &mut *rt),
                    &on,
                    577,
                    true,
                    Some(&Step::plain(hex_devices::multisample::instrument::GAIN)),
                    &resources,
                );
                assert!(out.iter().any(|frame| frame[0] != 0.));
                assert_eq!(
                    out.iter().any(|frame| frame[0] != frame[1]),
                    count >= 2 && velocity >= 70
                );
                let off = [Event::NoteOff {
                    frame_offset: 5,
                    occurrence_id: 1,
                }];
                handoff(
                    &mut rt,
                    b.create_runtime_with_resources(&resources).unwrap(),
                );
                let out = compare_block(
                    "multisample",
                    (&mut *reference, &mut *rt),
                    &off,
                    a.max_release_tail_frames() as usize + 12,
                    false,
                    None,
                    &resources,
                );
                assert_eq!(out.last(), Some(&[0.; 2]));
            }
        }
    }
}

fn handoff(
    source: &mut Box<dyn hex_lattice::MutableInstrumentRuntime>,
    mut candidate: Box<dyn hex_lattice::MutableInstrumentRuntime>,
) {
    assert!(candidate.supports_speculative_clone());
    let stats = allocation_counter::measure(|| {
        assert!(candidate.can_copy_history_from(source.as_ref()));
        candidate.copy_history_from(source.as_ref());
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
    *source = candidate;
}

fn compare_block(
    name: &str,
    (reference, rt): (
        &mut dyn hex_lattice::MutableInstrumentRuntime,
        &mut dyn hex_lattice::MutableInstrumentRuntime,
    ),
    events: &[Event],
    len: usize,
    reset: bool,
    step: Option<&Step>,
    resources: &dyn hex_lattice::DeviceResources,
) -> Vec<[f32; 2]> {
    struct BeatClock;
    impl hex_lattice::NativeInstrumentClock for BeatClock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some((1_u64 << 30) + offset as u64 * 180_000)
        }
    }
    let clock =
        (name == "wavetable").then_some(&BeatClock as &dyn hex_lattice::NativeInstrumentClock);
    let mut expected = vec![[0.; 2]; len];
    let mut actual = expected.clone();
    let mut gains = Vec::new();
    if let Some(id) = events.iter().find_map(|e| match *e {
        Event::NoteOn { occurrence_id, .. } => Some(occurrence_id),
        _ => None,
    }) {
        assert!(rt.supports_occurrence_gain(), "{name}");
        gains.push(
            hex_lattice::NativeInstrumentOccurrenceGain::new(id, 0.3, 1.3, len as u64 + 41, 13)
                .unwrap()
                .with_attenuation(1., 0.2, len as u64 + 90, 71)
                .unwrap(),
        );
    }
    if reset {
        reference.reset();
    }
    let render = |voice: &mut dyn hex_lattice::MutableInstrumentRuntime,
                  frames: &mut [[f32; 2]]| {
        voice.preflight_events(events, len, resources).unwrap();
        if clock.is_some() {
            voice.preflight_clock(clock, len, resources).unwrap();
        }
        voice.preflight_occurrence_gains(events, &gains).unwrap();
        if let Some(step) = step {
            let controls = voice.parameter_automation().unwrap();
            controls
                .preflight(events, len, None, &gains, step, resources)
                .unwrap();
            controls.process(events, frames, None, &gains, step, resources);
        } else {
            voice.process_block_with_clock_and_occurrence_gains(
                events, frames, clock, &gains, resources,
            );
        }
    };
    render(reference, &mut expected);
    let stats = allocation_counter::measure(|| {
        if reset {
            rt.reset();
        }
        render(rt, &mut actual);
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

    if reference.supports_active_occurrence_ids() {
        let mut a = [0; 64];
        let mut b = [0; 64];
        let count = reference.active_occurrence_ids(&mut a).unwrap();
        let stats = allocation_counter::measure(|| {
            assert_eq!(rt.active_occurrence_ids(&mut b), Ok(count), "{name}");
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
        assert_eq!(&a[..count], &b[..count], "{name}");
    }
    for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
        assert_eq!(a, b, "{name} frame {i} of {len}");
    }
    expected
}
