use super::*;
use hex_project::{
    BounceAdoption, InputMonitoring, RoutingCommand, RoutingOwner, TimeRange, TrackCommand,
};

fn track(session: &mut Session, name: &str) -> TrackId {
    let Created::Track(track) = session
        .command(Command::from(TrackCommand::InsertTrack {
            name: name.into(),
            before_track: None,
        }))
        .unwrap()
    else {
        panic!("track")
    };
    track
}

fn audio(
    session: &mut Session,
    folder: &Folder,
    track: TrackId,
    start: u64,
    sample: [f32; 2],
) -> ClipId {
    let path = folder.0.join(format!("{}-{start}.wav", track.value()));
    grouping::write_fixture(&path, 8000, &[sample; 512]);
    let decoded = hex_media::decode_wav_file(&path, hex_media::Limits::new(32_000, 2000)).unwrap();
    let (Created::Imported { clip, .. }, _) = session
        .import_prepared_audio_clip_revision(
            PreparedImport::new(decoded).unwrap(),
            track,
            start,
            None,
        )
        .unwrap()
    else {
        panic!("audio clip")
    };
    clip
}

fn bounce(
    session: &mut Session,
    folder: &Folder,
    target: BounceTarget,
    input: TrackId,
) -> Vec<[f32; 2]> {
    let original = session.project().clone();
    session
        .bounce_arrangement_adopting(
            target,
            false,
            BounceAdoption::NewTracksMutingSources,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    assert_eq!(session.project().track(input), original.track(input));
    let printed = session
        .project()
        .tracks()
        .iter()
        .find(|t| original.track(t.id()).is_none())
        .unwrap()
        .clips()
        .first()
        .unwrap();
    let samples = session.audio(printed.asset()).unwrap().frames().to_vec();
    assert!(session.undo());
    let mut before = original.snapshot();
    let restored = session.project().snapshot();
    assert!(restored.next_id > before.next_id);
    before.next_id = restored.next_id;
    assert_eq!(restored, before);
    samples
}

#[test]
fn selected_clips_print_only_the_audible_input_once_within_the_selection() {
    let folder = Folder::new();
    let mut session = Session::new(8000, 32, 400_000).unwrap();
    let input = track(&mut session, "input");
    let target = track(&mut session, "destination");
    let a = audio(&mut session, &folder, target, 512, [0.0, 0.25]);
    let b = audio(&mut session, &folder, target, 1536, [0.0, 0.125]);
    audio(&mut session, &folder, target, 2560, [0.0, 0.5]);
    let selected = BounceTarget::Clips(vec![a, b]);
    let dry = bounce(&mut session, &folder, selected.clone(), input);
    session
        .command(Command::from(RoutingCommand::AssignTrackAudioInput {
            destination: target,
            source: Some(RoutingOwner::Track(input)),
        }))
        .unwrap();
    assert_eq!(bounce(&mut session, &folder, selected.clone(), input), dry);
    audio(&mut session, &folder, input, 896, [0.25, 0.0]);
    // Cross the end of the last selected clip and start another one in the tail.
    audio(&mut session, &folder, input, 1792, [0.5, 0.0]);
    audio(&mut session, &folder, input, 2400, [0.75, 0.0]);
    session
        .command(Command::from(RoutingCommand::SetAudioFeed {
            source: RoutingOwner::Track(input),
            destination: target,
            gain: 0.5,
        }))
        .unwrap();
    let wet = bounce(&mut session, &folder, selected.clone(), input);
    assert_eq!(wet.len(), dry.len());
    for (i, (frame, reference)) in wet.iter().zip(&dry).enumerate() {
        assert_eq!(frame[1], reference[1]);
        let expected = match i {
            384..896 => 0.125,
            1280..1536 => 0.25,
            _ => 0.0,
        };
        assert!((frame[0] - expected).abs() < 1e-6, "frame {i}: {frame:?}");
    }
    session
        .command(Command::from(TrackCommand::ToggleMute(input)))
        .unwrap();
    assert_eq!(bounce(&mut session, &folder, selected.clone(), input), dry);
    // Input-only monitoring is a live choice. A selected clip must still print.
    session
        .command(Command::from(RoutingCommand::SetTrackInputMonitoring {
            track: target,
            mode: InputMonitoring::In,
        }))
        .unwrap();
    assert_eq!(bounce(&mut session, &folder, selected, input), dry);
}

#[test]
fn range_prints_live_instrument_input_unless_monitoring_is_off() {
    let folder = Folder::new();
    let (mut session, input, _) = fixture_at_rate(8000);
    let target = track(&mut session, "destination");
    audio(&mut session, &folder, target, 4375, [0.125, 0.0]);
    let effect = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_lattice_contract::DeviceTypeId::from_static("hex.overdrive"),
    )
    .unwrap();
    session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: target,
            before: None,
            state: effect,
        }))
        .unwrap();
    let selection = BounceTarget::Range(TimeRange::new(vec![target], 4375, 5375).unwrap());
    let dry = bounce(&mut session, &folder, selection.clone(), input);
    session
        .command(Command::from(RoutingCommand::AssignTrackAudioInput {
            destination: target,
            source: Some(RoutingOwner::Track(input)),
        }))
        .unwrap();
    let wet = bounce(&mut session, &folder, selection.clone(), input);
    assert_eq!(wet.len(), 1000);
    assert!(wet.iter().any(|frame| frame[1].abs() > 1e-4));
    // Compare with uninterrupted playback through the track's effect after
    // removing the instrument's independent path to Main.
    session
        .command(Command::from(RoutingCommand::SetTrackOutput {
            track: input,
            destination: hex_project::TrackOutputDestination::SendsOnly,
        }))
        .unwrap();
    let revision = session.compile_prepared_revision(None).unwrap();
    let start = 4375 + revision.arrangement().main_latency_frames() as usize;
    let playback = pcm(revision, start + wet.len());
    for (i, (printed, live)) in wet.iter().zip(&playback[start..]).enumerate() {
        assert!(
            (printed[0] - live[0]).abs() < 1e-6 && (printed[1] - live[1]).abs() < 1e-6,
            "frame {i}: {printed:?} versus {live:?}"
        );
    }
    session
        .command(Command::from(RoutingCommand::SetTrackInputMonitoring {
            track: target,
            mode: InputMonitoring::Off,
        }))
        .unwrap();
    assert_eq!(bounce(&mut session, &folder, selection, input), dry);
}

#[test]
fn an_input_freeze_ending_later_does_not_extend_the_selection() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 400_000).unwrap();
    let source = track(&mut session, "input");
    let target = track(&mut session, "target");
    let printed = audio(&mut session, &folder, target, 0, [0., 0.125]);
    audio(&mut session, &folder, source, 0, [0.25, 0.]);
    let asset = session.project().track(source).unwrap().clips()[0].asset();
    session
        .command(Command::from(TrackCommand::FreezeTrackWithAsset {
            track: source,
            asset,
            start: 256,
            duration: 512,
        }))
        .unwrap();
    session
        .command(Command::from(RoutingCommand::AssignTrackAudioInput {
            source: Some(RoutingOwner::Track(source)),
            destination: target,
        }))
        .unwrap();
    let frames = bounce(
        &mut session,
        &folder,
        BounceTarget::Clips(vec![printed]),
        source,
    );
    assert_eq!(frames.len(), 512);
    assert_eq!(frames[128], [0., 0.125]);
    assert_eq!(frames[384], [0.25, 0.125]);
}
