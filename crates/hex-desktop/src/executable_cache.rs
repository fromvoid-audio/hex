//! Keep the executable's file pages in memory on macOS. Otherwise the first
//! render after Play can wait on the disk for audio code it has not run yet.
//!
//! macOS drops file pages that nothing uses within seconds when memory is
//! short, so one request at startup is gone before a project is open. Reading
//! the file again marks its pages as used. They stay clean file cache that
//! macOS can still reclaim. Nothing is pinned and the audio callback never
//! waits for this worker.

use crate::managed_worker::ManagedWorker;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

/// Shorter than the few seconds unused pages survive during a large build.
const INTERVAL: Duration = Duration::from_secs(2);

// Code and constants precede symbols in the file. A release build is about
// 92 MB in total. The bound only matters for builds with debug information.
const MAX_READ: u64 = 128 * 1024 * 1024;
const CHUNK: usize = 1024 * 1024;

/// Read the running executable at once, then at a fixed interval until the
/// returned worker shuts down.
pub(super) fn start() -> io::Result<ManagedWorker> {
    keep_reading(File::open(std::env::current_exe()?)?, INTERVAL)
}

fn keep_reading(
    mut image: impl Read + Seek + Send + 'static,
    interval: Duration,
) -> io::Result<ManagedWorker> {
    let (quit, quitting) = mpsc::channel::<()>();
    ManagedWorker::spawn(
        "hex-executable-cache",
        move || drop(quit),
        move |stop| {
            let mut buffer = vec![0; CHUNK];
            // Best effort: a failed pass is retried at the next interval.
            loop {
                let _ = read_through(&mut image, &mut buffer, &stop);
                if quitting.recv_timeout(interval) != Err(RecvTimeoutError::Timeout) {
                    return;
                }
            }
        },
    )
}

fn read_through(
    image: &mut (impl Read + Seek),
    buffer: &mut [u8],
    stop: &AtomicBool,
) -> io::Result<()> {
    image.rewind()?;
    let mut image = image.take(MAX_READ);
    while !stop.load(Ordering::Acquire) && image.read(buffer)? > 0 {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::SeekFrom;

    /// Reports the length of each finished pass over a sparse image.
    struct Image {
        len: u64,
        position: u64,
        passes: mpsc::Sender<u64>,
    }

    impl Read for Image {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = (self.len - self.position).min(buffer.len() as u64);
            self.position += count;
            Ok(count as usize)
        }
    }

    impl Seek for Image {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            assert_eq!(to, SeekFrom::Start(0));
            if self.position > 0 {
                let _ = self.passes.send(self.position);
            }
            self.position = 0;
            Ok(0)
        }
    }

    fn passes(len: u64) -> (ManagedWorker, mpsc::Receiver<u64>) {
        let (passes, finished) = mpsc::channel();
        let image = Image {
            len,
            position: 0,
            passes,
        };
        let worker = keep_reading(image, Duration::from_millis(1)).unwrap();
        (worker, finished)
    }

    #[test]
    fn the_whole_image_is_read_again_until_shutdown() {
        // Past the 64 MiB where a single startup request used to end.
        let len = 92_202_224;
        let (mut worker, finished) = passes(len);
        for _ in 0..3 {
            assert_eq!(finished.recv_timeout(Duration::from_secs(5)), Ok(len));
        }
        assert!(worker.shutdown());
        while finished.try_recv().is_ok() {}
        assert_eq!(finished.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn a_large_debug_image_is_bounded() {
        let (_worker, finished) = passes(u64::MAX);
        assert_eq!(finished.recv_timeout(Duration::from_secs(5)), Ok(MAX_READ));
    }

    #[test]
    fn shutdown_does_not_wait_for_the_interval() {
        let image = io::Cursor::new(vec![0; CHUNK]);
        let mut worker = keep_reading(image, Duration::from_secs(3600)).unwrap();
        assert!(worker.shutdown());
    }
}
