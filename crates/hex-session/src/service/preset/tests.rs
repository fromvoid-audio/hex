use super::*;
use crate::service::{Event, Request, Service};
use hex_lattice_contract::{NativeDeviceState, ParameterId, ParameterValue};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
pub(super) struct Directory(pub(super) PathBuf);
impl Directory {
    pub(super) fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "hex-preset-service-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
pub(super) fn event(service: &Service) -> Event {
    // Blocks on the event channel; bounded only against hangs.
    match service.events.recv_timeout(crate::test_wait::HANG_BOUND) {
        Ok(event) => event,
        Err(error) => panic!("event: worker event absent: {error}"),
    }
}
pub(super) fn owner(event: &Event, device: DeviceId, class: NativeDeviceClass) -> Owner {
    Owner {
        project_generation: 0,
        revision: event.state.revision,
        device,
        class,
        type_id: event
            .state
            .project
            .device(device)
            .unwrap()
            .state()
            .type_id(),
    }
}
pub(super) fn fixture(
    class: NativeDeviceClass,
    type_name: &'static str,
) -> (Service, Event, DeviceId) {
    let service = Service::new(48_000, 32, 0).unwrap();
    event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "preset owner".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().expect("fixture instrument state"),
            },
        )))
        .unwrap();
    let added = event(&service);
    let track = added.state.project.tracks()[0].id();
    if class == NativeDeviceClass::Instrument {
        service
            .submit(Request::ReplaceNativeDevice {
                device: added
                    .state
                    .project
                    .track(track)
                    .unwrap()
                    .instrument()
                    .unwrap()
                    .id(),
                class,
                type_id: Box::new(DeviceTypeId::from_static(type_name)),
            })
            .unwrap();
    } else {
        service
            .submit(Request::AddNativeDevice {
                track,
                class,
                type_id: Box::new(DeviceTypeId::from_static(type_name)),
                before: None,
            })
            .unwrap();
    }
    let added = event(&service);
    assert!(added.error.is_none(), "{:?}", added.error);
    let device = if class == NativeDeviceClass::Instrument {
        added
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id()
    } else {
        added.state.project.track(track).unwrap().devices()[0].id()
    };
    // Real neighbors and a freely positioned instrument make whole-project
    // equality exercise chain ownership/order, not only an isolated device.
    for _ in 0..2 {
        service
            .submit(Request::AddNativeDevice {
                track,
                class: NativeDeviceClass::Effect,
                type_id: Box::new(DeviceTypeId::from_static("hex.utility")),
                before: None,
            })
            .unwrap();
        let neighbor = event(&service);
        assert!(neighbor.error.is_none());
    }
    if class == NativeDeviceClass::Instrument {
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::MoveTrackDevice {
                    device,
                    track,
                    before: None,
                },
            )))
            .unwrap();
        let moved = event(&service);
        assert!(moved.error.is_none());
        let second = moved.state.project.track(track).unwrap().devices()[1].id();
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::MoveTrackDevice {
                    device,
                    track,
                    before: Some(second),
                },
            )))
            .unwrap();
    } else {
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::SetDeviceBypass {
                    device,
                    bypassed: true,
                },
            )))
            .unwrap();
    }
    let positioned = event(&service);
    assert!(positioned.error.is_none());
    (service, positioned, device)
}

#[test]
fn device_preset_complete_state_one_undo_redo_preserves_identity_and_neighbors() {
    for (class, type_name) in [
        (NativeDeviceClass::Instrument, "hex.instrument.operator"),
        (NativeDeviceClass::Instrument, "hex.instrument.dyadra"),
        (NativeDeviceClass::Effect, "hex.utility"),
    ] {
        let dir = Directory::new();
        let path = dir.0.join("Exact.hex-device-preset.json");
        let (service, added, device) = fixture(class, type_name);
        let trimmed = added
            .state
            .project
            .device(device)
            .unwrap()
            .state()
            .clone()
            .with_output_gain_millidb(-12_345)
            .unwrap()
            .with_input_gain_millidb(-6_789)
            .unwrap();
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device,
                    state: trimmed,
                },
            )))
            .unwrap();
        let added = event(&service);
        assert!(added.error.is_none());
        let original = added.state.project.clone();
        let mut state = original.device(device).unwrap().state().clone();
        let mut edits = vec![(1, ParameterValue::Float(0.37))];
        if type_name == "hex.instrument.dyadra" {
            edits = vec![
                (1, ParameterValue::Choice(1)),
                (2, ParameterValue::Float(0.61)),
                (17, ParameterValue::Float(-12.)),
                (35, ParameterValue::Choice(2)),
            ];
        } else if class == NativeDeviceClass::Instrument {
            // Provider codec/version layout belongs to hex-devices; this
            // boundary compares the complete authored state after roundtrip.
            // Non-default values span level, tuning, envelope, signed routing
            // and supported LFO/harmonic/global/controller fields, including a hidden partial.
            // Compare complete opaque state below.
            edits.extend([
                // Start parallel before authoring a custom A-to-B edge; the
                // default serial B-to-A edge would otherwise form a cycle.
                (600, ParameterValue::Choice(11)),
                (601, ParameterValue::Choice(5)),
                (605, ParameterValue::Float(-37.5)),
                (628, ParameterValue::Choice(5)),
                (629, ParameterValue::Float(23.6)),
                (357, ParameterValue::Bool(false)),
                (358, ParameterValue::Float(0.25)),
                (359, ParameterValue::Bool(true)),
                (360, ParameterValue::Float(0.5)),
                (361, ParameterValue::Float(-0.3)),
                (362, ParameterValue::Choice(1)),
                (363, ParameterValue::Float(0.25)),
                (364, ParameterValue::Choice(4)),
                (513, ParameterValue::Bool(false)),
                (514, ParameterValue::Bool(true)),
                (515, ParameterValue::Bool(false)),
                (516, ParameterValue::Bool(true)),
                (2, ParameterValue::Float(0.27)),
                (14, ParameterValue::Float(-0.21)),
                (29, ParameterValue::Float(0.4)),
                (36, ParameterValue::Float(0.025)),
                (63, ParameterValue::Float(440.0)),
                (82, ParameterValue::Bool(true)),
                (85, ParameterValue::Float(1.25)),
                (57, ParameterValue::Choice(4)),
                (108, ParameterValue::Float(0.61)),
                (156, ParameterValue::Float(0.23)),
                (349, ParameterValue::Choice(0)),
                (353, ParameterValue::Choice(2)),
            ]);
        }
        for (id, value) in edits {
            state = hex_engine::patch_native_device_parameter_for_class(
                class,
                &state,
                ParameterId::from_static(id),
                value,
            )
            .unwrap();
        }
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device, state },
            )))
            .unwrap();
        let authored = event(&service);
        assert!(authored.error.is_none(), "{:?}", authored.error);
        if type_name == "hex.instrument.dyadra" {
            let bytes = hex_storage::encode(&authored.state.project).unwrap();
            assert_eq!(
                hex_storage::decode(&bytes).unwrap(),
                *authored.state.project
            );
        }
        service
            .submit(Request::SaveDevicePreset {
                owner: owner(&authored, device, class),
                path: path.clone(),
            })
            .unwrap();
        let saved = event(&service);
        assert!(saved.error.is_none(), "{:?}", saved.error);
        assert_eq!(saved.state.project, authored.state.project);
        assert_eq!(saved.state.revision, authored.state.revision);
        service.submit(Request::Undo).unwrap();
        let reset = event(&service);
        assert_eq!(reset.state.project, original);
        service
            .submit(Request::LoadDevicePreset {
                owner: owner(&reset, device, class),
                path: path.clone(),
            })
            .unwrap();
        let loaded = event(&service);
        assert!(loaded.error.is_none(), "{:?}", loaded.error);
        assert_eq!(
            loaded
                .state
                .project
                .device(device)
                .unwrap()
                .state()
                .input_gain_millidb(),
            -6_789,
            "loading must retain the target's host input trim",
        );
        assert_eq!(loaded.state.project, authored.state.project);
        assert_eq!(loaded.state.revision, reset.state.revision + 1);
        service.submit(Request::Undo).unwrap();
        let undone = event(&service);
        assert_eq!(undone.state.project, original);
        service.submit(Request::Redo).unwrap();
        let redone = event(&service);
        assert_eq!(redone.state.project, authored.state.project);
        assert_eq!(
            hex_storage::preset::load(&path).unwrap().state,
            authored
                .state
                .project
                .device(device)
                .unwrap()
                .state()
                .clone()
                .without_host_gains()
        );
        assert_eq!(
            redone
                .state
                .project
                .device(device)
                .unwrap()
                .state()
                .output_gain_millidb(),
            -12_345
        );
        assert_eq!(redone.state.project.device(device).unwrap().id(), device);
    }
}

