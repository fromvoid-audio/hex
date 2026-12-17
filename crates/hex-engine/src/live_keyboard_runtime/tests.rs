//! Unit, integration, clock, and pitch-domain tests for computer keyboard audition.
use super::*;
use crate::{
    PreparedRevision,
    playback::{Playback, PlaybackCommand},
};
use hex_project::{Command, Created, Editor, Project};
use std::collections::BTreeMap;

pub(super) fn fixture() -> (Project, TrackId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().expect("fixture instrument state"),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    (editor.project().clone(), track)
}
pub(super) fn prepared(project: &Project) -> Arc<PreparedRevision> {
    Arc::new(
        PreparedRevision::prepare(
            project,
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    )
}
pub(super) fn playback(
    project: &Project,
    track: TrackId,
    input: &Arc<ComputerKeyboardInput>,
) -> Playback {
    let mut playback = Playback::from_prepared(prepared(project));
    playback
        .prepare_computer_keyboard(project, track, Arc::clone(input))
        .unwrap();
    playback
}
#[test]
fn stopped_keyboard_pairs_cover_real_device_input_output_and_freeze_clocks() {
    let (project, track) = fixture();
    let mut editor = Editor::new(project, 16).unwrap();
    let state = crate::default_native_device_state(crate::DeviceTypeId::from_static("hex.utility"))
        .unwrap()
        .with_input_gain_millidb(6_000)
        .unwrap()
        .with_output_gain_millidb(-3_000)
        .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))
        .unwrap();
    let input = Arc::new(ComputerKeyboardInput::default());
    input.set_key(0, Some((60, 100, 1))).unwrap();
    let mut tested = playback(editor.project(), track, &input);
    let mut oracle = playback(editor.project(), track, &input);
    let mut actual = [[0.0; 2]; 512];
    let mut expected = actual;
    let mut calls = Vec::new();
    tested
        .render_with_node_signal_observer(
            &mut actual,
            Some(&mut |identity: crate::PostNodeIdentity,
                       phase: crate::NodeSignalPhase,
                       offset: usize,
                       frames: &[Frame]| {
                assert_eq!(
                    identity.owner,
                    hex_lattice::ProcessorChainOwner::Track(track.value())
                );
                calls.push((phase, offset, frames.to_vec()));
            }),
        )
        .unwrap();
    oracle.render(&mut expected).unwrap();
    assert_eq!(actual, expected);
    assert!(actual.iter().flatten().any(|sample| sample.abs() > 0.001));
    assert_eq!(calls.len(), 4);
    for (chunk, pair) in calls.chunks_exact(2).enumerate() {
        assert_eq!(
            (pair[0].0, pair[0].1),
            (crate::NodeSignalPhase::Input, chunk * 256)
        );
        assert_eq!(
            (pair[1].0, pair[1].1),
            (crate::NodeSignalPhase::Output, chunk * 256)
        );
        assert_eq!(pair[1].2, actual[chunk * 256..(chunk + 1) * 256]);
        assert_ne!(pair[0].2, pair[1].2);
    }
    assert_eq!((tested.position(), tested.performance_frame()), (0, 0));
    assert!(!tested.playing());
}
#[test]
fn computer_keyboard_stopped_polyphony_release_matches_independent_sine_pcm_and_freezes_transport()
{
    let (project, track) = fixture();
    let instrument = hex_devices::prepare_legacy_sine_instrument(48_000).unwrap();
    let a = instrument.prepare_note(60, 100).unwrap();
    let b = instrument.prepare_note(64, 80).unwrap();
    for partition in [1, 17, 127, 256] {
        let input = Arc::new(ComputerKeyboardInput::default());
        input.set_key(0, Some((60, 100, 1))).unwrap();
        input.set_key(1, Some((64, 80, 2))).unwrap();
        let mut playback = playback(&project, track, &input);
        let mut output = [[0.0; 2]; 512];
        for chunk in output.chunks_mut(partition) {
            playback.render(chunk).unwrap();
        }
        for (age, actual) in output.into_iter().enumerate() {
            let x = a.sample(age as u64, u64::MAX, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            let y = b.sample(age as u64, u64::MAX, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            assert_eq!(actual, [x[0] + y[0], x[1] + y[1]]);
        }
        input.set_key(0, None).unwrap();
        input.set_key(1, None).unwrap();
        let mut release = [[0.0; 2]; 3000];
        for chunk in release.chunks_mut(partition) {
            playback.render(chunk).unwrap();
        }
        for (offset, actual) in release.into_iter().enumerate() {
            let x = a.sample(
                512 + offset as u64,
                512,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            let y = b.sample(
                512 + offset as u64,
                512,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            assert_eq!(actual, [x[0] + y[0], x[1] + y[1]]);
        }
        assert!(!playback.playing());
        assert_eq!(playback.position(), 0);
        assert_eq!(playback.performance_frame(), 0);
    }
}
#[test]
fn controller_only_keyboard_publication_preserves_held_pcm_and_detaches_retired_lease() {
    let (project, track) = fixture();
    let revision = prepared(&project);
    let input = Arc::new(ComputerKeyboardInput::default());
    let oracle_input = Arc::new(ComputerKeyboardInput::default());
    for keys in [&input, &oracle_input] {
        keys.set_key(0, Some((60, 100, 1))).unwrap();
    }
    let mut old = Playback::from_prepared(Arc::clone(&revision));
    let mut oracle = Playback::from_prepared(Arc::clone(&revision));
    old.prepare_computer_keyboard(&project, track, Arc::clone(&input))
        .unwrap();
    oracle
        .prepare_computer_keyboard(&project, track, Arc::clone(&oracle_input))
        .unwrap();
    let mut actual = [[0.0; 2]; 257];
    let mut expected = actual;
    old.render(&mut actual).unwrap();
    oracle.render(&mut expected).unwrap();
    assert_eq!(actual, expected);
    let mut next = Playback::from_prepared(revision);
    next.prepare_computer_keyboard_for_controller_activation(&project, track, Arc::clone(&input))
        .unwrap();
    next.try_inherit_runtime_from(&mut old).unwrap();
    assert!(!input.is_cancelled());
    old.cancel_computer_keyboard();
    old.apply(PlaybackCommand::Stop);
    drop(old);
    assert!(
        !input.is_cancelled(),
        "retirement cannot cancel the adopted physical-key lease"
    );
    next.render(&mut actual).unwrap();
    oracle.render(&mut expected).unwrap();
    assert_eq!(
        actual, expected,
        "held notes keep their committed phase, envelope and age"
    );
    assert!(actual.iter().flatten().any(|sample| *sample != 0.0));
    input.set_key(0, None).unwrap();
    oracle_input.set_key(0, None).unwrap();
    next.render(&mut actual).unwrap();
    oracle.render(&mut expected).unwrap();
    assert_eq!(
        actual, expected,
        "the original physical key still sends its note off"
    );
}

#[test]
fn controller_keyboard_preservation_rejects_different_revision_and_never_revives_cancelled_input() {
    let (project, track) = fixture();
    let revision = prepared(&project);
    let input = Arc::new(ComputerKeyboardInput::default());
    input.set_key(0, Some((60, 100, 1))).unwrap();
    let mut old = Playback::from_prepared(Arc::clone(&revision));
    old.prepare_computer_keyboard(&project, track, Arc::clone(&input))
        .unwrap();
    old.render(&mut [[0.0; 2]; 64]).unwrap();
    let mut wrong = Playback::from_prepared(prepared(&project));
    wrong
        .prepare_computer_keyboard_for_controller_activation(&project, track, Arc::clone(&input))
        .unwrap();
    assert!(wrong.try_inherit_runtime_from(&mut old).is_err());
    assert!(
        !input.is_cancelled(),
        "rejection leaves the active owner untouched"
    );
    input.cancel();
    let mut cancelled = Playback::from_prepared(revision);
    cancelled
        .prepare_computer_keyboard_for_controller_activation(&project, track, Arc::clone(&input))
        .unwrap();
    cancelled.try_inherit_runtime_from(&mut old).unwrap();
    let mut silent = [[1.0; 2]; 64];
    cancelled.render(&mut silent).unwrap();
    assert_eq!(silent, [[0.0; 2]; 64]);
    assert!(input.is_cancelled());
}

#[test]
fn computer_keyboard_cancel_stop_and_bank_replacement_never_retrigger_old_held_keys() {
    let (project, track) = fixture();
    let input = Arc::new(ComputerKeyboardInput::default());
    input.set_key(0, Some((60, 100, 1))).unwrap();
    let mut old = playback(&project, track, &input);
    old.apply(PlaybackCommand::Play);
    old.render(&mut [[0.0; 2]; 256]).unwrap();
    assert!(!input.is_cancelled());
    let mut new = Playback::from_prepared(prepared(&project));
    new.try_inherit_runtime_from(&mut old).unwrap();
    assert!(
        input.is_cancelled(),
        "successful same-revision handoff must end the old lease"
    );
    let mut silent = [[1.0; 2]; 256];
    new.render(&mut silent).unwrap();
    assert_eq!(silent, [[0.0; 2]; 256]);
    let fresh = Arc::new(ComputerKeyboardInput::default());
    fresh.set_key(0, Some((60, 100, 1))).unwrap();
    new.prepare_computer_keyboard(&project, track, Arc::clone(&fresh))
        .unwrap();
    new.render(&mut silent).unwrap();
    assert!(silent.iter().flatten().any(|sample| sample.abs() > 1e-6));
    new.apply(PlaybackCommand::Stop);
    assert!(fresh.is_cancelled());
    new.render(&mut silent).unwrap();
    assert_eq!(silent, [[0.0; 2]; 256]);
    assert_eq!(new.position(), 0);
}
#[test]
fn output_keyboard_priority_stop_revokes_old_prefix_and_preserves_new_physical_epoch() {
    let (project, track) = fixture();
    let clock = Arc::new(KeyboardActivationClock::default());
    let input =
        Arc::new(ComputerKeyboardInput::with_output_activation(Arc::clone(&clock)).unwrap());
    input.set_key(0, Some((60, 100, 1))).unwrap();
    let mut actual = playback(&project, track, &input);
    let mut output = [[0.0; 2]; 64];
    actual.render(&mut output).unwrap();
    assert!(output.iter().flatten().any(|sample| sample.abs() > 1e-6));
    clock.revoke_reserved_prefix();
    actual.apply_priority_stop(&clock);
    actual.render(&mut output).unwrap();
    assert_eq!(output, [[0.0; 2]; 64]);
    assert!(!input.is_cancelled());

    // Reserve after Stop on control, then consume that older Stop on the callback.
    input.reactivate_on_control().unwrap();
    input.set_key(0, Some((60, 100, 2))).unwrap();
    actual.apply_priority_stop(&clock);
    actual.render(&mut output).unwrap();
    let oracle_input = Arc::new(ComputerKeyboardInput::default());
    oracle_input.set_key(0, Some((60, 100, 2))).unwrap();
    let mut oracle = playback(&project, track, &oracle_input);
    let mut expected = [[0.0; 2]; 64];
    oracle.render(&mut expected).unwrap();
    assert_eq!(
        output, expected,
        "fresh epoch must begin at its first sample"
    );

    clock.revoke_reserved_prefix();
    input.reactivate_on_control().unwrap();
    input.set_key(0, Some((64, 100, 3))).unwrap();
    clock.revoke_reserved_prefix();
    actual.apply_priority_stop(&clock);
    actual.render(&mut output).unwrap();
    assert_eq!(
        output, [[0.0; 2]; 64],
        "repeated Stop revokes all preceding epochs"
    );
    input.reactivate_on_control().unwrap();
    actual.apply(PlaybackCommand::Stop);
    assert!(
        input.is_cancelled(),
        "direct engine Stop remains terminal even for a bound root"
    );
    assert!(input.reactivate_on_control().is_err());
}

#[test]
fn output_keyboard_deferred_note_write_preserves_phase_but_new_epoch_cannot_reuse_old_words() {
    let (project, track) = fixture();
    let clock = Arc::new(KeyboardActivationClock::default());
    let input =
        Arc::new(ComputerKeyboardInput::with_output_activation(Arc::clone(&clock)).unwrap());
    let oracle_input = Arc::new(ComputerKeyboardInput::default());
    for input in [&input, &oracle_input] {
        input.set_key(0, Some((60, 100, 1))).unwrap();
    }
    let mut actual = playback(&project, track, &input);
    let mut oracle = playback(&project, track, &oracle_input);
    let mut output = [[0.0; 2]; 67];
    let mut expected = output;
    actual.render(&mut output).unwrap();
    oracle.render(&mut expected).unwrap();
    let after = input.begin_write().unwrap(); // deterministic paused sole control writer
    actual.render(&mut output).unwrap();
    oracle.render(&mut expected).unwrap();
    assert_eq!(
        output, expected,
        "deferred note write must not restart a held voice"
    );
    input
        .sequence
        .store(after, std::sync::atomic::Ordering::SeqCst);
    clock.revoke_reserved_prefix();
    input.reactivate_on_control().unwrap();
    let after = input.begin_write().unwrap();
    actual.render(&mut output).unwrap();
    assert_eq!(
        output, [[0.0; 2]; 67],
        "incomplete new activation cannot reuse old desired words"
    );
    input
        .sequence
        .store(after, std::sync::atomic::Ordering::SeqCst);
    input.cancel();
    assert!(input.reactivate_on_control().is_err());
    actual.render(&mut output).unwrap();
    assert_eq!(output, [[0.0; 2]; 67]);
}

#[test]
fn computer_keyboard_voice_pressure_rejects_held_press_until_new_press_without_sticking() {
    let (project, track) = fixture();
    let input = Arc::new(ComputerKeyboardInput::default());
    let release = ComputerKeyboardRuntime::prepare(&project, track, Arc::clone(&input))
        .unwrap()
        .release_frames;
    let mut playback = playback(&project, track, &input);
    for token in 1..=80 {
        input.set_key(0, Some((60, 100, token))).unwrap();
        playback.render(&mut [[0.0; 2]; 1]).unwrap();
    }
    assert!(input.rejected());
    let mut output = [[1.0; 2]; 256];
    // Voice pressure rejects this physical press, while already admitted
    // releases finish normally through the source instead of resetting it.
    for _ in 0..release.div_ceil(256) + 1 {
        playback.render(&mut output).unwrap();
    }
    assert_eq!(
        output, [[0.0; 2]; 256],
        "a held rejected press cannot start later"
    );
    input.set_key(0, None).unwrap();
    playback.render(&mut output).unwrap();
    input.set_key(0, Some((60, 100, 81))).unwrap();
    playback.render(&mut output).unwrap();
    assert!(
        output
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 0.000_001)
    );
    input.set_key(0, None).unwrap();
    for _ in 0..release.div_ceil(256) + 1 {
        playback.render(&mut output).unwrap();
    }
    assert_eq!(output, [[0.0; 2]; 256]);
}
#[test]
fn computer_keyboard_source_binding_refuses_mismatched_instrument_and_rate() {
    let (project, track) = fixture();
    let mut playback = Playback::from_prepared(prepared(&project));
    let mut snapshot = project.snapshot();
    snapshot.sample_rate = 44_100;
    assert!(
        playback
            .prepare_computer_keyboard(
                &Project::from_snapshot(snapshot).unwrap(),
                track,
                Arc::new(ComputerKeyboardInput::default())
            )
            .is_err()
    );
    let mut editor = Editor::new(project, 4).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::RemoveInstrument { track },
        ))
        .unwrap();
    assert!(
        playback
            .prepare_computer_keyboard(
                editor.project(),
                track,
                Arc::new(ComputerKeyboardInput::default())
            )
            .is_err()
    );
}
#[test]
fn computer_keyboard_invalid_payloads_and_cancelled_late_preparation_are_silent() {
    let (project, track) = fixture();
    let input = Arc::new(ComputerKeyboardInput::default());
    assert!(input.set_key(17, Some((60, 100, 1))).is_err());
    assert!(input.set_key(0, Some((60, 99, 1))).is_err());
    assert!(input.set_key(0, Some((60, 100, 0))).is_err());
    input.set_key(0, Some((60, 100, 1))).unwrap();
    input.cancel();
    let mut playback = playback(&project, track, &input);
    let mut output = [[1.0; 2]; 256];
    playback.render(&mut output).unwrap();
    assert_eq!(output, [[0.0; 2]; 256]);
}

#[cfg(test)]
mod integration_tests {
    use super::super::*;
    use crate::{
        PreparedRevision,
        playback::{Playback, PlaybackCommand},
    };
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
    use hex_project::{BeatTime, Command, Created, Editor, Project};
    use std::collections::BTreeMap;
    fn prepare(project: &Project) -> Arc<PreparedRevision> {
        Arc::new(
            PreparedRevision::prepare(
                project,
                &BTreeMap::new(),
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        )
    }
    #[test]
    fn computer_keyboard_graph_preparation_preserves_sounding_authored_note_history() {
        let (source, track) = super::tests::fixture();
        let mut editor = Editor::new(source, 16).unwrap();
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(2).unwrap(),
                pitch: 48,
                velocity: 80,
                channel: 0,
            }))
            .unwrap();
        let source = editor.project();
        let revision = prepare(source);
        let mut old = Playback::from_prepared(Arc::clone(&revision));
        let mut oracle = Playback::from_prepared(Arc::clone(&revision));
        for runtime in [&mut old, &mut oracle] {
            runtime.apply(PlaybackCommand::Play);
            runtime.render(&mut [[0.0; 2]; 257]).unwrap();
        }
        let mut candidate = Playback::from_prepared(revision);
        let input = Arc::new(ComputerKeyboardInput::default());
        candidate
            .prepare_computer_keyboard(source, track, Arc::clone(&input))
            .unwrap();
        candidate.try_inherit_runtime_from(&mut old).unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        let mut with_live = [[0.0; 2]; 256];
        let mut authored = with_live;
        candidate.render(&mut with_live).unwrap();
        oracle.render(&mut authored).unwrap();
        assert_ne!(with_live, authored);
        input.cancel();
        candidate.render(&mut with_live).unwrap();
        oracle.render(&mut authored).unwrap();
        assert_eq!(
            with_live, authored,
            "live cancellation must preserve the authored sounding note"
        );
        assert_eq!(
            (candidate.position(), candidate.performance_frame()),
            (769, 769)
        );
    }
    #[test]
    fn computer_keyboard_fader_applies_once_to_live_and_authored_notes() {
        let (project, track) = super::tests::fixture();
        let mut editor = Editor::new(project, 16).unwrap();
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(2).unwrap(),
                pitch: 48,
                velocity: 80,
                channel: 0,
            }))
            .unwrap();
        let mut snapshot = editor.project().snapshot();
        snapshot.tracks[0].gain = 0.25;
        let project = Project::from_snapshot(snapshot).unwrap();
        let instrument = hex_devices::prepare_legacy_sine_instrument(48000).unwrap();
        let live = instrument.prepare_note(60, 100).unwrap();
        let authored = instrument.prepare_note(48, 80).unwrap();
        for playing in [false, true] {
            let input = Arc::new(ComputerKeyboardInput::default());
            input.set_key(0, Some((60, 100, 1))).unwrap();
            let mut runtime = Playback::from_prepared(prepare(&project));
            runtime
                .prepare_computer_keyboard(&project, track, input)
                .unwrap();
            if playing {
                runtime.apply(PlaybackCommand::Play);
            }
            let mut output = [[0.0; 2]; 512];
            runtime.render(&mut output).unwrap();
            for (age, actual) in output.iter().enumerate() {
                let sample =
                    (live.sample(age as u64, u64::MAX, &hex_lattice::EMPTY_DEVICE_RESOURCES)[0]
                        + if playing {
                            authored.sample(age as u64, 48000, &hex_lattice::EMPTY_DEVICE_RESOURCES)
                                [0]
                        } else {
                            0.0
                        })
                        * 0.25;
                assert!(
                    (actual[0] - sample).abs() < 1e-6,
                    "playing={playing} age={age} actual={actual:?} expected={sample}"
                );
                assert!((actual[1] - sample).abs() < 1e-6);
            }
        }
    }
    #[test]
    fn computer_keyboard_silent_session_route_still_renders_live_notes() {
        let (project, track) = super::tests::fixture();
        let input = Arc::new(ComputerKeyboardInput::default());
        input.set_key(0, Some((60, 100, 1))).unwrap();
        let mut runtime = Playback::from_prepared(prepare(&project));
        runtime
            .prepare_computer_keyboard(&project, track, input)
            .unwrap();
        let mut groups = 0;
        assert_eq!(
            runtime.visit_candidate_groups(&mut |_, _, _| {
                groups += 1;
                Ok(())
            }),
            Err(crate::AudioStorageError::UnsupportedGraph)
        );
        assert_eq!(
            groups, 5,
            "only outer Playback locations may precede the live-input refusal"
        );
        runtime.apply(PlaybackCommand::Play);
        runtime
            .try_apply_action(crate::PlaybackAction::Session(
                crate::SessionPlaybackCommand::StopTrack {
                    track,
                    quantization: crate::LaunchQuantization::Immediate,
                },
            ))
            .unwrap();
        let mut output = [[0.0; 2]; 256];
        runtime.render(&mut output).unwrap();
        let instrument = hex_devices::prepare_legacy_sine_instrument(48000).unwrap();
        let note = instrument.prepare_note(60, 100).unwrap();
        for (age, actual) in output.iter().enumerate() {
            assert_eq!(
                *actual,
                note.sample(age as u64, u64::MAX, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            );
        }
        assert!(output.iter().flatten().any(|sample| sample.abs() > 1e-6));
    }
    #[test]
    fn computer_keyboard_stopped_live_audio_follows_typed_routing_and_one_suffix() {
        use hex_devices::utility::{UTILITY_DEFINITION, parameter};
        let (source, track) = super::tests::fixture();
        let mut editor = Editor::new(source, 16).unwrap();
        let state = UTILITY_DEFINITION
            .patch_parameter(
                &UTILITY_DEFINITION.default_state().unwrap(),
                parameter::INVERT_LEFT,
                ParameterValue::Bool(true),
            )
            .unwrap();
        for _ in 0..2 {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: state.clone(),
                }))
                .unwrap();
        }
        let mut snapshot = editor.project().snapshot();
        snapshot.tracks[0].instrument_position = Some(1);
        let mut editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 16).unwrap();
        let Created::Track(destination) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("bus")
        };
        editor
            .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
                source: hex_project::RoutingOwner::Track(track),
                destination,
                gain: 0.5,
            }))
            .unwrap();
        let source = editor.project();
        let mut playback = Playback::from_prepared(prepare(source));
        let input = Arc::new(ComputerKeyboardInput::default());
        input.set_key(0, Some((60, 100, 1))).unwrap();
        playback
            .prepare_computer_keyboard(source, track, input)
            .unwrap();
        let mut output = [[0.0; 2]; 512];
        playback.render(&mut output).unwrap();
        let instrument = hex_devices::prepare_legacy_sine_instrument(48_000).unwrap();
        let note = instrument.prepare_note(60, 100).unwrap();
        for (age, actual) in output.into_iter().enumerate() {
            let sample = note.sample(age as u64, u64::MAX, &hex_lattice::EMPTY_DEVICE_RESOURCES)[0];
            assert!(
                (actual[0] + sample * 1.5).abs() < 1e-6,
                "left at {age}: {actual:?} vs {sample}"
            );
            assert!((actual[1] - sample * 1.5).abs() < 1e-6);
        }
        assert_eq!((playback.position(), playback.performance_frame()), (0, 0));
    }
    #[test]
    fn computer_keyboard_mutable_operator_has_polyphony_and_bounded_release() {
        let (source, track) = super::tests::fixture();
        let metadata = &hex_devices::operator_state::OPERATOR_METADATA;
        let mut state = metadata.default_state().unwrap();
        state = metadata
            .patch_parameter(
                &state,
                ParameterId::from_static(78),
                ParameterValue::Float(0.4),
            )
            .unwrap();
        let mut editor = Editor::new(source, 8).unwrap();
        let device = editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device, state },
            ))
            .unwrap();
        let source = editor.project();
        let mut playback = Playback::from_prepared(prepare(source));
        let input = Arc::new(ComputerKeyboardInput::default());
        input.set_key(0, Some((60, 100, 1))).unwrap();
        input.set_key(1, Some((64, 80, 2))).unwrap();
        playback
            .prepare_computer_keyboard(source, track, Arc::clone(&input))
            .unwrap();
        let mut output = [[0.0; 2]; 256];
        playback.render(&mut output).unwrap();
        assert!(output.iter().flatten().any(|sample| sample.abs() > 1e-6));
        input.set_key(0, None).unwrap();
        input.set_key(1, None).unwrap();
        for _ in 0..2000 {
            playback.render(&mut output).unwrap();
        }
        assert_eq!(output, [[0.0; 2]; 256]);
        assert!(!input.rejected());
    }
}

