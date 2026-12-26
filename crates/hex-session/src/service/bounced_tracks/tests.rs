use super::super::{
    Event, Request, SavedTrack, Service, TrackClipboardAction, saved_project_tracks,
    service_tests::{TestDir, next_event, wav_mono},
};
use super::FOLDER;
use hex_export::ExportControl;
use hex_project::{
    AutomationCommand, BeatTime, BounceAdoption, BounceTarget, Command, Created, DeviceCommand,
    MidiCommand, Project, Track, TrackCommand, TrackId, TrackSelectionIds,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = finish(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

fn finish(service: &Service) -> Event {
    std::iter::from_fn(|| Some(next_event(service)))
        .find(|event| event.request_complete)
        .unwrap()
}

fn edit(service: &Service, command: impl Into<Command>) -> Event {
    run(service, Request::Edit(command.into()))
}

fn service(dir: &TestDir) -> Service {
    let journal = dir.0.join("app/recovery/test.hex-journal");
    let service = Service::with_recovery(48_000, 64, 8_000_000, journal).unwrap();
    assert!(next_event(&service).error.is_none());
    service
}

fn save_as(service: &Service, path: PathBuf) -> PathBuf {
    let saved = run(
        service,
        Request::SaveProjectAs {
            path,
            extension_added: false,
            include_bpm: false,
        },
    );
    saved.state.document_path.clone().unwrap()
}

fn bounce(event: &Event, target: BounceTarget, control: ExportControl) -> Request {
    Request::BounceArrangement {
        project_generation: generation(event),
        revision: event.state.revision,
        target,
        in_place: true,
        adoption: BounceAdoption::NewTracks,
        control,
    }
}

/// Opening a project replaces the one the service started with.
fn generation(event: &Event) -> u64 {
    u64::from(
        event
            .state
            .document_path
            .as_ref()
            .is_some_and(|path| path.ends_with("Reopened.hex")),
    )
}

fn stored(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root.join(FOLDER)) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn wavs(folder: &Path) -> usize {
    fs::read_dir(folder).map_or(0, |entries| entries.count())
}

/// One instrument track with an effect, a note and gain automation.
fn add_keys(service: &Service, name: &str) -> (TrackId, Event) {
    let added = edit(service, MidiCommand::AddMidiTrack { name: name.into() });
    let track = added.state.project.tracks().last().unwrap().id();
    edit(
        service,
        DeviceCommand::InsertInstrument {
            track,
            state: hex_project::test_instrument_state().unwrap(),
        },
    );
    let effect = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_devices::eq::EQ_TYPE_ID,
    )
    .unwrap();
    edit(
        service,
        DeviceCommand::InsertDevice {
            track,
            before: None,
            state: effect,
        },
    );
    let Some(Created::Clip(clip)) = edit(
        service,
        MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        },
    )
    .created
    else {
        panic!("clip")
    };
    edit(
        service,
        MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        },
    );
    let event = edit(
        service,
        AutomationCommand::UpsertTrackGainPoint {
            track,
            point: hex_project::GainPoint {
                incoming_gain: None,
                beat: BeatTime::ZERO,
                gain: 0.25,
                outgoing: hex_project::GainInterpolation::Linear,
            },
        },
    );
    (track, event)
}

fn bring_back(service: &Service, event: &Event, source: SavedTrack) -> Event {
    run(
        service,
        Request::TrackClipboard {
            project_generation: generation(event),
            revision: event.state.revision,
            action: TrackClipboardAction::Import {
                source,
                before: None,
            },
        },
    )
}

fn assert_same_track(project: &Project, track: &Track, original: &Track) {
    let states = |track: &Track| {
        track
            .devices()
            .iter()
            .chain(track.instrument())
            .map(|device| device.state().clone())
            .collect::<Vec<_>>()
    };
    let notes = |track: &Track| {
        track
            .midi_clips()
            .iter()
            .flat_map(|clip| clip.notes().iter())
            .map(|note| (note.pitch(), note.start(), note.duration(), note.velocity()))
            .collect::<Vec<_>>()
    };
    assert_eq!(states(track), states(original));
    assert_eq!(states(track).len(), 2);
    assert_eq!(notes(track), notes(original));
    assert_eq!(notes(track).len(), 1);
    assert_eq!(track.gain_lane(), original.gain_lane());
    assert!(project.track(track.id()).is_some());
}

