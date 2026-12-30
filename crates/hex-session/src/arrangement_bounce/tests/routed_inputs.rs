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

fn attach_audio_rate(session: &mut Session, target: TrackId, input: TrackId) {
    use hex_project::{
        DeviceModulation, DeviceModulationRoute, ModulationAmount, ModulationDestination,
        ModulationOutputId, ModulationRouteId, ModulationSourceId, Modulator,
    };
    let kind = hex_devices::utility::UTILITY_TYPE_ID;
    let Created::Device(device) = session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: target,
            before: None,
            state: hex_engine::default_native_device_state(kind).unwrap(),
        }))
        .unwrap()
    else {
        panic!("utility")
    };
    let next = session.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let modulation = DeviceModulation::new(
        vec![Modulator {
            id: source,
            input_track: Some(input),
            enabled: true,
            scale: Default::default(),
            color: Default::default(),
            state: hex_devices::modulation::audio_rate::default_state().unwrap(),
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source,
            enabled: true,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: kind,
                target: hex_project::DeviceAutomationTarget::Parameter(
                    hex_devices::utility::parameter::GAIN,
                ),
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.1).unwrap(),
            range: Default::default(),
        }],
    )
    .unwrap();
    session
        .command(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
        ))
        .unwrap();
}

#[test]
fn isolated_audio_rate_bounce_keeps_the_control_signal_and_excludes_its_dry_output() {
    let folder = Folder::new();
    let mut session = Session::new(8000, 32, 400_000).unwrap();
    let input = track(&mut session, "control");
    let target = track(&mut session, "printed");
    audio(&mut session, &folder, input, 256, [0.5; 2]);
    let clip = audio(&mut session, &folder, target, 0, [0., 0.125]);
    attach_audio_rate(&mut session, target, input);
    let printed = bounce(
        &mut session,
        &folder,
        BounceTarget::Clips(vec![clip]),
        input,
    );
    assert_eq!(printed.len(), 512);
    for (i, [left, right]) in printed.into_iter().enumerate() {
        let level = if i < 256 { 0.0 } else { 0.5 };
        let expected = 0.125 * 10.0_f32.powf(level * 0.1 * 53.0 / 0.75 / 20.0);
        assert!(
            left.abs() < 1e-6 && (right - expected).abs() < 1e-6,
            "sample {i} got {left}, {right}, expected 0, {expected}"
        );
    }
}

#[test]
fn isolated_audio_rate_bounce_protects_a_group_child_used_outside_the_group() {
    let folder = Folder::new();
    let mut session = Session::new(8000, 32, 400_000).unwrap();
    let input = track(&mut session, "control");
    let target = track(&mut session, "consumer");
    audio(&mut session, &folder, input, 0, [0.25; 2]);
    let Created::Track(group) = session
        .command(Command::from(TrackCommand::GroupTracks {
            name: "bus".into(),
            tracks: hex_project::TrackSelectionIds::new(&[input]).unwrap(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let bounce = BounceTarget::Track(group);
    session
        .project()
        .plan_arrangement_bounce(&bounce, true)
        .unwrap();
    attach_audio_rate(&mut session, target, input);
    let reason = session
        .project()
        .plan_arrangement_bounce(&bounce, true)
        .unwrap_err();
    assert!(reason.0.contains("modulation"), "{reason:?}");
    assert!(session.undo());
    attach_audio_rate(&mut session, target, group);
    let range = BounceTarget::Range(TimeRange::new(vec![group], 0, 512).unwrap());
    session
        .project()
        .validate_bounce_adoption(&range, false, BounceAdoption::NewTracks)
        .unwrap();
    let reason = session
        .project()
        .validate_bounce_adoption(&range, false, BounceAdoption::NewTracksMutingSources)
        .unwrap_err();
    assert!(reason.0.contains("modulation"), "{reason:?}");
}

#[test]
fn isolated_audio_rate_bounce_keeps_transitive_sources_for_merge_and_clipboard() {
    use hex_project::{
        BounceMergeSource, BouncePasteSource, ClipGroupPosition, TrackOutputDestination,
    };
    let folder = Folder::new();
    let mut session = Session::new(8000, 32, 400_000).unwrap();
    let control = track(&mut session, "control");
    let middle = track(&mut session, "control two");
    let source = track(&mut session, "selection");
    let target = track(&mut session, "target");
    audio(&mut session, &folder, control, 0, [0.25; 2]);
    audio(&mut session, &folder, middle, 0, [0.125; 2]);
    let clip = audio(&mut session, &folder, source, 0, [0.1; 2]);
    attach_audio_rate(&mut session, middle, control);
    attach_audio_rate(&mut session, source, middle);
    let project = session.project();
    let merge = BounceMergeSource::Clips {
        clips: vec![clip],
        anchor: clip,
        position: ClipGroupPosition::Audio(0),
    };
    let plan = project.plan_merge_into_bounce(&merge, target).unwrap();
    let copied =
        BouncePasteSource::Clips(std::sync::Arc::new(project.capture_clips(&[clip]).unwrap()));
    for isolated in [
        super::super::merge_into::isolate_merge_sources(project, &merge, &plan).unwrap(),
        super::super::paste_clipboard::isolate_paste_clipboard(project, &copied, 0).unwrap(),
    ] {
        assert_eq!(isolated.audio_modulation_inputs().count(), 2);
        for id in [control, middle] {
            let dependency = isolated.track(id).unwrap();
            assert_eq!(
                dependency.output_destination(),
                TrackOutputDestination::SendsOnly
            );
            assert_eq!(dependency.clips(), project.track(id).unwrap().clips());
        }
    }
}
