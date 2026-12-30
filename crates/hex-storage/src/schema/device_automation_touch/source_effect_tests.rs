use super::*;
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
use hex_project::{Command, Created, Editor};

#[test]
fn source_effect_touch_uses_a_distinct_schema_and_preserves_other_lanes() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(receiver) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "source".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("receiver");
    };
    let track = editor.project().track(receiver).unwrap();
    let source = track.source_id().unwrap();
    let instrument = track.instrument().unwrap().id();
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: receiver,
                source: None,
            },
        ))
        .unwrap();
    let effect_state =
        || NativeDeviceState::new(DeviceTypeId::from_static("test.effect"), 1, vec![8]).unwrap();
    let Created::Device(source_effect) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent: instrument,
                state: effect_state(),
            },
        ))
        .unwrap()
    else {
        panic!("source effect");
    };
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: receiver,
                source: Some(source),
            },
        ))
        .unwrap();
    let Created::Device(main) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: effect_state(),
            },
        ))
        .unwrap()
    else {
        panic!("main effect");
    };
    let target = DeviceAutomationTarget::HostOutputGain;
    let span = |count| DeviceAutomationTouchSpan {
        start: BeatTime::ZERO,
        end: BeatTime::from_quarters(2).unwrap(),
        steps: (0..count)
            .map(|i| DeviceAutomationTouchStep {
                beat: BeatTime::from_ratio(i, 1024).unwrap(),
                value: AutomationValue::new(if i % 2 == 0 { 0.25 } else { 0.75 }).unwrap(),
            })
            .collect(),
    };
    let splice = |device, count| {
        Command::from(
            hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                device,
                target,
                vst3_class: None,
                spans: vec![span(count)],
            },
        )
    };
    editor.execute(splice(main, 2)).unwrap();
    let earlier = editor.project().clone();
    let old = crate::encode(&earlier).unwrap();
    assert_eq!(
        crate::schema_version_for(&earlier),
        crate::BOUND_SOURCE_EFFECT_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&old).unwrap(), earlier);

    editor.execute(splice(source_effect, 1025)).unwrap();
    let recorded = editor.project().clone();
    let encoded = crate::encode(&recorded).unwrap();
    assert_eq!(
        crate::schema_version_for(&recorded),
        NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION
    );
    assert_eq!(crate::decode(&encoded).unwrap(), recorded);
    let mut wrong_owner: Value = serde_json::from_slice(&encoded).unwrap();
    wrong_owner["native_source_effect_touch"][0]["device"] = main.value().into();
    assert!(crate::decode(&serde_json::to_vec(&wrong_owner).unwrap()).is_err());

    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::SetNativeSourceReceiver {
                source,
                track: None,
            },
        ))
        .unwrap();
    assert_eq!(
        crate::schema_version_for(editor.project()),
        NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION
    );
    assert_eq!(
        crate::decode(&crate::encode(editor.project()).unwrap()).unwrap(),
        *editor.project()
    );
    assert_eq!(crate::decode(&old).unwrap(), earlier);

    use hex_project::{DeviceModulation, ElementColor, ModulationSourceId, Modulator};
    let counter = Modulator {
        input_track: None,
        scale: Default::default(),
        id: ModulationSourceId::new(editor.project().next_identity()).unwrap(),
        color: ElementColor::Cyan,
        enabled: true,
        state: NativeDeviceState::new(
            DeviceTypeId::from_static("hex.modulator.note-counter"),
            1,
            vec![12, 0, 5, 0, 1],
        )
        .unwrap(),
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: instrument,
                modulation: DeviceModulation::new(vec![counter], Vec::new()).unwrap(),
            },
        ))
        .unwrap();
    let with_counter = crate::encode(editor.project()).unwrap();
    let document: Value = serde_json::from_slice(&with_counter).unwrap();
    assert_eq!(
        document["native_source_effect_touch_base_version"],
        crate::NOTE_COUNTER_MODULATOR_SCHEMA_VERSION,
    );
    assert_eq!(crate::decode(&with_counter).unwrap(), *editor.project());
    let prior = crate::test_temp::TempFile::new("hex-ramp-source-touch", "hex");
    crate::save_new(&prior, editor.project()).unwrap();
    let (_, token) = crate::load_with_token(&prior).unwrap();
    let mut slots = editor
        .project()
        .device(instrument)
        .unwrap()
        .modulation()
        .sources()
        .to_vec();
    let mut payload = 500_000_u32.to_le_bytes().to_vec();
    payload.extend_from_slice(&[0, 0, 1]);
    slots.push(Modulator {
        input_track: None,
        scale: Default::default(),
        id: ModulationSourceId::new(editor.project().next_identity()).unwrap(),
        color: ElementColor::Cyan,
        enabled: true,
        state: NativeDeviceState::new(DeviceTypeId::from_static("hex.modulator.ramp"), 1, payload)
            .unwrap(),
    });
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: instrument,
                modulation: DeviceModulation::new(slots, Vec::new()).unwrap(),
            },
        ))
        .unwrap();
    let combined = editor.project();
    assert_eq!(
        crate::schema_version_for(combined),
        SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION
    );
    assert!(token.requires_save_confirmation(combined).unwrap());
    let bytes = crate::encode(combined).unwrap();
    assert_eq!(crate::decode(&bytes).unwrap(), *combined);
    assert_eq!(std::fs::read(&prior).unwrap(), with_counter);
    drop(prior);
    let mut downgraded: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        downgraded["native_source_effect_touch_base_version"],
        RAMP_MODULATOR_SCHEMA_VERSION
    );
    downgraded["version"] = NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&downgraded).unwrap()).is_err());
    let mut unsupported: Value = serde_json::from_slice(&with_counter).unwrap();
    unsupported["version"] = SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&unsupported).unwrap()).is_err());
    let mut slots = combined
        .device(instrument)
        .unwrap()
        .modulation()
        .sources()
        .to_vec();
    let mut ahd_payload: Vec<_> = [0_u32, 50_000, 125]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    ahd_payload.extend_from_slice(&[1, 2, 1]);
    slots.push(Modulator {
        input_track: None,
        scale: Default::default(),
        id: ModulationSourceId::new(combined.next_identity()).unwrap(),
        color: ElementColor::Cyan,
        enabled: true,
        state: NativeDeviceState::new(
            DeviceTypeId::from_static("hex.modulator.ahd-release"),
            1,
            ahd_payload,
        )
        .unwrap(),
    });
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: instrument,
                modulation: DeviceModulation::new(slots, Vec::new()).unwrap(),
            },
        ))
        .unwrap();
    let with_ahd = editor.project();
    assert_eq!(
        crate::schema_version_for(with_ahd),
        SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION
    );
    let with_ahd_bytes = crate::encode(with_ahd).unwrap();
    assert_eq!(crate::decode(&with_ahd_bytes).unwrap(), *with_ahd);
    let mut document: Value = serde_json::from_slice(&with_ahd_bytes).unwrap();
    assert_eq!(
        document["native_source_effect_touch_base_version"],
        AHD_RELEASE_MODULATOR_SCHEMA_VERSION
    );
    document["version"] = SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&document).unwrap()).is_err());
    let mut slots = with_ahd
        .device(instrument)
        .unwrap()
        .modulation()
        .sources()
        .to_vec();
    let mut payload: Vec<_> = [0_u32, 125, 250]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    payload.extend_from_slice(&0.375_f32.to_le_bytes());
    payload.push(1);
    slots.push(Modulator {
        input_track: None,
        scale: Default::default(),
        id: ModulationSourceId::new(with_ahd.next_identity()).unwrap(),
        color: ElementColor::Cyan,
        enabled: true,
        state: NativeDeviceState::new(DeviceTypeId::from_static("hex.modulator.adsr"), 1, payload)
            .unwrap(),
    });
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: instrument,
                modulation: DeviceModulation::new(slots, Vec::new()).unwrap(),
            },
        ))
        .unwrap();
    let with_adsr = editor.project();
    assert_eq!(
        crate::schema_version_for(with_adsr),
        SOURCE_EFFECT_TOUCH_WITH_ADSR_SCHEMA_VERSION
    );
    let bytes = crate::encode(with_adsr).unwrap();
    assert_eq!(crate::decode(&bytes).unwrap(), *with_adsr);
    let mut document: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        document["native_source_effect_touch_base_version"],
        ADSR_MODULATOR_SCHEMA_VERSION
    );
    document["version"] = SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&document).unwrap()).is_err());

    let mut slots = with_adsr
        .device(instrument)
        .unwrap()
        .modulation()
        .sources()
        .to_vec();
    slots.push(Modulator {
        input_track: None,
        scale: Default::default(),
        id: ModulationSourceId::new(with_adsr.next_identity()).unwrap(),
        color: ElementColor::Cyan,
        enabled: true,
        state: NativeDeviceState::new(
            DeviceTypeId::from_static("hex.modulator.steps"),
            1,
            vec![125, 0, 0, 0, 2, 3, 1, 128, 133, 255, 255, 127],
        )
        .unwrap(),
    });
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: instrument,
                modulation: DeviceModulation::new(slots, Vec::new()).unwrap(),
            },
        ))
        .unwrap();
    let with_steps = editor.project();
    assert_eq!(
        crate::schema_version_for(with_steps),
        SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION
    );
    let bytes = crate::encode(with_steps).unwrap();
    assert_eq!(crate::decode(&bytes).unwrap(), *with_steps);
    let mut document: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        document["native_source_effect_touch_base_version"],
        STEPS_MODULATOR_SCHEMA_VERSION
    );
    document["native_source_effect_touch_base_version"] = ADSR_MODULATOR_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&document).unwrap()).is_err());

    let transport = Modulator {
        input_track: None,
        scale: Default::default(),
        id: ModulationSourceId::new(with_steps.next_identity()).unwrap(),
        color: ElementColor::default(),
        enabled: true,
        state: NativeDeviceState::new(
            DeviceTypeId::from_static("hex.modulator.steps"),
            2,
            vec![16, 0, 0, 0, 1, 2, 1, 128, 255, 127],
        )
        .unwrap(),
    };
    let historical = with_steps.clone();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: source_effect,
                modulation: DeviceModulation::new(vec![transport], Vec::new()).unwrap(),
            },
        ))
        .unwrap();
    let with_transport = editor.project();
    assert_eq!(
        crate::schema_version_for(with_transport),
        SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION,
    );
    let encoded = crate::encode(with_transport).unwrap();
    assert_eq!(crate::decode(&encoded).unwrap(), *with_transport);
    assert_eq!(crate::decode(&bytes).unwrap(), historical);
    let mut transport_doc: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        transport_doc["native_source_effect_touch_base_version"],
        ARRANGEMENT_STEPS_SCHEMA_VERSION
    );
    transport_doc["version"] = SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&transport_doc).unwrap()).is_err());
    transport_doc["version"] = SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION.into();
    transport_doc["native_source_effect_touch_base_version"] =
        STEPS_MODULATOR_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&transport_doc).unwrap()).is_err());

    let historical = with_transport.clone();
    let Created::Track(vector) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "vector".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: NativeDeviceState::new(
                    DeviceTypeId::from_static("hex.instrument.operator"),
                    1,
                    vec![7],
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("vector");
    };
    let vector = editor
        .project()
        .track(vector)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let slot = Modulator {
        input_track: None,
        scale: Default::default(),
        id: ModulationSourceId::new(editor.project().next_identity()).unwrap(),
        color: ElementColor::default(),
        enabled: true,
        state: NativeDeviceState::new(
            DeviceTypeId::from_static("hex.modulator.macro"),
            1,
            0.5_f32.to_le_bytes().to_vec(),
        )
        .unwrap(),
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: vector,
                modulation: DeviceModulation::new(vec![slot], Vec::new()).unwrap(),
            },
        ))
        .unwrap();
    let with_vector = editor.project();
    assert_eq!(
        crate::schema_version_for(with_vector),
        SOURCE_EFFECT_TOUCH_WITH_OPERATOR_MODULATION_SCHEMA_VERSION,
    );
    let vector_bytes = crate::encode(with_vector).unwrap();
    assert_eq!(crate::decode(&vector_bytes).unwrap(), *with_vector);
    assert_eq!(crate::decode(&encoded).unwrap(), historical);
    let mut vector_doc: Value = serde_json::from_slice(&vector_bytes).unwrap();
    assert_eq!(
        vector_doc["native_source_effect_touch_base_version"],
        OPERATOR_MODULATION_SCHEMA_VERSION
    );
    vector_doc["native_source_effect_touch_base_version"] = ARRANGEMENT_STEPS_SCHEMA_VERSION.into();
    assert!(crate::decode(&serde_json::to_vec(&vector_doc).unwrap()).is_err());
}

