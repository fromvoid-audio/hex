use super::*;
use crate::MidiSpanBuffer;
use hex_project::{BeatTime, Command, Created, Editor, SessionCellContentSnapshot};

fn beat(value: u64) -> BeatTime {
    BeatTime::from_quarters(value).unwrap()
}
fn fixture() -> (Editor, [TrackId; 3], ClipId, ClipId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut tracks = Vec::new();
    for _ in 0..3 {
        let Created::Track(track) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "track".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().expect("fixture instrument state"),
                },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        tracks.push(track);
    }
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene");
    };
    let mut clips = Vec::new();
    for (track, pitch) in [(tracks[0], 60), (tracks[1], 84)] {
        let Created::SessionClip(clip) = editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionMidiClip {
                    track,
                    scene,
                    name: "clip".into(),
                    source_length: beat(4),
                },
            ))
            .unwrap()
        else {
            panic!("clip");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: beat(1),
                pitch,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
        clips.push(clip);
    }
    (
        editor,
        [tracks[0], tracks[1], tracks[2]],
        clips[0],
        clips[1],
    )
}
fn pcm(inventory: &PreparedSessionInventory, clip: &PreparedSessionMidiClip) -> Vec<[f32; 2]> {
    let mut output = vec![[0.0; 2]; 64];
    clip.instrument_template()
        .render(
            BeatTime::ZERO,
            inventory.timing(),
            inventory.sine_table(),
            0,
            &mut output,
            &mut MidiSpanBuffer::default(),
        )
        .unwrap();
    output
}

