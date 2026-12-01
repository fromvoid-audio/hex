//! Clip-clipboard paste and insert events carry the clips they created.
use super::service_tests::next_event;
use super::*;
use hex_project::BeatTime;

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = next_event(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

#[test]
fn unread_paste_observation_retains_the_newest_contiguous_state() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::AddTrack {
            name: "track".into(),
        }),
    );
    let track = added.state.project.tracks()[0].id();
    let placed = run(
        &service,
        Request::Edit(Command::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("placed clip")
    };
    run(&service, Request::CopyClips(vec![clip]));
    let first = run(
        &service,
        Request::PasteTimeRange {
            track,
            frame: 48_000,
        },
    );
    let second = run(
        &service,
        Request::PasteTimeRange {
            track,
            frame: 96_000,
        },
    );
    let observation = service.try_arrangement_edit_view().unwrap();
    let observed = observation.state.upgrade().unwrap();
    assert_eq!(
        observation.first_previous_revision + 1,
        first.state.revision
    );
    assert_eq!(observation.previous_revision, first.state.revision);
    assert_eq!(observed.revision, second.state.revision);
    assert_eq!(observed.project.track(track).unwrap().midi_clips().len(), 3);
    assert_eq!(first.state.revision + 1, second.state.revision);
}

#[test]
fn clip_paste_and_insert_events_report_created_clips() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::AddTrack {
            name: "track".into(),
        }),
    );
    let track = added.state.project.tracks()[0].id();
    let mut clips = Vec::new();
    for start in [0, 1] {
        let placed = run(
            &service,
            Request::Edit(Command::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(start).unwrap(),
                length: BeatTime::ONE,
            }),
        );
        let Some(Created::Clip(clip)) = placed.created else {
            panic!("placed clip")
        };
        clips.push(clip);
    }
    run(&service, Request::CopyClips(clips.clone()));
    let pasted = run(
        &service,
        Request::PasteTimeRange {
            track,
            frame: 480_000,
        },
    );
    let Some(Created::Clips { first, last }) = pasted.created else {
        panic!("paste reports clips: {:?}", pasted.created)
    };
    assert!(first > clips[1] && last > first);
    let midi = pasted.state.project.track(track).unwrap().midi_clips();
    assert!(midi.iter().any(|c| c.id() == first));
    assert!(midi.iter().any(|c| c.id() == last));

    run(&service, Request::CopyClips(vec![clips[0]]));
    let inserted = run(
        &service,
        Request::InsertTimeRange {
            track,
            frame: 960_000,
        },
    );
    let Some(Created::Clips { first: clip, last }) = inserted.created else {
        panic!("insert reports one clip: {:?}", inserted.created)
    };
    assert_eq!(clip, last);
    assert!(
        inserted
            .state
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .any(|c| c.id() == clip)
    );
}

#[test]
fn cut_clips_captures_and_removes_atomically_supports_paste_undo_and_refuses_invalid_inputs() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let source = run(
        &service,
        Request::Edit(Command::AddTrack {
            name: "source".into(),
        }),
    )
    .state
    .project
    .tracks()[0]
        .id();
    let target = run(
        &service,
        Request::Edit(Command::AddTrack {
            name: "target".into(),
        }),
    )
    .state
    .project
    .tracks()[1]
        .id();
    let mut clips = Vec::new();
    for start in [0, 2] {
        let placed = run(
            &service,
            Request::Edit(Command::PlaceMidiClip {
                track: source,
                start: BeatTime::from_quarters(start).unwrap(),
                length: BeatTime::ONE,
            }),
        );
        let Some(Created::Clip(clip)) = placed.created else {
            panic!("placed clip")
        };
        clips.push(clip);
    }

    let cut = run(&service, Request::CutClips(clips.clone()));
    assert_eq!(cut.status.as_deref(), Some("clips cut"));
    assert!(
        cut.state
            .project
            .track(source)
            .unwrap()
            .midi_clips()
            .is_empty()
    );

    // Malformed cuts refuse without replacing the previously captured clipboard.
    for invalid in [vec![], vec![clips[0]], vec![clips[0], clips[0]]] {
        service.submit(Request::CutClips(invalid)).unwrap();
        let refused = next_event(&service);
        assert!(refused.error.is_some());
    }

    let pasted = run(
        &service,
        Request::PasteTimeRange {
            track: target,
            frame: 48_000,
        },
    );
    let target_clips = pasted.state.project.track(target).unwrap().midi_clips();
    assert_eq!(target_clips.len(), 2);
    assert_eq!(
        target_clips[1].start().raw() - target_clips[0].start().raw(),
        BeatTime::from_quarters(2).unwrap().raw()
    );

    // Undo paste, then one atomic Undo restores both cut clips.
    run(&service, Request::Undo);
    let restored = run(&service, Request::Undo);
    assert_eq!(
        restored
            .state
            .project
            .track(source)
            .unwrap()
            .midi_clips()
            .len(),
        2
    );
    assert!(
        restored
            .state
            .project
            .track(target)
            .unwrap()
            .midi_clips()
            .is_empty()
    );
}

#[test]
fn paste_time_range_into_fills_selection_reports_births_and_noops_when_unaligned() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let mut tracks = Vec::new();
    for name in ["a", "b", "c"] {
        let added = run(
            &service,
            Request::Edit(Command::AddTrack { name: name.into() }),
        );
        let Some(Created::Track(track)) = added.created else {
            panic!("track")
        };
        tracks.push(track);
    }
    let (t1, t2, t3) = (tracks[0], tracks[1], tracks[2]);
    let c1 = match run(
        &service,
        Request::Edit(Command::PlaceMidiClip {
            track: t1,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }),
    )
    .created
    {
        Some(Created::Clip(id)) => id,
        _ => panic!("c1"),
    };
    let c2 = match run(
        &service,
        Request::Edit(Command::PlaceMidiClip {
            track: t2,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }),
    )
    .created
    {
        Some(Created::Clip(id)) => id,
        _ => panic!("c2"),
    };

    // Single-track copy fills another single track and reports created clip births.
    run(&service, Request::CopyClips(vec![c1]));
    let filled = run(
        &service,
        Request::PasteTimeRangeInto(
            hex_project::TimeRange::new(vec![t3], 48_000, 120_000).unwrap(),
        ),
    );
    assert_eq!(filled.status.as_deref(), Some("clips pasted"));
    assert!(matches!(filled.created, Some(Created::Clips { .. })));
    assert_eq!(
        filled.state.project.track(t3).unwrap().midi_clips().len(),
        3
    );

    // Multi-track copy pasted into unaligned [t3] is a clean no-op with no revision bump.
    run(&service, Request::CopyClips(vec![c1, c2]));
    let before_rev = filled.state.revision;
    let noop = run(
        &service,
        Request::PasteTimeRangeInto(
            hex_project::TimeRange::new(vec![t3], 144_000, 192_000).unwrap(),
        ),
    );
    assert_eq!(noop.state.revision, before_rev);
    assert!(noop.created.is_none());
    assert!(noop.error.is_none());
    assert!(noop.status.is_none());
    assert_eq!(noop.state.project.track(t3).unwrap().midi_clips().len(), 3);
}
