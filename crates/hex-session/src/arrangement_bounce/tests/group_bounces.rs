use super::*;
use hex_lattice_contract::DeviceTypeId;
use hex_project::{BounceAdoption, TimeRange, TrackSelectionIds};

fn group(session: &mut Session, tracks: &[TrackId], name: &str) -> TrackId {
    let Created::Track(id) = session
        .command(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(tracks).unwrap(),
            name: name.into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };
    id
}

fn audio_track(session: &mut Session, folder: &Folder, name: &str, frame: [f32; 2]) -> TrackId {
    let Created::Track(track) = session
        .command(Command::from(hex_project::TrackCommand::InsertTrack {
            name: name.into(),
            before_track: None,
        }))
        .unwrap()
    else {
        panic!("audio track");
    };
    let path = folder.0.join(format!("{name}.wav"));
    grouping::write_fixture(&path, 8_000, &[frame; 192]);
    let decoded = hex_media::decode_wav_file(&path, hex_media::Limits::new(16_000, 1_000)).unwrap();
    session
        .import_prepared_audio_clip_revision(
            PreparedImport::new(decoded).unwrap(),
            track,
            4_000,
            None,
        )
        .unwrap();
    track
}

fn overdrive() -> hex_lattice_contract::NativeDeviceState {
    hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        DeviceTypeId::from_static("hex.overdrive"),
    )
    .unwrap()
}

fn aligned_tap(session: &Session, frames: usize) -> Vec<hex_engine::Frame> {
    let revision = session.compile_prepared_revision(None).unwrap();
    let latency = revision.arrangement().main_latency_frames() as usize;
    pcm(revision, frames + latency).split_off(latency)
}

#[test]
fn mute_mark_gates_playback_and_new_track_bounce_and_clears_live() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 80_000).unwrap();
    let track = audio_track(&mut session, &folder, "marked", [0.25, -0.5]);
    let mark_type = hex_project::MarkTypeId::MUTE;
    let beat = |frame| session.project().tempo_map().frame_to_beat(frame).unwrap();
    session
        .command(Command::from(
            hex_project::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![track],
                start: beat(4_032),
                end: beat(4_160),
                mark_type: hex_project::FocalMarkTarget::Existing(mark_type),
            },
        ))
        .unwrap();
    let before = aligned_tap(&session, 4_192);
    for (i, sample) in before[4_000..].iter().enumerate() {
        assert_eq!(
            *sample,
            if (32..160).contains(&i) {
                [0.0; 2]
            } else {
                [0.25, -0.5]
            }
        );
    }
    session
        .bounce_arrangement_adopting(
            BounceTarget::Range(TimeRange::new(vec![track], 4_000, 4_192).unwrap()),
            false,
            BounceAdoption::NewTracksMutingSources,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    assert_eq!(aligned_tap(&session, 4_192), before);
    assert!(session.undo());
    session
        .command(Command::from(hex_project::TrackCommand::ClearTrackMarks {
            track,
            mark_type,
        }))
        .unwrap();
    assert_eq!(aligned_tap(&session, 4_192)[4_032], [0.25, -0.5]);
}

#[test]
fn merged_bounces_play_the_original_stereo_mix_once_inside_a_shared_group() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 80_000).unwrap();
    let a = audio_track(&mut session, &folder, "a", [0.2, 0.4]);
    let b = audio_track(&mut session, &folder, "b", [0.3, -0.2]);
    let inner = group(&mut session, &[a], "inner");
    let bus = group(&mut session, &[inner, b], "bus");
    for (track, gain) in [(a, 0.25), (b, 0.5), (inner, 0.5), (bus, 0.75)] {
        session
            .command(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain,
            }))
            .unwrap();
    }
    session
        .command(Command::from(hex_project::TrackCommand::Balance {
            track: a,
            balance: -0.75,
        }))
        .unwrap();
    session
        .command(Command::from(
            hex_project::AutomationCommand::SetTrackMixerAutomation {
                track: b,
                target: hex_project::MixerLaneTarget::Balance,
                points: vec![hex_project::MixerAutomationPoint {
                    beat: BeatTime::ZERO,
                    value: 0.5,
                    outgoing: hex_project::AutomationInterpolation::Step,
                }],
            },
        ))
        .unwrap();
    let points = [(4_000, 0.25), (4_192, 0.75)]
        .into_iter()
        .map(|(frame, gain)| hex_project::GainPoint {
            beat: session.project().tempo_map().frame_to_beat(frame).unwrap(),
            gain,
            incoming_gain: None,
            outgoing: hex_project::GainInterpolation::Linear,
        })
        .collect();
    session
        .command(Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope { track: b, points },
        ))
        .unwrap();
    let before = aligned_tap(&session, 4_256);
    assert!(before[4_080][0].abs() > 0.01);
    let merge_into = |tracks| BounceTarget::MergeInto {
        source: hex_project::BounceMergeSource::Range {
            range: TimeRange::new(tracks, 4_000, 4_192).unwrap(),
            expand_groups: false,
            start: 4_000,
        },
        target: b,
    };
    for target in [
        merge_into(vec![a]),
        merge_into(vec![a, b]),
        merge_into(vec![b]),
        merge_into(vec![bus, a, b]),
        BounceTarget::MergedRange {
            range: TimeRange::new(vec![a, b], 4_000, 4_192).unwrap(),
            expand_groups: false,
        },
    ] {
        let in_place = target.is_merge_into();
        let adoption = if in_place {
            BounceAdoption::NewTracks
        } else {
            BounceAdoption::NewTracksMutingSources
        };
        session
            .bounce_arrangement_adopting(
                target.clone(),
                in_place,
                adoption,
                &folder.0,
                &hex_export::ExportControl::default(),
                None,
            )
            .unwrap();
        let after = aligned_tap(&session, 4_256);
        for (frame, (actual, expected)) in after.iter().zip(&before).enumerate() {
            assert!(
                (actual[0] - expected[0]).abs() < 1e-6 && (actual[1] - expected[1]).abs() < 1e-6,
                "{target:?} frame {frame}: {actual:?} vs {expected:?}"
            );
        }
        assert!(session.undo());
    }
}

#[test]
fn range_bounces_print_the_audible_frozen_source() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 40_000).unwrap();
    let selected = audio_track(&mut session, &folder, "editable", [0.125, -0.25]);
    let reference = audio_track(&mut session, &folder, "render", [0.375, 0.25]);
    let asset = session.project().track(reference).unwrap().clips()[0].asset();
    session
        .command(Command::from(
            hex_project::TrackCommand::FreezeTrackWithAsset {
                track: selected,
                asset,
                start: 4_000,
                duration: 192,
            },
        ))
        .unwrap();
    let range = TimeRange::new(vec![selected], 4_032, 4_160).unwrap();
    for target in [
        BounceTarget::Range(range.clone()),
        BounceTarget::MergedRange {
            range,
            expand_groups: true,
        },
    ] {
        let (Created::Clips { first, .. }, _) = session
            .bounce_arrangement_adopting(
                target,
                false,
                BounceAdoption::NewTracks,
                &folder.0,
                &hex_export::ExportControl::default(),
                None,
            )
            .unwrap()
        else {
            panic!("expected bounced clip")
        };
        let printed = session.project().clip(first).unwrap();
        let wav = session.project().asset(printed.asset()).unwrap();
        let decoded =
            hex_media::decode_wav_file(wav.path(), hex_media::Limits::new(16_000, 1_000)).unwrap();
        assert_eq!(decoded.audio().frames().len(), 128);
        assert!(
            decoded
                .audio()
                .frames()
                .iter()
                .all(|frame| *frame == [0.375, 0.25]),
            "the range printed the editable clips behind the freeze"
        );
        assert!(session.undo());
        assert_eq!(
            session
                .project()
                .track(selected)
                .unwrap()
                .frozen()
                .unwrap()
                .asset,
            asset
        );
    }
}