#[test]
fn device_preset_refusals_preserve_revision_history_and_audio() {
    let dir = Directory::new();
    let path = dir.0.join("input.json");
    let (service, added, device) = fixture(NativeDeviceClass::Effect, "hex.utility");
    let target = owner(&added, device, NativeDeviceClass::Effect);
    let native = added.state.project.device(device).unwrap().state().clone();
    let valid = Preset {
        comparison: None,
        class: DeviceClass::Effect,
        state: native.clone(),
    };
    let inputs = [
        b"broken".to_vec(),
        vec![b' '; hex_storage::preset::MAX_PRESET_BYTES + 1],
        hex_storage::preset::encode(&Preset {
            comparison: None,
            class: DeviceClass::Instrument,
            state: native.clone(),
        })
        .unwrap(),
        hex_storage::preset::encode(&Preset {
            comparison: None,
            class: DeviceClass::Effect,
            state: hex_engine::default_native_device_state_for_class(
                NativeDeviceClass::Effect,
                DeviceTypeId::from_static("hex.saturator"),
            )
            .unwrap(),
        })
        .unwrap(),
        hex_storage::preset::encode(&Preset {
            comparison: None,
            class: DeviceClass::Effect,
            state: NativeDeviceState::new(native.type_id(), u32::MAX, native.payload().to_vec())
                .unwrap(),
        })
        .unwrap(),
        hex_storage::preset::encode(&Preset {
            comparison: None,
            class: DeviceClass::Effect,
            state: NativeDeviceState::new(native.type_id(), native.state_version(), vec![0])
                .unwrap(),
        })
        .unwrap(),
    ];
    for bytes in inputs {
        fs::write(&path, bytes).unwrap();
        service
            .submit(Request::LoadDevicePreset {
                owner: target,
                path: path.clone(),
            })
            .unwrap();
        let refused = event(&service);
        assert!(refused.error.is_some());
        assert_eq!(refused.state.project, added.state.project);
        assert_eq!(refused.state.revision, added.state.revision);
        assert_eq!(refused.state.can_undo, added.state.can_undo);
        assert_eq!(refused.state.can_redo, added.state.can_redo);
        assert!(refused.playback.is_none());
    }
    fs::remove_file(&path).unwrap();
    service
        .submit(Request::LoadDevicePreset {
            owner: target,
            path: path.clone(),
        })
        .unwrap();
    assert!(event(&service).error.is_some());
    hex_storage::preset::save_new(&path, &valid).unwrap();
    for stale in [
        Owner {
            project_generation: 1,
            ..target
        },
        Owner {
            revision: target.revision + 1,
            ..target
        },
        Owner {
            class: NativeDeviceClass::Instrument,
            ..target
        },
        Owner {
            type_id: DeviceTypeId::from_static("hex.saturator"),
            ..target
        },
    ] {
        let output = dir.0.join("stale.json");
        service
            .submit(Request::SaveDevicePreset {
                owner: stale,
                path: output.clone(),
            })
            .unwrap();
        let refused = event(&service);
        assert!(refused.error.is_some());
        assert!(!output.exists());
        service
            .submit(Request::LoadDevicePreset {
                owner: stale,
                path: path.clone(),
            })
            .unwrap();
        let refused = event(&service);
        assert!(refused.error.is_some());
        assert_eq!(refused.state.project, added.state.project);
        assert!(refused.playback.is_none());
    }
    let bytes = fs::read(&path).unwrap();
    service
        .submit(Request::SaveDevicePreset {
            owner: target,
            path: path.clone(),
        })
        .unwrap();
    let refused = event(&service);
    assert!(
        refused
            .error
            .as_deref()
            .unwrap()
            .contains("choose a new filename")
    );
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(refused.state.project, added.state.project);
}

#[test]
fn device_preset_with_an_above_nyquist_fixed_tone_loads_and_compiles() {
    let dir = Directory::new();
    let path = dir.0.join("nyquist.hex-device-preset.json");
    let (service, added, device) =
        fixture(NativeDeviceClass::Instrument, "hex.instrument.operator");
    let track = added.state.project.tracks()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: hex_project::BeatTime::ZERO,
                length: hex_project::BeatTime::from_quarters(4).unwrap(),
            },
        )))
        .unwrap();
    let placed = event(&service);
    assert!(placed.error.is_none(), "{:?}", placed.error);
    let clip = placed.state.project.tracks()[0].midi_clips()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNote {
                clip,
                start: hex_project::BeatTime::ZERO,
                duration: hex_project::BeatTime::from_quarters(1).unwrap(),
                pitch: 60,
                channel: 0,
                velocity: 100,
            },
        )))
        .unwrap();
    let notes = event(&service);
    assert!(notes.error.is_none());
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "redo guard".into(),
            },
        )))
        .unwrap();
    event(&service);
    service.submit(Request::Undo).unwrap();
    let before = event(&service);
    assert!(before.state.can_redo);
    let artifact = before
        .playback
        .as_ref()
        .unwrap()
        .prepared_revision()
        .unwrap()
        .clone();
    let mut state = before.state.project.device(device).unwrap().state().clone();
    for (id, value) in [
        (63, ParameterValue::Float(12_000.0)),
        (64, ParameterValue::Float(2.0)),
        (62, ParameterValue::Bool(true)),
    ] {
        state = hex_engine::patch_native_device_parameter_for_class(
            NativeDeviceClass::Instrument,
            &state,
            ParameterId::from_static(id),
            value,
        )
        .unwrap();
    }
    hex_engine::native_device_view_for_class(NativeDeviceClass::Instrument, &state)
        .expect("valid native metadata; admission is stricter");
    hex_storage::preset::save_new(
        &path,
        &Preset {
            comparison: None,
            class: DeviceClass::Instrument,
            state,
        },
    )
    .unwrap();
    service
        .submit(Request::LoadDevicePreset {
            owner: owner(&before, device, NativeDeviceClass::Instrument),
            path,
        })
        .unwrap();
    // A fixed tone at nyquist silences only that operator (Pulse #3957).
    let loaded = event(&service);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    assert_ne!(loaded.state.project, before.state.project);
    let compiled = loaded.playback.expect("above-nyquist preset compiles");
    assert!(!std::sync::Arc::ptr_eq(
        &artifact,
        compiled.prepared_revision().unwrap()
    ));
}

