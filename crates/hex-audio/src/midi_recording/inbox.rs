//! Control-side receipt storage for a Console performance. The output owns
//! only the existing SPSC producer. A slow editor neither owns the consumer
//! exclusively nor applies backpressure until both bounded stores fill.
use super::{MAX_TAKE_NOTES, Receipt};
use rtrb::Consumer;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::Duration,
};

// Enough room for every admitted onset and release. Expression shares this
// budget. Once full, leave the fixed output ring and its pressure policy intact.
const LIMIT: usize = 2 * MAX_TAKE_NOTES as usize;
const BATCH: usize = 128;

#[derive(Default, PartialEq)]
enum State {
    #[default]
    Idle,
    Recording,
    Closing,
}

/// Ordinary receipts only. Arm and terminal events have separate capacity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MidiBacklog {
    pub pending: usize,
    pub peak: usize,
    pub capacity: usize,
}

struct Reader {
    console: bool,
    peak: usize,
    source: Consumer<Receipt>,
    saved: VecDeque<Receipt>,
    state: State,
}

impl Reader {
    fn observe(&mut self) -> MidiBacklog {
        let pending = self.saved.len() + self.source.slots();
        self.peak = self.peak.max(pending);
        MidiBacklog {
            pending,
            peak: self.peak,
            capacity: super::EVENT_CAPACITY + if self.console { LIMIT } else { 0 },
        }
    }

    // At most one bounded batch per lock acquisition. Never hold the guard
    // while parking, waiting for another thread, or delivering to the editor.
    fn transfer(&mut self) -> usize {
        self.observe();
        let count = BATCH.min(LIMIT - self.saved.len());
        for i in 0..count {
            let Ok(event) = self.source.pop() else {
                return i;
            };
            self.saved.push_back(event);
        }
        count
    }
}

pub(super) struct Inbox {
    reader: Arc<Mutex<Reader>>,
    worker: Option<JoinHandle<()>>,
}

fn lock(reader: &Mutex<Reader>) -> MutexGuard<'_, Reader> {
    reader
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn collect(reader: Arc<Mutex<Reader>>) {
    loop {
        let active = {
            let mut queue = lock(&reader);
            match queue.state {
                State::Closing => return,
                State::Idle => false,
                State::Recording => {
                    if queue.transfer() == BATCH {
                        continue;
                    }
                    true
                }
            }
        };
        if active {
            thread::park_timeout(Duration::from_millis(1));
        } else {
            thread::park();
        }
    }
}

impl Inbox {
    pub(super) fn new(source: Consumer<Receipt>) -> Self {
        Self {
            reader: Arc::new(Mutex::new(Reader {
                source,
                saved: VecDeque::new(),
                console: false,
                peak: 0,
                state: State::Idle,
            })),
            worker: None,
        }
    }

    pub(super) fn prepare(&mut self) -> Result<(), &'static str> {
        if self.worker.is_some() {
            return Ok(());
        }
        let mut reader = lock(&self.reader);
        if reader.saved.capacity() < LIMIT {
            reader
                .saved
                .try_reserve_exact(LIMIT)
                .map_err(|_| "could not reserve console midi events")?;
        }
        drop(reader);
        let shared = Arc::clone(&self.reader);
        let handle = thread::Builder::new()
            .name("console-midi".into())
            .spawn(move || collect(shared))
            .map_err(|_| "could not start console midi capture")?;
        self.worker = Some(handle);
        Ok(())
    }

    pub(super) fn backlog(&self) -> MidiBacklog {
        lock(&self.reader).observe()
    }

    pub(super) fn begin(&self, console: bool) {
        {
            let mut reader = lock(&self.reader);
            reader.peak = 0;
            reader.console = console;
        }
        self.set_recording(console);
    }

    pub(super) fn set_recording(&self, recording: bool) {
        if let Some(worker) = &self.worker {
            lock(&self.reader).state = if recording {
                State::Recording
            } else {
                State::Idle
            };
            worker.thread().unpark();
        }
    }

    pub(super) fn pop(&self) -> Option<Receipt> {
        // This read also serves the interval before the worker gets scheduled.
        // Taking both sources under one guard keeps the terminal recheck valid.
        let mut queue = lock(&self.reader);
        queue.observe();
        queue.saved.pop_front().or_else(|| queue.source.pop().ok())
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            lock(&self.reader).state = State::Closing;
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}