#[test]
fn bounce_and_mute_cannot_leave_the_frozen_source_playing() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 40_000).unwrap();
    let track = audio_track(&mut session, &folder, "editable", [0.125, -0.25]);
    let other = audio_track(&mut session, &folder, "render", [0.375, 0.25]);
    let asset = session.project().track(other).unwrap().clips()[0].asset();
    session
        .command(Command::from(
            hex_project::TrackCommand::FreezeTrackWithAsset {
                track,
                asset,
                start: 4_000,
                duration: 192,
            },
        ))
        .unwrap();
    let clip = session.project().track(track).unwrap().clips()[0].id();
    let range = TimeRange::new(vec![track], 4_032, 4_160).unwrap();
    let bus = group(&mut session, &[track], "bus");
    let group_range = TimeRange::new(vec![bus], 4_032, 4_160).unwrap();
    let directory = folder.0.join("unpublished");
    for target in [
        BounceTarget::Range(range),
        BounceTarget::MergedRange {
            range: group_range.clone(),
            expand_groups: true,
        },
        BounceTarget::Clips(vec![clip]),
    ] {
        let result = session.bounce_arrangement_adopting(
            target,
            false,
            BounceAdoption::NewTracksMutingSources,
            &directory,
            &hex_export::ExportControl::default(),
            None,
        );
        assert_eq!(
            result.err().as_deref(),
            Some("unfreeze selected tracks before bouncing and muting their clips")
        );
    }
    assert!(!directory.exists());
    assert!(session.project().clip(clip).unwrap().active());
    // A group range mutes the bus output, so its frozen child is safe.
    for range in [
        group_range,
        TimeRange::new(vec![other], 4_032, 4_160).unwrap(),
        TimeRange::new(vec![track], 4_192, 4_256).unwrap(),
    ] {
        session
            .project()
            .validate_bounce_adoption(
                &BounceTarget::Range(range),
                false,
                BounceAdoption::NewTracksMutingSources,
            )
            .unwrap();
    }
}

#[test]
fn merged_range_prints_one_mix_and_mutes_only_the_source_interval() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 40_000).unwrap();
    let a = audio_track(&mut session, &folder, "first", [0.2, 0.4]);
    let b = audio_track(&mut session, &folder, "second", [0.3, -0.2]);
    let bus = group(&mut session, &[a, b], "group");
    let c = audio_track(&mut session, &folder, "third", [0.125, -0.25]);
    let outside = audio_track(&mut session, &folder, "outside", [0.9, 0.9]);
    for (track, gain) in [(a, 0.5), (b, 0.75), (bus, 0.5), (c, 0.25), (outside, 1.0)] {
        session
            .command(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain,
            }))
            .unwrap();
    }
    session
        .command(Command::from(hex_project::TrackCommand::Balance {
            track: b,
            balance: -1.0,
        }))
        .unwrap();
    let (start, end) = (4_032, 4_160);
    let group_row = TimeRange::new(vec![bus], start, end).unwrap();
    assert_eq!(
        session
            .project()
            .merged_bounce_range(&group_row)
            .unwrap()
            .tracks(),
        &[bus, a, b]
    );
    let range = TimeRange::new(vec![bus, a, b, c], start, end).unwrap();
    let before = session.project().snapshot();
    session
        .bounce_arrangement_adopting(
            BounceTarget::MergedRange {
                range: range.clone(),
                expand_groups: true,
            },
            false,
            BounceAdoption::NewTracksMutingSources,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    let project = session.project();
    assert_eq!(project.tracks().len(), before.tracks.len() + 1);
    let bounce = &project.tracks()[4];
    assert_eq!(bounce.parent_group(), None);
    assert_eq!(bounce.gain(), 1.0);
    assert_eq!(project.tracks()[5].id(), outside);
    let [clip] = bounce.clips() else {
        panic!("one bounced clip")
    };
    assert_eq!((clip.start(), clip.duration()), (start, end - start));
    let asset = project.asset(clip.asset()).unwrap();
    let pcm =
        hex_media::decode_wav_file(asset.path(), hex_media::Limits::new(16_000, 1_000)).unwrap();
    let expected = [
        0.5 * (0.2 * 0.5 + 0.3 * 0.75) + 0.125 * 0.25,
        0.5 * 0.4 * 0.5 - 0.25 * 0.25,
    ];
    assert_eq!(pcm.audio().frames().len(), (end - start) as usize);
    for frame in pcm.audio().frames() {
        assert!((frame[0] - expected[0]).abs() < 0.000_001, "{frame:?}");
        assert!((frame[1] - expected[1]).abs() < 0.000_001, "{frame:?}");
    }
    assert_eq!(
        project.time_range_has_active_clips(&range).unwrap(),
        Some(false)
    );
    for id in [a, b, c] {
        let clips = project.track(id).unwrap().clips();
        assert!(clips.first().unwrap().active() && clips.last().unwrap().active());
    }
    assert!(project.track(outside).unwrap().clips()[0].active());
    let after = project.snapshot();
    assert!(session.undo());
    assert_eq!(session.project().snapshot().tracks, before.tracks);
    assert!(session.redo());
    assert_eq!(session.project().snapshot().tracks, after.tracks);
}

#[test]
fn filtered_merged_range_excludes_hidden_tracks_and_unlisted_group_siblings() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 40_000).unwrap();
    let a = audio_track(&mut session, &folder, "visible_child", [0.2, 0.4]);
    let hidden_child = audio_track(&mut session, &folder, "hidden_child", [0.7, -0.7]);
    let bus = group(&mut session, &[a, hidden_child], "group");
    let hidden_mid = audio_track(&mut session, &folder, "hidden_mid", [0.9, 0.9]);
    let c = audio_track(&mut session, &folder, "visible_root", [0.125, -0.25]);
    session
        .command(Command::from(hex_project::TrackCommand::Gain {
            track: bus,
            gain: 0.5,
        }))
        .unwrap();
    let (start, end) = (4_032, 4_160);
    let range = TimeRange::new(vec![bus, a, c], start, end).unwrap();
    let before = session.project().snapshot();
    session
        .bounce_arrangement_adopting(
            BounceTarget::MergedRange {
                range: range.clone(),
                expand_groups: false,
            },
            false,
            BounceAdoption::NewTracksMutingSources,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    let project = session.project();
    assert_eq!(project.tracks().len(), before.tracks.len() + 1);
    let bounce = project.tracks().last().unwrap();
    assert_eq!(bounce.parent_group(), None);
    let [clip] = bounce.clips() else {
        panic!("one bounced clip")
    };
    assert_eq!((clip.start(), clip.duration()), (start, end - start));
    let asset = project.asset(clip.asset()).unwrap();
    let pcm =
        hex_media::decode_wav_file(asset.path(), hex_media::Limits::new(16_000, 1_000)).unwrap();
    let expected = [0.5 * 0.2 + 0.125, 0.5 * 0.4 - 0.25];
    assert_eq!(pcm.audio().frames().len(), (end - start) as usize);
    for frame in pcm.audio().frames() {
        assert!((frame[0] - expected[0]).abs() < 0.000_001, "{frame:?}");
        assert!((frame[1] - expected[1]).abs() < 0.000_001, "{frame:?}");
    }
    assert_eq!(
        project.time_range_has_active_clips(&range).unwrap(),
        Some(false)
    );
    for id in [hidden_child, hidden_mid] {
        let clips = project.track(id).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert!(clips[0].active());
    }
    let after = project.snapshot();
    assert!(session.undo());
    assert_eq!(session.project().snapshot().tracks, before.tracks);
    assert!(session.redo());
    assert_eq!(session.project().snapshot().tracks, after.tracks);
}