#[test]
fn bound_midi_source_prefix_touch_spans_round_trip_cleanly() {
    use hex_lattice_contract::{
        DeviceAutomationTarget, DeviceTypeId, NativeDeviceState, ParameterId,
    };

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let midi_pitch = NativeDeviceState::new(
        DeviceTypeId::from_static("hex.midi.pitch"),
        1,
        vec![0, 0, 127, 0],
    )
    .unwrap();
    let inst = hex_project::test_instrument_state().unwrap();
    let Created::NativeSource(source_id) = editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::CreateNativeSource {
                name: "prefix-source".into(),
                devices: vec![midi_pitch, inst],
                instrument_index: 1,
            },
        ))
        .unwrap()
    else {
        panic!("source");
    };
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track,
                source: Some(source_id),
            },
        ))
        .unwrap();
    let prefix_id = editor
        .project()
        .native_source(source_id)
        .unwrap()
        .pre_instrument_devices()[0]
        .id();
    let span = hex_project::DeviceAutomationTouchSpan {
        start: hex_project::BeatTime::ZERO,
        end: hex_project::BeatTime::from_quarters(1).unwrap(),
        steps: vec![hex_project::DeviceAutomationTouchStep {
            beat: hex_project::BeatTime::ZERO,
            value: hex_project::AutomationValue::new(0.75).unwrap(),
        }],
    };
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                device: prefix_id,
                target: DeviceAutomationTarget::Parameter(ParameterId::from_static(1)),
                vst3_class: None,
                spans: vec![span],
            },
        ))
        .unwrap();

    let encoded = crate::encode(editor.project()).unwrap();
    let decoded = crate::decode(&encoded).unwrap();
    assert_eq!(decoded, *editor.project());
}
