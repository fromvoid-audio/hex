//! Boundary tests for built-in External Audio Effect and External Instrument
//! preparation, parallel PDC alignment, bypass/power-off, snapshot round-trip,
//! Undo/Redo, and `PreparedRevision::has_active_external_hardware_devices`.

use crate::{Audio, Frame, PreparedRevision, SessionPlayback, SessionPlaybackCommand, SineTable};
use hex_devices::external_audio_effect::{
    EXTERNAL_AUDIO_EFFECT_DEFINITION, ExternalAudioEffectState, decode_state as decode_fx,
    encode_state as encode_fx,
};
use hex_devices::external_instrument::{
    ExternalInstrumentState, decode_state as decode_inst, encode_state as encode_inst,
};
use hex_lattice_contract::{HardwareAudioPortRef, HardwareMidiPortRef, NativeDeviceMetadata};
use hex_project::{
    BeatTime, ClipCommand, Command, Created, DeviceCommand, Editor, MidiCommand, Project,
    TrackCommand,
};
use std::{collections::BTreeMap, sync::Arc};

fn import_audio_track(
    editor: &mut Editor,
    media: &mut BTreeMap<hex_project::AssetId, Audio>,
    name: &str,
    samples: Vec<Frame>,
) -> hex_project::TrackId {
    let frames = samples.len() as u64;
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(ClipCommand::ImportPreparedAudioTrack {
            name: name.into(),
            path: format!("{name}.wav").into(),
            source_sample_rate: 48_000,
            source_frames: frames,
            playback_frames: frames,
            conversion_version: hex_project::IDENTITY_CONVERSION,
        }))
        .unwrap()
    else {
        panic!("expected imported audio track");
    };
    media.insert(asset, Audio::new(48_000, samples).unwrap());
    track
}

fn impulse_samples() -> Vec<Frame> {
    let mut frames = vec![[0.0_f32; 2]; 16];
    frames[0] = [0.5, 0.5];
    frames
}

fn render_frames(revision: Arc<PreparedRevision>, count: usize) -> Vec<Frame> {
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut out = vec![[0.0_f32; 2]; count];
    for chunk in out.chunks_mut(128) {
        playback.render(chunk).unwrap();
    }
    out
}

#[test]
fn external_hardware_effect_prepares_aligns_parallel_pdc_and_bypasses_cleanly() {
    let sample_rate = 48_000;
    let mut media = BTreeMap::new();
    let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 16).unwrap();

    let dry_track = import_audio_track(&mut editor, &mut media, "dry", impulse_samples());
    let mut hw_samples = vec![[0.0_f32; 2]; 512];
    hw_samples[0] = [0.5, 0.5];
    hw_samples[480] = [0.25, 0.25];
    let hw_track = import_audio_track(&mut editor, &mut media, "hw", hw_samples);

    // 10.0 ms at 48 kHz = 480 frames of hardware latency; dry_wet = 0.0 keeps
    // dry pass-through audible after the 480-frame startup latency window.
    let fx_state = encode_fx(&ExternalAudioEffectState {
        send: HardwareAudioPortRef::new("coreaudio:out-34", 1).unwrap(),
        return_port: HardwareAudioPortRef::new("coreaudio:in-56", 2).unwrap(),
        send_gain_db: 0.0,
        return_gain_db: 0.0,
        dry_wet: 0.0,
        hardware_latency_ms: 10.0,
        latency_compensation_enabled: true,
        feedback_guard_enabled: true,
    })
    .unwrap();

    let Created::Device(fx_id) = editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track: hw_track,
            before: None,
            state: fx_state,
        }))
        .unwrap()
    else {
        panic!("expected device");
    };

    let active_rev = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap(),
    );
    assert!(active_rev.has_active_external_hardware_devices());
    assert_eq!(active_rev.arrangement().main_latency_frames(), 480);

    // Capture parallel dry track and hardware-effect track independently:
    // - dry_track (0 latency) is PDC-delayed by exact 480 frames so its frame-0 impulse
    //   arrives at frame 480.
    // - hw_track is gated during its 480-frame declared startup window and passes audio
    //   from frame 480 onward, summing cleanly at frame 480 (0.5 + 0.25 = 0.75).
    let mut playback = SessionPlayback::new(Arc::clone(&active_rev)).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let ids = [
        crate::OutputCaptureId::Track(dry_track),
        crate::OutputCaptureId::Track(hw_track),
    ];
    let plan = playback.output_capture_plan(&ids, 512).unwrap();
    let mut main = vec![[0.0_f32; 2]; 512];
    let mut cap_dry = vec![[0.0_f32; 2]; 512];
    let mut cap_hw = vec![[0.0_f32; 2]; 512];
    {
        let mut views = [&mut cap_dry[..], &mut cap_hw[..]];
        let mut capture = crate::OutputCapture::new(&plan, &mut views);
        playback
            .render_with_capture(&mut main, &mut capture)
            .unwrap();
    }
    assert!(cap_dry[..480].iter().flatten().all(|&s| s == 0.0));
    assert!((cap_dry[480][0] - 0.5).abs() < 1e-5);
    assert!(cap_hw[..480].iter().flatten().all(|&s| s == 0.0));
    assert!((cap_hw[480][0] - 0.25).abs() < 1e-5);
    assert!(main[..480].iter().flatten().all(|&s| s == 0.0));
    assert!((main[480][0] - 0.75).abs() < 1e-5);
    assert!((main[480][1] - 0.75).abs() < 1e-5);

    // Powering off removes PDC latency and clears has_active_external_hardware_devices.
    editor
        .execute(Command::from(DeviceCommand::SetDeviceBypass {
            device: fx_id,
            bypassed: true,
        }))
        .unwrap();
    let bypassed_rev = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap(),
    );
    assert!(!bypassed_rev.has_active_external_hardware_devices());
    assert_eq!(bypassed_rev.arrangement().main_latency_frames(), 0);
    let rendered_bypassed = render_frames(bypassed_rev, 64);
    assert!((rendered_bypassed[0][0] - 1.0).abs() < 1e-5);
}