#[test]
fn routed_session_templates_use_destination_instruments_and_keep_source_occurrences_isolated() {
    let (mut editor, [source, a, b], source_clip, hidden_local) = fixture();
    for pitch in [85, 86] {
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip: hidden_local,
                start: BeatTime::ZERO,
                duration: beat(1),
                pitch,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
    }
    let table = Arc::new(SineTable::new());
    let reference =
        PreparedSessionInventory::prepare(editor.project(), Arc::clone(&table), None).unwrap();
    let expected = pcm(&reference, reference.midi_clip(source_clip).unwrap());
    assert!(expected.iter().any(|frame| frame[0] != 0.0));
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::RemoveInstrument { track: source },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetMidiSource {
            destination: a,
            source: Some(source),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetMidiSource {
            destination: b,
            source: Some(a),
        }))
        .unwrap();
    let prepared =
        PreparedSessionInventory::prepare(editor.project(), Arc::clone(&table), None).unwrap();
    let admitted = prepared
        .prepare_section_admission(prepared.source_admission_max_micro_bpm + 1, usize::MAX)
        .unwrap()
        .unwrap();
    // The muted origin contributes no voices. Each receiving instrument owns
    // the work of its actual routed source at the newly admitted rate.
    assert_eq!(admitted.track_voice_envelope(source), 0);
    let effective = EffectiveSessionMidi::new(&prepared, Some(&admitted));
    for track in [a, b] {
        let voices = effective
            .midi_clip_for_track(source_clip, track)
            .unwrap()
            .work()
            .active_voices;
        assert!(voices > 0);
        assert_eq!(admitted.track_voice_envelope(track), voices);
    }
    // Canonical inventory retains the hidden local clip for the Session UI.
    assert_eq!(prepared.midi_clips().len(), 2);
    assert_eq!(prepared.midi_clip(hidden_local).unwrap().track, a);
    assert!(prepared.midi_clip_for_track(hidden_local, a).is_none());
    let activity: Vec<_> = prepared
        .activity_midi_clips()
        .map(|clip| (clip.id, clip.track))
        .collect();
    assert_eq!(
        activity,
        [(source_clip, source), (source_clip, a), (source_clip, b)]
    );
    let destination_work = prepared
        .tracks()
        .iter()
        .find(|track| track.id == a)
        .unwrap()
        .work;
    assert_eq!(
        destination_work,
        prepared.midi_clip_for_track(source_clip, a).unwrap().work
    );
    assert!(
        destination_work.active_voices
            < prepared.midi_clip(hidden_local).unwrap().work.active_voices
    );
    assert!(
        pcm(&prepared, prepared.midi_clip(source_clip).unwrap())
            .iter()
            .all(|frame| *frame == [0.0; 2])
    );
    for destination in [a, b] {
        let routed = prepared
            .midi_clip_for_track(source_clip, destination)
            .unwrap();
        assert!(routed.instrument_enabled());
        assert_eq!(routed.track, destination);
        assert_eq!(routed.id, source_clip);
        assert_eq!(
            routed.instrument_id,
            editor
                .project()
                .track(destination)
                .unwrap()
                .instrument()
                .map(|device| device.id())
        );
        assert_eq!(pcm(&prepared, routed), expected);
        let mut spans = MidiSpanBuffer::default();
        routed
            .instrument_template()
            .query(BeatTime::ZERO, prepared.timing(), 0, 64, &mut spans)
            .unwrap();
        assert_eq!(spans.len(), 1);
        let span = spans.spans().next().unwrap();
        assert_eq!(
            (span.track, span.clip, span.pitch),
            (destination, source_clip, 60)
        );
    }
    let revision = crate::PreparedRevision::prepare(
        editor.project(),
        &std::collections::BTreeMap::new(),
        Arc::clone(&table),
        None,
    )
    .unwrap();
    let observation = crate::PreparedPlaybackObservation::prepare_on_control(&revision).unwrap();
    let activity = observation.activity();
    for track in [source, a, b] {
        assert_eq!(
            activity.session_midi_clip(track, source_clip.value()),
            Some(source_clip)
        );
        let owner = crate::SessionPlaybackOwner::Session { clip: source_clip };
        let origin = Some(crate::SessionMidiOrigin::launch(BeatTime::ZERO));
        let mut spans = MidiSpanBuffer::default();
        let projected = activity
            .gate_activity(track, owner, origin, None, (1, 1), &mut spans)
            .unwrap();
        assert_eq!(
            projected,
            revision
                .gate_activity(track, owner, origin, None, (1, 1), &mut spans)
                .unwrap()
        );
        if track == a || track == b {
            assert_eq!(projected.1[60], 100);
        }
        assert_eq!(
            activity
                .gate_keys(track, owner, origin, None, (1, 1), &mut spans)
                .unwrap(),
            revision
                .midi_gate_keys(track, owner, origin, None, (1, 1), &mut spans)
                .unwrap()
        );
    }
    assert!(
        activity
            .session_midi_clip(a, hidden_local.value())
            .is_none()
    );
    let reused =
        PreparedSessionInventory::prepare(editor.project(), Arc::clone(&table), Some(&prepared))
            .unwrap();
    assert!(std::ptr::eq(
        prepared
            .midi_clip_for_track(source_clip, a)
            .unwrap()
            .source_template(),
        reused
            .midi_clip_for_track(source_clip, a)
            .unwrap()
            .source_template()
    ));
    assert!(std::ptr::eq(
        prepared
            .midi_clip_for_track(source_clip, a)
            .unwrap()
            .instrument_template(),
        reused
            .midi_clip_for_track(source_clip, a)
            .unwrap()
            .instrument_template()
    ));
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetMidiSource {
            destination: a,
            source: None,
        }))
        .unwrap();
    let restored =
        PreparedSessionInventory::prepare(editor.project(), table, Some(&reused)).unwrap();
    assert!(restored.midi_clip_for_track(hidden_local, a).is_some());
    assert!(restored.midi_clip_for_track(source_clip, a).is_none());
    let activity: Vec<_> = restored
        .activity_midi_clips()
        .map(|clip| (clip.id, clip.track))
        .collect();
    assert_eq!(
        activity,
        [(source_clip, source), (hidden_local, a), (hidden_local, b)]
    );
    // B now resolves to A's local notes when its upstream route is cleared.
    let mut spans = MidiSpanBuffer::default();
    restored
        .midi_clip_for_track(hidden_local, b)
        .unwrap()
        .instrument_template()
        .query(BeatTime::ZERO, restored.timing(), 0, 64, &mut spans)
        .unwrap();
    assert_eq!(spans.spans().next().unwrap().pitch, 84);
}

