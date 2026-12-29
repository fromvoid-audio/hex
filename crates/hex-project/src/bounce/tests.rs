use super::*;
use crate::{BeatTime, TrackDeviceSlot, test_instrument_state};

#[test]
fn retained_receiver_adoption_keeps_source_devices_and_peer_while_replacing_material() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(receiver) = editor
        .execute(Command::from(crate::TrackCommand::InsertTrackWithDevice {
            name: "receiver".into(),
            before_track: None,
            slot: TrackDeviceSlot::Instrument,
            state: test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("receiver")
    };
    let instrument = editor
        .project()
        .track(receiver)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    for before in [Some(instrument), None] {
        editor
            .execute(Command::from(crate::DeviceCommand::InsertDevice {
                track: receiver,
                before,
                state: test_instrument_state().unwrap(),
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(crate::TrackCommand::Gain {
            track: receiver,
            gain: 0.5,
        }))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::UpsertTrackGainPoint {
                track: receiver,
                point: crate::GainPoint {
                    incoming_gain: None,
                    beat: BeatTime::ONE,
                    gain: 0.75,
                    outgoing: crate::GainInterpolation::Linear,
                },
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::Balance {
            track: receiver,
            balance: 0.25,
        }))
        .unwrap();
    let Created::ReturnTrack(bus) = editor
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    editor
        .execute(Command::from(crate::TrackCommand::SetReturnSend {
            track: receiver,
            return_track: bus,
            gain: 0.25,
        }))
        .unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(crate::ClipCommand::AddAsset {
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let Created::Clip(audio) = editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track: receiver,
            asset,
            start: 0,
            duration: 100,
            source_offset: 0,
            source_length: 100,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: receiver,
            start: BeatTime::ONE,
            length: BeatTime::ONE,
        }))
        .unwrap();
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    editor
        .execute(Command::from(
            crate::ClipCommand::CopyArrangementAudioClipToSession {
                source: audio,
                scene,
            },
        ))
        .unwrap();
    let Created::Scene(midi_scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("midi scene")
    };
    let Created::SessionClip(console_midi) = editor
        .execute(Command::from(crate::ClipCommand::CreateSessionMidiClip {
            track: receiver,
            scene: midi_scene,
            name: "midi".into(),
            source_length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("console midi")
    };
    let source = editor
        .project()
        .track(receiver)
        .unwrap()
        .source_id()
        .unwrap();
    let target = BounceTarget::Track(receiver);
    let plan = editor
        .project()
        .plan_arrangement_bounce(&target, true)
        .unwrap();
    assert_eq!(plan.len(), 3);
    let Created::Track(peer) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "peer".into(),
        }))
        .unwrap()
    else {
        panic!("peer")
    };
    editor
        .execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
            track: peer,
            source: Some(source),
        }))
        .unwrap();
    let before = editor.project().clone();
    let before_track = before.track(receiver).unwrap();
    let files: Vec<_> = plan
        .iter()
        .enumerate()
        .map(|(index, item)| BounceFile {
            source: item.source,
            track: receiver,
            start: item.start,
            frames: item.end - item.start,
            path: format!("printed-{index}.wav").into(),
        })
        .collect();
    // Public planning still refuses this case. The material plan was
    // captured before the peer joined, for this private-core test only.
    let mut invalid = files.clone();
    invalid[2].track = peer;
    let mut refused_candidate = before.clone();
    assert!(
        commit::commit_planned(
            &mut refused_candidate,
            target.clone(),
            true,
            BounceAdoption::NewTracks,
            invalid,
            plan.clone(),
        )
        .is_err()
    );
    assert_eq!(editor.project(), &before);
    let mut candidate = before.clone();
    commit::commit_planned(
        &mut candidate,
        target,
        true,
        BounceAdoption::NewTracks,
        files,
        plan,
    )
    .unwrap();
    let after = candidate.track(receiver).unwrap();
    assert!(after.retained_source_path());
    assert_eq!(after.source_id(), Some(source));
    assert_eq!(
        after.instrument_position(),
        before_track.instrument_position()
    );
    assert_eq!(after.instrument(), before_track.instrument());
    assert_eq!(after.devices(), before_track.devices());
    assert_eq!(after.gain_lane(), before_track.gain_lane());
    assert_eq!(
        (after.gain(), after.balance(), after.sends()),
        (
            before_track.gain(),
            before_track.balance(),
            before_track.sends()
        )
    );
    assert!(after.midi_clips().is_empty());
    assert_eq!(after.clips().len(), 1);
    assert_ne!(after.clips()[0].asset(), asset);
    assert_eq!(candidate.track(peer), before.track(peer));
    assert_eq!(
        candidate.native_source(source),
        before.native_source(source)
    );
    assert_eq!(
        candidate
            .source_contributors(source)
            .map(|track| track.id())
            .collect::<Vec<_>>(),
        vec![peer]
    );
    assert!(candidate.asset(asset).is_some());
    let SessionCellContent::Audio(printed) = candidate.session_cells()[0].content() else {
        panic!("printed console audio")
    };
    assert_ne!(printed.asset(), asset);
    assert!(candidate.session_cells().iter().any(|cell| {
        matches!(cell.content(), SessionCellContent::Audio(clip) if clip.id() == console_midi)
    }));
    assert_eq!(
        Project::from_snapshot(candidate.snapshot()).unwrap(),
        candidate
    );
    assert_eq!(editor.project(), &before);

    // Re-bouncing a retained path must not remove its devices just because
    // its last peer was subsequently unlinked.
    candidate
        .apply(Command::from(crate::LinkedSourceEdit::BindTrackSource {
            track: peer,
            source: None,
        }))
        .unwrap();
    let target = BounceTarget::Track(receiver);
    let plan = candidate.plan_arrangement_bounce(&target, true).unwrap();
    let files = plan
        .iter()
        .enumerate()
        .map(|(index, item)| BounceFile {
            source: item.source,
            track: receiver,
            start: item.start,
            frames: item.end - item.start,
            path: format!("reprinted-{index}.wav").into(),
        })
        .collect();
    commit(
        &mut candidate,
        target,
        true,
        BounceAdoption::NewTracks,
        files,
    )
    .unwrap();
    let after = candidate.track(receiver).unwrap();
    assert!(after.retained_source_path());
    assert_eq!(after.instrument(), before_track.instrument());
    assert_eq!(after.devices(), before_track.devices());
    assert_eq!(
        Project::from_snapshot(candidate.snapshot()).unwrap(),
        candidate
    );
}

#[test]
fn whole_track_shared_receiver_bounce_preserves_retained_source_path_and_contributors() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(receiver) = editor
        .execute(Command::from(crate::TrackCommand::InsertTrackWithDevice {
            name: "receiver".into(),
            before_track: None,
            slot: TrackDeviceSlot::Instrument,
            state: test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("receiver")
    };
    editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: receiver,
            start: BeatTime::ONE,
            length: BeatTime::ONE,
        }))
        .unwrap();
    let source = editor
        .project()
        .track(receiver)
        .unwrap()
        .source_id()
        .unwrap();
    let Created::Track(peer) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "linked".into(),
        }))
        .unwrap()
    else {
        panic!("peer")
    };
    editor
        .execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
            track: peer,
            source: Some(source),
        }))
        .unwrap();
    let original = editor.project().clone();
    let plan = editor
        .project()
        .plan_arrangement_bounce(&BounceTarget::Track(receiver), true)
        .unwrap();
    assert_eq!(plan.len(), 1);
    let item = &plan[0];
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(receiver),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: receiver,
                start: item.start,
                frames: item.end - item.start,
                path: "bounced.wav".into(),
            }],
        }))
        .unwrap();
    let bounced = editor.project().clone();
    let after = bounced.track(receiver).unwrap();
    assert!(after.retained_source_path());
    assert_eq!(after.source_id(), Some(source));
    assert!(after.midi_clips().is_empty());
    assert_eq!(after.clips().len(), 1);
    assert_eq!(
        bounced.native_source(source).unwrap().receiver(),
        Some(receiver)
    );
    assert_eq!(bounced.track(peer).unwrap().source_id(), Some(source));
    assert_eq!(
        bounced
            .source_contributors(source)
            .map(|track| track.id())
            .collect::<Vec<_>>(),
        vec![peer]
    );
    assert_eq!(Project::from_snapshot(bounced.snapshot()).unwrap(), bounced);
    assert!(editor.undo());
    assert_eq!(
        editor.project().snapshot().tracks,
        original.snapshot().tracks
    );
    assert_eq!(
        editor.project().snapshot().native_sources,
        original.snapshot().native_sources
    );
    assert!(editor.project().snapshot().retained_source_paths.is_empty());
    assert!(
        !editor
            .project()
            .track(receiver)
            .unwrap()
            .retained_source_path()
    );
    assert!(editor.redo());
    assert_eq!(editor.project(), &bounced);

    // H16: Duplicating a bounced retained-source-path receiver must clear `retained_source_path`
    // on the independent copy, and unlinking / reassigning receiver / removing instrument / moving
    // the instrument off the receiver must all succeed and clear `retained_source_path`.
    let Created::Tracks { first: dup, .. } = editor
        .execute(Command::from(crate::TrackCommand::DuplicateTracks {
            tracks: crate::TrackSelectionIds::new(&[receiver]).unwrap(),
            without_clips: false,
        }))
        .unwrap()
    else {
        panic!("duplicated track")
    };
    assert!(
        !editor.project().track(dup).unwrap().retained_source_path(),
        "duplicated track with independent source must not inherit retained_source_path"
    );
    assert!(editor.undo());

    // Reassigning receiver to `peer` succeeds and clears `retained_source_path` on `receiver`.
    editor
        .execute(Command::from(
            crate::LinkedSourceEdit::SetNativeSourceReceiver {
                source,
                track: Some(peer),
            },
        ))
        .unwrap();
    assert!(
        !editor
            .project()
            .track(receiver)
            .unwrap()
            .retained_source_path()
    );
    assert!(editor.undo());

    // Removing the instrument from `receiver` succeeds and clears `retained_source_path`.
    editor
        .execute(Command::from(crate::DeviceCommand::RemoveInstrument {
            track: receiver,
        }))
        .unwrap();
    assert!(
        !editor
            .project()
            .track(receiver)
            .unwrap()
            .retained_source_path()
    );
    assert!(editor.undo());

    // Reordering the instrument past an effect on the same `receiver` track preserves `retained_source_path`.
    let Created::Device(effect_id) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: receiver,
            before: None,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::new("hex.test.fx").unwrap(),
                1,
                vec![1],
            )
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("effect device")
    };
    let inst_id = editor
        .project()
        .track(receiver)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    editor
        .execute(Command::from(crate::DeviceCommand::MoveTrackDevice {
            device: inst_id,
            track: receiver,
            before: Some(effect_id),
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .track(receiver)
            .unwrap()
            .retained_source_path(),
        "same-track instrument reorder must preserve retained_source_path"
    );
    assert!(editor.undo());
    assert!(editor.undo());

    // Moving the instrument off `receiver` to a new track succeeds and clears `retained_source_path`.
    let Created::Track(other) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "moved-target".into(),
        }))
        .unwrap()
    else {
        panic!("target track")
    };
    let inst_id = editor
        .project()
        .track(receiver)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    editor
        .execute(Command::from(crate::DeviceCommand::MoveTrackDevice {
            device: inst_id,
            track: other,
            before: None,
        }))
        .unwrap();
    assert!(
        !editor
            .project()
            .track(receiver)
            .unwrap()
            .retained_source_path()
    );
    assert!(
        !editor
            .project()
            .track(other)
            .unwrap()
            .retained_source_path()
    );
}

#[test]
fn in_place_bounce_unlinks_receiver_but_retains_source_across_history() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::InsertTrackWithDevice {
            name: "source".into(),
            before_track: None,
            slot: TrackDeviceSlot::Instrument,
            state: test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("source track")
    };
    let Created::Clip(_clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ONE,
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("midi clip")
    };
    let source = editor.project().track(track).unwrap().source_id().unwrap();
    let instrument = editor
        .project()
        .native_source(source)
        .unwrap()
        .instrument()
        .id();
    let original = editor.project().clone();
    let item = original
        .plan_arrangement_bounce(&BounceTarget::Track(track), true)
        .unwrap()
        .remove(0);
    let after_command = Command::from(crate::ClipCommand::CommitArrangementBounce {
        target: BounceTarget::Track(track),
        in_place: true,
        adoption: BounceAdoption::NewTracks,
        files: vec![BounceFile {
            source: BounceSource::Arrangement,
            track,
            start: item.start,
            frames: item.end - item.start,
            path: "bounced.wav".into(),
        }],
    });

    editor.execute(after_command).unwrap();
    let after = editor.project().clone();
    assert!(after.track(track).unwrap().instrument().is_none());
    let retained = after.native_source(source).unwrap();
    assert_eq!(retained.instrument().id(), instrument);
    assert_eq!(retained.receiver(), None);
    assert_eq!(Project::from_snapshot(after.snapshot()).unwrap(), after);

    assert!(editor.undo());
    let mut restored = editor.project().snapshot();
    restored.next_id = original.snapshot().next_id;
    assert_eq!(restored, original.snapshot());
    assert_eq!(
        editor.project().native_source(source).unwrap().receiver(),
        Some(track)
    );
    assert!(editor.redo());
    assert_eq!(editor.project(), &after);
    assert_eq!(
        editor
            .project()
            .native_source(source)
            .unwrap()
            .instrument()
            .id(),
        instrument
    );
}