#[test]
fn device_preset_valid_native_state_can_fail_live_admission_without_mutation() {
    let dir = Directory::new();
    let path = dir.0.join("long-release.hex-device-preset.json");
    let (service, added, device) =
        fixture(NativeDeviceClass::Instrument, "hex.instrument.operator");
    let track = added.state.project.tracks()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: hex_project::BeatTime::ZERO,
                length: hex_project::BeatTime::from_quarters(12).unwrap(),
            },
        )))
        .unwrap();
    let placed = event(&service);
    assert!(placed.error.is_none(), "{:?}", placed.error);
    let clip = placed.state.project.tracks()[0].midi_clips()[0].id();
    // 65 short notes an eighth of a beat apart fit the 64-voice track
    // capacity with the default release tails.
    for index in 0..65_u8 {
        service
            .submit(Request::Edit(Command::from(
                hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: hex_project::BeatTime::from_ratio(u64::from(index), 8).unwrap(),
                    duration: hex_project::BeatTime::from_ratio(1, 32).unwrap(),
                    pitch: 36 + index % 48,
                    channel: 0,
                    velocity: 100,
                },
            )))
            .unwrap();
        let added = event(&service);
        assert!(added.error.is_none(), "{:?}", added.error);
    }
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "redo guard".into(),
            },
        )))
        .unwrap();
    event(&service);
    service.submit(Request::Undo).unwrap();
    let before = event(&service);
    assert!(before.state.can_redo);
    let artifact = before
        .playback
        .as_ref()
        .unwrap()
        .prepared_revision()
        .unwrap()
        .clone();
    // Without global polyphony every release tail keeps its own voice, so
    // maximum tails overlap all 65 notes: valid state, refused density.
    let mut state = before.state.project.device(device).unwrap().state().clone();
    for release in [38, 44, 50, 56] {
        // Set the release of all four FM operators to the 60 s maximum.
        state = hex_engine::patch_native_device_parameter_for_class(
            NativeDeviceClass::Instrument,
            &state,
            ParameterId::from_static(release),
            ParameterValue::Float(60.0),
        )
        .unwrap();
    }
    state = hex_engine::patch_native_device_parameter_for_class(
        NativeDeviceClass::Instrument,
        &state,
        ParameterId::from_static(608),
        ParameterValue::Choice(0),
    )
    .unwrap();
    hex_engine::native_device_view_for_class(NativeDeviceClass::Instrument, &state)
        .expect("valid native metadata; admission is stricter");
    hex_storage::preset::save_new(
        &path,
        &Preset {
            comparison: None,
            class: DeviceClass::Instrument,
            state,
        },
    )
    .unwrap();
    service
        .submit(Request::LoadDevicePreset {
            owner: owner(&before, device, NativeDeviceClass::Instrument),
            path,
        })
        .unwrap();
    let refused = event(&service);
    assert!(
        refused
            .error
            .as_deref()
            .is_some_and(|reason| reason.contains("voice density")),
        "{:?}",
        refused.error
    );
    assert_eq!(refused.state.project, before.state.project);
    assert_eq!(refused.state.revision, before.state.revision);
    assert!(refused.state.can_redo);
    assert!(refused.playback.is_none());
    service
        .submit(Request::RestorePlayback { generation: 7 })
        .unwrap();
    let restored = event(&service);
    assert!(std::sync::Arc::ptr_eq(
        &artifact,
        restored
            .playback
            .as_ref()
            .unwrap()
            .prepared_revision()
            .unwrap()
    ));
}

