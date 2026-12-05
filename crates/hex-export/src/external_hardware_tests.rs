//! Offline export guard tests for built-in External Audio Effect and External Instrument.

use crate::{
    BounceSpec, EXTERNAL_HARDWARE_EXPORT_ERROR, ExportControl, ExportError, ExportFormat,
    ExportJobSpec, ExportNormalization, ExportOptions, ExportSignal, Publication, Stem,
    render_arrangement_bounce_new, render_prepared_controlled, render_prepared_new,
    render_prepared_with_options, render_stems_new, test_temp::TempDir,
};
use hex_devices::external_audio_effect::{
    EXTERNAL_AUDIO_EFFECT_DEFINITION, ExternalAudioEffectState, decode_state as decode_fx,
    encode_state as encode_fx,
};
use hex_devices::external_instrument::{
    ExternalInstrumentState, decode_state as decode_inst, encode_state as encode_inst,
};
use hex_engine::{Audio, OutputCaptureId, PreparedRevision};
use hex_lattice_contract::{HardwareAudioPortRef, HardwareMidiPortRef, NativeDeviceMetadata};
use hex_project::{
    AssetId, ClipCommand, Command, Created, DeviceCommand, Editor, MidiCommand, Project,
};
use std::{collections::BTreeMap, fs, path::Path, sync::Arc};

fn assert_dir_empty(dir: &Path) {
    let entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert!(
        entries.is_empty(),
        "offline export touched disk before rejecting external hardware device: {entries:?}"
    );
}

fn prepare_revision(project: &Project, media: &BTreeMap<AssetId, Audio>) -> Arc<PreparedRevision> {
    Arc::new(
        PreparedRevision::prepare(
            project,
            media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    )
}

fn make_base_audio_project() -> (Editor, hex_project::TrackId, BTreeMap<AssetId, Audio>) {
    let sample_rate = 48_000;
    let mut media = BTreeMap::new();
    let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 16).unwrap();
    let samples = vec![[0.25_f32, -0.25_f32]; 1024];
    let frames = samples.len() as u64;
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(ClipCommand::ImportPreparedAudioTrack {
            name: "audio".into(),
            path: "tone.wav".into(),
            source_sample_rate: sample_rate,
            source_frames: frames,
            playback_frames: frames,
            conversion_version: hex_project::IDENTITY_CONVERSION,
        }))
        .unwrap()
    else {
        panic!("expected imported audio track");
    };
    media.insert(asset, Audio::new(sample_rate, samples).unwrap());
    (editor, track, media)
}