#[test]
fn retired_clip_and_range_in_place_refuse_without_history_mutation() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, asset } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!()
    };
    editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track,
            asset,
            start: 100,
            source_offset: 0,
            source_length: 100,
            duration: 100,
            looping: false,
        }))
        .unwrap();
    let original = editor.project().clone();
    let output = |frames| BounceFile {
        source: crate::BounceSource::Arrangement,
        track,
        start: 0,
        frames,
        path: "generated.wav".into(),
    };
    let error = editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Clips(vec![clip]),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![output(150)],
        }))
        .unwrap_err();
    assert!(error.to_string().contains("complete track"));
    assert_eq!(editor.project(), &original);
    assert!(
        editor
            .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
                target: BounceTarget::Range(TimeRange::new(vec![track], 0, 100).unwrap()),
                in_place: true,
                adoption: BounceAdoption::NewTracks,
                files: vec![output(101)]
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &original);
    assert!(
        editor
            .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
                target: BounceTarget::Clips(vec![clip]),
                in_place: false,
                adoption: BounceAdoption::NewTracks,
                files: vec![output(150)]
            }))
            .is_ok()
    );
    assert_eq!(editor.project().tracks()[0], original.tracks()[0]);
    // The view keeps the selected span; the 50-frame tail stays in the file.
    let bounced = &editor.project().tracks()[1].clips()[0];
    assert_eq!((bounced.duration(), bounced.source_length()), (100, 100));
    let asset = editor.project().asset(bounced.asset()).unwrap();
    assert_eq!(asset.playback_frames(), 150);
    let bounced = bounced.id();
    editor
        .execute(Command::from(crate::ClipCommand::TrimClipEdge {
            clip: bounced,
            edge: crate::TrimEdge::Right,
            frame: 150,
        }))
        .unwrap();
    let extended = editor.project().clip(bounced).unwrap();
    assert_eq!((extended.duration(), extended.source_length()), (150, 150));
    assert!(editor.undo());
    assert!(editor.undo());
    assert_eq!(
        editor.project().snapshot().tracks,
        original.snapshot().tracks
    );
}
#[test]
fn whole_track_refuses_incomplete_content_without_mutating_history() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { track, clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let target = BounceTarget::Track(track);
    assert!(
        editor
            .project()
            .plan_arrangement_bounce(&target, false)
            .is_err()
    );
    editor
        .execute(Command::from(crate::ClipCommand::SetClipActive {
            clip,
            active: false,
        }))
        .unwrap();
    // A track with only deactivated Arrangement clips plans zero rendered files
    // so bounce-in-place clears those clips and devices without rendering audio.
    assert!(
        editor
            .project()
            .plan_arrangement_bounce(&target, true)
            .unwrap()
            .is_empty()
    );
    editor
        .execute(Command::from(crate::ClipCommand::SetClipActive {
            clip,
            active: true,
        }))
        .unwrap();
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    editor
        .execute(Command::from(
            crate::ClipCommand::CopyArrangementAudioClipToSession {
                source: clip,
                scene,
            },
        ))
        .unwrap();
    let before = editor.project().clone();
    assert_eq!(
        editor
            .project()
            .plan_arrangement_bounce(&target, true)
            .unwrap()
            .len(),
        2
    );
    assert!(
        editor
            .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
                target,
                in_place: true,
                adoption: BounceAdoption::NewTracks,
                files: vec![BounceFile {
                    source: crate::BounceSource::Arrangement,
                    track,
                    start: 0,
                    frames: 100,
                    path: "bounce.wav".into()
                }],
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    let plan = editor
        .project()
        .plan_arrangement_bounce(&BounceTarget::Track(track), true)
        .unwrap();
    let mut files: Vec<_> = plan
        .iter()
        .enumerate()
        .map(|(i, item)| BounceFile {
            source: item.source,
            track: item.track,
            start: item.start,
            frames: item.end - item.start,
            path: format!("bounce-{i}.wav").into(),
        })
        .collect();
    // A second output from the same track must still identify its Console
    // cell; failure after the first private replacement cannot leak edits.
    files[1].source = BounceSource::Arrangement;
    assert!(
        editor
            .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
                target: BounceTarget::Track(track),
                in_place: true,
                adoption: BounceAdoption::NewTracks,
                files
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    assert!(editor.undo());
    assert!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Track(track), true)
            .is_ok()
    );
    let Created::Track(group) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[track]).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let grouped = editor.project().snapshot();
    let child_plan = editor
        .project()
        .plan_arrangement_bounce(&BounceTarget::Track(track), true)
        .unwrap();
    assert_eq!(child_plan.len(), 1);
    assert_eq!(child_plan[0].source, BounceSource::Arrangement);
    assert_eq!(
        (child_plan[0].track, child_plan[0].start, child_plan[0].end),
        (track, 0, 100)
    );
    let plan = editor
        .project()
        .plan_arrangement_bounce(&BounceTarget::Track(group), true)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].source, BounceSource::Arrangement);
    assert_eq!((plan[0].track, plan[0].start, plan[0].end), (group, 0, 100));
    assert_eq!(editor.project().snapshot(), grouped);
}

#[test]
fn bounce_and_mute_deactivates_exact_sources_in_one_history_step() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let original = editor.project().clone();
    let output = |start, frames| BounceFile {
        source: BounceSource::Arrangement,
        track,
        start,
        frames,
        path: "generated.wav".into(),
    };
    let range = TimeRange::new(vec![track], 25, 75).unwrap();
    for (target, in_place) in [
        (BounceTarget::Clips(vec![clip]), true),
        (BounceTarget::Track(track), true),
        (
            BounceTarget::AudioGroup {
                clips: vec![clip],
                range: None,
            },
            true,
        ),
    ] {
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
                    target,
                    in_place,
                    adoption: BounceAdoption::NewTracksMutingSources,
                    files: vec![output(0, 100)],
                }))
                .is_err()
        );
        assert_eq!(editor.project(), &original);
    }

    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Clips(vec![clip]),
            in_place: false,
            adoption: BounceAdoption::NewTracksMutingSources,
            files: vec![output(0, 100)],
        }))
        .unwrap();
    let muted = editor.project().clone();
    assert!(!muted.clip(clip).unwrap().active());
    assert!(muted.tracks()[1].clips()[0].active());
    assert!(editor.undo());
    assert_eq!(
        editor.project().snapshot().tracks,
        original.snapshot().tracks
    );
    assert!(editor.redo());
    assert_eq!(editor.project(), &muted);
    assert!(editor.undo());

    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Range(range.clone()),
            in_place: false,
            adoption: BounceAdoption::NewTracksMutingSources,
            files: vec![output(25, 50)],
        }))
        .unwrap();
    let fragments = editor.project().tracks()[0]
        .clips()
        .iter()
        .map(|c| (c.start(), c.duration(), c.active()))
        .collect::<Vec<_>>();
    assert_eq!(fragments, [(0, 25, true), (25, 50, false), (75, 25, true)]);
    let bounced = &editor.project().tracks()[1].clips()[0];
    assert_eq!((bounced.start(), bounced.duration()), (25, 50));
    assert!(editor.undo());
    assert_eq!(
        editor.project().snapshot().tracks,
        original.snapshot().tracks
    );
}

#[test]
fn bounce_drop_lands_at_the_anchor_offset_and_keeps_sources() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let Created::Track(other) = editor
        .execute(Command::from(crate::TrackCommand::InsertTrack {
            name: "other".into(),
            before_track: None,
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let original = editor.project().clone();
    let commit = |track_to, start: u64| {
        Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Clips(vec![clip]),
            in_place: false,
            adoption: BounceAdoption::Drop(BounceDrop {
                anchor: clip,
                track: track_to,
                position: crate::ClipGroupPosition::Audio(start),
            }),
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track,
                start: 0,
                frames: 150,
                path: "generated.wav".into(),
            }],
        })
    };
    // Overlapping the source on its own track refuses without any edit.
    let error = editor.execute(commit(track, 50)).unwrap_err();
    assert!(error.to_string().contains("own source"), "{error}");
    assert_eq!(editor.project(), &original);

    editor.execute(commit(other, 300)).unwrap();
    let p = editor.project();
    assert_eq!(p.tracks().len(), 2);
    assert_eq!(p.tracks()[0], original.tracks()[0]);
    let bounced = &p.track(other).unwrap().clips()[0];
    assert_eq!((bounced.start(), bounced.duration()), (300, 100));
    assert_eq!(p.asset(bounced.asset()).unwrap().playback_frames(), 150);
    let dropped = p.clone();
    assert!(editor.undo());
    assert_eq!(
        editor.project().snapshot().tracks,
        original.snapshot().tracks
    );
    assert!(editor.redo());
    assert_eq!(editor.project(), &dropped);
    assert!(editor.undo());

    // A same-track drop clear of the source is allowed; the source stays.
    editor.execute(commit(track, 100)).unwrap();
    let clips = editor.project().track(track).unwrap().clips();
    assert_eq!(clips.len(), 2);
    assert_eq!((clips[0].id(), clips[0].start()), (clip, 0));
    assert_eq!((clips[1].start(), clips[1].duration()), (100, 100));
    assert!(editor.undo());
    for target in [
        BounceTarget::Range(TimeRange::new(vec![track], 0, 100).unwrap()),
        BounceTarget::Track(track),
    ] {
        let Command::Clip(clip_cmd) = commit(other, 300) else {
            unreachable!()
        };
        let crate::ClipCommand::CommitArrangementBounce {
            adoption, files, ..
        } = *clip_cmd
        else {
            unreachable!()
        };
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
                    target,
                    in_place: false,
                    adoption,
                    files,
                }))
                .is_err()
        );
        assert_eq!(
            editor.project().snapshot().tracks,
            original.snapshot().tracks
        );
    }
}

#[test]
fn paste_bounce_replacement_preserves_parent_mute_during_temporary_clear() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "source.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let Created::Track(group) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[track]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    editor
        .execute(Command::from(crate::ClipCommand::SetTimeRangeActive {
            range: TimeRange::new(vec![group], 0, 48_000).unwrap(),
            active: false,
        }))
        .unwrap();
    let source = editor.project().capture_clips(&[clip]).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::PasteClipboard {
                source: crate::BouncePasteSource::Clips(std::sync::Arc::new(source)),
                track,
                start: 0,
            },
            in_place: false,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track,
                start: 0,
                frames: 48_000,
                path: "replacement.wav".into(),
            }],
        }))
        .unwrap();
    assert_eq!(
        editor.project().track(group).unwrap().group_output_mutes(),
        &[crate::GroupOutputMuteRange::new(0, 48_000).unwrap()]
    );
}

#[test]
fn bouncing_the_last_child_keeps_the_original_group_bus() {
    for name in [
        String::from("source"),
        "é".repeat(crate::MAX_NAME_BYTES / 2),
    ] {
        let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { track, clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name,
                path: "original.wav".into(),
                sample_rate: 48_000,
                frames: 100,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        editor
            .execute(Command::from(crate::TrackCommand::GroupTracks {
                tracks: crate::TrackSelectionIds::new(&[track]).unwrap(),
                name: "bus".into(),
            }))
            .unwrap();
        let bus = editor
            .project()
            .track(track)
            .unwrap()
            .parent_group()
            .unwrap();
        let Created::Clips { first, .. } = editor
            .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
                target: BounceTarget::Clips(vec![clip]),
                in_place: false,
                adoption: BounceAdoption::NewTracksMutingSources,
                files: vec![BounceFile {
                    source: BounceSource::Arrangement,
                    track,
                    start: 0,
                    frames: 100,
                    path: "bounce.wav".into(),
                }],
            }))
            .unwrap()
        else {
            panic!("bounce")
        };
        let printed = editor.project().tracks().last().unwrap();
        assert_eq!(printed.clips()[0].id(), first);
        assert_eq!(printed.parent_group(), Some(bus));
        assert!(printed.name().ends_with(" bounce"));
        assert!(printed.name().len() <= crate::MAX_NAME_BYTES);
    }
}