fn last_audio(event: &Event, track: TrackId) -> Vec<u8> {
    let project = &event.state.project;
    let clip = &project.track(track).unwrap().clips()[0];
    fs::read(project.asset(clip.asset()).unwrap().path()).unwrap()
}

#[test]
fn bounce_and_mute_keeps_the_edited_original_when_its_source_has_a_high_id() {
    let dir = TestDir::new();
    let service = service(&dir);
    for _ in 0..8 {
        edit(
            &service,
            TrackCommand::AddTrack {
                name: "other".into(),
            },
        );
    }
    let wav = dir.0.join("take.wav");
    fs::write(&wav, wav_mono(&[8_192; 4_096])).unwrap();
    let imported = run(&service, Request::Import(wav));
    let row = imported
        .state
        .project
        .tracks()
        .iter()
        .find(|t| !t.clips().is_empty())
        .unwrap();
    let track = row.id();
    let clip = row.clips()[0].id();
    edit(
        &service,
        hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: hex_project::AudioEventEdit::SetPitch {
                path: vec![1],
                cents: 100,
            },
        },
    );
    let saved = save_as(&service, dir.0.join("Song.hex"));
    let root = saved.parent().unwrap();
    let before = run(&service, Request::SaveCurrent);
    let source = before.state.project.clip(clip).unwrap();
    assert!(source.has_retained_audio_roots());
    let bounced = run(
        &service,
        Request::BounceArrangement {
            project_generation: generation(&before),
            revision: before.state.revision,
            target: BounceTarget::Clips(vec![clip]),
            in_place: false,
            adoption: BounceAdoption::NewTracksMutingSources,
            control: ExportControl::default(),
        },
    );
    let Some(Created::Clips { first, .. }) = bounced.created else {
        panic!("printed clip");
    };
    let project = &bounced.state.project;
    assert!(!project.clip(clip).unwrap().active());
    let printed = project.clip(first).unwrap();
    assert_eq!(printed.start(), source.start());
    assert!(printed.duration() >= source.duration());
    let names = stored(root);
    assert_eq!(names.len(), 1);
    let original = hex_storage::load(root.join(FOLDER).join(&names[0])).unwrap();
    let retained = &original.tracks()[0].clips()[0];
    assert!(retained.active() && retained.has_retained_audio_roots());
    assert_eq!(retained.duration(), source.duration());
    let undone = run(&service, Request::Undo);
    assert_eq!(
        undone.state.project.track(track),
        before.state.project.track(track)
    );
    assert!(undone.state.project.clip(first).is_none());
    let redone = run(&service, Request::Redo);
    assert_eq!(redone.state.project.tracks(), project.tracks());
    run(&service, Request::SaveCurrent);
    let reopened = hex_storage::load(&saved).unwrap();
    assert!(!reopened.clip(clip).unwrap().active());
    assert!(reopened.clip(first).unwrap().active());
}

#[test]
fn a_bounced_track_comes_back_from_the_project_folder_and_sounds_the_same() {
    let dir = TestDir::new();
    let service = service(&dir);
    let (track, _) = add_keys(&service, "Keys");
    let saved = save_as(&service, dir.0.join("Song.hex"));
    let root = saved.parent().unwrap();
    let before = edit(
        &service,
        TrackCommand::AddTrack {
            name: "other".into(),
        },
    );
    let original = before.state.project.track(track).unwrap().clone();

    let bounced = run(
        &service,
        bounce(
            &before,
            BounceTarget::Track(track),
            ExportControl::default(),
        ),
    );
    assert_eq!(
        bounced.status.as_deref(),
        Some("bounced to audio · original kept in bounced tracks")
    );
    assert!(
        bounced
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .is_none()
    );
    assert_eq!(stored(root), ["Keys.hex"]);
    run(&service, Request::SaveCurrent);
    drop(service);

    let reopened = root.join("Reopened.hex");
    fs::rename(&saved, &reopened).unwrap();
    let service = Service::new(48_000, 64, 8_000_000).unwrap();
    next_event(&service);
    let opened = run(&service, Request::Open(reopened));
    let mut tracks = saved_project_tracks(root.join(FOLDER).join("Keys.hex")).unwrap();
    assert_eq!(tracks.len(), 1);
    let returned = bring_back(&service, &opened, tracks.remove(0));
    let project = &returned.state.project;
    let back = project.tracks().last().unwrap();
    assert_same_track(project, back, &original);

    let id = back.id();
    let again = run(
        &service,
        bounce(&returned, BounceTarget::Track(id), ExportControl::default()),
    );
    let printed = last_audio(&again, id);
    let first = last_audio(&bounced, track);
    assert!(first.len() > 1_000);
    assert!(
        printed == first,
        "the returned track must print the same audio"
    );
}