#[test]
fn group_range_prints_the_nested_post_device_submix_and_adopts_a_sibling() {
    let folder = Folder::new();
    let (mut session, midi, _) = fixture_at_rate(8_000);
    let a = audio_track(&mut session, &folder, "first", [0.35, -0.27]);
    let b = audio_track(&mut session, &folder, "second", [0.26, 0.5]);
    let muted = audio_track(&mut session, &folder, "muted", [0.85, 0.9]);
    session
        .command(Command::from(hex_project::TrackCommand::Gain {
            track: a,
            gain: 0.7,
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::Balance {
            track: b,
            balance: -0.35,
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::Mute {
            track: muted,
            muted: true,
        }))
        .unwrap();
    session
        .command(Command::from(
            hex_project::AutomationCommand::SetTrackMixerAutomation {
                track: b,
                target: hex_project::MixerLaneTarget::Balance,
                points: vec![hex_project::MixerAutomationPoint {
                    beat: BeatTime::ZERO,
                    value: 0.5,
                    outgoing: hex_project::AutomationInterpolation::Step,
                }],
            },
        ))
        .unwrap();
    let inner = group(&mut session, &[midi, a], "inner");
    session
        .command(Command::from(hex_project::TrackCommand::Gain {
            track: inner,
            gain: 0.6,
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: inner,
            before: None,
            state: overdrive(),
        }))
        .unwrap();
    let selected = group(&mut session, &[inner, b, muted], "selected");
    let Created::Device(effect) = session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: selected,
            before: None,
            state: overdrive(),
        }))
        .unwrap()
    else {
        panic!("effect");
    };
    let start = 4_022;
    let end = 4_320;
    // With the selected group as the only root, a unity mixer and an empty
    // Main expose its normal post-device tap without using bounce isolation.
    let reference = aligned_tap(&session, end);
    assert!(
        reference[start..end]
            .iter()
            .flatten()
            .any(|s| s.abs() > 0.01)
    );
    session
        .command(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device: effect,
            bypassed: true,
        }))
        .unwrap();
    let bypassed = aligned_tap(&session, end);
    assert!(
        reference[start..end]
            .iter()
            .zip(&bypassed[start..end])
            .any(|(a, b)| (a[0] - b[0]).abs() > 0.01)
    );
    assert!(session.undo());

    // These paths change the normal Main mix but lie outside the printed tap.
    let unrelated = audio_track(&mut session, &folder, "unrelated", [0.75, -0.65]);
    let ancestor = group(&mut session, &[selected, unrelated], "ancestor");
    session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: ancestor,
            before: None,
            state: overdrive(),
        }))
        .unwrap();
    session
        .command(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: overdrive(),
            },
        ))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::MasterGain {
            gain: 0.4,
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::Gain {
            track: selected,
            gain: 0.55,
        }))
        .unwrap();
    let Created::ReturnTrack(bus) = session
        .command(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap()
    else {
        panic!("return");
    };
    session
        .command(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: a,
            return_track: bus,
            gain: 0.8,
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: selected,
            return_track: bus,
            gain: 0.7,
        }))
        .unwrap();

    let range = TimeRange::new(vec![selected], start as u64, end as u64).unwrap();
    let mut original = session.project().snapshot();
    let multi = TimeRange::new(vec![selected, inner], start as u64, end as u64).unwrap();
    let before_publish = folder.0.join("unsupported");
    assert!(
        session
            .bounce_arrangement_adopting(
                BounceTarget::Range(multi),
                false,
                BounceAdoption::NewTracksMutingSources,
                &before_publish,
                &hex_export::ExportControl::default(),
                None
            )
            .unwrap_err()
            .contains("select one group row")
    );
    assert!(!before_publish.exists());
    assert_eq!(session.project().snapshot(), original);

    let cancelled = hex_export::ExportControl::default();
    assert!(cancelled.cancel());
    assert!(
        session
            .bounce_arrangement(
                BounceTarget::Range(range.clone()),
                false,
                &folder.0,
                &cancelled,
                None
            )
            .is_err()
    );
    assert_eq!(session.project().snapshot(), original);

    let (Created::Clips { first, last }, _) = session
        .bounce_arrangement(
            BounceTarget::Range(range),
            false,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap()
    else {
        panic!("bounce");
    };
    assert_eq!(first, last);
    let project = session.project();
    let owner_index = project
        .tracks()
        .iter()
        .position(|track| track.clips().iter().any(|clip| clip.id() == first))
        .unwrap();
    let owner = &project.tracks()[owner_index];
    assert_eq!(owner.parent_group(), Some(ancestor));
    assert_eq!(project.tracks()[owner_index + 1].id(), unrelated);
    assert_eq!(owner.gain(), 0.55);
    let clip = project.clip(first).unwrap();
    assert_eq!(
        (clip.start(), clip.duration()),
        (start as u64, (end - start) as u64)
    );
    let samples = session.audio(clip.asset()).unwrap().frames();
    assert_eq!(samples.len(), end - start);
    assert!(
        samples
            .iter()
            .zip(&reference[start..end])
            .all(|(a, b)| (a[0] - b[0]).abs() <= 1e-7 && (a[1] - b[1]).abs() <= 1e-7)
    );
    let adopted = project.snapshot();
    let mut unchanged = adopted.tracks.clone();
    unchanged.remove(owner_index);
    assert_eq!(unchanged, original.tracks);
    assert!(session.undo());
    let undone = session.project().snapshot();
    assert!(undone.next_id > original.next_id);
    original.next_id = undone.next_id; // Undo keeps the allocator high-water mark.
    assert_eq!(undone, original);
    assert!(session.redo());
    assert_eq!(session.project().snapshot(), adopted);
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(session.project()).unwrap())
            .unwrap()
            .snapshot(),
        adopted
    );
}

#[test]
fn group_range_refuses_sources_and_sidechain_keys_crossing_its_boundary() {
    let (mut session, midi, _) = fixture_at_rate(8_000);
    let selected = group(&mut session, &[midi], "selected");
    let Created::Track(outside) = session
        .command(Command::from(hex_project::TrackCommand::InsertTrack {
            name: "outside".into(),
            before_track: None,
        }))
        .unwrap()
    else {
        panic!("outside");
    };
    let target = BounceTarget::Range(TimeRange::new(vec![selected], 4_000, 4_128).unwrap());
    assert!(
        session
            .project()
            .plan_arrangement_bounce(&target, false)
            .is_ok()
    );
    let source = session.project().track(midi).unwrap().source_id().unwrap();
    session
        .command(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: outside,
                source: Some(source),
            },
        ))
        .unwrap();
    assert_eq!(
        session
            .project()
            .plan_arrangement_bounce(&target, false)
            .unwrap_err()
            .0,
        "cannot bounce a group with a shared source crossing its boundary"
    );
    assert!(session.undo());
    let compressor = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        DeviceTypeId::from_static("hex.compressor"),
    )
    .unwrap();
    let Created::Device(device) = session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: selected,
            before: None,
            state: compressor.clone(),
        }))
        .unwrap()
    else {
        panic!("compressor");
    };
    session
        .command(Command::from(hex_project::RoutingCommand::SetSidechain {
            device,
            source: Some(outside),
        }))
        .unwrap();
    let ext_plan = session
        .project()
        .plan_arrangement_bounce(&target, false)
        .expect("group bounce with external sidechain key must plan cleanly");
    let ext_isolated = isolated(session.project(), &target, &ext_plan[0], false).unwrap();
    assert_eq!(ext_isolated.sidechains(), session.project().sidechains());
    assert_eq!(
        ext_isolated
            .track(outside)
            .expect("external key track retained")
            .output_destination(),
        hex_project::TrackOutputDestination::SendsOnly
    );
    session
        .command(Command::from(hex_project::RoutingCommand::SetSidechain {
            device,
            source: Some(midi),
        }))
        .unwrap();
    let plan = session
        .project()
        .plan_arrangement_bounce(&target, false)
        .unwrap();
    let isolated = isolated(session.project(), &target, &plan[0], false).unwrap();
    assert_eq!(isolated.sidechains(), session.project().sidechains());

    let Created::Device(external) = session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: outside,
            before: None,
            state: compressor,
        }))
        .unwrap()
    else {
        panic!("external compressor");
    };
    session
        .command(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: external,
            source: Some(midi),
        }))
        .unwrap();
    assert!(
        session
            .project()
            .plan_arrangement_bounce(&target, false)
            .is_ok()
    );
    assert_eq!(
        session
            .project()
            .plan_arrangement_bounce(&BounceTarget::Track(selected), true)
            .unwrap_err()
            .0,
        "cannot collapse group children used as external sidechain keys"
    );
    session
        .command(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: external,
            source: Some(selected),
        }))
        .unwrap();
    assert!(
        session
            .project()
            .plan_arrangement_bounce(&target, false)
            .is_ok()
    );
    assert_eq!(
        session
            .project()
            .validate_bounce_adoption(&target, false, BounceAdoption::NewTracksMutingSources)
            .unwrap_err()
            .0,
        "cannot mute a group used as a sidechain key"
    );
}

