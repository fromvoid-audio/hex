//! Mute and solo stay prompt and ordered while a Save prepares its image.
use super::*;
use hex_project::{Command, TrackCommand, TrackId};
use std::sync::atomic::AtomicU64;
use std::time::Duration;

/// A held capture ends only on release or cancellation, like native capture.
#[derive(Default)]
struct Capture {
    held: AtomicBool,
    started: AtomicUsize,
}
struct Sink(Arc<Capture>);
impl WorkerAudioSink for Sink {
    fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
        Ok(48_000)
    }
    fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
    fn poll(&mut self) {}
    fn close(&mut self) {}
    fn capture_plugin_states(
        &mut self,
        input: PluginStateCaptureInput<'_>,
    ) -> Result<Vec<PluginStateCapture>, String> {
        self.0.started.fetch_add(1, Ordering::AcqRel);
        while self.0.held.load(Ordering::Acquire) {
            if input.cancellation().is_cancelled() {
                return Err("vst3 state capture cancelled".into());
            }
            crate::test_wait::pause();
        }
        Ok(Vec::new())
    }
}

struct Fixture {
    service: Service,
    capture: Arc<Capture>,
    folder: PathBuf,
    path: PathBuf,
    track: TrackId,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.capture.held.store(false, Ordering::Release);
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}
impl Fixture {
    /// A saved project with one later edit, so the next Save has work to do.
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let folder = std::env::temp_dir().join(format!(
            "hex-postponed-save-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("project.hex");
        let capture = Arc::new(Capture::default());
        let service =
            Service::with_audio_sink(16, 1_000_000, None, Box::new(Sink(Arc::clone(&capture))))
                .unwrap();
        let next = |service: &Service| {
            service
                .events
                .recv_timeout(crate::test_wait::HANG_BOUND)
                .unwrap()
        };
        next(&service);
        service.submit(add_track("one")).unwrap();
        next(&service);
        service.submit(Request::SaveNew(path.clone())).unwrap();
        assert!(next(&service).save_complete);
        service.submit(add_track("two")).unwrap();
        let track = next(&service).state.project.tracks()[0].id();
        Self {
            service,
            capture,
            folder,
            path,
            track,
        }
    }
    fn hold_save(&self, request: Request) {
        self.capture.held.store(true, Ordering::Release);
        let before = self.capture.started.load(Ordering::Acquire);
        self.service.submit(request).unwrap();
        let start = std::time::Instant::now();
        while self.capture.started.load(Ordering::Acquire) == before {
            assert!(start.elapsed() < crate::test_wait::HANG_BOUND);
            crate::test_wait::pause();
        }
    }
    fn solo(&self) {
        self.service
            .submit(Request::Edit(Command::from(
                TrackCommand::IsolateSoloTracks {
                    tracks: hex_project::TrackSelectionIds::new(&[self.track]).unwrap(),
                },
            )))
            .unwrap();
    }
    fn soloed(&self, event: &Event) -> bool {
        event.state.project.track(self.track).unwrap().soloed()
    }
    /// The held capture cannot finish, so only a Save that yields answers.
    fn during_save(&self) -> Event {
        self.service
            .events
            .recv_timeout(Duration::from_secs(5))
            .expect("the switch must not wait for the save")
    }
    fn next(&self) -> Event {
        self.service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    }
    /// Skip progress events until the next ordered completion.
    fn completion(&self) -> Event {
        loop {
            let event = self.next();
            if event.request_complete {
                return event;
            }
        }
    }
}
fn add_track(name: &str) -> Request {
    Request::Edit(Command::from(TrackCommand::AddTrack { name: name.into() }))
}

#[test]
fn repeated_solo_during_a_slow_save_applies_each_press_before_the_save_ends() {
    let fixture = Fixture::new();
    fixture.hold_save(Request::SaveCurrent);
    for press in 1..=5 {
        fixture.solo();
        let expected = press % 2 == 1;
        loop {
            let event = fixture.during_save();
            assert!(event.error.is_none(), "{:?}", event.error);
            assert!(!event.save_complete);
            assert!(
                !event.request_complete,
                "the save keeps the first ordered completion"
            );
            if fixture.soloed(&event) == expected {
                break;
            }
        }
    }
    fixture.capture.held.store(false, Ordering::Release);

    let saved = fixture.completion();
    assert!(saved.save_complete && saved.error.is_none());
    assert!(!saved.state.unsaved && fixture.soloed(&saved));
    for _ in 0..5 {
        let switch = fixture.completion();
        assert!(!switch.save_complete && switch.error.is_none());
        assert!(!switch.state.unsaved && fixture.soloed(&switch));
    }
    let file = hex_storage::decode(&std::fs::read(&fixture.path).unwrap()).unwrap();
    assert!(file.track(fixture.track).unwrap().soloed());
    assert_eq!(file, *saved.state.project);
}

#[test]
fn a_postponed_new_version_publishes_one_file() {
    let fixture = Fixture::new();
    let files = || std::fs::read_dir(&fixture.folder).unwrap().count();
    let before = files();
    fixture.hold_save(Request::SaveVersion(Default::default()));
    for _ in 0..2 {
        fixture.solo();
        while !{ fixture.during_save() }.state.unsaved {}
    }
    fixture.capture.held.store(false, Ordering::Release);
    let saved = fixture.completion();
    assert!(
        saved.save_complete && saved.error.is_none(),
        "{:?}",
        saved.error
    );
    assert_eq!(files(), before + 1);
}

#[test]
fn solo_behind_another_edit_keeps_the_submitted_order() {
    let fixture = Fixture::new();
    fixture.hold_save(Request::SaveCurrent);
    fixture.service.submit(add_track("three")).unwrap();
    fixture.solo();
    // The edit may not enter the file, so the save has to finish first.
    fixture.capture.held.store(false, Ordering::Release);
    let saved = fixture.completion();
    assert!(saved.save_complete && saved.error.is_none());
    assert_eq!(saved.state.project.tracks().len(), 2);
    assert!(!fixture.soloed(&saved));
    let added = fixture.completion();
    assert_eq!(added.state.project.tracks().len(), 3);
    assert!(!fixture.soloed(&added));
    let soloed = fixture.completion();
    assert!(soloed.error.is_none() && fixture.soloed(&soloed));
    assert!(soloed.state.unsaved);
}

#[test]
fn shutdown_ends_a_postponed_save() {
    let mut fixture = Fixture::new();
    let before = std::fs::read(&fixture.path).unwrap();
    fixture.hold_save(Request::SaveCurrent);
    fixture.solo();
    while !fixture.soloed(&fixture.during_save()) {}
    fixture
        .service
        .shutdown(Duration::from_secs(10))
        .expect("clean shutdown");
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
}