#[test]
fn comparison_preset_roundtrip_restores_both_variants_but_not_global_trims_or_bypass() {
    use hex_project::{DeviceComparisonAction as Action, DeviceVariant as Slot};
    for (class, type_name) in [
        (NativeDeviceClass::Instrument, "hex.instrument.operator"),
        (NativeDeviceClass::Effect, "hex.utility"),
    ] {
        let directory = Directory::new();
        let path = directory.0.join("Comparison.hex-device-preset.json");
        let (service, initial, device) = fixture(class, type_name);
        let a = initial
            .state
            .project
            .device(device)
            .unwrap()
            .state()
            .clone();
        service
            .submit(Request::CompareDevice {
                owner: owner(&initial, device, class),
                expected: Slot::A,
                action: Action::Switch,
            })
            .unwrap();
        let switched = event(&service);
        assert!(switched.error.is_none());
        service
            .submit(Request::SetDeviceParameter {
                device,
                parameter: ParameterId::from_static(1),
                value: ParameterValue::Float(0.37),
            })
            .unwrap();
        let authored = event(&service);
        assert!(authored.error.is_none());
        let b = authored
            .state
            .project
            .device(device)
            .unwrap()
            .state()
            .clone();
        assert_ne!(a.payload(), b.payload());
        service
            .submit(Request::SaveDevicePreset {
                owner: owner(&authored, device, class),
                path: path.clone(),
            })
            .unwrap();
        let saved = event(&service);
        assert!(saved.error.is_none(), "{:?}", saved.error);
        let original_file = fs::read(&path).unwrap();
        let preset = hex_storage::preset::decode(&original_file).unwrap();
        assert_eq!(preset.state.payload(), b.payload());
        assert_eq!(preset.comparison.as_ref().unwrap().active(), Slot::B);
        assert_eq!(
            preset.comparison.as_ref().unwrap().inactive().payload(),
            a.payload()
        );
        let trimmed = b
            .clone()
            .with_input_gain_millidb(-1_234)
            .unwrap()
            .with_output_gain_millidb(4_321)
            .unwrap();
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device,
                    state: trimmed,
                },
            )))
            .unwrap();
        let trimmed = event(&service);
        assert!(trimmed.error.is_none());
        service
            .submit(Request::CompareDevice {
                owner: owner(&trimmed, device, class),
                expected: Slot::B,
                action: Action::Switch,
            })
            .unwrap();
        assert!(event(&service).error.is_none());
        service
            .submit(Request::SetDeviceParameter {
                device,
                parameter: ParameterId::from_static(1),
                value: ParameterValue::Float(0.62),
            })
            .unwrap();
        let edited = event(&service);
        assert!(edited.error.is_none());
        let bypassed = !edited.state.project.device(device).unwrap().bypassed();
        service
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::SetDeviceBypass { device, bypassed },
            )))
            .unwrap();
        let before = event(&service);
        assert!(before.error.is_none());
        let expected_state = b
            .with_input_gain_millidb(-1_234)
            .unwrap()
            .with_output_gain_millidb(4_321)
            .unwrap();
        let expected_pair = preset
            .comparison
            .unwrap()
            .with_global_trims_from(&expected_state)
            .unwrap();
        let mut expected = hex_project::Editor::new((*before.state.project).clone(), 1).unwrap();
        expected
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceComparison {
                    device,
                    state: expected_state,
                    comparison: Some(expected_pair),
                },
            ))
            .unwrap();
        service
            .submit(Request::LoadDevicePreset {
                owner: owner(&before, device, class),
                path: path.clone(),
            })
            .unwrap();
        let loaded = event(&service);
        assert!(loaded.error.is_none(), "{:?}", loaded.error);
        assert_eq!(loaded.state.project.as_ref(), expected.project());
        assert_eq!(loaded.state.revision, before.state.revision + 1);
        assert_eq!(
            loaded.state.project.device(device).unwrap().bypassed(),
            bypassed
        );
        assert_eq!(fs::read(&path).unwrap(), original_file);
        service.submit(Request::Undo).unwrap();
        let undone = event(&service);
        assert_eq!(undone.state.project, before.state.project);
        service.submit(Request::Redo).unwrap();
        let redone = event(&service);
        assert_eq!(redone.state.project, loaded.state.project);
        let mut malformed: serde_json::Value = serde_json::from_slice(&original_file).unwrap();
        malformed["comparison"]["state_version"] = u32::MAX.into();
        let invalid_path = directory.0.join("Invalid.hex-device-preset.json");
        fs::write(&invalid_path, serde_json::to_vec(&malformed).unwrap()).unwrap();
        service
            .submit(Request::LoadDevicePreset {
                owner: owner(&redone, device, class),
                path: invalid_path,
            })
            .unwrap();
        let refused = event(&service);
        assert!(refused.error.is_some());
        assert_eq!(refused.state.project, redone.state.project);
        assert_eq!(refused.state.revision, redone.state.revision);
        assert!(refused.playback.is_none());
        service.submit(Request::Undo).unwrap();
        assert_eq!(
            event(&service).state.project,
            before.state.project,
            "invalid inactive payload must not add history"
        );
    }
}

#[test]
fn actual_worker_preset_uses_retained_source_child_as_an_effect() {
    let dir = Directory::new();
    let (service, added, instrument) =
        fixture(NativeDeviceClass::Instrument, "hex.instrument.operator");
    let utility = added.state.project.tracks()[0].devices()[0].state().clone();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent: instrument,
                state: utility.clone(),
            },
        )))
        .unwrap();
    let inserted = event(&service);
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    let Some(hex_project::Created::Device(child)) = inserted.created else {
        panic!("source child")
    };
    let path = dir.0.join("Child.hex-device-preset.json");
    service
        .submit(Request::SaveDevicePreset {
            owner: owner(&inserted, child, NativeDeviceClass::Effect),
            path: path.clone(),
        })
        .unwrap();
    let saved = event(&service);
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert_eq!(saved.state.project, inserted.state.project);
    assert_eq!(saved.state.revision, inserted.state.revision);
    assert_eq!(hex_storage::preset::load(&path).unwrap().state, utility);

    let wrong_class = dir.0.join("Wrong.hex-device-preset.json");
    service
        .submit(Request::SaveDevicePreset {
            owner: owner(&saved, child, NativeDeviceClass::Instrument),
            path: wrong_class.clone(),
        })
        .unwrap();
    let rejected = event(&service);
    assert!(rejected.error.is_some());
    assert!(!wrong_class.exists());
    assert_eq!(rejected.state.project, inserted.state.project);
}

