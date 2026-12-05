//! The single-file import requests skip decoding a file whose identity still
//! matches a resident asset, and decode a changed file as a new asset.
use super::service_tests::{TestDir, next_event, wav_mono};
use super::*;
use std::{fs, path::Path};

// Service workers run on separate threads. Only count the unique paths
// registered by these fixtures, keeping parallel tests independent.
static DECODES: std::sync::Mutex<std::collections::BTreeMap<PathBuf, usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

pub(super) fn record_decode(path: &Path) {
    if let Some(count) = DECODES.lock().unwrap().get_mut(path) {
        *count += 1;
    }
}

pub(super) struct DecodeCount(PathBuf);

impl DecodeCount {
    pub(super) fn new(path: &Path) -> Self {
        DECODES.lock().unwrap().insert(path.to_owned(), 0);
        Self(path.to_owned())
    }

    pub(super) fn get(&self) -> usize {
        DECODES.lock().unwrap()[&self.0]
    }
}

impl Drop for DecodeCount {
    fn drop(&mut self) {
        DECODES.lock().unwrap().remove(&self.0);
    }
}

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = next_event(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

#[test]
fn unchanged_file_reimports_through_every_request_without_decoding() {
    let directory = TestDir::new();
    let path = directory.0.join("loop.wav");
    let decodes = DecodeCount::new(&path);
    fs::write(&path, wav_mono(&[1_000, -2_000, 3_000, -4_000])).unwrap();
    // The first import fills the entire resident frame budget. Every further
    // clip must use its existing media without another decode.
    let service = Service::new(48_000, 16, 4).unwrap();
    next_event(&service);
    let imported = run(&service, Request::Import(path.clone()));
    let track = imported.state.project.tracks()[0].id();
    let scene = run(
        &service,
        Request::Edit(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene".into(),
        })),
    )
    .state
    .project
    .scenes()[0]
        .id();
    assert_eq!(decodes.get(), 1);

    for request in [
        Request::Import(path.clone()),
        Request::ImportToTrack {
            path: path.clone(),
            track,
            start: 100,
        },
        Request::ImportToTrackWithOverwrite {
            path: path.clone(),
            track,
            start: 200,
        },
        Request::ImportToNewTrack {
            path: path.clone(),
            before_track: Some(track),
            start: 0,
        },
        Request::ImportToSession {
            path: path.clone(),
            track,
            scene,
        },
    ] {
        let event = run(&service, request);
        assert_eq!(event.state.project.assets().count(), 1);
    }
    let project = run(&service, Request::Import(path.clone()))
        .state
        .project
        .clone();
    assert_eq!(project.tracks().len(), 4);
    assert_eq!(decodes.get(), 1);
    assert_eq!(project.track(track).unwrap().clips().len(), 3);
    assert!(project.session_cell(track, scene).is_some());

    let distinct = directory.0.join("distinct.wav");
    fs::write(&distinct, wav_mono(&[2000])).unwrap();
    service.submit(Request::Import(distinct)).unwrap();
    let refused = next_event(&service);
    assert_eq!(
        refused.error.as_deref(),
        Some("resident audio frame limit reached")
    );
    assert_eq!(refused.state.project, project);
}

#[test]
fn changed_file_decodes_again_as_a_new_asset() {
    let directory = TestDir::new();
    let path = directory.0.join("take.wav");
    fs::write(&path, wav_mono(&[1_000, -2_000, 3_000, -4_000])).unwrap();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next_event(&service);
    run(&service, Request::Import(path.clone()));

    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, wav_mono(&[-500; 4])).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified + std::time::Duration::from_secs(120))
        .unwrap();
    let same_length = run(&service, Request::Import(path.clone()));
    assert_eq!(same_length.state.project.assets().count(), 2);

    fs::write(&path, wav_mono(&[500; 6])).unwrap();

    let project = run(&service, Request::Import(path.clone()))
        .state
        .project
        .clone();
    let frames = project
        .assets()
        .map(|asset| asset.source_frames())
        .collect::<Vec<_>>();
    assert_eq!(frames, [4, 4, 6]);

    // A changed file that no longer decodes reports the decode failure.
    fs::write(&path, b"not a wav").unwrap();
    service.submit(Request::Import(path)).unwrap();
    let refused = next_event(&service);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.project, project);
}

#[test]
fn fifo_new_track_gain_is_atomic_and_reuses_resident_audio() {
    let directory = TestDir::new();
    let path = directory.0.join("gain.wav");
    let decodes = DecodeCount::new(&path);
    fs::write(&path, wav_mono(&[1000, -2000, 3000, -4000])).unwrap();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "before".into(),
            },
        )))
        .unwrap();
    service
        .submit(Request::ImportToNewTrackWithGain {
            path: path.clone(),
            before_track: None,
            start: 19,
            gain: 0.25,
        })
        .unwrap();
    let first = next_event(&service);
    assert!(first.error.is_none());
    assert_eq!(first.state.project.tracks().len(), 1);
    let imported = next_event(&service);
    assert!(imported.error.is_none(), "{:?}", imported.error);
    assert_eq!(imported.state.project.tracks().len(), 2);
    assert_eq!(imported.state.project.tracks()[1].gain(), 0.25);
    assert_eq!(imported.state.project.tracks()[1].clips()[0].start(), 19);
    let after = imported.state.project.clone();
    let undo = run(&service, Request::Undo);
    assert_eq!(undo.state.project.tracks(), first.state.project.tracks());
    let redo = run(&service, Request::Redo);
    assert_eq!(redo.state.project, after);
    assert_eq!(decodes.get(), 1);
    let reused = run(
        &service,
        Request::ImportToNewTrackWithGain {
            path,
            before_track: None,
            start: 0,
            gain: 0.5,
        },
    );
    assert_eq!(reused.state.project.assets().count(), 1);
    assert_eq!(decodes.get(), 1);
    assert_eq!(reused.state.project.tracks().last().unwrap().gain(), 0.5);
    let before = reused.state.project.clone();
    service
        .submit(Request::ImportToNewTrackWithGain {
            path: directory.0.join("missing.wav"),
            before_track: None,
            start: 0,
            gain: f32::NAN,
        })
        .unwrap();
    let rejected = next_event(&service);
    assert!(
        rejected
            .error
            .as_deref()
            .is_some_and(|error| error.contains("gain"))
    );
    assert_eq!(rejected.state.project, before);
}