#[test]
fn whole_track_adopts_its_audible_freeze_with_or_without_original_clips() {
    for remove in [false, true] {
        let folder = Folder::new();
        let mut session = Session::new(8_000, 32, 400_000).unwrap();
        let track = audio_track(&mut session, &folder, "editable", [0.125, -0.25]);
        let original = session.project().track(track).unwrap().clips()[0].id();
        let reference = audio_track(&mut session, &folder, "render", [0.375, 0.25]);
        let asset = session.project().track(reference).unwrap().clips()[0].asset();
        session
            .command(Command::from(
                hex_project::TrackCommand::FreezeTrackWithAsset {
                    track,
                    asset,
                    start: 768,
                    duration: 128,
                },
            ))
            .unwrap();
        let cell = if !remove {
            let Created::Scene(scene) = session
                .command(Command::from(hex_project::ClipCommand::AddScene {
                    name: "verse".into(),
                }))
                .unwrap()
            else {
                panic!("scene")
            };
            let editable = session.project().clip(original).unwrap().asset();
            let Created::SessionClip(cell) = session
                .command(Command::from(
                    hex_project::ClipCommand::CreateSessionAudioClip {
                        track,
                        scene,
                        name: "console".into(),
                        asset: editable,
                        source_start: 0,
                        source_end: 128,
                    },
                ))
                .unwrap()
            else {
                panic!("console clip")
            };
            Some(cell)
        } else {
            None
        };
        if remove {
            session
                .command(Command::from(hex_project::ClipCommand::RemoveClip(
                    original,
                )))
                .unwrap();
        }
        let target = BounceTarget::Track(track);
        let before = aligned_tap(&session, 1024);
        assert_eq!(before[800], [0.375, 0.25]);
        let planned = session
            .project()
            .plan_arrangement_bounce(&target, true)
            .unwrap();
        assert_eq!((planned[0].start, planned[0].end), (768, 896));
        let captured = session.project().snapshot();
        session
            .bounce_arrangement(
                target,
                true,
                &folder.0,
                &hex_export::ExportControl::default(),
                None,
            )
            .unwrap();
        let flattened = session.project().track(track).unwrap();
        assert!(!flattened.is_frozen());
        assert_eq!(flattened.clips().len(), 1);
        assert_eq!(flattened.clips()[0].start(), 768);
        assert_eq!(aligned_tap(&session, 1024), before);
        if let Some(cell) = cell {
            let rendered = session.project().session_audio_clip(cell).unwrap();
            let asset = session.project().asset(rendered.asset()).unwrap();
            let decoded =
                hex_media::decode_wav_file(asset.path(), hex_media::Limits::new(1_000_000, 40_000))
                    .unwrap();
            assert_eq!(decoded.audio().frames()[64], [0.125, -0.25]);
        }
        let path = folder.0.join("flattened.hexproj");
        hex_storage::save_new(&path, session.project()).unwrap();
        assert_eq!(hex_storage::load(&path).unwrap(), *session.project());
        assert!(session.undo());
        let mut restored = session.project().snapshot();
        assert!(restored.next_id >= captured.next_id);
        restored.next_id = captured.next_id;
        assert_eq!(restored, captured);
        assert!(session.redo());
        assert!(!session.project().track(track).unwrap().is_frozen());
    }
}

#[test]
fn whole_track_refuses_to_reenable_a_frozen_shared_receiver() {
    let folder = Folder::new();
    let (mut session, receiver, _) = fixture_at_rate(8_000);
    let source = session
        .project()
        .track(receiver)
        .unwrap()
        .source_id()
        .unwrap();
    let Created::Track(contributor) = session
        .command(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "peer".into(),
        }))
        .unwrap()
    else {
        panic!("peer")
    };
    session
        .command(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: contributor,
                source: Some(source),
            },
        ))
        .unwrap();
    let render = audio_track(&mut session, &folder, "render", [0.25, -0.125]);
    let asset = session.project().track(render).unwrap().clips()[0].asset();
    session
        .command(Command::from(
            hex_project::TrackCommand::FreezeTrackWithAsset {
                track: receiver,
                asset,
                start: 768,
                duration: 128,
            },
        ))
        .unwrap();
    let before = session.project().clone();
    assert!(
        session
            .project()
            .plan_arrangement_bounce(&BounceTarget::Track(receiver), true)
            .unwrap_err()
            .0
            .contains("unfreeze the shared instrument receiver")
    );
    assert_eq!(session.project(), &before);
}

#[test]
fn whole_group_uses_frozen_child_extent_without_live_clips() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 400_000).unwrap();
    let child = audio_track(&mut session, &folder, "editable", [0.125, -0.25]);
    let group = group(&mut session, &[child], "group");
    let clip = &session.project().track(child).unwrap().clips()[0];
    let (id, asset) = (clip.id(), clip.asset());
    session
        .command(Command::from(
            hex_project::TrackCommand::FreezeTrackWithAsset {
                track: child,
                asset,
                start: 768,
                duration: 128,
            },
        ))
        .unwrap();
    let target = BounceTarget::Track(group);
    for remove in [false, true] {
        if remove {
            session
                .command(Command::from(hex_project::ClipCommand::RemoveClip(id)))
                .unwrap();
        }
        let plan = session
            .project()
            .plan_arrangement_bounce(&target, true)
            .unwrap();
        assert_eq!((plan[0].start, plan[0].end), (768, 896));
    }
    let before = aligned_tap(&session, 1024);
    assert_eq!(before[800], [0.125, -0.25]);
    session
        .bounce_arrangement(
            target,
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    assert_eq!(aligned_tap(&session, 1024), before);
    assert!(session.undo());
    assert!(session.project().track(child).unwrap().is_frozen());
}

#[test]
fn whole_group_collapses_to_single_ordinary_track_with_exact_audio_and_atomic_undo() {
    let folder = Folder::new();
    let (mut session, midi, midi_clip) = fixture_at_rate(8_000);
    let audio = audio_track(&mut session, &folder, "audio", [0.3, -0.2]);
    let muted = audio_track(&mut session, &folder, "muted", [0.8, 0.75]);
    session
        .command(Command::from(hex_project::TrackCommand::Mute {
            track: muted,
            muted: true,
        }))
        .unwrap();
    let inner = group(&mut session, &[midi, audio], "inner");
    let selected = group(&mut session, &[inner, muted], "selected");
    session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: inner,
            before: None,
            state: overdrive(),
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: selected,
            before: None,
            state: overdrive(),
        }))
        .unwrap();
    let Created::Scene(scene) = session
        .command(Command::from(hex_project::ClipCommand::AddScene {
            name: "independent".into(),
        }))
        .unwrap()
    else {
        panic!("scene");
    };
    session
        .command(Command::from(
            hex_project::ClipCommand::CopyArrangementMidiToSession {
                source: midi_clip,
                scene,
            },
        ))
        .unwrap();
    let audio_clip = session.project().track(audio).unwrap().clips()[0].id();
    session
        .command(Command::from(
            hex_project::ClipCommand::CopyArrangementAudioClipToSession {
                source: audio_clip,
                scene,
            },
        ))
        .unwrap();

    let target = BounceTarget::Track(selected);
    session
        .command(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: audio,
            exclusive: false,
        }))
        .unwrap();
    assert_eq!(
        session
            .project()
            .plan_arrangement_bounce(&target, true)
            .unwrap_err()
            .0,
        "unsolo the group children before bouncing in place"
    );
    assert!(session.undo());
    let plan = session
        .project()
        .plan_arrangement_bounce(&target, true)
        .unwrap();
    assert_eq!(plan.len(), 1, "child console cells are not printed");
    assert_eq!(
        (plan[0].track, plan[0].start, plan[0].end),
        (selected, 4_000, 8_000)
    );

    let tap = aligned_tap(&session, 8_032);
    assert!(
        tap[8_000..].iter().flatten().any(|s| s.abs() > 1e-4),
        "group effects have a real tail"
    );
    session
        .command(Command::from(hex_project::TrackCommand::Gain {
            track: selected,
            gain: 0.6,
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::Balance {
            track: selected,
            balance: 0.1,
        }))
        .unwrap();
    let Created::ReturnTrack(ret) = session
        .command(Command::from(
            hex_project::TrackCommand::AddReturnTrackWithGain {
                name: "reverb".into(),
                gain: 0.5,
            },
        ))
        .unwrap()
    else {
        panic!("return");
    };
    session
        .command(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: selected,
            return_track: ret,
            gain: 0.35,
        }))
        .unwrap();
    let live_before = aligned_tap(&session, 8_032);
    let mut original = session.project().snapshot();
    let control = hex_export::ExportControl::default();
    assert!(control.cancel());
    assert!(
        session
            .bounce_arrangement(target.clone(), true, &folder.0, &control, None)
            .is_err()
    );
    assert_eq!(session.project().snapshot(), original);
    let (Created::Clips { first, last }, _) = session
        .bounce_arrangement(
            target,
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap()
    else {
        panic!("whole group bounce");
    };
    assert_eq!(first, last);
    let project = session.project();
    assert_eq!(
        project.tracks().len(),
        1,
        "group collapses to a single ordinary track"
    );
    let collapsed = project.track(selected).unwrap();
    assert!(!collapsed.is_group());
    assert_eq!(collapsed.name(), "selected");
    assert_eq!(collapsed.clips().len(), 1);
    assert_eq!(collapsed.clips()[0].id(), first);
    assert!(collapsed.devices().is_empty());
    assert!(!collapsed.muted());
    assert_eq!((collapsed.gain(), collapsed.balance()), (0.6, 0.1));
    assert_eq!(collapsed.sends().len(), 1);
    assert_eq!(collapsed.sends()[0].gain(), 0.35);
    assert!(project.track(inner).is_none());
    assert!(project.track(midi).is_none());
    assert!(project.track(audio).is_none());
    assert!(project.track(muted).is_none());
    assert!(project.session_cells().is_empty());
    let clip = project.clip(first).unwrap();
    assert_eq!(clip.start(), 4_000);
    let samples = session.audio(clip.asset()).unwrap().frames();
    assert!(
        samples.len() > 4_032,
        "bounded whole-track tail extends the material"
    );
    assert!(
        samples[..4_032]
            .iter()
            .zip(&tap[4_000..])
            .all(|(a, b)| (a[0] - b[0]).abs() <= 1e-7 && (a[1] - b[1]).abs() <= 1e-7)
    );
    let live_after = aligned_tap(&session, 8_032);
    // The whole-track file starts at the earliest authored clip. Normal
    // latency-compensated playback can have filter pre-ringing before it.
    assert!(live_after[..4_000].iter().all(|frame| *frame == [0.0; 2]));
    for (offset, (a, b)) in live_after[4_000..]
        .iter()
        .zip(&live_before[4_000..])
        .enumerate()
    {
        let frame = 4_000 + offset;
        assert!(
            (a[0] - b[0]).abs() <= 1e-7 && (a[1] - b[1]).abs() <= 1e-7,
            "collapsed track audio matches original group mix, frame {frame}: {a:?} != {b:?}"
        );
    }

    let adopted = project.snapshot();
    assert_eq!(adopted.assets.len(), original.assets.len() + 1);
    assert!(session.undo());
    let undone = session.project().snapshot();
    assert!(undone.next_id > original.next_id);
    original.next_id = undone.next_id;
    assert_eq!(undone, original);
    assert!(session.redo());
    assert_eq!(session.project().snapshot(), adopted);
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(session.project()).unwrap())
            .unwrap()
            .snapshot(),
        adopted
    );
}

