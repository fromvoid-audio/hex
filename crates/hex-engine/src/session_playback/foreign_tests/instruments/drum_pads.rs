//! Hosted channels use the pad's projected events, with one endpoint per channel.
use super::*;
use hex_project::{ClipCommand, MidiCommand, RoutingCommand, TrackCommand, TrackDeviceSlot};

fn beat(frame: u64) -> BeatTime {
    BeatTime::from_raw((frame << 32) / 24_000)
}

fn kit() -> (Editor, [ProcessorInstanceIdentity; 2], hex_project::ClipId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(rack) = editor
        .execute(
            TrackCommand::InsertTrackWithDevice {
                name: "kit".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: crate::default_native_device_state_for_class(
                    crate::NativeDeviceClass::Instrument,
                    hex_lattice_contract::DRUM_RACK_TYPE_ID,
                )
                .unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("rack")
    };
    let identities = [(36, 60), (38, 72)].map(|(receive_note, play_note)| {
        let Created::Track(pad) = editor
            .execute(
                TrackCommand::InsertDrumPad {
                    rack,
                    receive_note,
                    play_note,
                    name: format!("pad {receive_note}"),
                    state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("channel")
        };
        let device = editor.project().track(pad).unwrap().instrument().unwrap();
        ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(pad.value()), device.id().value())
            .unwrap()
    });
    let Created::Clip(arrangement) = editor
        .execute(
            MidiCommand::PlaceMidiClip {
                track: rack,
                start: BeatTime::ZERO,
                length: beat(512),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("clip")
    };
    let Created::Scene(scene) = editor
        .execute(
            ClipCommand::AddScene {
                name: "variation".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(session) = editor
        .execute(
            ClipCommand::CreateSessionMidiClip {
                track: rack,
                scene,
                name: "variation".into(),
                source_length: beat(512),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("session")
    };
    for (clip, shift) in [(arrangement, 0), (session, 32)] {
        for (pitch, start, length) in [(36, 0, 96), (38, 32, 128), (40, 64, 32)] {
            editor
                .execute(
                    MidiCommand::AddMidiNote {
                        clip,
                        start: beat(start + shift),
                        duration: beat(length),
                        pitch,
                        channel: 2,
                        velocity: 101,
                    }
                    .into(),
                )
                .unwrap();
        }
    }
    (editor, identities, session)
}

#[test]
fn arrangement_and_console_only_deliver_each_key_to_its_own_hosted_pad() {
    let (editor, [first, second], session) = kit();
    let revision = prepare_instruments(&editor, first, Some(second), true, 1).unwrap();
    assert_eq!(revision.arrangement().main_latency_frames(), 19);
    for console in [false, true] {
        for block in [1, 63, 128, 257] {
            let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
            if console {
                playback
                    .apply(SessionPlaybackCommand::LaunchClip {
                        clip: session,
                        quantization: crate::LaunchQuantization::Immediate,
                    })
                    .unwrap();
            }
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            let mut endpoint = MultiEndpoint {
                left: Some(first.device_id()),
                ..Default::default()
            };
            let mut output = [[0.0; 2]; 257];
            // Endpoints can render whole blocks in either order. The order
            // and the absolute sample offset within each endpoint are exact.
            let mut events = [Vec::new(), Vec::new()];
            for (index, frames) in output.chunks_mut(block).enumerate() {
                endpoint.render(&mut playback, frames).unwrap();
                for (id, offset, note) in endpoint.notes.drain(..) {
                    let channel = if id == first.device_id() {
                        0
                    } else {
                        assert_eq!(id, second.device_id());
                        1
                    };
                    events[channel].push((
                        index * block + offset + usize::from(note.frame),
                        note.pitch,
                        note.kind,
                    ));
                }
            }
            let shift = usize::from(console) * 32;
            assert_eq!(
                events,
                [
                    vec![(shift, 60, On), (shift + 96, 60, Off)],
                    vec![(shift + 32, 72, On), (shift + 160, 72, Off)],
                ],
                "console {console}, block {block}"
            );
            assert!(
                output
                    .iter()
                    .any(|frame| frame[0] != 0.0 && frame[1] != 0.0)
            );
        }
    }
}

#[test]
fn ordinary_routed_instrument_is_still_refused() {
    let (mut editor, first) = fixture();
    let source = editor.project().tracks()[0].id();
    let (destination, second) = add_second_synth(&mut editor);
    editor
        .execute(
            RoutingCommand::SetMidiSource {
                destination,
                source: Some(source),
            }
            .into(),
        )
        .unwrap();
    let revision = prepare_instruments(&editor, first, Some(second), true, 1).unwrap();
    assert!(matches!(
        SessionPlayback::new(revision),
        Err(SessionPlaybackError::MutableInstrumentDiagnostic(
            "routed vst3 instrument sources are unavailable"
        ))
    ));
}

#[test]
fn monitored_rack_targets_only_the_selected_hosted_pad_across_quanta() {
    use crate::{
        live_keyboard_runtime::ComputerKeyboardInput,
        playback::{Playback, PlaybackCommand},
    };
    let (editor, [first, second], _) = kit();
    let revision = prepare_instruments(&editor, first, Some(second), true, 1).unwrap();
    let project = editor.project();
    let rack = project.tracks()[0].id();
    for playing in [false, true] {
        let mut playback = Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
        let input = Arc::new(ComputerKeyboardInput::default().with_live_notes().unwrap());
        playback
            .prepare_computer_keyboard(project, rack, Arc::clone(&input))
            .unwrap();
        let queue = input.live_notes().unwrap();
        let activation = queue.current_activation_on_control().unwrap();
        if playing {
            playback.apply(PlaybackCommand::Play);
        }
        let mut endpoint = MultiEndpoint::default();
        let mut render = |count| {
            endpoint.notes.clear();
            playback
                .render_with_foreign_processors(
                    &mut vec![[0.; 2]; count],
                    None,
                    None,
                    None,
                    &mut endpoint,
                )
                .unwrap();
            assert!(queue.same_current_activation(activation));
            assert!(!input.is_cancelled() && !input.rejected());
            endpoint.notes.clone()
        };
        // At the first onset the arranged kick and the preview use the
        // same pitch but must have separate occurrence IDs and note offs.
        input
            .trigger_live_note_audition_on_control(&[(36, 110)], 16)
            .unwrap();
        let onset = render(5);
        assert_eq!(
            onset.len(),
            1 + usize::from(playing),
            "first pad, playing={playing}"
        );
        let preview = onset.iter().find(|(_, _, e)| e.value == 110).unwrap();
        assert_eq!(
            (preview.0, preview.2.pitch, preview.2.kind),
            (first.device_id(), 60, On)
        );
        let authored = onset
            .iter()
            .find(|(_, _, e)| e.value == 101)
            .map(|e| e.2.note_id);
        assert_ne!(authored, Some(preview.2.note_id));
        assert!(render(11).is_empty());
        let release = render(8);
        let [(device, _, off)] = release[..] else {
            panic!("preview must release exactly once")
        };
        assert_eq!(
            (device, off.kind, off.note_id),
            (first.device_id(), Off, preview.2.note_id)
        );
        input
            .trigger_live_note_audition_on_control(&[(38, 87)], 128)
            .unwrap();
        let second_on = render(8);
        let [(device, _, on)] = second_on[..] else {
            panic!("second pad onset")
        };
        assert_eq!(
            (device, on.kind, on.pitch, on.value),
            (second.device_id(), On, 72, 87)
        );
        input.cancel_live_note_audition_on_control();
        let rest = render(160);
        assert!(rest.iter().any(|(id, _, e)| *id == second.device_id()
            && e.kind == Off
            && e.note_id == on.note_id));
        assert_eq!(rest.len(), if playing { 4 } else { 1 });
        if playing {
            assert!(rest.iter().any(|(id, _, e)| *id == first.device_id()
                && e.kind == Off
                && Some(e.note_id) == authored));
        }
    }
}