#[test]
fn bouncing_again_after_undo_reuses_the_file_and_an_edited_track_gets_its_own() {
    let dir = TestDir::new();
    let service = service(&dir);
    let (track, _) = add_keys(&service, "Keys");
    let saved = save_as(&service, dir.0.join("Song.hex"));
    let root = saved.parent().unwrap();
    let mut event = run(&service, Request::SaveCurrent);
    for _ in 0..2 {
        run(
            &service,
            bounce(&event, BounceTarget::Track(track), ExportControl::default()),
        );
        event = run(&service, Request::Undo);
        assert_eq!(stored(root), ["Keys.hex"]);
    }
    let first = fs::read(root.join(FOLDER).join("Keys.hex")).unwrap();
    let clip = event.state.project.track(track).unwrap().midi_clips()[0].id();
    let edited = edit(
        &service,
        MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 67,
            channel: 0,
            velocity: 100,
        },
    );
    run(
        &service,
        bounce(
            &edited,
            BounceTarget::Track(track),
            ExportControl::default(),
        ),
    );
    assert_eq!(stored(root), ["Keys 2.hex", "Keys.hex"]);
    assert_eq!(fs::read(root.join(FOLDER).join("Keys.hex")).unwrap(), first);
}

#[test]
fn every_selected_track_is_kept_and_a_group_keeps_what_is_inside_it() {
    let dir = TestDir::new();
    let service = service(&dir);
    let (keys, _) = add_keys(&service, "Keys");
    let (lead, _) = add_keys(&service, "Lead");
    let (pad, _) = add_keys(&service, "Pad");
    let grouped = edit(
        &service,
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[lead, pad]).unwrap(),
            name: "Synths".into(),
        },
    );
    let group = grouped
        .state
        .project
        .tracks()
        .iter()
        .find(|track| track.is_group())
        .unwrap()
        .id();
    let saved = save_as(&service, dir.0.join("Song.hex"));
    let root = saved.parent().unwrap();
    let event = run(&service, Request::SaveCurrent);
    let bounced = run(
        &service,
        bounce(
            &event,
            BounceTarget::Tracks(vec![keys, group]),
            ExportControl::default(),
        ),
    );
    assert_eq!(
        bounced.status.as_deref(),
        Some("bounced to audio · originals kept in bounced tracks")
    );
    assert_eq!(stored(root), ["Keys.hex", "Synths.hex"]);
    let tracks = saved_project_tracks(root.join(FOLDER).join("Synths.hex")).unwrap();
    let names: Vec<_> = tracks.iter().map(|t| (t.name(), t.depth())).collect();
    assert_eq!(names, [("Synths", 0), ("Lead", 1), ("Pad", 1)]);
}

#[test]
fn a_bounce_that_cannot_keep_the_original_or_is_cancelled_changes_nothing() {
    let dir = TestDir::new();
    let service = service(&dir);
    let (track, _) = add_keys(&service, "Keys");
    let saved = save_as(&service, dir.0.join("Song.hex"));
    let root = saved.parent().unwrap();
    let event = run(&service, Request::SaveCurrent);

    fs::write(root.join(FOLDER), b"in the way").unwrap();
    service
        .submit(bounce(
            &event,
            BounceTarget::Track(track),
            ExportControl::default(),
        ))
        .unwrap();
    let refused = finish(&service);
    let error = refused.error.as_deref().unwrap();
    assert!(
        error.contains("could not keep the original track"),
        "{error}"
    );
    assert_eq!(refused.state.project, event.state.project);
    assert_eq!(wavs(&root.join("samples/bounces")), 0);

    // The bounce itself refuses here, after the original was written.
    fs::remove_file(root.join(FOLDER)).unwrap();
    let mut request = bounce(&event, BounceTarget::Track(track), ExportControl::default());
    if let Request::BounceArrangement { in_place, .. } = &mut request {
        *in_place = false;
    }
    service.submit(request).unwrap();
    assert!(finish(&service).error.is_some());
    assert!(root.join(FOLDER).is_dir());
    assert!(stored(root).is_empty());

    let control = ExportControl::default();
    control.cancel();
    service
        .submit(bounce(&event, BounceTarget::Track(track), control))
        .unwrap();
    let cancelled = finish(&service);
    assert!(cancelled.error.is_some());
    assert_eq!(cancelled.state.project, event.state.project);
    assert!(stored(root).is_empty());
}

