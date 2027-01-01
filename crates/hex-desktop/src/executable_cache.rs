//! Keep the executable's file pages in memory on macOS. Otherwise the first
//! render after Play can wait on the disk for audio code it has not run yet.
//!
//! macOS drops file pages that nothing uses within seconds when memory is
//! short, so one request at startup is gone before a project is open. Reading
//! the file again marks its pages as used. They stay clean file cache that
//! macOS can still reclaim. Nothing is pinned and the audio callback never
//! waits for this worker.

use crate::managed_worker::ManagedWorker;
use hex_audio::executable_cache::ExecutableCache;
use std::io;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

/// Shorter than the few seconds unused pages survive during a large build.
const INTERVAL: Duration = Duration::from_secs(2);

/// Read the running executable at once, then at a fixed interval until the
/// returned worker shuts down.
pub(super) fn start() -> io::Result<ManagedWorker> {
    let mut cache = ExecutableCache::open()?;
    keep_reading(move |stop| cache.refresh(stop), INTERVAL)
}

fn keep_reading(
    mut refresh: impl FnMut(&AtomicBool) -> io::Result<()> + Send + 'static,
    interval: Duration,
) -> io::Result<ManagedWorker> {
    let (quit, quitting) = mpsc::channel::<()>();
    ManagedWorker::spawn(
        "hex-executable-cache",
        move || drop(quit),
        move |stop| loop {
            // Best effort: a failed pass is retried at the next interval.
            let _ = refresh(&stop);
            if quitting.recv_timeout(interval) != Err(RecvTimeoutError::Timeout) {
                return;
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_repeats_until_shutdown_even_after_a_read_error() {
        let (passes, finished) = mpsc::channel();
        let mut pass = 0;
        let mut worker = keep_reading(
            move |_| {
                pass += 1;
                passes.send(pass).unwrap();
                if pass == 1 {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                Ok(())
            },
            Duration::from_millis(1),
        )
        .unwrap();
        for n in 1..=3 {
            assert_eq!(finished.recv_timeout(Duration::from_secs(5)), Ok(n));
        }
        assert!(worker.shutdown());
        while finished.try_recv().is_ok() {}
        assert_eq!(finished.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn shutdown_does_not_wait_for_the_interval() {
        let mut worker = keep_reading(|_| Ok(()), Duration::from_secs(3600)).unwrap();
        assert!(worker.shutdown());
    }
}