#[test]
fn merged_tracks_become_one_track_that_sounds_the_same_with_one_undo() {
    let folder = Folder::new();
    let (mut session, midi, _) = fixture_at_rate(8_000);
    let grouped = audio_track(&mut session, &folder, "grouped", [0.3, -0.2]);
    let muted = audio_track(&mut session, &folder, "muted", [0.8, 0.75]);
    let loose = audio_track(&mut session, &folder, "loose", [0.1, 0.25]);
    let apart = audio_track(&mut session, &folder, "apart", [-0.05, 0.15]);
    let bus = group(&mut session, &[midi, grouped], "bus");
    let Created::ReturnTrack(ret) = session
        .command(Command::from(
            hex_project::TrackCommand::AddReturnTrackWithGain {
                name: "reverb".into(),
                gain: 0.5,
            },
        ))
        .unwrap()
    else {
        panic!("return");
    };
    let mut edits = vec![
        Command::from(hex_project::DeviceCommand::InsertDevice {
            track: bus,
            before: None,
            state: overdrive(),
        }),
        Command::from(hex_project::TrackCommand::Gain {
            track: bus,
            gain: 0.6,
        }),
        Command::from(hex_project::TrackCommand::Gain {
            track: loose,
            gain: 0.4,
        }),
        Command::from(hex_project::TrackCommand::Balance {
            track: loose,
            balance: -0.3,
        }),
        Command::from(hex_project::TrackCommand::Mute {
            track: muted,
            muted: true,
        }),
    ];
    for track in [bus, loose, muted] {
        edits.push(Command::from(hex_project::TrackCommand::SetReturnSend {
            track,
            return_track: ret,
            gain: 0.35,
        }));
    }
    for edit in edits {
        session.command(edit).unwrap();
    }

    // A selected track inside a selected group is already part of it.
    let target = BounceTarget::MergedTracks(vec![bus, grouped, muted, loose]);
    assert_eq!(
        session.project().bounce_originals(&target, true).unwrap(),
        [bus, muted, loose]
    );
    let before = aligned_tap(&session, 8_032);
    let mut original = session.project().snapshot();
    let (Created::Clips { first, last }, _) = session
        .bounce_arrangement(
            target,
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap()
    else {
        panic!("merge");
    };
    assert_eq!(first, last);
    let project = session.project();
    let [merged, other] = project.tracks() else {
        panic!("one track replaces the merged ones")
    };
    assert_eq!(other.id(), apart);
    assert!(!merged.is_group() && merged.devices().is_empty() && merged.instrument().is_none());
    assert_eq!(merged.clips()[0].id(), first);
    assert_eq!((merged.gain(), merged.balance()), (1.0, 0.0));
    assert_eq!(merged.sends().len(), 1, "a send they all had stays");
    assert_eq!(merged.sends()[0].gain(), 0.35);
    let after = aligned_tap(&session, 8_032);
    for (frame, (a, b)) in after.iter().zip(&before).enumerate().skip(4_000) {
        assert!(
            (a[0] - b[0]).abs() <= 1e-6 && (a[1] - b[1]).abs() <= 1e-6,
            "frame {frame}: {a:?} != {b:?}"
        );
    }

    let adopted = project.snapshot();
    assert!(session.undo());
    let undone = session.project().snapshot();
    original.next_id = undone.next_id;
    assert_eq!(undone, original, "one undo brings every track back");
    assert!(session.redo());
    assert_eq!(session.project().snapshot(), adopted);
}

#[test]
fn merging_a_group_refuses_nested_return_routes_before_archiving_or_rendering() {
    use hex_project::{
        AutomationCommand, AutomationInterpolation, MixerAutomationPoint, MixerLaneTarget,
        TrackCommand,
    };
    for automated in [false, true] {
        let folder = Folder::new();
        let mut session = Session::new(8_000, 32, 1_000_000).unwrap();
        let track = audio_track(&mut session, &folder, "keys", [0.2, 0.2]);
        let loose = audio_track(&mut session, &folder, "bass", [0.1, 0.1]);
        let inner = group(&mut session, &[track], "keys bus");
        let outer = group(&mut session, &[inner], "band");
        let Created::ReturnTrack(ret) = session
            .command(
                TrackCommand::AddReturnTrackWithGain {
                    name: "room".into(),
                    gain: 0.5,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("return")
        };
        let route = if automated {
            Command::from(AutomationCommand::SetTrackMixerAutomation {
                track,
                target: MixerLaneTarget::Send(ret),
                points: vec![MixerAutomationPoint {
                    beat: BeatTime::ZERO,
                    value: 0.5,
                    outgoing: AutomationInterpolation::Step,
                }],
            })
        } else {
            Command::from(TrackCommand::SetReturnSend {
                track,
                return_track: ret,
                gain: 0.5,
            })
        };
        session.command(route).unwrap();
        let before = session.project().snapshot();
        let target = BounceTarget::MergedTracks(vec![outer, loose]);
        let error = session
            .project()
            .plan_arrangement_bounce(&target, true)
            .unwrap_err();
        assert!(error.0.contains("return send"), "{error}");
        assert!(session.project().bounce_originals(&target, true).is_err());
        assert!(
            session
                .bounce_arrangement(
                    target,
                    true,
                    &folder.0,
                    &hex_export::ExportControl::default(),
                    None
                )
                .is_err()
        );
        assert_eq!(session.project().snapshot(), before);
    }
}

#[test]
fn merging_tracks_refuses_what_would_change_the_sound() {
    let folder = Folder::new();
    let (mut session, midi, _) = fixture_at_rate(8_000);
    let inside = audio_track(&mut session, &folder, "inside", [0.3, -0.2]);
    let loose = audio_track(&mut session, &folder, "loose", [0.1, 0.25]);
    let bus = group(&mut session, &[midi, inside], "bus");
    let plan = |session: &Session, ids: &[TrackId]| {
        session
            .project()
            .plan_arrangement_bounce(&BounceTarget::MergedTracks(ids.to_vec()), true)
    };
    assert!(
        plan(&session, &[inside, loose])
            .unwrap_err()
            .0
            .contains("different groups")
    );
    for one in [vec![loose], vec![bus, inside]] {
        assert_eq!(
            plan(&session, &one).unwrap_err().0,
            "select two or more tracks to merge"
        );
    }
    // Inside one group, the merged track stays in it.
    session
        .bounce_arrangement(
            BounceTarget::MergedTracks(vec![midi, inside]),
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    let project = session.project();
    assert_eq!(project.tracks().len(), 3);
    assert_eq!(project.tracks()[1].parent_group(), Some(bus));

    let Created::ReturnTrack(ret) = session
        .command(Command::from(
            hex_project::TrackCommand::AddReturnTrackWithGain {
                name: "reverb".into(),
                gain: 0.5,
            },
        ))
        .unwrap()
    else {
        panic!("return");
    };
    let ids = [bus, loose];
    assert!(session.project().merged_tracks_share_sends(&ids).unwrap());
    session
        .command(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: loose,
            return_track: ret,
            gain: 0.35,
        }))
        .unwrap();
    assert!(!session.project().merged_tracks_share_sends(&ids).unwrap());
    let (merged, group) = session.project().with_merged_tracks(&ids).unwrap();
    assert!(merged.track(group).unwrap().sends().is_empty());
}

#[test]
fn nested_inner_group_collapse_preserves_outer_group_mix_and_baked_output_mutes() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 400_000).unwrap();
    let kick = audio_track(&mut session, &folder, "kick", [0.35, -0.25]);
    let snare = audio_track(&mut session, &folder, "snare", [0.25, 0.4]);
    let bass = audio_track(&mut session, &folder, "bass", [0.15, -0.3]);
    let inner = group(&mut session, &[kick, snare], "drums");
    session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: inner,
            before: None,
            state: overdrive(),
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::Gain {
            track: inner,
            gain: 0.7,
        }))
        .unwrap();
    let outer = group(&mut session, &[inner, bass], "rhythm");
    session
        .command(Command::from(hex_project::TrackCommand::Gain {
            track: outer,
            gain: 0.8,
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::Balance {
            track: outer,
            balance: -0.2,
        }))
        .unwrap();
    // Add a group_output_mute on inner via range bounce-and-mute, then delete the extra sibling.
    let mute_range = TimeRange::new(vec![inner], 4_048, 4_112).unwrap();
    session
        .bounce_arrangement_adopting(
            BounceTarget::Range(mute_range),
            false,
            BounceAdoption::NewTracksMutingSources,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    let extra = session.project().tracks()[4].id();
    session
        .command(Command::from(hex_project::TrackCommand::RemoveTrack(extra)))
        .unwrap();
    assert_eq!(
        session
            .project()
            .track(inner)
            .unwrap()
            .group_output_mutes()
            .len(),
        1
    );

    let live_before = aligned_tap(&session, 4_256);
    let mut original = session.project().snapshot();
    session
        .bounce_arrangement(
            BounceTarget::Track(inner),
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    let project = session.project();
    assert_eq!(
        project
            .tracks()
            .iter()
            .map(hex_project::Track::id)
            .collect::<Vec<_>>(),
        vec![outer, inner, bass]
    );
    let collapsed = project.track(inner).unwrap();
    assert!(!collapsed.is_group());
    assert_eq!(collapsed.parent_group(), Some(outer));
    assert!(collapsed.group_output_mutes().is_empty());
    assert!(collapsed.devices().is_empty());
    assert!(project.track(outer).unwrap().is_group());
    assert_eq!(
        (
            project.track(outer).unwrap().gain(),
            project.track(outer).unwrap().balance()
        ),
        (0.8, -0.2)
    );
    let clip = &collapsed.clips()[0];
    assert_eq!(clip.start(), 4_000);
    let samples = session.audio(clip.asset()).unwrap().frames();
    assert!(samples[..48].iter().flatten().any(|s| s.abs() > 0.01));
    assert!(
        samples[48..112].iter().all(|frame| *frame == [0.0; 2]),
        "baked group_output_mutes interval must be silent"
    );
    assert!(samples[112..192].iter().flatten().any(|s| s.abs() > 0.01));

    let live_after = aligned_tap(&session, 4_256);
    for (frame, (a, b)) in live_after[4_000..]
        .iter()
        .zip(&live_before[4_000..])
        .enumerate()
    {
        assert!(
            (a[0] - b[0]).abs() <= 1e-7 && (a[1] - b[1]).abs() <= 1e-7,
            "nested collapse frame {} mismatch: {a:?} != {b:?}",
            4_000 + frame
        );
    }

    let adopted = project.snapshot();
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(project).unwrap())
            .unwrap()
            .snapshot(),
        adopted
    );
    assert!(session.undo());
    let undone = session.project().snapshot();
    original.next_id = undone.next_id;
    assert_eq!(undone, original);
    assert!(session.redo());
    assert_eq!(session.project().snapshot(), adopted);
}