#[cfg(test)]
mod clock_tests {
    use super::super::*;
    use crate::{
        MidiTiming, PreparedTempoMap,
        prepared_tempo::{
            AnchoredSessionTempoView, SessionBaseTimingView, SessionClockAnchor, SessionTimingView,
        },
    };
    use hex_lattice::NativeInstrumentClock;
    use hex_project::{BeatTime, Tempo, TempoMap, TempoPoint};
    #[test]
    fn computer_keyboard_musical_clock_uses_nonzero_performance_and_anchors_monitor_at_current_tempo()
     {
        let map = PreparedTempoMap::prepare(
            TempoMap::new(
                48_000,
                vec![
                    TempoPoint::new(BeatTime::ZERO, Tempo::new(120_000_000).unwrap()),
                    TempoPoint::new(
                        BeatTime::from_quarters(1).unwrap(),
                        Tempo::new(60_000_000).unwrap(),
                    ),
                    TempoPoint::new(
                        BeatTime::from_quarters(5).unwrap(),
                        Tempo::new(30_000_000).unwrap(),
                    ),
                ],
            )
            .unwrap(),
            48_000,
        )
        .unwrap();
        let performance = map
            .beat_to_frame(BeatTime::from_quarters(4).unwrap())
            .unwrap();
        let anchor = SessionClockAnchor {
            cut_frame: performance,
            old_beat: BeatTime::from_quarters(2).unwrap(),
            new_beat: BeatTime::from_quarters(4).unwrap(),
        };
        let timing = SessionTimingView::Anchored(AnchoredSessionTempoView::new(
            SessionBaseTimingView::Canonical(&map),
            anchor,
        ));
        let (project, track) = super::tests::fixture();
        let input = Arc::new(ComputerKeyboardInput::default());
        let mut runtime = ComputerKeyboardRuntime::prepare(&project, track, input).unwrap();
        runtime.begin_block();
        let clock = runtime.musical_clock(&timing, performance, true).unwrap();
        assert_eq!(clock.transport_is_running(), Some(true));
        assert_eq!(
            clock.performance_frame_at_offset(48_000),
            Some(performance + 48_000)
        );
        assert_eq!(
            clock.beat_at_offset(0),
            Some(BeatTime::from_quarters(2).unwrap().raw())
        );
        assert_eq!(
            clock.beat_at_offset(48_000),
            timing
                .frame_to_beat(performance + 48_000)
                .ok()
                .map(|beat| beat.raw())
        );
        let clock = runtime.musical_clock(&timing, performance, false).unwrap();
        assert_eq!(clock.transport_is_running(), Some(false));
        assert_eq!(clock.performance_frame_at_offset(0), None);
        assert_eq!(clock.performance_frame_at_offset(96_000), None);
        assert_eq!(
            clock.beat_at_offset(96_000),
            Some(BeatTime::from_quarters(4).unwrap().raw()),
            "stopped monitor stays at60bpm beyond future30bpm marker"
        );
        runtime.scratch_age = 48_000;
        let clock = runtime.musical_clock(&timing, performance, false).unwrap();
        assert_eq!(
            clock.beat_at_offset(0),
            Some(BeatTime::from_quarters(3).unwrap().raw())
        );
        runtime.rollback();
        runtime.begin_block();
        assert!(
            runtime.scratch_monitor_anchor.is_none(),
            "failed monitor block must not retain clock anchor"
        );
    }
}

