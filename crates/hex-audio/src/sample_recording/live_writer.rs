//! A Console take already owns its playback storage. A separate worker drains
//! confirmed ranges from there so neither the input drain nor the output
//! packet recycler has to wait on disk. No worker runs on the audio thread.
use super::{FRAMES, console::Take, takes::encode_frames};
use hex_engine::Frame;
use std::{
    io::{self, Write},
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// Complete frames accepted by the writer, distinct from the prefix
/// available to playback. A write is not a guarantee of durable storage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConsoleWriterStatus {
    pub captured_frames: u64,
    pub written_frames: u64,
    pub peak_backlog_frames: u64,
    pub failed: bool,
}

#[derive(Default)]
pub(super) struct WriterProgress {
    written: AtomicU64,
    peak: AtomicU64,
    failed: AtomicBool,
}

impl WriterProgress {
    pub(super) fn snapshot(&self, take: &Take) -> ConsoleWriterStatus {
        let failed = self.failed.load(Acquire);
        let written_frames = self.written.load(Acquire);
        let captured_frames = take.available();
        let backlog = captured_frames.saturating_sub(written_frames);
        let peak_backlog_frames = self.peak.fetch_max(backlog, Relaxed).max(backlog);
        ConsoleWriterStatus {
            captured_frames,
            written_frames,
            peak_backlog_frames,
            failed,
        }
    }
}

#[derive(Default)]
struct Progress {
    submitted: AtomicU64,
    done: AtomicBool,
}

// Also terminate the worker if a producer exits during setup or unwinding.
struct Sender(Arc<Progress>);
impl Drop for Sender {
    fn drop(&mut self) {
        self.0.done.store(true, Release);
    }
}

type Saved<W> = (W, u64, io::Result<()>);
enum Destination<W> {
    Direct(W),
    Console {
        take: Arc<Take>,
        sender: Sender,
        worker: JoinHandle<Saved<W>>,
    },
}

pub(crate) struct Sink<W>(Destination<W>);

impl<W: Write + Send + 'static> Sink<W> {
    pub(crate) fn new(file: W, take: Option<&Arc<Take>>) -> io::Result<Self> {
        let Some(take) = take else {
            return Ok(Self(Destination::Direct(file)));
        };
        let progress = Arc::new(Progress::default());
        let sender = Sender(progress.clone());
        let source = take.clone();
        let worker = thread::Builder::new()
            .name("console-wav".into())
            .spawn(move || {
                let mut file = file;
                let mut written = 0;
                let result = persist(&mut file, &source, &progress, &mut written);
                if result.is_err() {
                    source.writer.failed.store(true, Release);
                }
                (file, written, result)
            })?;
        Ok(Self(Destination::Console {
            take: take.clone(),
            sender,
            worker,
        }))
    }

    pub(crate) fn submit(
        &mut self,
        start: u64,
        pcm: &[Frame],
        direct: impl FnOnce(&mut W) -> io::Result<()>,
    ) -> io::Result<()> {
        match &mut self.0 {
            Destination::Direct(file) => direct(file),
            Destination::Console { take, sender, .. } => {
                if take.writer.failed.load(Acquire) {
                    return Err(io::Error::other("Console WAV writer stopped"));
                }
                // Routed capture publishes before enqueuing the packet.
                // Physical capture publishes here, before any file operation.
                if start != sender.0.submitted.load(Acquire) || !take.write(start, pcm) {
                    return Err(io::Error::other("incomplete Console recording buffer"));
                }
                let end = start + pcm.len() as u64;
                let backlog = end.saturating_sub(take.writer.written.load(Acquire));
                take.writer.peak.fetch_max(backlog, Relaxed);
                sender.0.submitted.store(end, Release);
                Ok(())
            }
        }
    }

    pub(crate) fn finish(self, submitted: u64) -> io::Result<Saved<W>> {
        match self.0 {
            Destination::Direct(file) => Ok((file, submitted, Ok(()))),
            Destination::Console { sender, worker, .. } => {
                drop(sender);
                worker.thread().unpark();
                worker
                    .join()
                    .map_err(|_| io::Error::other("Console WAV writer exited unexpectedly"))
            }
        }
    }
}