fn aligned_group_capture(
    session: &Session,
    group: TrackId,
    unrelated: TrackId,
    frames: usize,
    block: usize,
) -> [Vec<hex_engine::Frame>; 3] {
    use hex_engine::{OutputCapture, OutputCaptureId, SessionPlayback, SessionPlaybackCommand};
    let revision = session.compile_prepared_revision(None).unwrap();
    let latency = revision.arrangement().main_latency_frames() as usize;
    let mut runtime = SessionPlayback::new_linear_arrangement_export(revision).unwrap();
    runtime.apply(SessionPlaybackCommand::Play).unwrap();
    let plan = runtime
        .output_capture_plan(
            &[
                OutputCaptureId::Track(group),
                OutputCaptureId::Track(unrelated),
            ],
            block,
        )
        .unwrap();
    let [mut main, mut group, mut unrelated] =
        std::array::from_fn(|_| vec![[0.0; 2]; frames + latency]);
    for ((main, group), unrelated) in main
        .chunks_mut(block)
        .zip(group.chunks_mut(block))
        .zip(unrelated.chunks_mut(block))
    {
        let mut buffers: [&mut [hex_engine::Frame]; 2] = [group, unrelated];
        let mut capture = OutputCapture::new(&plan, &mut buffers);
        runtime.render_with_capture(main, &mut capture).unwrap();
    }
    [
        main.split_off(latency),
        group.split_off(latency),
        unrelated.split_off(latency),
    ]
}

