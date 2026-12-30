//! Actual callback publication preserves a held keyboard during controller activation.
use allocation_counter::measure;
use hex_audio::prepared::{self, PublicationPolicy};
use hex_devices::SineTable;
use hex_engine::{
    NativeDeviceClass, PreparedRevision, live_expression::LiveExpressionInput, playback::Playback,
};
use hex_lattice_contract::DeviceTypeId;
use hex_live_input::ComputerKeyboardInput;
use hex_project::{Command, Created, Editor, Project};
use std::{collections::BTreeMap, error::Error, sync::Arc};

#[test]
fn held_keyboard_controller_publication_note_off_and_retirement_have_zero_callback_allocations()
-> Result<(), Box<dyn Error>> {
    let mut editor = Editor::new(Project::new(48_000)?, 8)?;
    let Created::Track(track) = editor.execute(Command::from(
        hex_project::TrackCommand::InsertTrackWithDevice {
            name: "vector keyboard".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::test_instrument_state()?,
        },
    ))?
    else {
        return Err("track missing".into());
    };
    let instrument = editor
        .project()
        .track(track)
        .and_then(|track| track.instrument())
        .ok_or("instrument missing")?
        .id();
    let state = hex_engine::default_native_device_state_for_class(
        NativeDeviceClass::Instrument,
        DeviceTypeId::from_static("hex.instrument.operator"),
    )?;
    editor.execute(Command::from(
        hex_project::DeviceCommand::ReplaceDeviceState {
            device: instrument,
            state,
        },
    ))?;
    let revision = Arc::new(PreparedRevision::prepare(
        editor.project(),
        &BTreeMap::new(),
        Arc::new(SineTable::new()),
        None,
    )?);
    let keys = Arc::new(ComputerKeyboardInput::default());
    let oracle_keys = Arc::new(ComputerKeyboardInput::default());
    for input in [&keys, &oracle_keys] {
        input.set_key(0, Some((60, 100, 1)))?;
    }
    let mut playback = Playback::try_from_prepared_with_session(Arc::clone(&revision))?;
    playback.prepare_computer_keyboard(editor.project(), track, Arc::clone(&keys))?;
    let mut oracle = Playback::try_from_prepared_with_session(Arc::clone(&revision))?;
    oracle.prepare_computer_keyboard(editor.project(), track, Arc::clone(&oracle_keys))?;
    let controllers = Arc::new(LiveExpressionInput::new(0, track, instrument));
    let (mut control, mut callback) = prepared::channel(48_000)?;
    control
        .publish_with_policy_and_context_generation(playback, PublicationPolicy::InheritRuntime, 0)
        .map_err(|error| error.reason)?;
    let mut actual = [[0.0; 2]; 257];
    let mut expected = actual;
    for step in 0..4 {
        if step == 1 {
            let mut candidate = Playback::try_from_prepared_with_session(Arc::clone(&revision))?;
            candidate.prepare_live_expression(editor.project(), Arc::clone(&controllers))?;
            candidate.prepare_computer_keyboard_for_controller_activation(
                editor.project(),
                track,
                Arc::clone(&keys),
            )?;
            control
                .publish_with_policy_and_context_generation(
                    candidate,
                    PublicationPolicy::InheritRuntime,
                    0,
                )
                .map_err(|error| error.reason)?;
            // Independent uninterrupted engine oracle: attach on control, keeping
            // its live keyboard history in place instead of publishing a graph.
            oracle.prepare_live_expression(editor.project(), Arc::clone(&controllers))?;
        } else if step == 2 {
            keys.set_key(0, None)?;
            oracle_keys.set_key(0, None)?;
        } else if step == 3 {
            keys.cancel();
            oracle_keys.cancel();
        }
        oracle.render(&mut expected)?;
        let mut rendered = None;
        let counts = measure(|| {
            callback.begin_block();
            rendered = Some(callback.render(&mut actual));
        });
        rendered.ok_or("callback did not render")??;
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0),
            "step {step}"
        );
        assert_eq!(
            actual, expected,
            "held phase/envelope and original physical-key note off must survive controller publication"
        );
        if step < 3 {
            assert!(
                !keys.is_cancelled(),
                "successful controller activation must retain the keyboard lease"
            );
            assert!(actual.iter().flatten().any(|sample| *sample != 0.0));
        }
        control.reclaim(); // old graph destruction belongs to control
        if step < 3 {
            assert!(
                !keys.is_cancelled(),
                "retirement cannot cancel the new owner"
            );
        }
    }
    control.request_shutdown();
    let mut rendered = None;
    let counts = measure(|| {
        callback.begin_block();
        rendered = Some(callback.render(&mut actual));
    });
    rendered.ok_or("shutdown did not render")??;
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
    control.reclaim();
    Ok(())
}