#[test]
fn external_hardware_effect_blocks_offline_exports_before_touching_disk_and_succeeds_when_off() {
    let (mut editor, track, media) = make_base_audio_project();
    let fx_state = encode_fx(&ExternalAudioEffectState {
        send: HardwareAudioPortRef::new("coreaudio:out-34", 1).unwrap(),
        return_port: HardwareAudioPortRef::new("coreaudio:in-56", 2).unwrap(),
        send_gain_db: 0.0,
        return_gain_db: 0.0,
        dry_wet: 0.5,
        hardware_latency_ms: 4.0,
        latency_compensation_enabled: true,
        feedback_guard_enabled: true,
    })
    .unwrap();
    let Created::Device(fx_id) = editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track,
            before: None,
            state: fx_state,
        }))
        .unwrap()
    else {
        panic!("expected device");
    };

    let active_rev = prepare_revision(editor.project(), &media);
    let dir = TempDir::new("hex-ext-fx-guard");
    let wav_path = dir.path().join("mix.wav");
    let stems_dir = dir.path().join("stems");
    let bounce_path = dir.path().join("bounce.wav");

    // 1. Controlled export refuses before touching disk.
    let err = render_prepared_controlled(
        &wav_path,
        Arc::clone(&active_rev),
        0,
        256,
        ExportSignal::Main,
        &ExportControl::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ExportError::Invalid(msg) if msg == EXTERNAL_HARDWARE_EXPORT_ERROR
    ));
    assert_dir_empty(dir.path());

    // 2. Post-processed options export (non-identity) refuses before touching disk.
    let err = render_prepared_with_options(
        ExportJobSpec {
            path: &wav_path,
            revision: Arc::clone(&active_rev),
            resources: None,
            start: 0,
            frames: 256,
            signal: ExportSignal::Main,
            format: ExportFormat::Pcm16,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        },
        ExportOptions {
            target_sample_rate: None,
            normalization: ExportNormalization::Peak { target_dbfs: -1.0 },
        },
        None,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ExportError::Invalid(msg) if msg == EXTERNAL_HARDWARE_EXPORT_ERROR
    ));
    assert_dir_empty(dir.path());

    // 3. Direct prepared export refuses before touching disk.
    let err = render_prepared_new(&wav_path, Arc::clone(&active_rev), 0, 256).unwrap_err();
    assert!(matches!(
        err,
        ExportError::Invalid(msg) if msg == EXTERNAL_HARDWARE_EXPORT_ERROR
    ));
    assert_dir_empty(dir.path());

    // 4. Stems export refuses before touching disk.
    let stems = [Stem {
        id: OutputCaptureId::Track(track),
        name: "audio".into(),
    }];
    let err = render_stems_new(
        &stems_dir,
        Arc::clone(&active_rev),
        0,
        256,
        &stems,
        &ExportControl::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ExportError::Invalid(msg) if msg == EXTERNAL_HARDWARE_EXPORT_ERROR
    ));
    assert_dir_empty(dir.path());

    // 5. Arrangement bounce refuses before touching disk.
    let err = render_arrangement_bounce_new(BounceSpec {
        path: &bounce_path,
        revision: active_rev,
        resources: None,
        start: 0,
        frames: 256,
        include_tails: false,
        control: &ExportControl::default(),
    })
    .unwrap_err();
    assert!(matches!(
        err,
        ExportError::Invalid(msg) if msg == EXTERNAL_HARDWARE_EXPORT_ERROR
    ));
    assert_dir_empty(dir.path());

    // Powering off the external hardware effect allows offline export to succeed.
    editor
        .execute(Command::from(DeviceCommand::SetDeviceBypass {
            device: fx_id,
            bypassed: true,
        }))
        .unwrap();
    let bypassed_rev = prepare_revision(editor.project(), &media);
    let report = render_prepared_controlled(
        &wav_path,
        bypassed_rev,
        0,
        256,
        ExportSignal::Main,
        &ExportControl::default(),
    )
    .unwrap();
    assert_eq!(report.frames, 256);
    assert!(wav_path.exists());
}

#[test]
fn external_hardware_instrument_blocks_offline_export_until_powered_off_or_removed() {
    let (mut editor, _audio_track, media) = make_base_audio_project();
    let Created::Track(midi_track) = editor
        .execute(Command::from(MidiCommand::AddMidiTrack {
            name: "ext synth".into(),
        }))
        .unwrap()
    else {
        panic!("expected midi track");
    };
    let inst_state = encode_inst(&ExternalInstrumentState {
        midi_out: HardwareMidiPortRef::new("coremidi:synth-a", 1).unwrap(),
        program_change: Some(3),
        bank_msb: None,
        bank_lsb: None,
        audio_return: HardwareAudioPortRef::new("coreaudio:in-34", 1).unwrap(),
        gain_db: 0.0,
        hardware_latency_ms: 6.0,
        latency_compensation_enabled: true,
    })
    .unwrap();
    let Created::Device(inst_id) = editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track: midi_track,
            state: inst_state,
        }))
        .unwrap()
    else {
        panic!("expected instrument");
    };

    let active_rev = prepare_revision(editor.project(), &media);
    let dir = TempDir::new("hex-ext-inst-guard");
    let wav_path = dir.path().join("mix.wav");

    let err = render_prepared_controlled(
        &wav_path,
        active_rev,
        0,
        256,
        ExportSignal::Main,
        &ExportControl::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ExportError::Invalid(msg) if msg == EXTERNAL_HARDWARE_EXPORT_ERROR
    ));
    assert_dir_empty(dir.path());

    // Also verify active External Audio Effect on Main chain blocks export even if instrument is off.
    editor
        .execute(Command::from(DeviceCommand::SetDeviceBypass {
            device: inst_id,
            bypassed: true,
        }))
        .unwrap();
    let Created::Device(main_fx) = editor
        .execute(Command::from(DeviceCommand::InsertMainDevice {
            before: None,
            state: EXTERNAL_AUDIO_EFFECT_DEFINITION.default_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected main device");
    };
    let main_active = prepare_revision(editor.project(), &media);
    let err = render_prepared_controlled(
        &wav_path,
        main_active,
        0,
        256,
        ExportSignal::Main,
        &ExportControl::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ExportError::Invalid(msg) if msg == EXTERNAL_HARDWARE_EXPORT_ERROR
    ));
    assert_dir_empty(dir.path());

    // Removing the active main device and the bypassed instrument track lets export succeed.
    editor
        .execute(Command::from(DeviceCommand::RemoveDevice(main_fx)))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            midi_track,
        )))
        .unwrap();
    let clean_rev = prepare_revision(editor.project(), &media);
    let report = render_prepared_controlled(
        &wav_path,
        clean_rev,
        0,
        256,
        ExportSignal::Main,
        &ExportControl::default(),
    )
    .unwrap();
    assert_eq!(report.frames, 256);
    assert!(wav_path.exists());
}