#[test]
fn group_bounce_and_mute_replaces_only_the_half_open_output_with_exact_pcm() {
    use hex_project::{GainInterpolation, GainPoint, GroupOutputMuteRange};

    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 2_000_000).unwrap();
    let source = audio_track(&mut session, &folder, "source", [0.4, -0.28]);
    let group = group(&mut session, &[source], "selected");
    session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: group,
            before: None,
            state: overdrive(),
        }))
        .unwrap();
    let points = [0, 8_000]
        .into_iter()
        .zip([0.7, 1.1])
        .map(|(frame, gain)| GainPoint {
            beat: session.project().tempo_map().frame_to_beat(frame).unwrap(),
            gain,
            incoming_gain: None,
            outgoing: GainInterpolation::Linear,
        })
        .collect();
    session
        .command(Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track: group,
                points,
            },
        ))
        .unwrap();
    let Created::ReturnTrack(bus) = session
        .command(Command::from(
            hex_project::TrackCommand::AddReturnTrackWithGain {
                name: "return".into(),
                gain: 0.5,
            },
        ))
        .unwrap()
    else {
        panic!("return");
    };
    session
        .command(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: group,
            return_track: bus,
            gain: 0.25,
        }))
        .unwrap();
    for (target, value) in [
        (hex_project::MixerLaneTarget::Balance, 0.3),
        (hex_project::MixerLaneTarget::Send(bus), 0.6),
        (hex_project::MixerLaneTarget::Mute, 0.0),
    ] {
        session
            .command(Command::from(
                hex_project::AutomationCommand::SetTrackMixerAutomation {
                    track: group,
                    target,
                    points: vec![hex_project::MixerAutomationPoint {
                        beat: BeatTime::ZERO,
                        value,
                        outgoing: hex_project::AutomationInterpolation::Step,
                    }],
                },
            ))
            .unwrap();
    }
    let unrelated = audio_track(&mut session, &folder, "unrelated", [0.16, 0.32]);
    let start = 4_055;
    let end = 4_133;
    let before = aligned_group_capture(&session, group, unrelated, 4_288, 17);
    assert!(
        before[1][start - 1..=end]
            .iter()
            .all(|frame| frame[0].abs() > 0.01)
    );
    let range = TimeRange::new(vec![group], start as u64, end as u64).unwrap();
    let mut original = session.project().snapshot();
    let target = BounceTarget::Range(range);
    let (Created::Clips { first, last }, _) = session
        .bounce_arrangement_adopting(
            target,
            false,
            BounceAdoption::NewTracksMutingSources,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap()
    else {
        panic!("group bounce and mute");
    };
    assert_eq!(first, last);
    let project = session.project();
    let group_track = project.track(group).unwrap();
    assert!(!group_track.muted());
    assert_eq!(
        group_track.group_output_mutes(),
        &[GroupOutputMuteRange::new(start as u64, end as u64).unwrap()]
    );
    let bounced = project.clip(first).unwrap();
    assert_eq!(
        (bounced.start(), bounced.duration()),
        (start as u64, (end - start) as u64)
    );
    for block in [7, 64, 256] {
        let after = aligned_group_capture(&session, group, unrelated, 4_288, block);
        assert_eq!(after[2], before[2], "unrelated track");
        for (frame, sample) in after[1].iter().enumerate() {
            let expected = if (start..end).contains(&frame) {
                [0.0; 2]
            } else {
                before[1][frame]
            };
            assert_eq!(*sample, expected, "source output at frame {frame}");
            let main = after[0][frame];
            let previous = before[0][frame];
            assert!(
                (main[0] - previous[0]).abs() < 1e-7 && (main[1] - previous[1]).abs() < 1e-7,
                "audible group replacement at frame {frame}: {main:?} != {previous:?}"
            );
        }
    }
    let adopted = project.snapshot();
    let printed = project
        .tracks()
        .iter()
        .find(|row| row.clips().iter().any(|clip| clip.id() == first))
        .unwrap();
    assert_eq!(printed.mute_lane(), group_track.mute_lane());
    let group_before = &original.tracks[0];
    let mut restored_group = adopted.tracks[0].clone();
    restored_group.group_output_mutes.clear();
    assert_eq!(&restored_group, group_before);
    assert_eq!(
        adopted.tracks[1], original.tracks[1],
        "source clip crosses both boundaries unchanged"
    );
    assert!(session.undo());
    let undone = session.project().snapshot();
    original.next_id = undone.next_id;
    assert_eq!(undone, original);
    assert!(session.redo());
    assert_eq!(session.project().snapshot(), adopted);
    let bytes = hex_storage::encode(session.project()).unwrap();
    assert_eq!(hex_storage::decode(&bytes).unwrap().snapshot(), adopted);
}

#[test]
fn bounce_succeeds_when_tracks_returns_and_main_have_out_section_devices() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 40_000).unwrap();
    let child = audio_track(&mut session, &folder, "child", [0.25, -0.25]);
    let unrelated = audio_track(&mut session, &folder, "unrelated", [0.125, 0.125]);
    let group_id = group(&mut session, &[child], "bus");
    let Created::ReturnTrack(ret) = session
        .command(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "verb".into(),
        }))
        .unwrap()
    else {
        panic!("expected return track");
    };
    let fx = overdrive();
    for owner in [
        hex_project::DeviceChainOwner::Track(child),
        hex_project::DeviceChainOwner::Track(group_id),
        hex_project::DeviceChainOwner::Track(unrelated),
        hex_project::DeviceChainOwner::Return(ret),
        hex_project::DeviceChainOwner::Main,
    ] {
        session
            .command(Command::from(
                hex_project::DeviceCommand::InsertDeviceInSection {
                    owner,
                    section: hex_project::DeviceChainSection::Out,
                    before: None,
                    state: fx.clone(),
                },
            ))
            .unwrap();
    }
    let child_clip = session.project().track(child).unwrap().clips()[0].id();

    // 1. BounceAndMuteSources on a group range drops `unrelated`, returns, and main.
    let group_range = TimeRange::new(vec![group_id], 4_000, 4_192).unwrap();
    session
        .bounce_arrangement_adopting(
            BounceTarget::Range(group_range.clone()),
            false,
            BounceAdoption::NewTracksMutingSources,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    assert!(session.undo());

    // 2. MergedRange bounce muting sources drops unselected tracks with out-section devices.
    session
        .bounce_arrangement_adopting(
            BounceTarget::MergedRange {
                range: group_range,
                expand_groups: true,
            },
            false,
            BounceAdoption::NewTracksMutingSources,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    assert!(session.undo());

    // 3. Single-track clip bounce muting sources drops return and main out-sections.
    session
        .bounce_arrangement_adopting(
            BounceTarget::Clips(vec![child_clip]),
            false,
            BounceAdoption::NewTracksMutingSources,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    assert!(session.undo());

    // 4. AudioGroup bounce clears all track devices while keeping tracks.
    session
        .bounce_arrangement_adopting(
            BounceTarget::AudioGroup {
                clips: vec![child_clip],
                range: Some(TimeRange::new(vec![child], 4_000, 4_192).unwrap()),
            },
            true,
            BounceAdoption::NewTracks,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    assert!(session.undo());

    // 5. In-place whole-track bounce prints and resets out_device_count cleanly.
    session
        .bounce_arrangement_adopting(
            BounceTarget::Track(unrelated),
            true,
            BounceAdoption::NewTracks,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    assert_eq!(
        session
            .project()
            .track(unrelated)
            .unwrap()
            .out_device_count(),
        0
    );
    assert!(session.undo());
    assert_eq!(
        session
            .project()
            .track(unrelated)
            .unwrap()
            .out_device_count(),
        1
    );

    // 6. In-place group bounce prints and resets the collapsed group's out_device_count.
    session
        .bounce_arrangement_adopting(
            BounceTarget::Track(group_id),
            true,
            BounceAdoption::NewTracks,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    assert_eq!(
        session
            .project()
            .track(group_id)
            .unwrap()
            .out_device_count(),
        0
    );
    assert!(session.undo());
    assert_eq!(
        session
            .project()
            .track(group_id)
            .unwrap()
            .out_device_count(),
        1
    );
}

#[test]
fn grouped_child_whole_track_in_place_preserves_parent_group_mix_and_undo() {
    let folder = Folder::new();
    let (mut session, midi, _) = fixture_at_rate(8_000);
    let sibling = audio_track(&mut session, &folder, "sibling", [0.25, -0.15]);
    let bus = group(&mut session, &[midi, sibling], "bus");
    session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: midi,
            before: None,
            state: overdrive(),
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: bus,
            before: None,
            state: overdrive(),
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::Gain {
            track: midi,
            gain: 0.7,
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::Gain {
            track: bus,
            gain: 0.6,
        }))
        .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::Balance {
            track: bus,
            balance: -0.25,
        }))
        .unwrap();

    let before_mix = aligned_tap(&session, 8_032);
    let captured = session.project().snapshot();
    session
        .bounce_arrangement(
            BounceTarget::Track(midi),
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();

    let child = session.project().track(midi).unwrap();
    assert_eq!(child.parent_group(), Some(bus));
    assert!(child.devices().is_empty());
    assert!(child.instrument().is_none());
    assert!(child.midi_clips().is_empty());
    assert_eq!(child.clips().len(), 1);
    assert_eq!(child.gain(), 0.7);
    let parent = session.project().track(bus).unwrap();
    assert!(parent.is_group());
    assert_eq!(parent.devices().len(), 1);
    assert_eq!(parent.gain(), 0.6);
    assert_eq!(parent.balance(), -0.25);
    assert_eq!(
        session.project().track(sibling).unwrap().parent_group(),
        Some(bus)
    );

    let after_mix = aligned_tap(&session, 8_032);
    let max_diff = before_mix
        .iter()
        .zip(&after_mix)
        .flat_map(|(a, b)| [(a[0] - b[0]).abs(), (a[1] - b[1]).abs()])
        .fold(0.0_f32, f32::max);
    assert!(
        max_diff < 1e-4,
        "grouped child in-place bounce must match live mix through parent group (max_diff={max_diff})"
    );

    let path = folder.0.join("grouped-child-bounced.hexproj");
    hex_storage::save_new(&path, session.project()).unwrap();
    assert_eq!(hex_storage::load(&path).unwrap(), *session.project());

    assert!(session.undo());
    let mut restored = session.project().snapshot();
    assert!(restored.next_id >= captured.next_id);
    restored.next_id = captured.next_id;
    assert_eq!(restored, captured);
    assert_eq!(aligned_tap(&session, 8_032), before_mix);

    assert!(session.redo());
    assert!(session.project().track(midi).unwrap().devices().is_empty());
    assert_eq!(
        session.project().track(midi).unwrap().parent_group(),
        Some(bus)
    );
}

#[test]
fn group_bounce_with_external_sidechain_prints_ducking_without_key_bleed() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 400_000).unwrap();
    let add_audio = |session: &mut Session, name: &str, frame: [f32; 2]| -> TrackId {
        let Created::Track(track) = session
            .command(Command::from(hex_project::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("audio track")
        };
        let path = folder.0.join(format!("{name}.wav"));
        grouping::write_fixture(&path, 8_000, &[frame; 512]);
        let decoded =
            hex_media::decode_wav_file(&path, hex_media::Limits::new(32_000, 2_000)).unwrap();
        let (Created::Imported { .. }, _) = session
            .import_prepared_audio_clip_revision(
                PreparedImport::new(decoded).unwrap(),
                track,
                0,
                None,
            )
            .unwrap()
        else {
            panic!("audio clip")
        };
        track
    };
    let kick = add_audio(&mut session, "kick", [0.75, 0.75]);
    let pad = add_audio(&mut session, "pad", [0.0625, 0.0625]);
    let silent = add_audio(&mut session, "silent", [0.0, 0.0]);

    let Created::Track(silent_group) = session
        .command(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[silent]).unwrap(),
            name: "silent-bus".into(),
        }))
        .unwrap()
    else {
        panic!("silent group")
    };
    let Created::Track(synths) = session
        .command(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[pad]).unwrap(),
            name: "synths".into(),
        }))
        .unwrap()
    else {
        panic!("synths group")
    };

    let comp = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        DeviceTypeId::from_static("hex.compressor"),
    )
    .unwrap();

    let insert_keyed_comp =
        |session: &mut Session, target: TrackId, source: TrackId| -> hex_project::DeviceId {
            let Created::Device(id) = session
                .command(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track: target,
                    before: None,
                    state: comp.clone(),
                }))
                .unwrap()
            else {
                panic!("comp")
            };
            session
                .command(Command::from(hex_project::RoutingCommand::SetSidechain {
                    device: id,
                    source: Some(source),
                }))
                .unwrap();
            id
        };
    let _silent_comp = insert_keyed_comp(&mut session, silent_group, kick);
    let synths_comp = insert_keyed_comp(&mut session, synths, kick);

    let sample_at = |session: &Session, track: TrackId, index: usize| -> f32 {
        let asset = session.project().track(track).unwrap().clips()[0].asset();
        session.media_bank().resident.get(&asset).unwrap().frames()[index][0]
    };

    // 1. Silent group with loud external sidechain prints digital silence (zero dry key bleed).
    session
        .bounce_arrangement(
            BounceTarget::Track(silent_group),
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .expect("in-place bounce of silent group with external sidechain must succeed");
    let silent_asset = session.project().track(silent_group).unwrap().clips()[0].asset();
    assert!(
        session
            .media_bank()
            .resident
            .get(&silent_asset)
            .unwrap()
            .frames()
            .iter()
            .flatten()
            .all(|&s| s == 0.0),
        "silent group bounce must not leak external sidechain key into offline Main"
    );
    assert!(session.undo());

    // 2. Whole-group in-place collapse prints ducking, prunes the retired sidechain, and undoes cleanly.
    let before_sidechains = session.project().sidechains().to_vec();
    session
        .bounce_arrangement(
            BounceTarget::Track(synths),
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .expect("in-place group bounce with external sidechain must succeed");
    assert!(!session.project().track(synths).unwrap().is_group());
    let ducked = sample_at(&session, synths, 400);
    assert!(
        ducked > 0.001 && ducked < 0.04,
        "in-place group bounce must print sidechain ducking below unkeyed 0.125, got {ducked}"
    );
    assert!(
        !session
            .project()
            .sidechains()
            .iter()
            .any(|route| route.device == synths_comp),
        "collapsed group compressor sidechain must be pruned"
    );
    assert!(session.undo());
    assert_eq!(session.project().sidechains(), before_sidechains.as_slice());

    // 3. Range bounce of a group whose child has an external sidechain prints ducking even when key is soloed.
    session
        .command(Command::from(hex_project::DeviceCommand::RemoveDevice(
            synths_comp,
        )))
        .unwrap();
    let _pad_comp = insert_keyed_comp(&mut session, pad, kick);
    session
        .command(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: kick,
            exclusive: false,
        }))
        .unwrap();
    let range = TimeRange::new(vec![synths], 0, 512).unwrap();
    session
        .bounce_arrangement(
            BounceTarget::Range(range),
            false,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .expect("group range bounce with child external sidechain must succeed");
    let bounced_track = session
        .project()
        .tracks()
        .iter()
        .find(|track| ![kick, pad, silent, silent_group, synths].contains(&track.id()))
        .expect("bounced range track")
        .id();
    let range_ducked = sample_at(&session, bounced_track, 400);
    assert!(
        range_ducked > 0.001 && range_ducked < 0.04,
        "group range bounce must print child sidechain ducking below unkeyed 0.0625, got {range_ducked}"
    );
    assert!(session.undo());
    session
        .command(Command::from(hex_project::TrackCommand::ToggleSolo {
            track: kick,
            exclusive: false,
        }))
        .unwrap();

    // 4. External group as sidechain key retains the external group subtree as SendsOnly and prints ducking.
    let Created::Track(drums) = session
        .command(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[kick]).unwrap(),
            name: "drums".into(),
        }))
        .unwrap()
    else {
        panic!("drums group")
    };
    let pad_comp = session.project().track(pad).unwrap().devices()[0].id();
    session
        .command(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: pad_comp,
            source: Some(drums),
        }))
        .unwrap();
    session
        .bounce_arrangement(
            BounceTarget::Track(synths),
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .expect("group bounce keyed by external group must succeed");
    let group_key_ducked = sample_at(&session, synths, 400);
    assert!(
        group_key_ducked > 0.001 && group_key_ducked < 0.04,
        "group bounce keyed by external group must print ducking below 0.125, got {group_key_ducked}"
    );
    assert!(session.undo());
}