#[test]
fn external_hardware_instrument_and_bus_chains_report_active_state_and_pdc() {
    let sample_rate = 48_000;
    let mut media = BTreeMap::new();
    let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 16).unwrap();

    let _audio_track = import_audio_track(&mut editor, &mut media, "audio", impulse_samples());

    let Created::Track(midi_track) = editor
        .execute(Command::from(MidiCommand::AddMidiTrack {
            name: "ext synth".into(),
        }))
        .unwrap()
    else {
        panic!("expected midi track");
    };
    let inst_state = encode_inst(&ExternalInstrumentState {
        midi_out: HardwareMidiPortRef::new("coremidi:unavailable-synth", 4).unwrap(),
        program_change: Some(12),
        bank_msb: Some(2),
        bank_lsb: Some(3),
        audio_return: HardwareAudioPortRef::new("coreaudio:unavailable-in-78", 3).unwrap(),
        gain_db: 0.0,
        hardware_latency_ms: 5.0,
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

    let Created::Clip(clip) = editor
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track: midi_track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(1).unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected midi clip");
    };
    editor
        .execute(Command::from(MidiCommand::AddMidiNote {
            clip,
            pitch: 60,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(1).unwrap(),
            velocity: 100,
            channel: 0,
        }))
        .unwrap();

    let active_rev = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap(),
    );
    assert!(active_rev.has_active_external_hardware_devices());
    assert_eq!(active_rev.arrangement().main_latency_frames(), 240);
    let rendered = render_frames(active_rev, 300);
    assert!(rendered[..240].iter().flatten().all(|&s| s == 0.0));
    assert!((rendered[240][0] - 0.5).abs() < 1e-5);

    // Bypassing External Instrument clears active flag and PDC latency.
    editor
        .execute(Command::from(DeviceCommand::SetDeviceBypass {
            device: inst_id,
            bypassed: true,
        }))
        .unwrap();
    let bypassed_rev =
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap();
    assert!(!bypassed_rev.has_active_external_hardware_devices());
    assert_eq!(bypassed_rev.arrangement().main_latency_frames(), 0);

    // Active External Audio Effect on Return bus triggers active flag; bypassing clears it.
    let Created::ReturnTrack(ret_id) = editor
        .execute(Command::from(TrackCommand::AddReturnTrack {
            name: "hw rev".into(),
        }))
        .unwrap()
    else {
        panic!("expected return");
    };
    let fx_default = EXTERNAL_AUDIO_EFFECT_DEFINITION.default_state().unwrap();
    let Created::Device(ret_fx) = editor
        .execute(Command::from(DeviceCommand::InsertReturnDevice {
            return_track: ret_id,
            before: None,
            state: fx_default.clone(),
        }))
        .unwrap()
    else {
        panic!("expected return device");
    };
    let ret_active =
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap();
    assert!(ret_active.has_active_external_hardware_devices());
    editor
        .execute(Command::from(DeviceCommand::SetDeviceBypass {
            device: ret_fx,
            bypassed: true,
        }))
        .unwrap();
    let ret_bypassed =
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap();
    assert!(!ret_bypassed.has_active_external_hardware_devices());

    // Active External Audio Effect on Main chain triggers active flag; removing clears it.
    let Created::Device(main_fx) = editor
        .execute(Command::from(DeviceCommand::InsertMainDevice {
            before: None,
            state: fx_default,
        }))
        .unwrap()
    else {
        panic!("expected main device");
    };
    let main_active =
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap();
    assert!(main_active.has_active_external_hardware_devices());
    editor
        .execute(Command::from(DeviceCommand::RemoveDevice(main_fx)))
        .unwrap();
    let main_removed =
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap();
    assert!(!main_removed.has_active_external_hardware_devices());
}