#[test]
fn worker_restores_a_complete_unit_and_uses_it_for_new_defaults() {
    use hex_lattice_contract::DeviceAutomationTarget;
    use hex_project::{
        Created, DeviceComparison, DeviceModulation, DeviceModulationRoute, DeviceVariant,
        ElementColor, ModulationAmount, ModulationDestination, ModulationOutputId, ModulationRange,
        ModulationRouteId, ModulationSourceId, Modulator,
    };
    let directory = Directory::new();
    let class = NativeDeviceClass::Effect;
    let (mut service, first, root) = fixture(class, "hex.utility");
    service
        .set_device_defaults_directory(directory.0.clone())
        .unwrap();
    let track = first.state.project.tracks()[0].id();
    let base = first.state.project.device(root).unwrap().state().clone();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent: root,
                state: base.clone(),
            },
        )))
        .unwrap();
    let child_added = event(&service);
    assert!(child_added.error.is_none(), "{:?}", child_added.error);
    let Some(Created::Device(child)) = child_added.created else {
        panic!("nested utility")
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::SetDeviceBypass {
                device: child,
                bypassed: true,
            },
        )))
        .unwrap();
    assert!(event(&service).error.is_none());

    let active = base.clone().with_output_gain_millidb(-1100).unwrap();
    let inactive = hex_engine::patch_native_device_parameter_for_class(
        class,
        &active,
        ParameterId::from_static(1),
        ParameterValue::Float(0.45),
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceComparison {
                device: root,
                state: active,
                comparison: Some(DeviceComparison::new(DeviceVariant::B, inactive)),
            },
        )))
        .unwrap();
    let compared = event(&service);
    assert!(compared.error.is_none(), "{:?}", compared.error);
    let next = compared.state.project.next_identity();
    let slot = ModulationSourceId::new(next).unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: root,
                modulation: DeviceModulation::new(
                    vec![Modulator {
                        input_track: None,
                        scale: Default::default(),
                        id: slot,
                        color: ElementColor::Cyan,
                        enabled: true,
                        state: hex_devices::modulation::macro_value::Settings { value: 0.625 }
                            .encode()
                            .unwrap(),
                    }],
                    vec![DeviceModulationRoute {
                        id: ModulationRouteId::new(next + 1).unwrap(),
                        source: slot,
                        output: ModulationOutputId::MAIN,
                        destination: ModulationDestination::Device {
                            device_type: base.type_id(),
                            target: DeviceAutomationTarget::Parameter(ParameterId::from_static(1)),
                            vst3_class: None,
                        },
                        amount: ModulationAmount::new(0.15).unwrap(),
                        range: ModulationRange::default(),
                        enabled: true,
                    }],
                )
                .unwrap(),
            },
        )))
        .unwrap();
    let authored = event(&service);
    assert!(authored.error.is_none(), "{:?}", authored.error);
    let expected = authored
        .state
        .project
        .capture_portable_device_unit(root)
        .unwrap();
    let target = owner(&authored, root, class);
    let path = directory.0.join("Unit.hex-device-preset.json");
    service
        .submit(Request::SaveDeviceUnitPreset {
            owner: target,
            path: path.clone(),
        })
        .unwrap();
    let saved = event(&service);
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert_eq!(saved.state.project, authored.state.project);
    assert_eq!(
        hex_storage::preset::load_contents(&path).unwrap(),
        PresetContents::Unit(expected.clone())
    );
    service
        .submit(Request::SaveDeviceUnitDefault {
            owner: target,
            root: directory.0.clone(),
        })
        .unwrap();
    assert!(event(&service).error.is_none());

    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveDevice(child),
        )))
        .unwrap();
    let removed = event(&service);
    assert!(removed.error.is_none(), "{:?}", removed.error);
    service
        .submit(Request::LoadDevicePreset {
            owner: owner(&removed, root, class),
            path,
        })
        .unwrap();
    let loaded = event(&service);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    assert_eq!(
        loaded
            .state
            .project
            .capture_portable_device_unit(root)
            .unwrap(),
        expected
    );
    let restored_child = loaded
        .state
        .project
        .devices()
        .find(|item| item.parent() == Some(root))
        .unwrap();
    assert_ne!(restored_child.id(), child);
    assert!(restored_child.bypassed());
    let restored_id = restored_child.id();
    assert_ne!(
        loaded
            .state
            .project
            .device(root)
            .unwrap()
            .modulation()
            .sources()[0]
            .id,
        slot
    );

    service.submit(Request::Undo).unwrap();
    let undone = event(&service);
    assert!(undone.error.is_none(), "{:?}", undone.error);
    let mut before = removed.state.project.snapshot();
    before.next_id = undone.state.project.snapshot().next_id;
    assert_eq!(undone.state.project.snapshot(), before);
    assert!(undone.state.project.device(restored_id).is_none());

    service
        .submit(Request::AddNativeDevice {
            track,
            class,
            type_id: Box::new(base.type_id()),
            before: None,
        })
        .unwrap();
    let default = event(&service);
    assert!(default.error.is_none(), "{:?}", default.error);
    let Some(Created::Device(added)) = default.created else {
        panic!("default root")
    };
    assert_ne!(added, root);
    assert_eq!(
        default
            .state
            .project
            .capture_portable_device_unit(added)
            .unwrap(),
        expected
    );
    let legacy = directory.0.join("Legacy.hex-device-preset.json");
    hex_storage::preset::save_new(
        &legacy,
        &Preset {
            class: DeviceClass::Effect,
            state: base,
            comparison: None,
        },
    )
    .unwrap();
    let default_child = default
        .state
        .project
        .devices()
        .find(|item| item.parent() == Some(added))
        .unwrap()
        .id();
    service
        .submit(Request::LoadDevicePreset {
            owner: owner(&default, added, class),
            path: legacy,
        })
        .unwrap();
    let loaded_legacy = event(&service);
    assert!(loaded_legacy.error.is_none(), "{:?}", loaded_legacy.error);
    let project = &loaded_legacy.state.project;
    let legacy_root = project.device(added).unwrap();
    assert_eq!(legacy_root.state().output_gain_millidb(), -1100);
    assert!(legacy_root.bypassed());
    assert!(legacy_root.comparison().is_none());
    assert!(project.device(default_child).unwrap().bypassed());
}

#[test]
fn same_request_gesture_barrier_commit_succeeds_for_compare_preset_default_and_project_requests() {
    use crate::device_gesture::{GestureKey, GestureRequest, GestureTarget};
    use hex_lattice_contract::{ParameterId, ParameterValue};
    use hex_project::{BeatTime, DeviceComparisonAction, DeviceVariant};

    let dir = Directory::new();
    let (service, added, device) = fixture(NativeDeviceClass::Effect, "hex.utility");
    let parameter = ParameterId::from_static(1);
    let mut token = 1_u64;
    let mut current = added;

    let start_modified_gesture = |service: &Service, token: &mut u64, next_value: f32| {
        let key = GestureKey {
            generation: 0,
            token: *token,
        };
        *token += 1;
        service
            .submit(Request::device_gesture(GestureRequest::Begin {
                key,
                target: GestureTarget::DeviceParameter { device, parameter },
            }))
            .unwrap();
        assert!(event(service).gesture_ack.unwrap().accepted);
        service
            .submit(Request::device_gesture(GestureRequest::Change {
                key,
                sequence: 1,
                value: ParameterValue::Float(next_value),
            }))
            .unwrap();
        assert!(event(service).gesture_ack.unwrap().accepted);
    };

    // 1. CompareDevice Switch commits active gesture AND switches A -> B.
    start_modified_gesture(&service, &mut token, 1.5);
    service
        .submit(Request::CompareDevice {
            owner: owner(&current, device, NativeDeviceClass::Effect),
            expected: DeviceVariant::A,
            action: DeviceComparisonAction::Switch,
        })
        .unwrap();
    current = event(&service);
    assert!(current.error.is_none(), "{:?}", current.error);
    assert_eq!(
        current
            .state
            .project
            .device(device)
            .unwrap()
            .active_variant(),
        DeviceVariant::B
    );

    // 2. SaveDevicePreset commits active gesture AND saves modified state.
    let preset_path = dir.0.join("barrier-save.hex-device-preset.json");
    start_modified_gesture(&service, &mut token, 2.5);
    service
        .submit(Request::SaveDevicePreset {
            owner: owner(&current, device, NativeDeviceClass::Effect),
            path: preset_path.clone(),
        })
        .unwrap();
    current = event(&service);
    assert!(current.error.is_none(), "{:?}", current.error);
    assert!(preset_path.exists());
    let saved_preset = hex_storage::preset::load(&preset_path).unwrap();
    assert_eq!(
        hex_engine::native_device_parameter_for_class(
            NativeDeviceClass::Effect,
            &saved_preset.state,
            parameter,
        )
        .unwrap(),
        ParameterValue::Float(2.5)
    );

    // 3. SaveDeviceDefault commits active gesture AND saves modified default.
    let default_dir = dir.0.join("defaults");
    start_modified_gesture(&service, &mut token, 3.5);
    service
        .submit(Request::SaveDeviceDefault {
            owner: owner(&current, device, NativeDeviceClass::Effect),
            root: default_dir,
        })
        .unwrap();
    current = event(&service);
    assert!(current.error.is_none(), "{:?}", current.error);

    // 4. SaveDeviceUnitPreset commits active gesture AND saves unit preset.
    let unit_preset_path = dir.0.join("barrier-unit.hex-device-preset.json");
    start_modified_gesture(&service, &mut token, 4.5);
    service
        .submit(Request::SaveDeviceUnitPreset {
            owner: owner(&current, device, NativeDeviceClass::Effect),
            path: unit_preset_path.clone(),
        })
        .unwrap();
    current = event(&service);
    assert!(current.error.is_none(), "{:?}", current.error);
    assert!(unit_preset_path.exists());

    // 5. SaveDeviceUnitDefault commits active gesture AND saves unit default.
    let unit_default_dir = dir.0.join("unit-defaults");
    start_modified_gesture(&service, &mut token, 5.5);
    service
        .submit(Request::SaveDeviceUnitDefault {
            owner: owner(&current, device, NativeDeviceClass::Effect),
            root: unit_default_dir,
        })
        .unwrap();
    current = event(&service);
    assert!(current.error.is_none(), "{:?}", current.error);

    // 6. LoadDevicePreset commits active gesture AND loads the saved preset cleanly.
    start_modified_gesture(&service, &mut token, 6.5);
    service
        .submit(Request::LoadDevicePreset {
            owner: owner(&current, device, NativeDeviceClass::Effect),
            path: preset_path,
        })
        .unwrap();
    current = event(&service);
    assert!(current.error.is_none(), "{:?}", current.error);
    assert_eq!(
        hex_engine::native_device_parameter_for_class(
            NativeDeviceClass::Effect,
            current.state.project.device(device).unwrap().state(),
            parameter,
        )
        .unwrap(),
        ParameterValue::Float(2.5)
    );

    // 7. ConvertClip commits active gesture and passes revision validation (reaches unsupported audio->midi check rather than stale project error).
    let clip_track = current.state.project.tracks()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track: clip_track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            },
        )))
        .unwrap();
    current = event(&service);
    let clip = current
        .state
        .project
        .track(clip_track)
        .unwrap()
        .midi_clips()[0]
        .id();
    start_modified_gesture(&service, &mut token, 7.5);
    service
        .submit(Request::ConvertClip {
            project_generation: 0,
            revision: current.state.revision,
            clip,
            to_audio: false,
        })
        .unwrap();
    current = event(&service);
    assert_eq!(
        current.error.as_deref(),
        Some(hex_project::AUDIO_TO_MIDI_UNSUPPORTED),
        "ConvertClip must pass revision reconciliation across its own barrier commit"
    );

    // 8. LoadFirstSampler commits active gesture and passes revision validation (reaches resident admission check rather than stale target error).
    start_modified_gesture(&service, &mut token, 8.5);
    service
        .submit(Request::LoadFirstSampler {
            request_id: 1,
            project_generation: 0,
            revision: current.state.revision,
            target: crate::service::SamplerLoadTarget::NewTrack { before_track: None },
            path: dir.0.join("missing.wav"),
            cancel: std::sync::Arc::default(),
        })
        .unwrap();
    current = event(&service);
    assert_ne!(
        current.error.as_deref(),
        Some("sampler load target changed"),
        "LoadFirstSampler must pass revision reconciliation across its own barrier commit"
    );

    // 9. ChangeProjectSampleRate commits active gesture AND updates sample rate.
    start_modified_gesture(&service, &mut token, 9.5);
    service
        .submit(Request::ChangeProjectSampleRate {
            project_generation: 0,
            revision: current.state.revision,
            choice: crate::service::ProjectSampleRate::Fixed(44_100),
        })
        .unwrap();
    current = event(&service);
    assert!(current.error.is_none(), "{:?}", current.error);
    assert_eq!(current.state.project.sample_rate(), 44_100);
}

