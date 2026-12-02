//! Shared UI-side clock and availability cache for retrospective capture.
use hex_audio::prepared::TransportObservation;
use hex_engine::session_playback::ArrangementLoopState;
use hex_project::Project;
use hex_session::capture_midi::CaptureTransportClock;
use std::sync::atomic::Ordering::Acquire;
use std::{
    cell::RefCell,
    ops::{Deref, DerefMut},
    sync::{Arc, Weak},
};

/// Playback and frame must come from the same callback when available.
/// Older runtimes and a conflicting bounded read can lack an observation.
fn observed_position(
    observation: Option<TransportObservation>,
    revision: u64,
) -> Option<(bool, u64, Option<ArrangementLoopState>)> {
    observation
        .filter(|clock| clock.audio_revision == revision)
        .map(|clock| (clock.playing, clock.arrangement_frame, clock.loop_state))
}

impl super::EditorView {
    pub(super) fn current_capture_transport(&self) -> CaptureTransportClock {
        self.capture_transport_snapshot().0
    }

    pub(super) fn capture_transport_snapshot(
        &self,
    ) -> (CaptureTransportClock, Option<ArrangementLoopState>) {
        let sample_rate = self
            .state
            .as_ref()
            .map_or(48_000, |s| s.project.sample_rate());
        let (playing, arrangement_frame, loop_state) = self
            .audio_status()
            .map(|status| {
                observed_position(
                    status.transport_observation(),
                    status.applied_revision.load(Acquire),
                )
                .unwrap_or_else(|| {
                    (
                        status.playing.load(Acquire),
                        status.position.load(Acquire),
                        None,
                    )
                })
            })
            .unwrap_or_else(|| (false, self.playback_start_frame(), None));
        (
            CaptureTransportClock {
                playing,
                arrangement_frame,
                sample_rate,
            },
            loop_state,
        )
    }
}

struct Availability {
    generation: u64,
    project: Weak<Project>,
    available: bool,
}

pub(super) struct CaptureHistory<B> {
    buffer: B,
    check: fn(&B, u64, &Project) -> bool,
    cached: RefCell<Option<Availability>>,
}

impl<B: Default> CaptureHistory<B> {
    pub(super) fn new(check: fn(&B, u64, &Project) -> bool) -> Self {
        Self {
            buffer: B::default(),
            check,
            cached: RefCell::default(),
        }
    }

    pub(super) fn available(&self, generation: u64, project: &Arc<Project>) -> bool {
        let mut cached = self.cached.borrow_mut();
        // ViewState publishes immutable project snapshots. A weak reference
        // prevents address reuse without retaining the old project contents.
        if let Some(entry) = cached.as_ref()
            && entry.generation == generation
            && entry.project.as_ptr() == Arc::as_ptr(project)
        {
            return entry.available;
        }
        let available = (self.check)(&self.buffer, generation, project);
        *cached = Some(Availability {
            generation,
            project: Arc::downgrade(project),
            available,
        });
        available
    }
}

impl<B> Deref for CaptureHistory<B> {
    type Target = B;
    fn deref(&self) -> &B {
        &self.buffer
    }
}

impl<B> DerefMut for CaptureHistory<B> {
    fn deref_mut(&mut self) -> &mut B {
        *self.cached.get_mut() = None;
        &mut self.buffer
    }
}

#[test]
fn unchanged_frames_scan_once_until_history_or_project_changes() {
    #[derive(Default)]
    struct Buffer {
        scans: std::cell::Cell<usize>,
        has_notes: bool,
    }
    let mut history = CaptureHistory::new(|b: &Buffer, _, _| {
        b.scans.set(b.scans.get() + 1);
        b.has_notes
    });
    let project = Arc::new(Project::new(48_000).unwrap());
    for _ in 0..1000 {
        assert!(!history.available(0, &project));
    }
    assert_eq!(history.scans.get(), 1);
    history.has_notes = true;
    assert!(history.available(0, &project));
    assert!(history.available(1, &project));
    let next = Arc::new(Project::new(48_000).unwrap());
    assert!(history.available(1, &next));
    assert_eq!(history.scans.get(), 4);
    assert_eq!(Arc::strong_count(&next), 1);
}

#[test]
fn capture_reads_one_arrangement_clock_only_from_the_applied_revision() {
    let region = Some(ArrangementLoopState {
        pass: 2,
        active_region: Some((12, 50)),
    });
    let mut clock = TransportObservation {
        playing: true,
        arrangement_frame: 48,
        performance_frame: 96048,
        audio_revision: 3,
        control_generation: 2,
        consumed_command_ticket: 7,
        loop_state: region,
    };
    assert_eq!(observed_position(Some(clock), 3), Some((true, 48, region)));
    assert_eq!(observed_position(Some(clock), 4), None);
    clock.playing = false;
    assert_eq!(observed_position(Some(clock), 3), Some((false, 48, region)));
    assert_eq!(observed_position(None, 3), None);
}