#[test]
fn multi_track_in_place_bounce_handles_long_spans_empty_tracks_and_groups_atomically() {
    let mut editor = crate::Editor::new(Project::new(44_100).unwrap(), 8).unwrap();
    // 10,000,000 frames (~3m46s at 44.1 kHz): well past the old 8M-frame ceiling.
    const LONG_FRAMES: u64 = 10_000_000;
    let Created::Imported {
        track: long_track, ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "long".into(),
            path: "long.wav".into(),
            sample_rate: 44_100,
            frames: LONG_FRAMES,
        }))
        .unwrap()
    else {
        panic!("import long")
    };
    let Created::Imported {
        track: grouped_child,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "child".into(),
            path: "child.wav".into(),
            sample_rate: 44_100,
            frames: 44_100,
        }))
        .unwrap()
    else {
        panic!("import child")
    };
    let Created::Track(group) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[grouped_child]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let Created::Track(empty_track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "empty".into(),
        }))
        .unwrap()
    else {
        panic!("empty")
    };
    let fx = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::new("hex.test.fx").unwrap(),
        1,
        vec![1],
    )
    .unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: long_track,
            before: None,
            state: fx.clone(),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: empty_track,
            before: None,
            state: fx,
        }))
        .unwrap();
    let before = editor.project().snapshot();
    // Select ALL tracks (including group + its covered child + empty track).
    let all_tracks: Vec<_> = editor
        .project()
        .tracks()
        .iter()
        .map(crate::Track::id)
        .collect();
    let target = BounceTarget::Tracks(all_tracks);
    let plan = editor
        .project()
        .plan_arrangement_bounce(&target, true)
        .unwrap();
    // Empty track is skipped; grouped_child is collapsed into its selected parent group.
    assert_eq!(plan.len(), 2);
    assert_eq!(
        (plan[0].track, plan[0].start, plan[0].end),
        (long_track, 0, LONG_FRAMES)
    );
    assert_eq!(
        (plan[1].track, plan[1].start, plan[1].end),
        (group, 0, 44_100)
    );
    let files = plan
        .iter()
        .enumerate()
        .map(|(i, item)| BounceFile {
            source: item.source,
            track: item.track,
            start: item.start,
            frames: item.end - item.start,
            path: format!("bounced-{i}.wav").into(),
        })
        .collect();
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target,
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files,
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .track(long_track)
            .unwrap()
            .devices()
            .is_empty()
    );
    assert_eq!(
        editor.project().track(long_track).unwrap().clips()[0].duration(),
        LONG_FRAMES
    );
    // Skipped empty track retains its device chain untouched.
    assert_eq!(
        editor.project().track(empty_track).unwrap().devices().len(),
        1
    );
    // Group collapsed in place to a single ordinary track with the bounced clip;
    // its child was removed.
    assert!(editor.project().track(grouped_child).is_none());
    let collapsed = editor.project().track(group).unwrap();
    assert!(!collapsed.is_group());
    assert_eq!(collapsed.clips().len(), 1);
    assert_eq!(collapsed.clips()[0].duration(), 44_100);
    // One atomic Undo restores everything; Redo re-applies.
    assert!(editor.next_history_requires_stopped_bounce(false));
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);
    assert_eq!(editor.project().snapshot().assets, before.assets);
    assert!(editor.redo());
    assert!(editor.project().track(grouped_child).is_none());
    assert!(!editor.project().track(group).unwrap().is_group());
    assert!(
        editor
            .project()
            .track(long_track)
            .unwrap()
            .devices()
            .is_empty()
    );
}

#[test]
fn whole_track_bounce_excludes_and_clears_deactivated_clips_atomically() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let fx = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::new("hex.test.fx").unwrap(),
        1,
        vec![1],
    )
    .unwrap();
    // Track 1: active clip [500..600) with deactivated clips before [0..100) and after [700..800).
    let Created::Imported {
        track: mixed_track,
        clip: early_muted,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "mixed".into(),
            path: "a.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let Created::Imported {
        clip: active_clip, ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportPreparedAudioClip {
            track: mixed_track,
            start: 500,
            path: "b.wav".into(),
            source_sample_rate: 48_000,
            source_frames: 100,
            playback_frames: 100,
            conversion_version: crate::IDENTITY_CONVERSION,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let Created::Imported {
        clip: late_muted, ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportPreparedAudioClip {
            track: mixed_track,
            start: 700,
            path: "c.wav".into(),
            source_sample_rate: 48_000,
            source_frames: 100,
            playback_frames: 100,
            conversion_version: crate::IDENTITY_CONVERSION,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    for clip in [early_muted, late_muted] {
        editor
            .execute(Command::from(crate::ClipCommand::SetClipActive {
                clip,
                active: false,
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: mixed_track,
            before: None,
            state: fx.clone(),
        }))
        .unwrap();

    // Track 2: only deactivated Arrangement clips (audio + MIDI) and a device.
    let Created::Imported {
        track: muted_only,
        clip: muted_audio,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "muted only".into(),
            path: "d.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let Created::Clip(muted_midi) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: muted_only,
            start: crate::BeatTime::ONE,
            length: crate::BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("midi")
    };
    for clip in [muted_audio, muted_midi] {
        editor
            .execute(Command::from(crate::ClipCommand::SetClipActive {
                clip,
                active: false,
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: muted_only,
            before: None,
            state: fx.clone(),
        }))
        .unwrap();

    // Track 3: deactivated Arrangement clip + Console cell + device.
    let Created::Imported {
        track: console_track,
        clip: console_arr,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "console".into(),
            path: "e.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    editor
        .execute(Command::from(
            crate::ClipCommand::CopyArrangementAudioClipToSession {
                source: console_arr,
                scene,
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::SetClipActive {
            clip: console_arr,
            active: false,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: console_track,
            before: None,
            state: fx.clone(),
        }))
        .unwrap();

    // Track 4: truly empty track with a device (must stay skipped/untouched).
    let Created::Track(empty_track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "empty".into(),
        }))
        .unwrap()
    else {
        panic!("empty")
    };
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: empty_track,
            before: None,
            state: fx.clone(),
        }))
        .unwrap();

    // Track 5: muted track with an active clip (stays muted after pre-mixer bounce).
    let Created::Imported {
        track: muted_track, ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "muted track".into(),
            path: "f.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    editor
        .execute(Command::from(crate::TrackCommand::Mute {
            track: muted_track,
            muted: true,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: muted_track,
            before: None,
            state: fx,
        }))
        .unwrap();

    // Single-track bounce of muted-only track clears its clips and devices with 0 rendered files.
    let before_single = editor.project().snapshot();
    assert!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Track(muted_only), true)
            .unwrap()
            .is_empty()
    );
    let created = editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(muted_only),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: Vec::new(),
        }))
        .unwrap();
    assert_eq!(created, Created::None);
    let cleared = editor.project().track(muted_only).unwrap();
    assert!(cleared.clips().is_empty() && cleared.midi_clips().is_empty());
    assert!(cleared.devices().is_empty());
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before_single.tracks);

    // Multi-track bounce across all five tracks.
    let before_multi = editor.project().snapshot();
    let target = BounceTarget::Tracks(vec![
        mixed_track,
        muted_only,
        console_track,
        empty_track,
        muted_track,
    ]);
    let plan = editor
        .project()
        .plan_arrangement_bounce(&target, true)
        .unwrap();
    // Mixed track spans ONLY its active clip [500..600), while removing all 3 clips.
    assert_eq!(plan.len(), 3);
    assert_eq!(
        (plan[0].track, plan[0].start, plan[0].end),
        (mixed_track, 500, 600)
    );
    assert_eq!(plan[0].clips, vec![early_muted, active_clip, late_muted]);
    assert!(matches!(
        plan[1].source,
        crate::BounceSource::Console { .. }
    ));
    assert_eq!(plan[1].track, console_track);
    assert_eq!(
        (plan[2].track, plan[2].start, plan[2].end),
        (muted_track, 0, 100)
    );
    // Include a release tail on mixed_track overlapping late_muted's old [700..800) span.
    let files = vec![
        BounceFile {
            source: plan[0].source,
            track: plan[0].track,
            start: plan[0].start,
            frames: 250,
            path: "mixed-bounce.wav".into(),
        },
        BounceFile {
            source: plan[1].source,
            track: plan[1].track,
            start: plan[1].start,
            frames: plan[1].end - plan[1].start,
            path: "console-bounce.wav".into(),
        },
        BounceFile {
            source: plan[2].source,
            track: plan[2].track,
            start: plan[2].start,
            frames: plan[2].end - plan[2].start,
            path: "muted-track-bounce.wav".into(),
        },
    ];
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target,
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files,
        }))
        .unwrap();

    let mixed = editor.project().track(mixed_track).unwrap();
    assert_eq!(mixed.clips().len(), 1);
    assert_eq!(
        (mixed.clips()[0].start(), mixed.clips()[0].duration()),
        (500, 250)
    );
    assert!(mixed.devices().is_empty());

    let cleared = editor.project().track(muted_only).unwrap();
    assert!(cleared.clips().is_empty() && cleared.midi_clips().is_empty());
    assert!(cleared.devices().is_empty());

    let console_after = editor.project().track(console_track).unwrap();
    assert!(console_after.clips().is_empty());
    assert!(console_after.devices().is_empty());

    assert_eq!(
        editor.project().track(empty_track).unwrap().devices().len(),
        1
    );

    let muted_after = editor.project().track(muted_track).unwrap();
    assert!(muted_after.muted());
    assert_eq!(muted_after.clips().len(), 1);
    assert!(muted_after.devices().is_empty());

    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before_multi.tracks);
    assert!(editor.redo());
    assert!(
        editor
            .project()
            .track(muted_only)
            .unwrap()
            .clips()
            .is_empty()
    );
    assert!(
        editor
            .project()
            .track(console_track)
            .unwrap()
            .clips()
            .is_empty()
    );
}

#[test]
fn shared_source_multi_track_bounce_clears_receiver_when_peer_only_has_deactivated_midi() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(receiver) = editor
        .execute(Command::from(crate::TrackCommand::InsertTrackWithDevice {
            name: "receiver".into(),
            before_track: None,
            slot: TrackDeviceSlot::Instrument,
            state: test_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("receiver")
    };
    let source = editor
        .project()
        .track(receiver)
        .unwrap()
        .source_id()
        .unwrap();
    let Created::Track(peer) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "linked".into(),
        }))
        .unwrap()
    else {
        panic!("peer")
    };
    editor
        .execute(Command::from(crate::LinkedSourceEdit::BindTrackSource {
            track: peer,
            source: Some(source),
        }))
        .unwrap();
    let Created::Clip(receiver_midi) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: receiver,
            start: crate::BeatTime::ZERO,
            length: crate::BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("receiver midi")
    };
    let Created::Clip(peer_midi) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: peer,
            start: crate::BeatTime::ZERO,
            length: crate::BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("peer midi")
    };
    editor
        .execute(Command::from(crate::ClipCommand::SetClipActive {
            clip: peer_midi,
            active: false,
        }))
        .unwrap();
    let before = editor.project().snapshot();
    let target = BounceTarget::Tracks(vec![receiver, peer]);
    let plan = editor
        .project()
        .plan_arrangement_bounce(&target, true)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].track, receiver);
    assert_eq!(plan[0].clips, vec![receiver_midi]);
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target,
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: plan[0].source,
                track: receiver,
                start: plan[0].start,
                frames: plan[0].end - plan[0].start,
                path: "receiver-bounce.wav".into(),
            }],
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .track(peer)
            .unwrap()
            .midi_clips()
            .is_empty()
    );
    assert!(editor.project().track(peer).unwrap().instrument().is_none());
    assert!(
        editor
            .project()
            .track(receiver)
            .unwrap()
            .instrument()
            .is_none()
    );
    assert!(
        !editor
            .project()
            .track(receiver)
            .unwrap()
            .retained_source_path()
    );
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);
}