#[test]
fn stale_preset_and_default_requests_preflight_fail_without_committing_active_gesture() {
    use crate::device_gesture::{GestureKey, GestureRequest, GestureTarget};
    use hex_lattice_contract::{ParameterId, ParameterValue};
    use hex_project::{DeviceComparisonAction, DeviceVariant};

    let dir = Directory::new();
    let (service, added, device) = fixture(NativeDeviceClass::Effect, "hex.utility");
    let parameter = ParameterId::from_static(1);
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    service
        .submit(Request::device_gesture(GestureRequest::Begin {
            key,
            target: GestureTarget::DeviceParameter { device, parameter },
        }))
        .unwrap();
    assert!(event(&service).gesture_ack.unwrap().accepted);
    service
        .submit(Request::device_gesture(GestureRequest::Change {
            key,
            sequence: 1,
            value: ParameterValue::Float(4.0),
        }))
        .unwrap();
    assert!(event(&service).gesture_ack.unwrap().accepted);

    let mut stale_owner = owner(&added, device, NativeDeviceClass::Effect);
    stale_owner.revision = added.state.revision.saturating_sub(1);
    assert_ne!(stale_owner.revision, added.state.revision);

    let stale_requests = [
        Request::CompareDevice {
            owner: stale_owner,
            expected: DeviceVariant::A,
            action: DeviceComparisonAction::Switch,
        },
        Request::SaveDevicePreset {
            owner: stale_owner,
            path: dir.0.join("stale.hex-device-preset.json"),
        },
        Request::LoadDevicePreset {
            owner: stale_owner,
            path: dir.0.join("stale.hex-device-preset.json"),
        },
        Request::SaveDeviceDefault {
            owner: stale_owner,
            root: dir.0.join("stale-defaults"),
        },
        Request::SaveDeviceUnitPreset {
            owner: stale_owner,
            path: dir.0.join("stale-unit.hex-device-preset.json"),
        },
        Request::SaveDeviceUnitDefault {
            owner: stale_owner,
            root: dir.0.join("stale-unit-defaults"),
        },
    ];

    for request in stale_requests {
        service.submit(request).unwrap();
        let refused = event(&service);
        assert!(refused.error.is_some());
        assert!(
            refused.gesture_ack.is_none(),
            "stale request must preflight fail before committing an unrelated active gesture"
        );
        assert_eq!(refused.state.revision, added.state.revision);
        assert_eq!(refused.state.project, added.state.project);
    }

    // The active gesture must still be alive and committable afterward.
    service
        .submit(Request::device_gesture(GestureRequest::Commit {
            key,
            sequence: 2,
            value: ParameterValue::Float(4.0),
            manual_edit: false,
        }))
        .unwrap();
    let committed = event(&service);
    assert!(committed.error.is_none(), "{:?}", committed.error);
    assert!(committed.gesture_ack.unwrap().accepted);
    assert_eq!(
        hex_engine::native_device_parameter_for_class(
            NativeDeviceClass::Effect,
            committed.state.project.device(device).unwrap().state(),
            parameter,
        )
        .unwrap(),
        ParameterValue::Float(4.0)
    );
}