#[test]
fn external_hardware_devices_survive_hex_storage_save_and_reopen_with_export_guard() {
    let (mut editor, audio_track, media) = make_base_audio_project();
    let Created::Track(midi_track) = editor
        .execute(Command::from(MidiCommand::AddMidiTrack {
            name: "hw synth".into(),
        }))
        .unwrap()
    else {
        panic!("expected midi track");
    };

    let fx_authored = ExternalAudioEffectState {
        send: HardwareAudioPortRef::new("coreaudio:saved-offline-out", 2).unwrap(),
        return_port: HardwareAudioPortRef::new("coreaudio:saved-offline-in", 3).unwrap(),
        send_gain_db: -1.0,
        return_gain_db: 2.0,
        dry_wet: 0.4,
        hardware_latency_ms: 9.5,
        latency_compensation_enabled: true,
        feedback_guard_enabled: true,
    };
    let inst_authored = ExternalInstrumentState {
        midi_out: HardwareMidiPortRef::new("coremidi:saved-offline-midi", 12).unwrap(),
        program_change: Some(19),
        bank_msb: Some(1),
        bank_lsb: Some(7),
        audio_return: HardwareAudioPortRef::new("coreaudio:saved-offline-ret", 4).unwrap(),
        gain_db: -3.0,
        hardware_latency_ms: 6.25,
        latency_compensation_enabled: true,
    };

    let Created::Device(fx_id) = editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track: audio_track,
            before: None,
            state: encode_fx(&fx_authored).unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected fx");
    };
    let Created::Device(inst_id) = editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track: midi_track,
            state: encode_inst(&inst_authored).unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected inst");
    };

    let dir = TempDir::new("hex-ext-hw-save-reopen");
    let project_path = dir.path().join("hardware.hex");
    hex_storage::save_new(&project_path, editor.project()).unwrap();
    let reopened = hex_storage::load(&project_path).unwrap();

    assert_eq!(
        decode_fx(reopened.device(fx_id).unwrap().state()).unwrap(),
        fx_authored
    );
    assert_eq!(
        decode_inst(reopened.device(inst_id).unwrap().state()).unwrap(),
        inst_authored
    );

    let reopened_rev = prepare_revision(&reopened, &media);
    assert!(reopened_rev.has_active_external_hardware_devices());
    let export_dir = TempDir::new("hex-ext-hw-reopened-export");
    let wav_path = export_dir.path().join("reopened.wav");
    let err = render_prepared_controlled(
        &wav_path,
        reopened_rev,
        0,
        256,
        ExportSignal::Main,
        &ExportControl::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ExportError::Invalid(msg) if msg == EXTERNAL_HARDWARE_EXPORT_ERROR
    ));
    assert_dir_empty(export_dir.path());
}