#[test]
fn external_hardware_unavailable_ports_survive_snapshot_and_undo_redo() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();

    let Created::Track(track) = editor
        .execute(Command::from(MidiCommand::AddMidiTrack {
            name: "hardware".into(),
        }))
        .unwrap()
    else {
        panic!("expected midi track");
    };

    let inst_authored = ExternalInstrumentState {
        midi_out: HardwareMidiPortRef::new("coremidi:disconnected-prophet", 9).unwrap(),
        program_change: Some(64),
        bank_msb: Some(4),
        bank_lsb: Some(18),
        audio_return: HardwareAudioPortRef::new("coreaudio:disconnected-in-910", 4).unwrap(),
        gain_db: -1.5,
        hardware_latency_ms: 7.25,
        latency_compensation_enabled: true,
    };
    let fx_authored = ExternalAudioEffectState {
        send: HardwareAudioPortRef::new("coreaudio:disconnected-out-1112", 5).unwrap(),
        return_port: HardwareAudioPortRef::new("coreaudio:disconnected-in-1314", 6).unwrap(),
        send_gain_db: -2.0,
        return_gain_db: 1.5,
        dry_wet: 0.75,
        hardware_latency_ms: 14.0,
        latency_compensation_enabled: true,
        feedback_guard_enabled: true,
    };

    let Created::Device(inst_id) = editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track,
            state: encode_inst(&inst_authored).unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected instrument");
    };
    let Created::Device(fx_id) = editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track,
            before: None,
            state: encode_fx(&fx_authored).unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected effect");
    };

    // Snapshot round-trip preserves exact unavailable port IDs and settings.
    let snapshot = editor.project().snapshot();
    let restored = Project::from_snapshot(snapshot).unwrap();
    assert_eq!(
        decode_inst(restored.device(inst_id).unwrap().state()).unwrap(),
        inst_authored
    );
    assert_eq!(
        decode_fx(restored.device(fx_id).unwrap().state()).unwrap(),
        fx_authored
    );

    // Update FX state, then Undo and Redo -> unavailable ports survive every transition.
    let mut fx_updated = fx_authored.clone();
    fx_updated.dry_wet = 0.25;
    editor
        .execute(Command::from(DeviceCommand::ReplaceDeviceState {
            device: fx_id,
            state: encode_fx(&fx_updated).unwrap(),
        }))
        .unwrap();
    assert_eq!(
        decode_fx(editor.project().device(fx_id).unwrap().state()).unwrap(),
        fx_updated
    );

    assert!(editor.undo());
    assert_eq!(
        decode_fx(editor.project().device(fx_id).unwrap().state()).unwrap(),
        fx_authored
    );
    assert_eq!(
        decode_inst(editor.project().device(inst_id).unwrap().state()).unwrap(),
        inst_authored
    );

    assert!(editor.redo());
    assert_eq!(
        decode_fx(editor.project().device(fx_id).unwrap().state()).unwrap(),
        fx_updated
    );
}