#[test]
fn non_contiguous_merged_and_per_track_range_bounces_exclude_unlisted_tracks() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut ids = Vec::new();
    for name in ["child_a", "child_b", "hidden", "visible"] {
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        editor
            .execute(Command::from(crate::ClipCommand::ImportPreparedAudioClip {
                track,
                start: 0,
                path: format!("{name}.wav").into(),
                source_sample_rate: 48_000,
                source_frames: 48_000,
                playback_frames: 48_000,
                conversion_version: crate::IDENTITY_CONVERSION,
            }))
            .unwrap();
        ids.push(track);
    }
    let [child_a, child_b, hidden, visible] = [ids[0], ids[1], ids[2], ids[3]];
    let Created::Track(bus) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[child_a, child_b]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let freeze_asset = editor.project().track(visible).unwrap().clips()[0].asset();
    for frozen_track in [child_b, hidden] {
        editor
            .execute(Command::from(crate::TrackCommand::FreezeTrackWithAsset {
                track: frozen_track,
                asset: freeze_asset,
                start: 0,
                duration: 48_000,
            }))
            .unwrap();
    }

    let range_no_bus = TimeRange::new(vec![child_a, visible], 12_000, 36_000).unwrap();
    assert_eq!(
        editor
            .project()
            .merged_bounce_range(&range_no_bus)
            .unwrap()
            .tracks(),
        &[child_a, visible]
    );
    let range_with_bus = TimeRange::new(vec![bus, visible], 12_000, 36_000).unwrap();
    assert_eq!(
        editor
            .project()
            .merged_bounce_range(&range_with_bus)
            .unwrap()
            .tracks(),
        &[bus, child_a, child_b, visible]
    );
    let filtered_group = TimeRange::new(vec![bus, child_a, visible], 12_000, 36_000).unwrap();
    assert_eq!(
        editor
            .project()
            .merged_bounce_tracks(&filtered_group, false)
            .unwrap()
            .tracks(),
        &[bus, child_a, visible]
    );

    // Expanding the group hits frozen `child_b`, while the filtered exact set
    // excludes both frozen `child_b` and frozen `hidden`.
    assert_eq!(
        editor.project().validate_bounce_adoption(
            &BounceTarget::MergedRange {
                range: filtered_group.clone(),
                expand_groups: true,
            },
            false,
            BounceAdoption::NewTracksMutingSources,
        ),
        Err(Invalid(
            "unfreeze selected tracks before bouncing and muting their clips"
        ))
    );
    let target = BounceTarget::MergedRange {
        range: filtered_group.clone(),
        expand_groups: false,
    };
    editor
        .project()
        .validate_bounce_adoption(&target, false, BounceAdoption::NewTracksMutingSources)
        .unwrap();
    let plan = editor
        .project()
        .plan_arrangement_bounce(&target, false)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].track, visible);

    // Per-track range bounce also accepts non-contiguous canonical subsets.
    let per_track_plan = editor
        .project()
        .plan_arrangement_bounce(&BounceTarget::Range(range_no_bus.clone()), false)
        .unwrap();
    assert_eq!(
        per_track_plan
            .iter()
            .map(|item| item.track)
            .collect::<Vec<_>>(),
        [child_a, visible]
    );

    // Out-of-order subsets are rejected cleanly.
    let reversed = TimeRange::new(vec![visible, child_a], 12_000, 36_000).unwrap();
    assert_eq!(
        editor
            .project()
            .plan_arrangement_bounce(
                &BounceTarget::MergedRange {
                    range: reversed,
                    expand_groups: false,
                },
                false,
            )
            .err(),
        Some(Invalid("time selection track order changed"))
    );

    let before = editor.project().snapshot();
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target,
            in_place: false,
            adoption: BounceAdoption::NewTracksMutingSources,
            files: vec![BounceFile {
                source: plan[0].source,
                track: plan[0].track,
                start: plan[0].start,
                frames: plan[0].end - plan[0].start,
                path: "filtered-merge.wav".into(),
            }],
        }))
        .unwrap();
    assert_eq!(
        editor.project().time_range_has_active_clips(&range_no_bus),
        Ok(Some(false))
    );
    for untouched in [child_b, hidden] {
        let clips = editor.project().track(untouched).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert!(clips[0].active());
    }
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);
}

#[test]
fn whole_group_in_place_collapses_nested_group_preserves_mixer_and_cleans_up_references() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let fx = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.compressor"),
        1,
        vec![1],
    )
    .unwrap();
    let Created::Imported {
        track: child_a,
        clip: clip_a,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "kick".into(),
            path: "kick.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import a")
    };
    let Created::Imported {
        track: child_b,
        clip: clip_b,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "snare".into(),
            path: "snare.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import b")
    };
    editor
        .execute(Command::from(crate::ClipCommand::MoveClip {
            clip: clip_b,
            track: child_b,
            start: 50,
        }))
        .unwrap();
    let Created::Imported { track: sibling, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "bass".into(),
            path: "bass.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import sibling")
    };
    // Create an alias of clip_a on sibling outside the collapsing group.
    let Created::Clips {
        first: external_alias,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClipsAt {
            clips: vec![clip_a],
            anchor: clip_a,
            track: sibling,
            position: crate::ClipGroupPosition::Audio(200),
        }))
        .unwrap()
    else {
        panic!("alias")
    };
    assert!(editor.project().clip_alias(clip_a).is_some());
    assert!(editor.project().clip_alias(external_alias).is_some());

    let Created::Track(inner) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[child_a, child_b]).unwrap(),
            name: "drums".into(),
        }))
        .unwrap()
    else {
        panic!("inner")
    };
    let Created::Track(outer) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[inner, sibling]).unwrap(),
            name: "rhythm".into(),
        }))
        .unwrap()
    else {
        panic!("outer")
    };
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "room".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    let Created::Device(inner_fx) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: inner,
            before: None,
            state: fx.clone(),
        }))
        .unwrap()
    else {
        panic!("inner fx")
    };
    let Created::Device(sibling_fx) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: sibling,
            before: None,
            state: fx,
        }))
        .unwrap()
    else {
        panic!("sibling fx")
    };
    // Add a group_output_mute on inner via range bounce-and-mute before binding
    // sibling's external sidechain, then collapse inner.
    let range = TimeRange::new(vec![inner], 20, 40).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Range(range),
            in_place: false,
            adoption: BounceAdoption::NewTracksMutingSources,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: inner,
                start: 20,
                frames: 20,
                path: "range.wav".into(),
            }],
        }))
        .unwrap();
    let range_bounce_track = editor.project().tracks()[4].id();
    editor
        .execute(Command::from(crate::TrackCommand::RemoveTrack(
            range_bounce_track,
        )))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .track(inner)
            .unwrap()
            .group_output_mutes()
            .len(),
        1
    );
    // Internal sidechain inside inner (pruned on collapse) + external sidechain keyed to inner (preserved!).
    editor
        .execute(Command::from(crate::RoutingCommand::SetSidechain {
            device: inner_fx,
            source: Some(child_a),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::RoutingCommand::SetSidechain {
            device: sibling_fx,
            source: Some(inner),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::Gain {
            track: inner,
            gain: 0.75,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::Balance {
            track: inner,
            balance: -0.25,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::SetReturnSend {
            track: inner,
            return_track: ret,
            gain: 0.4,
        }))
        .unwrap();
    let tag = crate::TrackTag::new("perc").unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::SetTrackTags {
            track: inner,
            tags: vec![tag.clone()],
        }))
        .unwrap();
    // Add a Console cell on child_b to ensure collapse cleans up descendant cells.
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    editor
        .execute(Command::from(
            crate::ClipCommand::CopyArrangementAudioClipToSession {
                source: clip_b,
                scene,
            },
        ))
        .unwrap();

    // An external device output route crossing the group boundary is refused.
    editor
        .execute(Command::from(crate::RoutingCommand::SetDeviceOutputRoute {
            device: inner_fx,
            bus_index: 1,
            destination: Some(crate::DeviceOutputDestination::Track(sibling)),
        }))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Track(inner), true)
            .unwrap_err()
            .0,
        "cannot collapse a group with an external device output route"
    );
    assert!(editor.undo());

    let before = editor.project().snapshot();
    let plan = editor
        .project()
        .plan_arrangement_bounce(&BounceTarget::Track(inner), true)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!((plan[0].track, plan[0].start, plan[0].end), (inner, 0, 150));

    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(inner),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: inner,
                start: 0,
                frames: 180,
                path: "drums-collapsed.wav".into(),
            }],
        }))
        .unwrap();

    let p = editor.project();
    assert_eq!(
        p.tracks().iter().map(crate::Track::id).collect::<Vec<_>>(),
        vec![outer, inner, sibling]
    );
    assert!(p.track(child_a).is_none() && p.track(child_b).is_none());
    let collapsed = p.track(inner).unwrap();
    assert!(!collapsed.is_group());
    assert_eq!(collapsed.parent_group(), Some(outer));
    assert_eq!(collapsed.name(), "drums");
    assert_eq!((collapsed.gain(), collapsed.balance()), (0.75, -0.25));
    assert_eq!(
        collapsed
            .sends()
            .iter()
            .find(|send| send.return_track() == ret)
            .map(crate::SendLevel::gain),
        Some(0.4)
    );
    assert!(collapsed.has_tag(&tag));
    assert!(collapsed.devices().is_empty());
    assert!(collapsed.group_output_mutes().is_empty());
    assert_eq!(collapsed.clips().len(), 1);
    assert_eq!(
        (
            collapsed.clips()[0].start(),
            collapsed.clips()[0].duration()
        ),
        (0, 180)
    );
    // Descendant console cell was removed; deleted child's alias pruned while external alias survived cleanly.
    assert!(p.session_cells().is_empty());
    assert!(p.clip(external_alias).is_some());
    assert!(p.clip_alias(clip_a).is_none());
    // External sidechain keyed on inner survived; internal sidechain was pruned.
    assert_eq!(
        p.sidechains(),
        &[crate::SidechainRoute {
            device: sibling_fx,
            source: inner,
        }]
    );

    let after = p.snapshot();
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);
    assert_eq!(editor.project().snapshot().session, before.session);
    assert_eq!(editor.project().snapshot().sidechains, before.sidechains);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot().tracks, after.tracks);
    assert_eq!(editor.project().snapshot().sidechains, after.sidechains);
}

#[test]
fn group_bounce_allows_external_sidechain_keys_and_prunes_on_collapse() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { track: kick, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "kick".into(),
            path: "kick.wav".into(),
            sample_rate: 48_000,
            frames: 240,
        }))
        .unwrap()
    else {
        panic!("kick")
    };
    let Created::Imported { track: child, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "pad".into(),
            path: "pad.wav".into(),
            sample_rate: 48_000,
            frames: 240,
        }))
        .unwrap()
    else {
        panic!("pad")
    };
    let Created::Track(bus) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[child]).unwrap(),
            name: "synths".into(),
        }))
        .unwrap()
    else {
        panic!("bus")
    };
    let comp_state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.compressor"),
        1,
        vec![1],
    )
    .unwrap();
    let Created::Device(bus_comp) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: bus,
            before: None,
            state: comp_state.clone(),
        }))
        .unwrap()
    else {
        panic!("bus comp")
    };
    let Created::Device(child_comp) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: child,
            before: None,
            state: comp_state,
        }))
        .unwrap()
    else {
        panic!("child comp")
    };
    for device in [bus_comp, child_comp] {
        editor
            .execute(Command::from(crate::RoutingCommand::SetSidechain {
                device,
                source: Some(kick),
            }))
            .unwrap();
    }

    assert_eq!(
        editor
            .project()
            .group_bounce_tracks(bus)
            .unwrap()
            .iter()
            .map(crate::Track::id)
            .collect::<Vec<_>>(),
        vec![bus, child]
    );
    let range = TimeRange::new(vec![bus], 0, 120).unwrap();
    assert!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Range(range), false)
            .is_ok()
    );
    let plan = editor
        .project()
        .plan_arrangement_bounce(&BounceTarget::Track(bus), true)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!((plan[0].track, plan[0].start, plan[0].end), (bus, 0, 240));

    let before = editor.project().snapshot();
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(bus),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: bus,
                start: 0,
                frames: 240,
                path: "synths-bounced.wav".into(),
            }],
        }))
        .unwrap();

    let p = editor.project();
    assert_eq!(
        p.tracks().iter().map(crate::Track::id).collect::<Vec<_>>(),
        vec![kick, bus]
    );
    assert!(!p.track(bus).unwrap().is_group());
    assert!(p.track(bus).unwrap().devices().is_empty());
    assert!(p.sidechains().is_empty());

    let after = p.snapshot();
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);
    assert_eq!(editor.project().snapshot().sidechains, before.sidechains);
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot().tracks, after.tracks);
    assert_eq!(editor.project().snapshot().sidechains, after.sidechains);
}

#[test]
fn whole_group_in_place_collapse_succeeds_at_max_tracks_limit() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track: child, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "child".into(),
            path: "child.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let Created::Track(group) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[child]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    while editor.project().tracks().len() < crate::MAX_TRACKS {
        editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "filler".into(),
            }))
            .unwrap();
    }
    assert_eq!(editor.project().tracks().len(), crate::MAX_TRACKS);
    let plan = editor
        .project()
        .plan_arrangement_bounce(&BounceTarget::Track(group), true)
        .unwrap();
    assert_eq!(plan.len(), 1);
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(group),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: group,
                start: 0,
                frames: 100,
                path: "collapsed.wav".into(),
            }],
        }))
        .unwrap();
    assert_eq!(editor.project().tracks().len(), crate::MAX_TRACKS - 1);
    assert!(!editor.project().track(group).unwrap().is_group());
    assert!(editor.project().track(child).is_none());
}