#[cfg(test)]
mod pitch_domain_tests {
    use super::super::*;
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
    #[test]
    fn computer_keyboard_and_authored_track_admit_existing_sixty_second_operator_release() {
        let (source, track) = super::tests::fixture();
        let mut editor = hex_project::Editor::new(source, 4).unwrap();
        let metadata = &hex_devices::operator_state::OPERATOR_METADATA;
        let mut state = metadata.default_state().unwrap();
        for (id, value) in [(38, 60.0), (78, 0.2)] {
            state = metadata
                .patch_parameter(
                    &state,
                    ParameterId::from_static(id),
                    ParameterValue::Float(value),
                )
                .unwrap();
        }
        let device = editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        editor
            .execute(hex_project::Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device, state },
            ))
            .unwrap();
        let hex_project::Created::Clip(clip) = editor
            .execute(hex_project::Command::from(
                hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: hex_project::BeatTime::ZERO,
                    length: hex_project::BeatTime::from_quarters(1).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(hex_project::Command::from(
                hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: hex_project::BeatTime::ZERO,
                    duration: hex_project::BeatTime::from_quarters(1).unwrap(),
                    pitch: 60,
                    velocity: 100,
                    channel: 0,
                },
            ))
            .unwrap();
        let input = Arc::new(ComputerKeyboardInput::default());
        let keyboard = ComputerKeyboardRuntime::prepare(editor.project(), track, input).unwrap();
        assert!(keyboard.release_frames >= 48_000 * 60);
        assert!(keyboard.mutable.is_some());
        let revision = Arc::new(
            crate::PreparedRevision::prepare(
                editor.project(),
                &std::collections::BTreeMap::new(),
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mut playback = crate::SessionPlayback::new(revision).unwrap();
        playback.apply(crate::SessionPlaybackCommand::Play).unwrap();
        let mut pcm = [[0.0; 2]; 128];
        playback.render(&mut pcm).unwrap();
        assert!(pcm.iter().flatten().any(|sample| sample.abs() > 1.0e-6));
    }

    #[test]
    fn computer_keyboard_mutable_nyquist_note_is_silenced_and_audio_stays_usable() {
        let (source, track) = super::tests::fixture();
        let mut snapshot = source.snapshot();
        snapshot.sample_rate = 8000;
        let mut source =
            hex_project::Editor::new(hex_project::Project::from_snapshot(snapshot).unwrap(), 4)
                .unwrap();
        let metadata = &hex_devices::operator_state::OPERATOR_METADATA;
        let state = metadata
            .patch_parameter(
                &metadata.default_state().unwrap(),
                ParameterId::from_static(78),
                ParameterValue::Float(0.4),
            )
            .unwrap();
        let device = source
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        source
            .execute(hex_project::Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device, state },
            ))
            .unwrap();
        let revision = Arc::new(
            crate::PreparedRevision::prepare(
                source.project(),
                &std::collections::BTreeMap::new(),
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mut playback = crate::playback::Playback::from_prepared(revision);
        let input = Arc::new(ComputerKeyboardInput::default());
        input.set_key(0, Some((127, 100, 1))).unwrap();
        playback
            .prepare_computer_keyboard(source.project(), track, Arc::clone(&input))
            .unwrap();
        let mut frames = [[1.0; 2]; 256];
        playback.render(&mut frames).unwrap();
        // Every operator is above 4 kHz nyquist: silenced, not refused (Pulse #3957).
        assert!(!input.rejected());
        assert_eq!(frames, [[0.0; 2]; 256]);
        input.set_key(0, Some((60, 100, 2))).unwrap();
        playback.render(&mut frames).unwrap();
        assert!(frames.iter().flatten().any(|sample| sample.abs() > 1e-6));
    }
}

#[test]
fn duplicate_at_voice_limit_preserves_authored_audio_and_rejects_live_press() {
    use hex_project::{BeatTime, ClipCommand, MidiCommand};

    let (project, track) = fixture();
    let mut editor = Editor::new(project, 16).unwrap();
    let length = BeatTime::from_ratio(1, 16).unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    // The first chord's releases overlap the duplicate's 32 onsets.
    for pitch in 36..68 {
        editor
            .execute(Command::from(MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: length,
                pitch,
                velocity: 50,
                channel: 0,
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(ClipCommand::DuplicateClips(vec![clip])))
        .unwrap();
    let project = editor.project();
    let input = Arc::new(ComputerKeyboardInput::default());
    let mut selected = playback(project, track, &input);
    let mut authored = Playback::from_prepared(prepared(project));
    input.set_key(0, Some((72, 100, 1))).unwrap();
    for player in [&mut selected, &mut authored] {
        player.apply(PlaybackCommand::Play);
    }
    // Render across the join at frame 1500 (120 bpm, 48 kHz).
    for _ in 0..8 {
        let mut actual = [[0.0; 2]; 256];
        let mut expected = actual;
        selected.render(&mut actual).unwrap();
        authored.render(&mut expected).unwrap();
        assert!(expected.iter().flatten().any(|sample| sample.abs() > 1e-6));
        assert_eq!(actual, expected);
    }
    assert!(input.rejected());
}
