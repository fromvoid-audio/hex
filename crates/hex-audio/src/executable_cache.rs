//! Best-effort macOS executable read-ahead. Called only on control or a
//! background worker, never from a running audio callback.
//!
//! The desktop refreshes periodically. If its first pass is still pending
//! (or there is no desktop worker), prepare the image before exposing the
//! first native stream. The kernel may reclaim these clean pages at any time.

use std::fs::File;
use std::io::{self, Read, Seek};
use std::sync::atomic::{AtomicBool, Ordering};

// Code and constants precede symbols in the file. A release build is about
// 92 MB in total. The bound only matters for builds with debug information.
const MAX_READ: u64 = 128 * 1024 * 1024;
const CHUNK: usize = 1024 * 1024;

static PRIMED: AtomicBool = AtomicBool::new(false);

/// A reusable reader for the running executable. Opening it does no reading.
pub struct ExecutableCache {
    image: File,
    buffer: Vec<u8>,
}

impl ExecutableCache {
    /// Open the process image once and keep the handle for later passes.
    pub fn open() -> io::Result<Self> {
        let image = File::open(std::env::current_exe()?)?;
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(CHUNK)
            .map_err(|_| io::ErrorKind::OutOfMemory)?;
        buffer.resize(CHUNK, 0);
        Ok(Self { image, buffer })
    }

    /// Refresh the file cache on a non-realtime thread. A stopped or failed
    /// pass must not suppress the fallback at native stream preparation.
    pub fn refresh(&mut self, stop: &AtomicBool) -> io::Result<()> {
        read_through(&mut self.image, &mut self.buffer, stop)?;
        PRIMED.store(true, Ordering::Release);
        Ok(())
    }
}

pub(crate) fn prepare_on_control() {
    // A racing desktop pass may read the same pages. Do not join it, and
    // leave future opens free to try again if the file is unavailable.
    if !PRIMED.load(Ordering::Acquire)
        && let Ok(mut cache) = ExecutableCache::open()
    {
        let _ = cache.refresh(&AtomicBool::new(false));
    }
}

fn read_through(
    image: &mut (impl Read + Seek),
    buffer: &mut [u8],
    stop: &AtomicBool,
) -> io::Result<()> {
    image.rewind()?;
    let mut image = image.take(MAX_READ);
    while !stop.load(Ordering::Acquire) {
        if image.read(buffer)? == 0 {
            return Ok(());
        }
    }
    Err(io::ErrorKind::Interrupted.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::SeekFrom;

    struct Image {
        len: u64,
        position: u64,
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
            self.position = 0;
            Ok(0)
        }
    }

    #[test]
    fn each_pass_rewinds_and_bounds_large_debug_images() {
        let mut buffer = vec![0; CHUNK];
        let stop = AtomicBool::new(false);
        for len in [0, 92_202_224, u64::MAX] {
            let mut image = Image { len, position: 0 };
            for _ in 0..3 {
                read_through(&mut image, &mut buffer, &stop).unwrap();
                assert_eq!(image.position, len.min(MAX_READ));
            }
        }
    }

    #[test]
    fn aborted_read_is_not_reported_as_a_complete_preparation() {
        let mut image = io::Cursor::new([1u8; 32]);
        let stop = AtomicBool::new(true);
        let mut buffer = [0; 8];
        let result = read_through(&mut image, &mut buffer, &stop);
        assert_eq!(image.position(), 0);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        stop.store(false, Ordering::Release);
        read_through(&mut image, &mut buffer, &stop).unwrap();
        assert_eq!(image.position(), 32);
    }

    #[test]
    fn native_setup_completes_the_first_pass_without_a_desktop_worker() {
        prepare_on_control();
        assert!(PRIMED.load(Ordering::Acquire));
    }
}