#[test]
fn in_place_bounce_clears_track_midi_processor_and_undo_restores_it() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("midi track");
    };
    editor
        .execute(Command::from(crate::DeviceCommand::InsertMidiProcessor {
            track,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::from_static("hex.midi.pitch"),
                1,
                vec![],
            )
            .unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.wavetable"),
                1,
                vec![],
            )
            .unwrap(),
        }))
        .unwrap();
    let Created::Clip(_clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: crate::BeatTime::ZERO,
            length: crate::BeatTime::from_quarters(1).unwrap(),
        }))
        .unwrap()
    else {
        panic!("midi clip");
    };
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .midi_processor()
            .is_some()
    );

    // 1. Whole-track in-place bounce clears midi_processor; Undo restores it.
    let plan = editor
        .project()
        .plan_arrangement_bounce(&BounceTarget::Track(track), true)
        .unwrap();
    let frames = plan[0].end - plan[0].start;
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(track),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track,
                start: plan[0].start,
                frames,
                path: "flat_whole.wav".into(),
            }],
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .midi_processor()
            .is_none(),
        "whole-track in-place bounce must clear baked midi_processor"
    );
    assert!(editor.undo());
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .midi_processor()
            .is_some()
    );

    // 2. Multi-track in-place bounce also clears midi_processor; Undo restores it.
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Tracks(vec![track]),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track,
                start: plan[0].start,
                frames,
                path: "flat_tracks.wav".into(),
            }],
        }))
        .unwrap();
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .midi_processor()
            .is_none(),
        "multi-track in-place bounce must clear baked midi_processor"
    );
    assert!(editor.undo());
    assert!(
        editor
            .project()
            .track(track)
            .unwrap()
            .midi_processor()
            .is_some()
    );
}

#[test]
fn bounce_routing_checks_scope_to_target_tracks() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 64).unwrap();
    let Created::Imported {
        track: target,
        clip: target_clip,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "target".into(),
            path: "target.wav".into(),
            sample_rate: 48_000,
            frames: 200,
        }))
        .unwrap()
    else {
        panic!("target")
    };
    editor
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track: target,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.wavetable"),
                1,
                vec![],
            )
            .unwrap(),
        }))
        .unwrap();
    let Created::Track(unrelated_a) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "other a".into(),
        }))
        .unwrap()
    else {
        panic!("other a")
    };
    let Created::Track(unrelated_b) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "other b".into(),
        }))
        .unwrap()
    else {
        panic!("other b")
    };
    editor
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track: unrelated_b,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.wavetable"),
                1,
                vec![],
            )
            .unwrap(),
        }))
        .unwrap();
    let Created::ReturnTrack(ret_a) = editor
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "ret a".into(),
        }))
        .unwrap()
    else {
        panic!("ret a")
    };
    let Created::ReturnTrack(ret_b) = editor
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "ret b".into(),
        }))
        .unwrap()
    else {
        panic!("ret b")
    };

    // Unrelated routing elsewhere in the project must never block bouncing `target`.
    editor
        .execute(Command::from(crate::RoutingCommand::SetReturnFeed {
            source: ret_a,
            destination: ret_b,
            gain: 0.5,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::RoutingCommand::SetAudioFeed {
            source: crate::RoutingOwner::Track(unrelated_a),
            destination: unrelated_b,
            gain: 0.7,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::RoutingCommand::SetMidiSource {
            destination: unrelated_b,
            source: Some(unrelated_a),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::RoutingCommand::SetTrackOutput {
            track: unrelated_a,
            destination: crate::TrackOutputDestination::SendsOnly,
        }))
        .unwrap();

    let range = TimeRange::new(vec![target], 0, 200).unwrap();
    assert_eq!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Track(target), true)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Clips(vec![target_clip]), false)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Range(range.clone()), false)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        editor
            .project()
            .plan_arrangement_bounce(
                &BounceTarget::MergedRange {
                    range: range.clone(),
                    expand_groups: true,
                },
                false,
            )
            .unwrap()
            .len(),
        1
    );

    // Post-fader output destinations on `target` stay live on in-place bounce and
    // copy onto new-track bounces. Only `Default`/`Main` are valid for merged ranges.
    for destination in [
        crate::TrackOutputDestination::Main,
        crate::TrackOutputDestination::SendsOnly,
        crate::TrackOutputDestination::Return(ret_a),
        crate::TrackOutputDestination::Track(unrelated_b),
    ] {
        editor
            .execute(Command::from(crate::RoutingCommand::SetTrackOutput {
                track: target,
                destination,
            }))
            .unwrap();
        let in_place_plan = editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Track(target), true)
            .unwrap();
        assert_eq!(in_place_plan.len(), 1);
        editor
            .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
                target: BounceTarget::Track(target),
                in_place: true,
                adoption: BounceAdoption::NewTracks,
                files: vec![BounceFile {
                    source: BounceSource::Arrangement,
                    track: target,
                    start: 0,
                    frames: 200,
                    path: "target_in_place.wav".into(),
                }],
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(target).unwrap().output_destination(),
            destination
        );
        editor.project().validate_playback_routing().unwrap();
        assert!(editor.undo());

        editor
            .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
                target: BounceTarget::Clips(vec![target_clip]),
                in_place: false,
                adoption: BounceAdoption::NewTracks,
                files: vec![BounceFile {
                    source: BounceSource::Arrangement,
                    track: target,
                    start: 0,
                    frames: 200,
                    path: "target_new_track.wav".into(),
                }],
            }))
            .unwrap();
        let bounced_track = editor
            .project()
            .tracks()
            .iter()
            .find(|track| track.name() == "target bounce")
            .unwrap();
        assert_eq!(bounced_track.output_destination(), destination);
        editor.project().validate_playback_routing().unwrap();
        assert!(editor.undo());

        let merged = editor.project().plan_arrangement_bounce(
            &BounceTarget::MergedRange {
                range: range.clone(),
                expand_groups: true,
            },
            false,
        );
        if destination == crate::TrackOutputDestination::Main {
            assert!(merged.is_ok());
        } else {
            assert_eq!(
                merged.unwrap_err().to_string(),
                "bounce does not support external audio or midi routing"
            );
        }
    }

    // Reset target output to Default, then verify an outgoing audio feed from `target`
    // stays intact across whole-track in-place bounce.
    editor
        .execute(Command::from(crate::RoutingCommand::SetTrackOutput {
            track: target,
            destination: crate::TrackOutputDestination::Default,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::RoutingCommand::SetAudioFeed {
            source: crate::RoutingOwner::Track(target),
            destination: unrelated_b,
            gain: 0.5,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(target),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: target,
                start: 0,
                frames: 200,
                path: "target_with_out_feed.wav".into(),
            }],
        }))
        .unwrap();
    assert!(editor.project().audio_feeds().iter().any(|feed| {
        feed.source() == crate::RoutingOwner::Track(target) && feed.destination() == unrelated_b
    }));
    assert!(editor.undo());

    // Outgoing MIDI route from `target` blocks in-place bounce (which removes MIDI clips),
    // while new-track clip/range bounce stays allowed.
    editor
        .execute(Command::from(crate::RoutingCommand::SetMidiSource {
            destination: unrelated_b,
            source: Some(target),
        }))
        .unwrap();
    assert_eq!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Track(target), true)
            .unwrap_err()
            .to_string(),
        "bounce does not support external audio or midi routing"
    );
    assert!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Clips(vec![target_clip]), false)
            .is_ok()
    );
    assert!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Range(range.clone()), false)
            .is_ok()
    );
    assert!(editor.undo());

    // Only track inputs can follow a selection into an isolated bounce.
    let incoming_cases = [
        Command::from(crate::RoutingCommand::SetAudioFeed {
            source: crate::RoutingOwner::Track(unrelated_a),
            destination: target,
            gain: 0.5,
        }),
        Command::from(crate::RoutingCommand::SetAudioFeed {
            source: crate::RoutingOwner::Return(ret_a),
            destination: target,
            gain: 0.5,
        }),
        Command::from(crate::RoutingCommand::SetTrackOutput {
            track: unrelated_a,
            destination: crate::TrackOutputDestination::Track(target),
        }),
        Command::from(crate::RoutingCommand::SetMidiSource {
            destination: target,
            source: Some(unrelated_a),
        }),
    ];
    for command in incoming_cases {
        let track_input = matches!(
            command.as_routing(),
            Some(crate::RoutingCommand::SetAudioFeed {
                source: crate::RoutingOwner::Track(_),
                ..
            })
        );
        editor.execute(command).unwrap();
        for (bounce_target, in_place) in [
            (BounceTarget::Track(target), true),
            (BounceTarget::Clips(vec![target_clip]), false),
            (BounceTarget::Range(range.clone()), false),
            (
                BounceTarget::MergedRange {
                    range: range.clone(),
                    expand_groups: true,
                },
                false,
            ),
        ] {
            let plan = editor
                .project()
                .plan_arrangement_bounce(&bounce_target, in_place);
            if track_input
                && matches!(
                    bounce_target,
                    BounceTarget::Clips(_) | BounceTarget::Range(_)
                )
            {
                let plan = plan.unwrap();
                assert_eq!(plan.len(), 1);
                assert_eq!(plan[0].track, target);
                continue;
            }
            assert_eq!(
                plan.unwrap_err().to_string(),
                "bounce does not support external audio or midi routing"
            );
        }
        assert!(editor.undo());
    }
}

#[test]
fn group_bounce_routing_checks_scope_to_group_subtree() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 64).unwrap();
    let Created::Imported { track: child, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "child".into(),
            path: "child.wav".into(),
            sample_rate: 48_000,
            frames: 200,
        }))
        .unwrap()
    else {
        panic!("child")
    };
    editor
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track: child,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.wavetable"),
                1,
                vec![],
            )
            .unwrap(),
        }))
        .unwrap();
    let Created::Track(group) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[child]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let Created::Track(outside_a) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "outside a".into(),
        }))
        .unwrap()
    else {
        panic!("outside a")
    };
    let Created::Track(outside_b) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "outside b".into(),
        }))
        .unwrap()
    else {
        panic!("outside b")
    };
    editor
        .execute(Command::from(crate::DeviceCommand::InsertInstrument {
            track: outside_b,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.wavetable"),
                1,
                vec![],
            )
            .unwrap(),
        }))
        .unwrap();
    let Created::ReturnTrack(ret_a) = editor
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "ret a".into(),
        }))
        .unwrap()
    else {
        panic!("ret a")
    };
    let Created::ReturnTrack(ret_b) = editor
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "ret b".into(),
        }))
        .unwrap()
    else {
        panic!("ret b")
    };

    // Unrelated routing plus post-fader output & outgoing audio feed on the group bus
    // itself remain valid for both whole-group collapse and group range bounce.
    editor
        .execute(Command::from(crate::RoutingCommand::SetReturnFeed {
            source: ret_a,
            destination: ret_b,
            gain: 0.4,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::RoutingCommand::SetAudioFeed {
            source: crate::RoutingOwner::Track(outside_a),
            destination: outside_b,
            gain: 0.5,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::RoutingCommand::SetMidiSource {
            destination: outside_b,
            source: Some(outside_a),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::RoutingCommand::SetTrackOutput {
            track: group,
            destination: crate::TrackOutputDestination::Return(ret_a),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::RoutingCommand::SetAudioFeed {
            source: crate::RoutingOwner::Track(group),
            destination: outside_b,
            gain: 0.8,
        }))
        .unwrap();

    let group_range = TimeRange::new(vec![group], 0, 200).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Range(group_range.clone()),
            in_place: false,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: group,
                start: 0,
                frames: 200,
                path: "group_range.wav".into(),
            }],
        }))
        .unwrap();
    let range_copy = editor
        .project()
        .tracks()
        .iter()
        .find(|track| track.name() == "bus bounce")
        .unwrap();
    assert_eq!(
        range_copy.output_destination(),
        crate::TrackOutputDestination::Return(ret_a)
    );
    editor.project().validate_playback_routing().unwrap();
    assert!(editor.undo());

    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(group),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: group,
                start: 0,
                frames: 200,
                path: "group_collapse.wav".into(),
            }],
        }))
        .unwrap();
    assert_eq!(
        editor.project().track(group).unwrap().output_destination(),
        crate::TrackOutputDestination::Return(ret_a)
    );
    assert!(editor.project().audio_feeds().iter().any(|feed| {
        feed.source() == crate::RoutingOwner::Track(group) && feed.destination() == outside_b
    }));
    editor.project().validate_playback_routing().unwrap();
    assert!(editor.undo());

    // Any child with non-default output or incoming routing into the subtree refuses both.
    let subtree_refusals = [
        Command::from(crate::RoutingCommand::SetTrackOutput {
            track: child,
            destination: crate::TrackOutputDestination::Main,
        }),
        Command::from(crate::RoutingCommand::SetTrackOutput {
            track: child,
            destination: crate::TrackOutputDestination::SendsOnly,
        }),
        Command::from(crate::RoutingCommand::SetAudioFeed {
            source: crate::RoutingOwner::Track(outside_a),
            destination: child,
            gain: 0.5,
        }),
        Command::from(crate::RoutingCommand::SetTrackOutput {
            track: outside_a,
            destination: crate::TrackOutputDestination::Track(group),
        }),
        Command::from(crate::RoutingCommand::SetMidiSource {
            destination: child,
            source: Some(outside_a),
        }),
    ];
    for command in subtree_refusals {
        editor.execute(command).unwrap();
        assert_eq!(
            editor
                .project()
                .plan_arrangement_bounce(&BounceTarget::Track(group), true)
                .unwrap_err()
                .to_string(),
            "bounce does not support external audio or midi routing"
        );
        assert_eq!(
            editor
                .project()
                .plan_arrangement_bounce(&BounceTarget::Range(group_range.clone()), false)
                .unwrap_err()
                .to_string(),
            "bounce does not support external audio or midi routing"
        );
        assert!(editor.undo());
    }

    // Outgoing audio feed or MIDI route from a child refuses whole-group collapse
    // because deleting children would destroy those routes.
    for command in [
        Command::from(crate::RoutingCommand::SetAudioFeed {
            source: crate::RoutingOwner::Track(child),
            destination: outside_b,
            gain: 0.5,
        }),
        Command::from(crate::RoutingCommand::SetMidiSource {
            destination: outside_b,
            source: Some(child),
        }),
    ] {
        editor.execute(command).unwrap();
        assert_eq!(
            editor
                .project()
                .plan_arrangement_bounce(&BounceTarget::Track(group), true)
                .unwrap_err()
                .to_string(),
            "bounce does not support external audio or midi routing"
        );
        assert!(editor.undo());
    }
}

