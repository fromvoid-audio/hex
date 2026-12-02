//! Shared UI-side availability cache for retrospective capture indicators.
use hex_project::Project;
use std::{
    cell::RefCell,
    ops::{Deref, DerefMut},
    sync::{Arc, Weak},
};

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