fn persist(
    file: &mut impl Write,
    take: &Take,
    progress: &Progress,
    written: &mut u64,
) -> io::Result<()> {
    let mut pcm = [[0.; 2]; FRAMES];
    let mut encoded = [0; FRAMES * std::mem::size_of::<Frame>()];
    loop {
        // Read done first so the final release covers every submitted frame.
        let done = progress.done.load(Acquire);
        let end = progress.submitted.load(Acquire);
        if *written == end {
            if done {
                return Ok(());
            }
            thread::park_timeout(Duration::from_millis(1));
            continue;
        }
        let count = (end - *written).min(FRAMES as u64) as usize;
        if !take.copy_confirmed(*written, &mut pcm[..count]) {
            return Err(io::Error::other("Console WAV range is unavailable"));
        }
        file.write_all(encode_frames(&pcm[..count], &mut encoded))?;
        *written += count as u64;
        take.writer.written.store(*written, Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample_recording::console::scheduled_input;
    use std::sync::mpsc::{self, Receiver, SyncSender};

    struct Paused {
        ready: Option<SyncSender<()>>,
        resume: Receiver<()>,
        bytes: u64,
    }
    impl Write for Paused {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if let Some(ready) = self.ready.take() {
                ready.send(()).unwrap();
                self.resume.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            assert!(bytes.chunks_exact(4).all(|s| s == 0.125_f32.to_le_bytes()));
            self.bytes += bytes.len() as u64;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn disk_can_wait_through_sixty_seconds_and_two_wraps() {
        let (ready, waiting) = mpsc::sync_channel(1);
        let (resume, permit) = mpsc::sync_channel(1);
        let length = 60 * 48_000 - 1;
        let take = scheduled_input(length);
        let file = Paused {
            ready: Some(ready),
            resume: permit,
            bytes: 0,
        };
        let mut sink = Sink::new(file, Some(&take)).unwrap();
        let packet = [[0.125; 2]; FRAMES];
        for i in (0..length).step_by(FRAMES) {
            let n = FRAMES.min((length - i) as usize);
            sink.submit(i, &packet[..n], |_| panic!("blocking producer"))
                .unwrap();
            if i == 0 {
                waiting.recv_timeout(Duration::from_millis(500)).unwrap();
            }
        }
        assert_eq!(take.available(), length);
        for i in (0..2 * length).step_by(FRAMES) {
            let mut out = [[0.; 2]; FRAMES];
            take.mix(length + i, &mut out);
            assert_eq!(out, packet);
        }
        let paused = take.writer.snapshot(&take);
        resume.send(()).unwrap();
        let (file, saved, result) = sink.finish(length).unwrap();
        result.unwrap();
        assert_eq!(
            paused.written_frames, 0,
            "the blocked writer had not completed a single write"
        );
        assert_eq!((saved, file.bytes), (length, length * 8));
        assert_eq!(
            paused,
            ConsoleWriterStatus {
                captured_frames: length,
                written_frames: 0,
                peak_backlog_frames: length,
                failed: false,
            }
        );
        assert_eq!(
            take.writer.snapshot(&take),
            ConsoleWriterStatus {
                written_frames: length,
                ..paused
            }
        );
    }

    #[test]
    fn a_partial_disk_error_cannot_promote_the_live_tail() {
        let take = scheduled_input(300);
        let file = io::Cursor::new([0_u8; FRAMES * 8 + 4]);
        let mut sink = Sink::new(file, Some(&take)).unwrap();
        sink.submit(0, &[[0.25; 2]; 300], |_| panic!("blocking producer"))
            .unwrap();
        let (_, saved, result) = sink.finish(300).unwrap();
        assert!(result.is_err());
        assert_eq!(saved, FRAMES as u64);
        assert_eq!(take.available(), 300);
        let status = take.writer.snapshot(&take);
        assert!(status.failed);
        assert_eq!(
            (status.written_frames, status.captured_frames),
            (saved, 300)
        );
    }
}