#[test]
fn full_unit_preset_and_fresh_default_live_playback_undo_redo_and_malformed_refusal() {
    use hex_devices::SineTable;
    use hex_engine::{
        PreparedRevision,
        session_playback::{SessionPlayback, SessionPlaybackCommand},
    };
    use hex_lattice_contract::{DeviceAutomationTarget, ParameterId, ParameterValue};
    use hex_project::{
        BeatTime, Created, DeviceModulation, DeviceModulationRoute, ElementColor, ModulationAmount,
        ModulationDestination, ModulationOutputId, ModulationRange, ModulationRouteId,
        ModulationSourceId, Modulator,
    };
    use std::{collections::BTreeMap, sync::Arc};

    let render = |project: &hex_project::Project| {
        let revision = Arc::new(
            PreparedRevision::prepare(project, &BTreeMap::new(), Arc::new(SineTable::new()), None)
                .unwrap(),
        );
        let mut playback = SessionPlayback::new(revision).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut frames = [[0.0_f32; 2]; 128];
        playback.render(&mut frames).unwrap();
        frames
    };

    let dir = Directory::new();
    let class = NativeDeviceClass::Effect;
    let (mut service, first, root) = fixture(class, "hex.utility");
    service
        .set_device_defaults_directory(dir.0.clone())
        .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::SetDeviceBypass {
                device: root,
                bypassed: false,
            },
        )))
        .unwrap();
    assert!(event(&service).error.is_none());
    let track = first.state.project.tracks()[0].id();
    let base = first.state.project.device(root).unwrap().state().clone();

    // Give the track a playable MIDI note so live playback reflects the full unit.
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
            },
        )))
        .unwrap();
    let Created::Clip(clip) = event(&service).created.unwrap() else {
        panic!("clip");
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNote {
                clip,
                pitch: 60,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(1).unwrap(),
                velocity: 100,
                channel: 0,
            },
        )))
        .unwrap();
    let before_unit_authored = event(&service);
    let baseline_pcm = render(&before_unit_authored.state.project);
    assert!(baseline_pcm.iter().flatten().any(|s| s.abs() > 1e-3));

    // Build a nested full unit: root (0.5x gain + macro modulator) -> child (0.5x) -> grandchild (bypassed).
    let half_gain = hex_engine::patch_native_device_parameter_for_class(
        class,
        &base,
        ParameterId::from_static(1),
        ParameterValue::Float(0.5),
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device: root,
                state: half_gain.clone(),
            },
        )))
        .unwrap();
    assert!(event(&service).error.is_none());
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent: root,
                state: half_gain.clone(),
            },
        )))
        .unwrap();
    let Created::Device(child) = event(&service).created.unwrap() else {
        panic!("child");
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent: child,
                state: half_gain,
            },
        )))
        .unwrap();
    let Created::Device(grandchild) = event(&service).created.unwrap() else {
        panic!("grandchild");
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::SetDeviceBypass {
                device: grandchild,
                bypassed: true,
            },
        )))
        .unwrap();
    let with_children = event(&service);
    let next = with_children.state.project.next_identity();
    let slot = ModulationSourceId::new(next).unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: root,
                modulation: DeviceModulation::new(
                    vec![Modulator {
                        input_track: None,
                        scale: Default::default(),
                        id: slot,
                        color: ElementColor::Cyan,
                        enabled: true,
                        state: hex_devices::modulation::macro_value::Settings { value: 0.5 }
                            .encode()
                            .unwrap(),
                    }],
                    vec![DeviceModulationRoute {
                        id: ModulationRouteId::new(next + 1).unwrap(),
                        source: slot,
                        output: ModulationOutputId::MAIN,
                        destination: ModulationDestination::Device {
                            device_type: base.type_id(),
                            target: DeviceAutomationTarget::Parameter(ParameterId::from_static(1)),
                            vst3_class: None,
                        },
                        amount: ModulationAmount::new(0.1).unwrap(),
                        range: ModulationRange::default(),
                        enabled: true,
                    }],
                )
                .unwrap(),
            },
        )))
        .unwrap();
    let authored = event(&service);
    assert!(authored.error.is_none(), "{:?}", authored.error);
    let unit_pcm = render(&authored.state.project);
    assert_ne!(unit_pcm, baseline_pcm);

    // Save schema-3 full-unit preset and per-type default.
    let preset_path = dir.0.join("FullNestedUnit.hex-device-preset.json");
    let target_owner = owner(&authored, root, class);
    service
        .submit(Request::SaveDeviceUnitPreset {
            owner: target_owner,
            path: preset_path.clone(),
        })
        .unwrap();
    assert!(event(&service).error.is_none());
    service
        .submit(Request::SaveDeviceUnitDefault {
            owner: target_owner,
            root: dir.0.clone(),
        })
        .unwrap();
    assert!(event(&service).error.is_none());

    // Remove the nested unit from track, add a fresh factory utility, then load the full-unit preset atomically.
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveDevice(root),
        )))
        .unwrap();
    assert!(event(&service).error.is_none());
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: base.clone(),
            },
        )))
        .unwrap();
    let clean_target = event(&service);
    let Created::Device(target) = clean_target.created.unwrap() else {
        panic!("target");
    };
    assert_eq!(render(&clean_target.state.project), baseline_pcm);

    // Malformed schema-3 preset must refuse without mutating project or audio.
    let bad_path = dir.0.join("Malformed.hex-device-preset.json");
    let mut raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&preset_path).unwrap()).unwrap();
    raw["schema"] = serde_json::json!(4);
    std::fs::write(&bad_path, serde_json::to_vec(&raw).unwrap()).unwrap();
    service
        .submit(Request::LoadDevicePreset {
            owner: owner(&clean_target, target, class),
            path: bad_path,
        })
        .unwrap();
    let refused = event(&service);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, clean_target.state.project);

    // Valid schema-3 preset loads parent, macro, nested children, and grandchild bypass in one Undo/Redo step.
    service
        .submit(Request::LoadDevicePreset {
            owner: owner(&clean_target, target, class),
            path: preset_path,
        })
        .unwrap();
    let loaded = event(&service);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    assert_eq!(render(&loaded.state.project), unit_pcm);
    let loaded_child = loaded
        .state
        .project
        .devices()
        .find(|d| d.parent() == Some(target))
        .unwrap();
    let loaded_grandchild = loaded
        .state
        .project
        .devices()
        .find(|d| d.parent() == Some(loaded_child.id()))
        .unwrap();
    assert!(loaded_grandchild.bypassed());
    assert!(!loaded_child.bypassed());

    // Single Undo restores pre-load PCM and removes restored children; Redo restores exact unit PCM.
    service.submit(Request::Undo).unwrap();
    let undone = event(&service);
    assert!(undone.error.is_none());
    assert_eq!(render(&undone.state.project), baseline_pcm);
    assert!(
        undone
            .state
            .project
            .devices()
            .all(|d| d.parent() != Some(target))
    );
    service.submit(Request::Redo).unwrap();
    let redone = event(&service);
    assert!(redone.error.is_none());
    assert_eq!(render(&redone.state.project), unit_pcm);

    // Fresh nested catalog construction via device_defaults::initialize honors saved default.
    let nested_session = crate::Session::new(48_000, 8, 1024).unwrap();
    let nested_cmd = crate::service::device_defaults::initialize(
        &nested_session,
        Command::from(hex_project::DeviceCommand::InsertNestedDevice {
            parent: target,
            state: base,
        }),
        class,
        Some(&dir.0),
    )
    .unwrap();
    assert!(matches!(
        (nested_cmd.command).as_device(),
        Some(hex_project::DeviceCommand::InitializeDevice(_))
    ));
    assert!(nested_cmd.originals.is_empty());
}