#[test]
fn new_track_bounce_enforces_project_wide_gain_point_limit() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    let tracks_needed = crate::MAX_GAIN_POINTS / crate::MAX_GAIN_POINTS_PER_TRACK;
    for idx in 1..tracks_needed {
        editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: format!("filler {idx}"),
            }))
            .unwrap();
    }
    let full_lane: Vec<crate::GainPoint> = (0..crate::MAX_GAIN_POINTS_PER_TRACK)
        .map(|i| crate::GainPoint {
            incoming_gain: None,
            beat: crate::BeatTime::from_quarters(i as u64).unwrap(),
            gain: 1.0,
            outgoing: crate::GainInterpolation::Linear,
        })
        .collect();
    let mut snapshot = editor.project().snapshot();
    // Fill 64 tracks with MAX_GAIN_POINTS_PER_TRACK (1,024) each => exactly MAX_GAIN_POINTS (65,536).
    for track_snap in &mut snapshot.tracks {
        track_snap.gain_envelope = full_lane.clone();
    }
    let project = Project::from_snapshot(snapshot).unwrap();
    let mut editor = crate::Editor::new(project, 8).unwrap();
    let before = editor.project().clone();

    let err = editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Clips(vec![clip]),
            in_place: false,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track,
                start: 0,
                frames: 48_000,
                path: "bounce.wav".into(),
            }],
        }))
        .unwrap_err();
    assert_eq!(err.to_string(), "project gain lane limit reached");
    assert_eq!(editor.project(), &before);
    assert!(Project::from_snapshot(editor.project().snapshot()).is_ok());

    // In-place bounce does not duplicate gain lanes and still succeeds with a reopenable snapshot.
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(track),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track,
                start: 0,
                frames: 48_000,
                path: "bounce-in-place.wav".into(),
            }],
        }))
        .unwrap();
    assert!(Project::from_snapshot(editor.project().snapshot()).is_ok());
}

#[test]
fn bounce_drop_with_release_tail_preserves_clips_past_dropped_span() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported {
        track: src_track,
        clip: src_clip,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "src.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("source import")
    };
    let Created::Imported {
        track: dst_track,
        clip: neighbor,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "dest".into(),
            path: "neighbor.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("neighbor import")
    };
    editor
        .execute(Command::from(crate::ClipCommand::MoveClip {
            clip: neighbor,
            track: dst_track,
            start: 100,
        }))
        .unwrap();

    // Drop the bounced clip (visible span 100, rendered tail 250) onto dst_track at frame 0,
    // immediately ahead of `neighbor` at [100, 200).
    let Created::Clips { first: dropped, .. } = editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Clips(vec![src_clip]),
            in_place: false,
            adoption: BounceAdoption::Drop(BounceDrop {
                anchor: src_clip,
                track: dst_track,
                position: crate::ClipGroupPosition::Audio(0),
            }),
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: src_track,
                start: 0,
                frames: 250,
                path: "bounced-with-tail.wav".into(),
            }],
        }))
        .unwrap()
    else {
        panic!("expected dropped clip")
    };

    let dst = editor.project().track(dst_track).unwrap();
    let dropped_clip = editor.project().clip(dropped).unwrap();
    let neighbor_clip = editor.project().clip(neighbor).unwrap();
    assert_eq!((dropped_clip.start(), dropped_clip.duration()), (0, 100));
    assert_eq!(dropped_clip.source_length(), 100);
    assert_eq!(
        editor
            .project()
            .asset(dropped_clip.asset())
            .unwrap()
            .playback_frames(),
        250,
        "rendered tail must remain in the registered asset for edge extension"
    );
    assert_eq!(
        (neighbor_clip.start(), neighbor_clip.duration()),
        (100, 100),
        "neighbor clip past the visible dropped span must remain intact"
    );
    assert_eq!(dst.clips().len(), 2);
}

#[test]
fn bounce_planning_validates_incoming_and_inplace_outgoing_device_output_routes() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported {
        track: track_a,
        clip: clip_a,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "a".into(),
            path: "a.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("track a")
    };
    let Created::Imported {
        track: track_b,
        clip: clip_b,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "b".into(),
            path: "b.wav".into(),
            sample_rate: 48_000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("track b")
    };
    let fx = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.test.fx"),
        1,
        vec![],
    )
    .unwrap();
    let Created::Device(dev_a) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: track_a,
            before: None,
            state: fx,
        }))
        .unwrap()
    else {
        panic!("device a")
    };
    editor
        .execute(Command::from(crate::RoutingCommand::SetDeviceOutputRoute {
            device: dev_a,
            bus_index: 1,
            destination: Some(crate::DeviceOutputDestination::Track(track_b)),
        }))
        .unwrap();

    // Bouncing the receiving track (clips, range, or whole-track) must be refused.
    for (target, in_place) in [
        (BounceTarget::Clips(vec![clip_b]), false),
        (
            BounceTarget::Range(TimeRange::new(vec![track_b], 0, 100).unwrap()),
            false,
        ),
        (BounceTarget::Track(track_b), true),
    ] {
        assert_eq!(
            editor
                .project()
                .plan_arrangement_bounce(&target, in_place)
                .unwrap_err()
                .0,
            "bounce does not support external audio or midi routing"
        );
    }

    // In-place whole-track bounce of the source track removes devices and must be refused.
    assert_eq!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Track(track_a), true)
            .unwrap_err()
            .0,
        "bounce does not support external audio or midi routing"
    );

    // Non-in-place clip bounce of the source track keeps the live route intact and succeeds.
    assert!(
        editor
            .project()
            .plan_arrangement_bounce(&BounceTarget::Clips(vec![clip_a]), false)
            .is_ok()
    );

    // Merged bounce containing BOTH source and destination tracks keeps the route internal.
    let both = BounceTarget::MergedRange {
        range: TimeRange::new(vec![track_a, track_b], 0, 100).unwrap(),
        expand_groups: false,
    };
    assert!(
        editor
            .project()
            .plan_arrangement_bounce(&both, false)
            .is_ok()
    );
}

#[test]
fn in_place_bounce_commit_resets_out_section_count_and_preserves_undo() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    for (name, path) in [("solo", "solo.wav"), ("member", "member.wav")] {
        editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: name.into(),
                path: path.into(),
                sample_rate: 48_000,
                frames: 200,
            }))
            .unwrap();
    }
    let solo = editor.project().tracks()[0].id();
    let member = editor.project().tracks()[1].id();
    let Created::Track(group) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[member]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("expected group");
    };
    let fx = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::new("hex.utility").unwrap(),
        1,
        b"out".to_vec(),
    )
    .unwrap();
    for owner in [
        crate::DeviceChainOwner::Track(solo),
        crate::DeviceChainOwner::Track(group),
    ] {
        editor
            .execute(Command::from(crate::DeviceCommand::InsertDeviceInSection {
                owner,
                section: crate::DeviceChainSection::Out,
                before: None,
                state: fx.clone(),
            }))
            .unwrap();
    }
    assert_eq!(editor.project().track(solo).unwrap().out_device_count(), 1);
    assert_eq!(editor.project().track(group).unwrap().out_device_count(), 1);

    // 1. Whole-track in-place bounce clears devices and resets out_device_count.
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(solo),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: solo,
                start: 0,
                frames: 200,
                path: "solo_in_place.wav".into(),
            }],
        }))
        .unwrap();
    assert_eq!(editor.project().track(solo).unwrap().out_device_count(), 0);
    // Subsequent main-section insert stays in the main section (not out).
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: solo,
            before: None,
            state: fx.clone(),
        }))
        .unwrap();
    assert_eq!(editor.project().track(solo).unwrap().out_device_count(), 0);
    assert!(editor.undo());
    assert!(editor.undo());
    assert_eq!(editor.project().track(solo).unwrap().out_device_count(), 1);

    // 2. In-place group collapse resets the collapsed group's out_device_count.
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(group),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: BounceSource::Arrangement,
                track: group,
                start: 0,
                frames: 200,
                path: "bus_in_place.wav".into(),
            }],
        }))
        .unwrap();
    let collapsed = editor.project().track(group).unwrap();
    assert!(!collapsed.is_group());
    assert!(collapsed.devices().is_empty());
    assert_eq!(collapsed.out_device_count(), 0);
    assert!(editor.undo());
    assert_eq!(editor.project().track(group).unwrap().out_device_count(), 1);
}

#[test]
fn grouped_child_whole_track_in_place_bounce_preserves_group_and_supports_multi_select_and_undo() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported {
        track: child_a,
        clip: clip_a,
        ..
    } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "kick".into(),
            path: "kick.wav".into(),
            sample_rate: 48_000,
            frames: 200,
        }))
        .unwrap()
    else {
        panic!("import kick")
    };
    let Created::Imported { track: child_b, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "snare".into(),
            path: "snare.wav".into(),
            sample_rate: 48_000,
            frames: 300,
        }))
        .unwrap()
    else {
        panic!("import snare")
    };
    let Created::Track(inner) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[child_a, child_b]).unwrap(),
            name: "kit".into(),
        }))
        .unwrap()
    else {
        panic!("inner group")
    };
    let Created::Track(outer) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[inner]).unwrap(),
            name: "drums".into(),
        }))
        .unwrap()
    else {
        panic!("outer group")
    };
    let fx = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::new("hex.test.fx").unwrap(),
        1,
        vec![1],
    )
    .unwrap();
    for owner in [child_a, child_b, inner, outer] {
        editor
            .execute(Command::from(crate::DeviceCommand::InsertDevice {
                track: owner,
                before: None,
                state: fx.clone(),
            }))
            .unwrap();
    }
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDeviceInSection {
            owner: crate::DeviceChainOwner::Track(child_a),
            section: crate::DeviceChainSection::Out,
            before: None,
            state: fx.clone(),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::Gain {
            track: child_a,
            gain: 0.75,
        }))
        .unwrap();
    let Created::Scene(scene) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "loop".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    editor
        .execute(Command::from(
            crate::ClipCommand::CopyArrangementAudioClipToSession {
                source: clip_a,
                scene,
            },
        ))
        .unwrap();

    let before = editor.project().snapshot();

    // 1. Single grouped child whole-track in-place bounce (Arrangement + Console).
    let plan = editor
        .project()
        .plan_arrangement_bounce(&BounceTarget::Track(child_a), true)
        .unwrap();
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0].source, BounceSource::Arrangement);
    assert_eq!(
        (plan[0].track, plan[0].start, plan[0].end),
        (child_a, 0, 200)
    );
    assert!(matches!(plan[1].source, BounceSource::Console { .. }));
    let files = plan
        .iter()
        .enumerate()
        .map(|(i, item)| BounceFile {
            source: item.source,
            track: item.track,
            start: item.start,
            frames: item.end - item.start,
            path: format!("child-a-{i}.wav").into(),
        })
        .collect();
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Track(child_a),
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files,
        }))
        .unwrap();

    let bounced_a = editor.project().track(child_a).unwrap();
    assert_eq!(bounced_a.parent_group(), Some(inner));
    assert!(bounced_a.devices().is_empty());
    assert_eq!(bounced_a.out_device_count(), 0);
    assert_eq!(bounced_a.gain(), 0.75);
    assert_eq!(bounced_a.clips().len(), 1);
    assert_eq!(editor.project().track(child_b).unwrap().devices().len(), 1);
    assert!(editor.project().track(inner).unwrap().is_group());
    assert_eq!(editor.project().track(inner).unwrap().devices().len(), 1);
    assert!(editor.project().track(outer).unwrap().is_group());
    assert_eq!(editor.project().track(outer).unwrap().devices().len(), 1);
    assert!(editor.next_history_requires_stopped_bounce(false));

    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);
    assert!(editor.redo());
    assert!(
        editor
            .project()
            .track(child_a)
            .unwrap()
            .devices()
            .is_empty()
    );
    assert_eq!(
        editor.project().track(child_a).unwrap().parent_group(),
        Some(inner)
    );
    assert!(editor.undo());

    // 2. Multi-track selection of sibling children bounces both in place while keeping the group.
    let target = BounceTarget::Tracks(vec![child_a, child_b]);
    let multi_plan = editor
        .project()
        .plan_arrangement_bounce(&target, true)
        .unwrap();
    assert_eq!(multi_plan.len(), 3);
    let multi_files = multi_plan
        .iter()
        .enumerate()
        .map(|(i, item)| BounceFile {
            source: item.source,
            track: item.track,
            start: item.start,
            frames: item.end - item.start,
            path: format!("multi-child-{i}.wav").into(),
        })
        .collect();
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target,
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: multi_files,
        }))
        .unwrap();
    assert_eq!(
        editor.project().track(child_a).unwrap().parent_group(),
        Some(inner)
    );
    assert_eq!(
        editor.project().track(child_b).unwrap().parent_group(),
        Some(inner)
    );
    assert!(
        editor
            .project()
            .track(child_a)
            .unwrap()
            .devices()
            .is_empty()
    );
    assert!(
        editor
            .project()
            .track(child_b)
            .unwrap()
            .devices()
            .is_empty()
    );
    assert!(editor.project().track(inner).unwrap().is_group());
    assert_eq!(editor.project().track(inner).unwrap().devices().len(), 1);
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);
}