#[test]
fn live_audition_trigger_expiry_and_hardware_release_are_allocation_free()
-> Result<(), Box<dyn Error>> {
    use hex_live_input::LiveNoteEvent;

    let mut editor = Editor::new(Project::new(48_000)?, 8)?;
    let Created::Track(track) = editor.execute(Command::from(
        hex_project::TrackCommand::InsertTrackWithDevice {
            name: "audition".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::test_instrument_state()?,
        },
    ))?
    else {
        return Err("track missing".into());
    };
    let revision = Arc::new(PreparedRevision::prepare(
        editor.project(),
        &BTreeMap::new(),
        Arc::new(SineTable::new()),
        None,
    )?);
    let root = Arc::new(ComputerKeyboardInput::default().with_live_notes()?);
    let activation = root.begin_live_notes_activation_on_control()?;
    let hardware = root.live_notes().ok_or("hardware queue missing")?;
    let mut playback = Playback::try_from_prepared_with_session(revision)?;
    playback.prepare_computer_keyboard(editor.project(), track, Arc::clone(&root))?;
    let (mut control, mut callback) = prepared::channel(48_000)?;
    control
        .publish_with_policy_and_context_generation(playback, PublicationPolicy::InheritRuntime, 0)
        .map_err(|error| error.reason)?;

    hardware
        .publish(
            activation,
            LiveNoteEvent::NoteOn {
                channel: 1,
                pitch: 60,
                velocity: 37,
            },
        )
        .map_err(|_| "could not publish hardware onset")?;
    root.trigger_live_note_audition_on_control(&[(60, 93)], 64)?;
    let mut frames = [[0.0; 2]; 64];
    for step in 0..3 {
        if step == 2 {
            hardware
                .publish(
                    activation,
                    LiveNoteEvent::NoteOff {
                        channel: 1,
                        pitch: 60,
                        velocity: 0,
                    },
                )
                .map_err(|_| "could not publish hardware release")?;
        }
        let mut rendered = None;
        let counts = measure(|| {
            callback.begin_block();
            rendered = Some(callback.render(&mut frames));
        });
        rendered.ok_or("callback did not render")??;
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0),
            "audition step {step}"
        );
        assert!(frames.iter().flatten().any(|sample| *sample != 0.0));
        assert!(hardware.same_current_activation(activation));
    }
    control.reclaim();
    Ok(())
}

#[test]
fn playing_keyboard_selection_and_retirement_allocate_nothing() -> Result<(), Box<dyn Error>> {
    check_keyboard_selection(true)
}

#[test]
fn stopped_keyboard_selection_and_retirement_allocate_nothing() -> Result<(), Box<dyn Error>> {
    check_keyboard_selection(false)
}

fn check_keyboard_selection(playing: bool) -> Result<(), Box<dyn Error>> {
    switch_keyboard(playing, None)?;
    let center = switch_keyboard(playing, Some(0))?;
    let bent = switch_keyboard(playing, Some(8191))?;
    assert_ne!(center, bent, "Vector must receive the paired pitch bend");
    Ok(())
}