#[test]
fn chain_worker_rejects_stale_and_unavailable_then_appends_with_one_undo() {
    let dir = Directory::new();
    let path = dir.0.join("pair.chain.hexpreset");
    let (service, source, device) = fixture(NativeDeviceClass::Effect, "hex.utility");
    let track = &source.state.project.tracks()[0];
    let last = track.devices().last().unwrap().id();
    assert_ne!(device, last);
    let save = |revision| Request::SaveChainPreset {
        project_generation: 0,
        revision,
        track: track.id(),
        selected: hex_project::DeviceSelectionIds::new(&[last, device]).unwrap(),
        path: path.clone(),
    };
    service.submit(save(source.state.revision - 1)).unwrap();
    assert!(event(&service).error.is_some());
    assert!(!path.exists());
    service.submit(save(source.state.revision)).unwrap();
    let saved = event(&service);
    assert!(saved.error.is_none(), "{:?}", saved.error);
    assert_eq!(saved.state.revision, source.state.revision);
    service
        .submit(Request::Edit(
            hex_project::TrackCommand::AddTrack {
                name: "receiver".into(),
            }
            .into(),
        ))
        .unwrap();
    let before = event(&service);
    let receiver = before.state.project.tracks().last().unwrap().id();
    let load = |revision| Request::AppendChainPreset {
        project_generation: 0,
        revision,
        track: receiver,
        path: path.clone(),
    };
    service.submit(load(source.state.revision)).unwrap();
    assert!(event(&service).error.is_some());
    let bytes = fs::read(&path).unwrap();
    let mut invalid: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    invalid["nodes"][1]["type_id"] = serde_json::json!("unavailable.provider");
    fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
    service.submit(load(before.state.revision)).unwrap();
    let refused = event(&service);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, before.state.project);
    fs::write(&path, bytes).unwrap();
    service.submit(load(before.state.revision)).unwrap();
    let loaded = event(&service);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    let installed = loaded.state.project.track(receiver).unwrap().devices();
    assert_eq!(installed.len(), 2);
    for (new, old) in installed.iter().zip([device, last]) {
        let prior = source.state.project.device(old).unwrap();
        assert_ne!(new.id(), old);
        assert_eq!(new.state(), prior.state());
        assert_eq!(new.bypassed(), prior.bypassed());
    }
    service.submit(Request::Undo).unwrap();
    let restored = event(&service);
    let mut expected = before.state.project.snapshot();
    expected.next_id = loaded.state.project.snapshot().next_id;
    assert_eq!(restored.state.project.snapshot(), expected);
}

#[test]
fn track_sound_service_prepares_selected_and_complete_recall_with_one_undo() {
    use hex_project::{DeviceCommand as D, DeviceVariant as V};
    let (service, initial, device) = fixture(NativeDeviceClass::Effect, "hex.utility");
    let track = initial.state.project.tracks()[0].id();
    let instrument = initial
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let edit = |command: D| {
        service.submit(Request::Edit(command.into())).unwrap();
        let event = event(&service);
        assert!(event.error.is_none(), "{:?}", event.error);
        event.state
    };
    edit(D::SetDeviceBypass {
        device,
        bypassed: false,
    });
    edit(D::CaptureTrackSound {
        track,
        slot: V::A,
        overwrite: false,
    });
    edit(D::SetDeviceBypass {
        device,
        bypassed: true,
    });
    edit(D::SetDeviceBypass {
        device: instrument,
        bypassed: true,
    });
    let before = edit(D::CaptureTrackSound {
        track,
        slot: V::B,
        overwrite: false,
    });
    let selected = edit(D::RecallTrackSound {
        track,
        slot: V::A,
        only: Some(device),
    });
    assert!(selected.project.device(instrument).unwrap().bypassed());
    assert!(!selected.project.device(device).unwrap().bypassed());
    service.submit(Request::Undo).unwrap();
    assert_eq!(event(&service).state.project, before.project);
    let all = edit(D::RecallTrackSound {
        track,
        slot: V::A,
        only: None,
    });
    assert!(!all.project.device(instrument).unwrap().bypassed());
    assert!(!all.project.device(device).unwrap().bypassed());
    assert_eq!(
        edit(D::RecallTrackSound {
            track,
            slot: V::B,
            only: None
        })
        .project,
        before.project
    );
    let changed = edit(D::RemoveDevice(device));
    service
        .submit(Request::Edit(
            D::RecallTrackSound {
                track,
                slot: V::A,
                only: None,
            }
            .into(),
        ))
        .unwrap();
    let refused = event(&service);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, changed.project);
}

#[test]
fn presets_and_default_tracks_with_eq8_load_with_eq() {
    let directory = Directory::new();
    let eq_state = hex_devices::eq::eq8::Eq8State::default().encode().unwrap();
    let state = directory.0.join("state.hex-device-preset.json");
    hex_storage::preset::save_new(
        &state,
        &Preset {
            class: DeviceClass::Effect,
            state: eq_state.clone(),
            comparison: Some(hex_project::DeviceComparison::new(
                hex_project::DeviceVariant::A,
                eq_state.clone(),
            )),
        },
    )
    .unwrap();
    let (_service, added, _) = fixture(NativeDeviceClass::Effect, "hex.utility");
    let track = added.state.project.tracks()[0].id();
    let mut editor = hex_project::Editor::new((*added.state.project).clone(), 8).unwrap();
    let hex_project::Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: eq_state,
        }))
        .unwrap()
    else {
        panic!("device")
    };
    let project = editor.project();
    let unit = directory.0.join("unit.hex-device-preset.json");
    hex_storage::preset::save_unit_new(
        &unit,
        &project.capture_portable_device_unit(device).unwrap(),
    )
    .unwrap();
    for path in [&state, &unit] {
        let (class, type_id, _) = load_for_insertion(path).unwrap();
        assert_eq!(class, NativeDeviceClass::Effect);
        assert_eq!(type_id, hex_devices::eq::EQ_TYPE_ID);
    }

    let template = project.capture_track_template(track).unwrap();
    hex_storage::preset::defaults::save_track(&directory.0, Some(&template)).unwrap();
    let loaded = load_track_template(&directory.0).unwrap().unwrap();
    let types: Vec<_> = loaded
        .units()
        .iter()
        .map(|(_, unit)| unit.nodes()[0].state.type_id())
        .collect();
    assert!(types.contains(&hex_devices::eq::EQ_TYPE_ID));
    assert!(!types.contains(&hex_devices::eq::eq8::EQ8_TYPE_ID));
}

#[test]
fn a_preset_with_a_removed_device_is_refused_by_name() {
    let directory = Directory::new();
    let path = directory.0.join("old.hex-device-preset.json");
    let state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.multisample"),
        1,
        vec![1, 2, 3],
    )
    .unwrap();
    hex_storage::preset::save_new(
        &path,
        &Preset {
            class: DeviceClass::Instrument,
            state,
            comparison: None,
        },
    )
    .unwrap();
    assert_eq!(
        super::read_contents(&path).err().as_deref(),
        Some("this preset needs multisample, which hex no longer includes")
    );
}