#[test]
fn merged_range_inside_group_places_bounce_inside_common_group_after_last_selected() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut ids = Vec::new();
    for (index, name) in [
        "sib_before",
        "sub_a",
        "sub_b",
        "sub_c",
        "sib_after",
        "outside",
    ]
    .into_iter()
    .enumerate()
    {
        editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: name.into(),
                path: format!("group-merge-{index}.wav").into(),
                sample_rate: 48_000,
                frames: 400,
            }))
            .unwrap();
        ids.push(editor.project().tracks().last().unwrap().id());
    }
    let [sib_before, sub_a, sub_b, sub_c, sib_after, outside] = ids.try_into().unwrap();
    let Created::Track(inner) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[sub_a, sub_b, sub_c]).unwrap(),
            name: "inner".into(),
        }))
        .unwrap()
    else {
        panic!("expected inner group");
    };
    let Created::Track(outer) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[sib_before, inner, sib_after]).unwrap(),
            name: "outer".into(),
        }))
        .unwrap()
    else {
        panic!("expected outer group");
    };

    let commit_merged = |editor: &mut crate::Editor,
                         tracks: Vec<TrackId>,
                         path: &str|
     -> (usize, TrackId, Option<TrackId>) {
        let target = BounceTarget::MergedRange {
            range: TimeRange::new(tracks, 0, 200).unwrap(),
            expand_groups: true,
        };
        let plan = editor
            .project()
            .plan_arrangement_bounce(&target, false)
            .unwrap();
        assert_eq!(plan.len(), 1);
        editor
            .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
                target,
                in_place: false,
                adoption: BounceAdoption::NewTracksMutingSources,
                files: vec![BounceFile {
                    source: plan[0].source,
                    track: plan[0].track,
                    start: plan[0].start,
                    frames: plan[0].end - plan[0].start,
                    path: path.into(),
                }],
            }))
            .unwrap();
        editor.project().track_hierarchy().unwrap();
        editor.project().validate_playback_routing().unwrap();
        let (index, track) = editor
            .project()
            .tracks()
            .iter()
            .enumerate()
            .find(|(_, t)| t.name() == "bounce")
            .unwrap();
        (index, track.id(), track.parent_group())
    };

    // Canonical order: [outer, sib_before, inner, sub_a, sub_b, sub_c, sib_after, outside]
    let before = editor.project().snapshot();

    // 1. Multiple tracks inside `inner` (not all children): placed inside `inner` right below `sub_b`.
    let (index, bounce_id, parent) = commit_merged(&mut editor, vec![sub_a, sub_b], "m1.wav");
    assert_eq!(parent, Some(inner));
    assert_eq!(
        editor
            .project()
            .tracks()
            .iter()
            .map(crate::Track::id)
            .collect::<Vec<_>>(),
        vec![
            outer, sib_before, inner, sub_a, sub_b, bounce_id, sub_c, sib_after, outside
        ]
    );
    assert_eq!(index, 5);
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);

    // 2. All children of `inner`: placed inside `inner` at the bottom (after `sub_c`, before `sib_after`).
    let (index, bounce_id, parent) =
        commit_merged(&mut editor, vec![sub_a, sub_b, sub_c], "m2.wav");
    assert_eq!(parent, Some(inner));
    assert_eq!(
        editor
            .project()
            .tracks()
            .iter()
            .map(crate::Track::id)
            .collect::<Vec<_>>(),
        vec![
            outer, sib_before, inner, sub_a, sub_b, sub_c, bounce_id, sib_after, outside
        ]
    );
    assert_eq!(index, 6);
    assert!(editor.undo());

    // 3. Spanning `inner` child and `outer` sibling: placed inside common group `outer` after `sib_after`.
    let (index, bounce_id, parent) = commit_merged(&mut editor, vec![sub_b, sib_after], "m3.wav");
    assert_eq!(parent, Some(outer));
    assert_eq!(
        editor
            .project()
            .tracks()
            .iter()
            .map(crate::Track::id)
            .collect::<Vec<_>>(),
        vec![
            outer, sib_before, inner, sub_a, sub_b, sub_c, sib_after, bounce_id, outside
        ]
    );
    assert_eq!(index, 7);
    assert!(editor.undo());

    // 4. Last selected deeper than common group (`sib_before` + `sub_a`): placed inside `outer` after `inner` subtree.
    let (index, bounce_id, parent) = commit_merged(&mut editor, vec![sib_before, sub_a], "m4.wav");
    assert_eq!(parent, Some(outer));
    assert_eq!(
        editor
            .project()
            .tracks()
            .iter()
            .map(crate::Track::id)
            .collect::<Vec<_>>(),
        vec![
            outer, sib_before, inner, sub_a, sub_b, sub_c, bounce_id, sib_after, outside
        ]
    );
    assert_eq!(index, 6);
    assert!(editor.undo());

    // 5. Selecting `inner` group itself inside `outer`: placed inside `outer` after `inner` (not double-routed into `inner`).
    let (index, bounce_id, parent) =
        commit_merged(&mut editor, vec![inner, sub_a, sub_b], "m5.wav");
    assert_eq!(parent, Some(outer));
    assert_eq!(
        editor
            .project()
            .tracks()
            .iter()
            .map(crate::Track::id)
            .collect::<Vec<_>>(),
        vec![
            outer, sib_before, inner, sub_a, sub_b, sub_c, bounce_id, sib_after, outside
        ]
    );
    assert_eq!(index, 6);
    assert!(editor.undo());

    // 6. Selecting top-level `outer` group or crossing outside to `outside`: placed at top level.
    let (_, bounce_id, parent) = commit_merged(&mut editor, vec![outer, sub_a], "m6.wav");
    assert_eq!(parent, None);
    assert_eq!(
        editor
            .project()
            .tracks()
            .iter()
            .map(crate::Track::id)
            .collect::<Vec<_>>(),
        vec![
            outer, sib_before, inner, sub_a, sub_b, sub_c, sib_after, bounce_id, outside
        ]
    );
    assert!(editor.undo());

    let (_, bounce_id, parent) = commit_merged(&mut editor, vec![sub_a, outside], "m7.wav");
    assert_eq!(parent, None);
    assert_eq!(
        editor
            .project()
            .tracks()
            .iter()
            .map(crate::Track::id)
            .collect::<Vec<_>>(),
        vec![
            outer, sib_before, inner, sub_a, sub_b, sub_c, sib_after, outside, bounce_id
        ]
    );
    assert!(editor.undo());
}

#[test]
fn commit_arrangement_bounce_respects_auto_group_color_and_preserves_staging_invariants() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut tracks = Vec::new();
    for (index, name) in ["a", "b"].into_iter().enumerate() {
        editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: name.into(),
                path: format!("auto-color-{index}.wav").into(),
                sample_rate: 48_000,
                frames: 400,
            }))
            .unwrap();
        tracks.push(editor.project().tracks().last().unwrap().id());
    }
    let [a, b] = tracks.try_into().unwrap();
    let Created::Track(group) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[a, b]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("expected group");
    };
    editor
        .execute(Command::from(crate::TrackCommand::SetTrackColor {
            track: group,
            color: crate::ElementColor::Cyan,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::SetTrackColor {
            track: a,
            color: crate::ElementColor::Amber,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::SetTrackColor {
            track: b,
            color: crate::ElementColor::Rose,
        }))
        .unwrap();

    let clip_a = editor.project().track(a).unwrap().clips()[0].id();

    // 1. New-track clip bounce: off keeps source track color, on adopts group color.
    for (auto_color, expected_color, path) in [
        (false, crate::ElementColor::Amber, "clip-off.wav"),
        (true, crate::ElementColor::Cyan, "clip-on.wav"),
    ] {
        let target = BounceTarget::Clips(vec![clip_a]);
        let plan = editor
            .project()
            .plan_arrangement_bounce(&target, false)
            .unwrap();
        let Created::Clips { first, .. } = editor
            .execute(
                Command::from(crate::ClipCommand::CommitArrangementBounce {
                    target,
                    in_place: false,
                    adoption: BounceAdoption::NewTracks,
                    files: vec![BounceFile {
                        source: plan[0].source,
                        track: plan[0].track,
                        start: plan[0].start,
                        frames: plan[0].end - plan[0].start,
                        path: path.into(),
                    }],
                })
                .with_auto_group_color(auto_color),
            )
            .unwrap()
        else {
            panic!("expected bounced clip");
        };
        let bounced_track = editor
            .project()
            .tracks()
            .iter()
            .find(|t| t.clips().iter().any(|c| c.id() == first))
            .unwrap();
        assert_eq!(bounced_track.parent_group(), Some(group));
        assert_eq!(bounced_track.color(), expected_color);
        assert!(editor.undo());
    }

    // 2. Merged-range bounce inside group adopts group color when enabled.
    {
        let target = BounceTarget::MergedRange {
            range: TimeRange::new(vec![a, b], 0, 200).unwrap(),
            expand_groups: true,
        };
        let plan = editor
            .project()
            .plan_arrangement_bounce(&target, false)
            .unwrap();
        let Created::Clips { first, .. } = editor
            .execute(
                Command::from(crate::ClipCommand::CommitArrangementBounce {
                    target,
                    in_place: false,
                    adoption: BounceAdoption::NewTracksMutingSources,
                    files: vec![BounceFile {
                        source: plan[0].source,
                        track: plan[0].track,
                        start: plan[0].start,
                        frames: plan[0].end - plan[0].start,
                        path: "merged-on.wav".into(),
                    }],
                })
                .with_auto_group_color(true),
            )
            .unwrap()
        else {
            panic!("expected merged bounce clip");
        };
        let bounced_track = editor
            .project()
            .tracks()
            .iter()
            .find(|t| t.clips().iter().any(|c| c.id() == first))
            .unwrap();
        assert_eq!(bounced_track.parent_group(), Some(group));
        assert_eq!(bounced_track.color(), crate::ElementColor::Cyan);
        assert!(editor.undo());
    }

    // 3. In-place bounce wrapped in WithAutoGroupColor keeps stopped_bounce,
    // preserves the existing track color, and cleans up clip aliases.
    editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
            vec![clip_a],
        )))
        .unwrap();
    let alias_clip = editor.project().track(a).unwrap().clips()[1].id();
    assert!(editor.project().clip_alias(clip_a).is_some());
    assert!(editor.project().clip_alias(alias_clip).is_some());

    let target = BounceTarget::Track(a);
    let plan = editor
        .project()
        .plan_arrangement_bounce(&target, true)
        .unwrap();
    editor
        .execute(
            Command::from(crate::ClipCommand::CommitArrangementBounce {
                target,
                in_place: true,
                adoption: BounceAdoption::NewTracks,
                files: vec![BounceFile {
                    source: plan[0].source,
                    track: plan[0].track,
                    start: plan[0].start,
                    frames: plan[0].end - plan[0].start,
                    path: "in-place-on.wav".into(),
                }],
            })
            .with_auto_group_color(true),
        )
        .unwrap();
    assert!(
        editor.next_history_requires_stopped_bounce(false),
        "WithAutoGroupColor must preserve stopped_bounce staging flag"
    );
    assert_eq!(
        editor.project().track(a).unwrap().color(),
        crate::ElementColor::Amber
    );
    assert!(!editor.project().has_clip_aliases());
}