#[test]
fn merged_range_of_group_children_lands_inside_group_without_double_processing_bus_gain() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 40_000).unwrap();
    let a = audio_track(&mut session, &folder, "first", [0.2, 0.4]);
    let b = audio_track(&mut session, &folder, "second", [0.3, -0.2]);
    let c = audio_track(&mut session, &folder, "third", [0.1, 0.1]);
    let bus = group(&mut session, &[a, b, c], "group");
    let outside = audio_track(&mut session, &folder, "outside", [0.9, 0.9]);
    for (track, gain) in [(a, 0.5), (b, 0.75), (bus, 0.5)] {
        session
            .command(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain,
            }))
            .unwrap();
    }
    let (start, end) = (4_032, 4_160);
    let range = TimeRange::new(vec![a, b], start, end).unwrap();
    let before = session.project().snapshot();
    session
        .bounce_arrangement_adopting(
            BounceTarget::MergedRange {
                range: range.clone(),
                expand_groups: true,
            },
            false,
            BounceAdoption::NewTracksMutingSources,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap();
    let project = session.project();
    // Resulting track lands inside `bus`, directly below `b` (last selected) and before `c`.
    let bounce = &project.tracks()[3];
    assert_eq!(bounce.name(), "bounce");
    assert_eq!(bounce.parent_group(), Some(bus));
    assert_eq!(bounce.gain(), 1.0);
    assert_eq!(project.tracks()[4].id(), c);
    assert_eq!(project.tracks()[5].id(), outside);

    // Printed audio is pre-group (`a * 0.5 + b * 0.75`), so routing through `bus`
    // (`0.5`) applies group bus gain exactly once without double-processing.
    let [clip] = bounce.clips() else {
        panic!("one bounced clip")
    };
    let asset = project.asset(clip.asset()).unwrap();
    let pcm =
        hex_media::decode_wav_file(asset.path(), hex_media::Limits::new(16_000, 1_000)).unwrap();
    let expected = [0.2 * 0.5 + 0.3 * 0.75, 0.4 * 0.5 - 0.2 * 0.75];
    assert_eq!(pcm.audio().frames().len(), (end - start) as usize);
    for frame in pcm.audio().frames() {
        assert!((frame[0] - expected[0]).abs() < 0.000_001, "{frame:?}");
        assert!((frame[1] - expected[1]).abs() < 0.000_001, "{frame:?}");
    }
    assert!(session.undo());
    assert_eq!(session.project().snapshot().tracks, before.tracks);
}