#[test]
fn routed_session_fanout_admits_exact_weighted_note_limit_before_reserving_templates() {
    let (mut editor, [source, a, _b], _, _) = fixture();
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetMidiSource {
            destination: a,
            source: Some(source),
        }))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    // Remove destination-local notes: the weighted cost is two copies of root notes.
    let SessionCellContentSnapshot::Midi(local) = &mut snapshot.session.cells[1].content else {
        panic!("local");
    };
    local.source.notes.clear();
    let next_id = snapshot.next_id;
    let count = hex_project::midi_note_capacity() / 2;
    let SessionCellContentSnapshot::Midi(root) = &mut snapshot.session.cells[0].content else {
        panic!("root");
    };
    let template = root.source.notes[0].clone();
    root.source.notes = (0..count)
        .map(|index| {
            let mut note = template.clone();
            note.id = next_id + index as u64;
            note.start_raw = beat(index as u64).raw();
            note
        })
        .collect();
    root.source.source_length_raw = beat(count as u64 + 2).raw();
    root.source.loop_end_raw = root.source.source_length_raw;
    snapshot.next_id = next_id + count as u64;
    let at_limit = Project::from_snapshot(snapshot.clone()).unwrap();
    assert_eq!(
        RoutedMidiPlan::prepare(&at_limit).unwrap().template_count,
        1
    );
    let id = snapshot.next_id;
    snapshot.next_id += 1;
    let SessionCellContentSnapshot::Midi(root) = &mut snapshot.session.cells[0].content else {
        panic!("root");
    };
    let mut extra = template;
    extra.id = id;
    extra.start_raw = beat(count as u64).raw();
    root.source.notes.push(extra);
    let over_limit = Project::from_snapshot(snapshot).unwrap();
    assert!(matches!(
        PreparedSessionInventory::prepare(&over_limit, Arc::new(SineTable::new()), None),
        Err(crate::Invalid("routed Session MIDI note key limit reached"))
    ));
}

mod volume;

#[test]
fn reversed_launch_keeps_the_source_note_and_plays_the_reflected_gate() {
    use hex_project::{ClipCommand as C, MidiCommand as M};
    for looping in [false, true] {
        let length = beat(if looping { 8 } else { 4 });
        let (mut editor, [_, _, track], _, _) = fixture();
        let scene = editor.project().scenes()[0].id();
        let Created::Clip(clip) = editor
            .execute(
                M::PlaceMidiClip {
                    track,
                    start: beat(0),
                    length,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(
                M::SetMidiClipSource {
                    clip,
                    source_length: beat(4),
                    source_start: beat(0),
                    loop_start: beat(0),
                    loop_end: beat(4),
                    looping,
                    length,
                }
                .into(),
            )
            .unwrap();
        editor
            .execute(
                M::AddMidiNote {
                    clip,
                    start: beat(3),
                    duration: beat(1),
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }
                .into(),
            )
            .unwrap();
        editor.execute(C::ReverseClips(vec![clip]).into()).unwrap();
        let Created::SessionClip(id) = editor
            .execute(
                C::CopyArrangementMidiToSession {
                    source: clip,
                    scene,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("cell")
        };
        let canonical = editor.project().session_midi_clip(id).unwrap();
        assert_eq!(canonical.source().notes()[0].start(), beat(3));
        assert_eq!(
            canonical.launch_note_count().unwrap(),
            if looping { 2 } else { 1 }
        );
        let phase = |n| canonical.launch_source_phase(beat(n));
        assert_eq!(phase(0), Some(BeatTime::from_raw(beat(4).raw() - 1)));
        assert_eq!(phase(3), Some(BeatTime::from_raw(beat(1).raw() - 1)));
        assert_eq!(phase(4), if looping { phase(0) } else { None });
        let inventory =
            PreparedSessionInventory::prepare(editor.project(), Arc::new(SineTable::new()), None)
                .unwrap();
        let cell = inventory.midi_clip(id).unwrap();
        assert_eq!(
            cell.source_template()
                .earliest_elapsed_for_source(phase(0).unwrap())
                .unwrap(),
            Some(beat(0)),
            "cue the original source through its reflected window"
        );
        let audible = |n| {
            let mut out = [[0.; 2]; 64];
            cell.instrument_template()
                .render(
                    BeatTime::ZERO,
                    inventory.timing(),
                    inventory.sine_table(),
                    editor.project().tempo_map().beat_to_frame(beat(n)).unwrap(),
                    &mut out,
                    &mut MidiSpanBuffer::default(),
                )
                .unwrap();
            out.iter().any(|f| f[0] != 0.)
        };
        assert!(audible(0));
        assert!(!audible(3));
        assert_eq!(audible(4), looping);
        assert_eq!(audible(8), looping);
    }
}