#[test]
fn merge_into_clips_and_range_plan_commit_bake_target_mute_sources_and_undo() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut tracks = Vec::new();
    for (index, name) in ["src_a", "src_b", "dest"].into_iter().enumerate() {
        editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: name.into(),
                path: format!("merge-into-{index}.wav").into(),
                sample_rate: 48_000,
                frames: 400,
            }))
            .unwrap();
        tracks.push(editor.project().tracks().last().unwrap().id());
    }
    let [src_a, src_b, dest] = tracks.try_into().unwrap();
    let clip_a = editor.project().track(src_a).unwrap().clips()[0].id();
    let clip_dest = editor.project().track(dest).unwrap().clips()[0].id();

    // Give dest a live gain, balance, and an effect device so we verify baking.
    editor
        .execute(Command::from(crate::TrackCommand::Gain {
            track: dest,
            gain: 0.5,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::Balance {
            track: dest,
            balance: -0.25,
        }))
        .unwrap();
    let effect_state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
        1,
        vec![0],
    )
    .unwrap();
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: dest,
            before: None,
            state: effect_state,
        }))
        .unwrap();

    // Validation refusals: in_place == false, NewTracksMutingSources adoption.
    let valid_clips = BounceTarget::MergeInto {
        source: crate::BounceMergeSource::Clips {
            clips: vec![clip_a],
            anchor: clip_a,
            position: crate::ClipGroupPosition::Audio(200),
        },
        target: dest,
    };
    assert!(
        editor
            .project()
            .validate_bounce_adoption(&valid_clips, false, BounceAdoption::NewTracks)
            .is_err()
    );
    assert!(
        editor
            .project()
            .validate_bounce_adoption(&valid_clips, true, BounceAdoption::NewTracksMutingSources)
            .is_err()
    );

    // 1. Clips MergeInto: src_a [0, 400) shifted to [200, 600) merged with dest [0, 400) -> [0, 600).
    let before = editor.project().snapshot();
    let plan = editor
        .project()
        .plan_arrangement_bounce(&valid_clips, true)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].track, dest);
    assert_eq!((plan[0].start, plan[0].end), (0, 600));
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: valid_clips,
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: plan[0].source,
                track: plan[0].track,
                start: plan[0].start,
                frames: 640, // includes release tail
                path: "merged-dest-1.wav".into(),
            }],
        }))
        .unwrap();
    assert!(editor.next_history_requires_stopped_bounce(false));
    let baked = editor.project().track(dest).unwrap();
    assert!(baked.devices().is_empty());
    assert_eq!(baked.gain(), 1.0);
    assert_eq!(baked.balance(), 0.0);
    assert_eq!(baked.clips().len(), 1);
    assert_ne!(baked.clips()[0].id(), clip_dest);
    assert_eq!(
        (baked.clips()[0].start(), baked.clips()[0].duration()),
        (0, 640)
    );
    assert!(!editor.project().clip(clip_a).unwrap().active());
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);

    // 2. Range MergeInto across [src_a, src_b] [100, 300) shifted to start=500 -> [0, 700).
    let range = TimeRange::new(vec![src_a, src_b], 100, 300).unwrap();
    let range_target = BounceTarget::MergeInto {
        source: crate::BounceMergeSource::Range {
            range: range.clone(),
            expand_groups: true,
            start: 500,
        },
        target: dest,
    };
    let plan = editor
        .project()
        .plan_arrangement_bounce(&range_target, true)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!((plan[0].start, plan[0].end), (0, 700));
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: range_target,
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: plan[0].source,
                track: plan[0].track,
                start: plan[0].start,
                frames: 700,
                path: "merged-dest-2.wav".into(),
            }],
        }))
        .unwrap();
    assert!(editor.project().track(dest).unwrap().devices().is_empty());
    assert_eq!(
        editor
            .project()
            .time_range_has_active_clips(&range)
            .unwrap(),
        Some(false)
    );
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);

    // 3. Same-track Clips MergeInto: drag clip_dest [0, 400) onto dest at 200 -> [0, 600),
    // baking dest in place without failing or muting the baked clip.
    let self_clips = BounceTarget::MergeInto {
        source: crate::BounceMergeSource::Clips {
            clips: vec![clip_dest],
            anchor: clip_dest,
            position: crate::ClipGroupPosition::Audio(200),
        },
        target: dest,
    };
    let plan = editor
        .project()
        .plan_arrangement_bounce(&self_clips, true)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].track, dest);
    assert_eq!((plan[0].start, plan[0].end), (0, 600));
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: self_clips,
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: plan[0].source,
                track: plan[0].track,
                start: plan[0].start,
                frames: 600,
                path: "merged-self-clips.wav".into(),
            }],
        }))
        .unwrap();
    let baked_self = editor.project().track(dest).unwrap();
    assert!(baked_self.devices().is_empty());
    assert_eq!(baked_self.clips().len(), 1);
    assert!(baked_self.clips()[0].active());
    assert_eq!(
        (
            baked_self.clips()[0].start(),
            baked_self.clips()[0].duration()
        ),
        (0, 600)
    );
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);

    // 4. Multi-track Range MergeInto including dest ([src_a, dest] [100, 300) onto dest at 500):
    // bakes dest into [0, 700) keeping dest's baked clip active while muting src_a's range.
    let mixed_range = TimeRange::new(vec![src_a, dest], 100, 300).unwrap();
    let self_range_target = BounceTarget::MergeInto {
        source: crate::BounceMergeSource::Range {
            range: mixed_range,
            expand_groups: true,
            start: 500,
        },
        target: dest,
    };
    let plan = editor
        .project()
        .plan_arrangement_bounce(&self_range_target, true)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!((plan[0].start, plan[0].end), (0, 700));
    editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: self_range_target,
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: plan[0].source,
                track: plan[0].track,
                start: plan[0].start,
                frames: 700,
                path: "merged-self-range.wav".into(),
            }],
        }))
        .unwrap();
    let baked_mixed = editor.project().track(dest).unwrap();
    assert!(baked_mixed.devices().is_empty());
    assert_eq!(baked_mixed.clips().len(), 1);
    assert!(
        baked_mixed.clips()[0].active(),
        "dest's freshly baked merged clip must stay active when dest is in source range"
    );
    assert_eq!(
        editor
            .project()
            .time_range_has_active_clips(&TimeRange::new(vec![src_a], 100, 300).unwrap())
            .unwrap(),
        Some(false),
        "external source track range must still be muted"
    );
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);
}

#[test]
fn paste_clipboard_bounce_overwrites_target_span_preserves_target_devices_and_undoes_atomically() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(crate::ClipCommand::AddAsset {
            path: "src.wav".into(),
            sample_rate: 48_000,
            frames: 8_000,
        }))
        .unwrap()
    else {
        panic!("asset");
    };
    let Created::Track(src_a) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "src a".into(),
        }))
        .unwrap()
    else {
        panic!("src_a");
    };
    let Created::Track(src_b) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "src b".into(),
        }))
        .unwrap()
    else {
        panic!("src_b");
    };
    let Created::Track(dest) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "dest".into(),
        }))
        .unwrap()
    else {
        panic!("dest");
    };
    let Created::Track(group) = editor
        .execute(Command::from(crate::TrackCommand::GroupTracks {
            tracks: crate::TrackSelectionIds::new(&[src_b]).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };
    editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: dest,
            before: None,
            state: test_instrument_state().unwrap(),
        }))
        .unwrap();
    let Created::Clip(clip_a) = editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track: src_a,
            asset,
            start: 0,
            duration: 2_000,
            source_offset: 0,
            source_length: 2_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("clip_a");
    };
    editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track: src_b,
            asset,
            start: 1_000,
            duration: 2_000,
            source_offset: 0,
            source_length: 2_000,
            looping: false,
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track: dest,
            asset,
            start: 0,
            duration: 6_000,
            source_offset: 0,
            source_length: 6_000,
            looping: false,
        }))
        .unwrap();

    // 1. ClipClipboard paste-bounce: refuses group target, in_place, and muting adoption.
    let clip_clipboard = std::sync::Arc::new(editor.project().capture_clips(&[clip_a]).unwrap());
    let group_target = BounceTarget::PasteClipboard {
        source: crate::BouncePasteSource::Clips(clip_clipboard.clone()),
        track: group,
        start: 2_000,
    };
    assert!(
        editor
            .project()
            .plan_arrangement_bounce(&group_target, false)
            .is_err()
    );

    let clips_target = BounceTarget::PasteClipboard {
        source: crate::BouncePasteSource::Clips(clip_clipboard),
        track: dest,
        start: 2_000,
    };
    assert!(clips_target.includes_tails());
    assert!(
        editor
            .project()
            .validate_bounce_adoption(&clips_target, true, BounceAdoption::NewTracks)
            .is_err()
    );
    assert!(
        editor
            .project()
            .validate_bounce_adoption(&clips_target, false, BounceAdoption::NewTracksMutingSources,)
            .is_err()
    );

    let before = editor.project().snapshot();
    let plan = editor
        .project()
        .plan_arrangement_bounce(&clips_target, false)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].track, dest);
    assert_eq!((plan[0].start, plan[0].end), (2_000, 4_000));
    let dest_device_id = editor.project().track(dest).unwrap().devices()[0].id();

    let Created::Clip(pasted_clip) = editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: clips_target,
            in_place: false,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: plan[0].source,
                track: plan[0].track,
                start: plan[0].start,
                frames: 2_600, // 2_000 span + 600-frame release tail
                path: "paste-bounce-clips.wav".into(),
            }],
        }))
        .unwrap()
    else {
        panic!("expected Created::Clip");
    };
    let dest_after = editor.project().track(dest).unwrap();
    assert_eq!(dest_after.devices().len(), 1);
    assert_eq!(dest_after.devices()[0].id(), dest_device_id);
    assert!(editor.project().clip(clip_a).unwrap().active());
    let mut spans: Vec<(u64, u64)> = dest_after
        .clips()
        .iter()
        .map(|c| (c.start(), c.duration()))
        .collect();
    spans.sort();
    assert_eq!(
        spans,
        vec![(0, 2_000), (2_000, 2_000), (4_000, 2_000)],
        "paste-bounce overwrites [2_000, 4_000) while keeping exterior segments and tail in asset"
    );
    let pasted = editor.project().clip(pasted_clip).unwrap();
    assert_eq!((pasted.start(), pasted.duration()), (2_000, 2_000));
    assert_eq!(
        editor.project().asset(pasted.asset()).unwrap().frames(),
        2_600
    );

    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);
    assert!(editor.redo());
    assert_eq!(editor.project().track(dest).unwrap().clips().len(), 3);
    assert!(editor.undo());

    // 2. RangeClipboard paste-bounce across [src_a, src_b] [500, 2_500) pasted at start=1_000.
    let range = TimeRange::new(vec![src_a, src_b], 500, 2_500).unwrap();
    let range_clipboard = std::sync::Arc::new(editor.project().capture_time_range(&range).unwrap());
    let range_target = BounceTarget::PasteClipboard {
        source: crate::BouncePasteSource::Range(range_clipboard),
        track: dest,
        start: 1_000,
    };
    assert!(!range_target.includes_tails());
    let plan = editor
        .project()
        .plan_arrangement_bounce(&range_target, false)
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!((plan[0].start, plan[0].end), (1_000, 3_000));
    let Created::Clip(range_clip) = editor
        .execute(Command::from(crate::ClipCommand::CommitArrangementBounce {
            target: range_target,
            in_place: false,
            adoption: BounceAdoption::NewTracks,
            files: vec![BounceFile {
                source: plan[0].source,
                track: plan[0].track,
                start: plan[0].start,
                frames: 2_000,
                path: "paste-bounce-range.wav".into(),
            }],
        }))
        .unwrap()
    else {
        panic!("expected Created::Clip");
    };
    let dest_after_range = editor.project().track(dest).unwrap();
    assert_eq!(dest_after_range.devices().len(), 1);
    assert_eq!(dest_after_range.devices()[0].id(), dest_device_id);
    assert_eq!(editor.project().clip(range_clip).unwrap().duration(), 2_000);
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot().tracks, before.tracks);
}

#[test]
fn a_selection_that_is_one_track_or_group_is_not_a_merge() {
    let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let mut add = |command: crate::TrackCommand| {
        let Created::Track(track) = editor.execute(Command::from(command)).unwrap() else {
            panic!("track")
        };
        track
    };
    let [inside, loose] =
        ["inside", "loose"].map(|name| add(crate::TrackCommand::AddTrack { name: name.into() }));
    let group = add(crate::TrackCommand::GroupTracks {
        tracks: crate::TrackSelectionIds::new(&[inside]).unwrap(),
        name: "group".into(),
    });
    let project = editor.project();
    let originals = |ids: &[TrackId]| {
        let target = BounceTarget::MergedTracks(ids.to_vec());
        project.bounce_originals(&target, true)
    };
    assert_eq!(originals(&[loose]), Ok(vec![loose]));
    assert_eq!(originals(&[inside, group]), Ok(vec![group]));
    assert_eq!(originals(&[group, loose]), Ok(vec![group, loose]));
    assert!(originals(&[inside, loose]).is_err(), "different groups");
}