fn switch_keyboard(playing: bool, bend: Option<i16>) -> Result<[[f32; 2]; 128], Box<dyn Error>> {
    use hex_engine::playback::PlaybackCommand;

    let mut editor = Editor::new(Project::new(44_100)?, 8)?;
    let mut tracks = Vec::new();
    let destination = if bend.is_some() {
        hex_engine::default_native_device_state_for_class(
            NativeDeviceClass::Instrument,
            DeviceTypeId::from_static("hex.instrument.operator"),
        )?
    } else {
        hex_project::test_instrument_state()?
    };
    for (name, state) in [
        ("keys", hex_project::test_instrument_state()?),
        ("pad", destination),
    ] {
        let Created::Track(track) = editor.execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: name.into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state,
            },
        ))?
        else {
            return Err("missing instrument".into());
        };
        tracks.push(track);
    }
    let revision = Arc::new(PreparedRevision::prepare(
        editor.project(),
        &BTreeMap::new(),
        Arc::new(SineTable::new()),
        None,
    )?);
    let make = || Playback::try_from_prepared_with_session(Arc::clone(&revision));
    let (mut control, mut callback) = prepared::channel(44_100)?;
    control
        .publish_with_policy_and_context_generation(make()?, PublicationPolicy::InheritRuntime, 1)
        .map_err(|error| error.reason)?;
    let mut output = [[0.0; 2]; 128];
    callback.begin_block();
    callback.render(&mut output)?;
    if playing {
        control.command(PlaybackCommand::Play).map_err(|_| "play")?;
    }
    callback.begin_block();
    callback.render(&mut output)?;
    let mut previous: Option<Arc<ComputerKeyboardInput>> = None;
    for (i, track) in tracks.into_iter().enumerate() {
        let mut next = make()?;
        let keys = if let Some(bend) = bend.filter(|_| i == 1) {
            let keys = Arc::new(
                ComputerKeyboardInput::with_output_activation(Arc::default())?.with_live_notes()?,
            );
            let instrument = editor
                .project()
                .track(track)
                .and_then(|track| track.instrument())
                .ok_or("missing Vector")?;
            let paired = Arc::new(LiveExpressionInput::new(1, track, instrument.id()));
            paired.publish(
                hex_engine::live_expression::Snapshot::new(0, bend, 0).ok_or("invalid bend")?,
            );
            next.prepare_computer_keyboard(editor.project(), track, Arc::clone(&keys))?;
            next.prepare_live_expression(editor.project(), paired)?;
            let notes = keys.live_notes().ok_or("missing hardware notes")?;
            notes
                .publish(
                    keys.begin_live_notes_activation_on_control()?,
                    hex_live_input::LiveNoteEvent::NoteOn {
                        channel: 1,
                        pitch: 60,
                        velocity: 100,
                    },
                )
                .map_err(|_| "note refused")?;
            keys
        } else {
            let keys = Arc::new(ComputerKeyboardInput::default());
            next.prepare_computer_keyboard(editor.project(), track, Arc::clone(&keys))?;
            if i == 1 {
                keys.set_key(0, Some((60, 100, 1)))?;
            }
            keys
        };
        next.request_keyboard_selection();
        control
            .publish_with_policy_and_context_generation(next, PublicationPolicy::InheritRuntime, 1)
            .map_err(|error| error.reason)?;
        let mut result = None;
        let counts = measure(|| {
            callback.begin_block();
            result = Some(callback.render(&mut output));
        });
        result.ok_or("missing render")??;
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
        control.reclaim();
        assert!(!keys.is_cancelled());
        if let Some(old) = previous.replace(keys) {
            assert!(old.is_cancelled());
        }
        assert_eq!(
            control
                .status
                .playing
                .load(std::sync::atomic::Ordering::Acquire),
            playing
        );
        assert_eq!(output.iter().flatten().any(|s| *s != 0.0), i == 1);
    }
    Ok(output)
}

#[test]
fn rack_pad_preview_switch_and_release_use_only_prepared_storage() -> Result<(), Box<dyn Error>> {
    use hex_project::{TrackCommand, TrackDeviceSlot};
    let mut editor = Editor::new(Project::new(44_100)?, 8)?;
    let Created::Track(rack) = editor.execute(
        TrackCommand::InsertTrackWithDevice {
            name: "kit".into(),
            before_track: None,
            slot: TrackDeviceSlot::Instrument,
            state: hex_engine::default_native_device_state_for_class(
                NativeDeviceClass::Instrument,
                hex_lattice_contract::DRUM_RACK_TYPE_ID,
            )?,
        }
        .into(),
    )?
    else {
        return Err("missing rack".into());
    };
    for key in [36, 38] {
        editor.execute(
            TrackCommand::InsertDrumPad {
                rack,
                receive_note: key,
                play_note: key + 24,
                name: "channel".into(),
                state: hex_engine::default_native_device_state_for_class(
                    NativeDeviceClass::Instrument,
                    DeviceTypeId::from_static("hex.instrument.operator"),
                )?,
            }
            .into(),
        )?;
    }
    let revision = Arc::new(PreparedRevision::prepare(
        editor.project(),
        &BTreeMap::new(),
        Arc::new(SineTable::new()),
        None,
    )?);
    let input = Arc::new(ComputerKeyboardInput::default().with_live_notes()?);
    let mut playback = Playback::try_from_prepared_with_session(revision)?;
    playback.prepare_computer_keyboard(editor.project(), rack, Arc::clone(&input))?;
    let (mut control, mut callback) = prepared::channel(44_100)?;
    control.publish(playback).map_err(|error| error.reason)?;
    for key in [Some(36), Some(38), Some(38), None] {
        if let Some(key) = key {
            input.trigger_live_note_audition_on_control(&[(key, 110)], 512)?;
        } else {
            input.cancel_live_note_audition_on_control();
        }
        let mut frames = [[0.0; 2]; 128];
        let counts = measure(|| {
            callback.begin_block();
            callback.render(&mut frames).unwrap();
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
        assert!(frames.iter().flatten().any(|sample| sample.abs() > 1e-6));
        assert!(!input.is_cancelled() && !input.rejected());
    }
    control.reclaim();
    Ok(())
}