#[test]
fn failed_archive_transfer_keeps_the_source_bound_for_a_corrected_save_as() {
    let dir = TestDir::new();
    let service = service(&dir);
    let (keys, _) = add_keys(&service, "Keys");
    let source = save_as(&service, dir.0.join("Song.hex"));
    let root = source.parent().unwrap();
    let before = run(&service, Request::SaveCurrent);
    run(
        &service,
        bounce(&before, BounceTarget::Track(keys), ExportControl::default()),
    );
    let folder = root.join(FOLDER);
    let original = fs::read(folder.join("Keys.hex")).unwrap();
    let damaged = folder.join("Truncated.hex");
    fs::write(&damaged, b"truncated").unwrap();

    service
        .submit(Request::SaveProjectAs {
            path: dir.0.join("Partial.hex"),
            extension_added: false,
            include_bpm: false,
        })
        .unwrap();
    let failed = finish(&service);
    let message = failed.error.as_deref().unwrap();
    assert!(
        message.contains("bounced tracks") && message.contains("Truncated.hex"),
        "{message}"
    );
    assert!(failed.save_complete && failed.state.unsaved);
    assert_eq!(failed.state.document_path.as_ref(), Some(&source));
    assert_ne!(failed.status.as_deref(), Some("project saved"));
    assert_eq!(fs::read(folder.join("Keys.hex")).unwrap(), original);

    fs::rename(damaged, folder.join("Truncated.bad")).unwrap();
    let saved = save_as(&service, dir.0.join("Retry.hex"));
    let copied = saved.parent().unwrap().join(FOLDER).join("Keys.hex");
    assert_eq!(fs::read(&copied).unwrap(), original);
    assert_eq!(saved_project_tracks(copied).unwrap().len(), 1);
}

#[test]
fn an_unsaved_project_brings_its_originals_and_their_samples_to_its_folder() {
    let dir = TestDir::new();
    let service = service(&dir);
    let wav = dir.0.join("take.wav");
    fs::write(&wav, wav_mono(&[8_192; 512])).unwrap();
    let imported = run(&service, Request::Import(wav.clone()));
    let track = imported.state.project.tracks()[0].id();
    // The first bounce makes the audio that the second one prints.
    let once = run(
        &service,
        bounce(
            &imported,
            BounceTarget::Track(track),
            ExportControl::default(),
        ),
    );
    run(
        &service,
        bounce(&once, BounceTarget::Track(track), ExportControl::default()),
    );
    assert_eq!(stored(&dir.0.join("app/media")).len(), 2);

    let saved = save_as(&service, dir.0.join("Song.hex"));
    let root = saved.parent().unwrap();
    let names = stored(root);
    assert_eq!(names.len(), 2);
    let audio = |root: &Path, name: &str| {
        let file = root.join(FOLDER).join(name);
        let project = hex_storage::load(&file).unwrap();
        let asset = project.assets().next().unwrap().path().to_path_buf();
        assert!(file.parent().unwrap().join(&asset).is_file(), "{asset:?}");
        asset
    };
    let own = names
        .iter()
        .map(|name| audio(root, name))
        .filter(|path| path.starts_with("../samples/bounces"))
        .count();
    assert_eq!(own, 1);

    // Moving the whole folder and saving into another one both keep them.
    let elsewhere = save_as(&service, dir.0.join("Second.hex"));
    let second = elsewhere.parent().unwrap();
    assert_ne!(second, root);
    assert_eq!(stored(second), names);
    drop(service);
    let moved = dir.0.join("Moved");
    fs::rename(root, &moved).unwrap();
    fs::remove_dir_all(dir.0.join("app")).unwrap();
    for name in &names {
        audio(&moved, name);
        audio(second, name);
    }
    let service = Service::new(48_000, 64, 8_000_000).unwrap();
    let event = next_event(&service);
    let own = names
        .iter()
        .find(|name| audio(&moved, name).is_relative())
        .unwrap();
    let source = saved_project_tracks(moved.join(FOLDER).join(own)).unwrap();
    let returned = bring_back(&service, &event, source[0].clone());
    let asset = returned.state.project.assets().next().unwrap().path();
    assert_eq!(
        asset.parent(),
        Some(moved.join("samples/bounces").as_path())
    );
}
