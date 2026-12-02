//! Disposable, process-local project-rate audio. Only preparation and disk
//! workers touch files. No cache path enters a document. Share anonymous
//! descriptors across stems and release the segment with its last owner.
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

#[cfg(target_os = "macos")]
mod persistent;

const GIB: u64 = 1 << 30;
const LIMIT: u64 = 64 * GIB;
const WINDOW: usize = 4096;
static RESERVED: AtomicU64 = AtomicU64::new(0);
static CURRENT: Mutex<Weak<Segment>> = Mutex::new(Weak::new());

#[derive(Debug)]
struct Segment {
    file: Mutex<File>,
    reserved: AtomicU64,
}

impl Drop for Segment {
    fn drop(&mut self) {
        RESERVED.fetch_sub(self.reserved.load(Relaxed), Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaybackKey {
    pub fingerprint: [u8; 32],
    pub frames: u64,
    pub rate: u32,
    pub conversion: u32,
}

/// An immutable slice of an anonymous file. A writer must complete the whole
/// slice before any reader can acquire it.
#[derive(Clone, Debug)]
pub struct PlaybackCache {
    segment: Arc<Segment>,
    offset: u64,
    key: PlaybackKey,
}

pub struct PlaybackWriter {
    cache: PlaybackCache,
    written: u64,
}

impl PlaybackWriter {
    /// Best effort. Leave space for user saves and fall back to the original
    /// on quota, scratch-volume or descriptor pressure. Reservation includes
    /// all abandoned slices until the whole segment is released.
    pub fn new(key: PlaybackKey) -> Option<Self> {
        let size = key.frames.checked_mul(8)?;
        let mut current = CURRENT.lock().ok()?;
        if size == 0
            || size > LIMIT.saturating_sub(RESERVED.load(Relaxed))
            || fs2::available_space(std::env::temp_dir()).ok()? < size + 8 * GIB
        {
            return None;
        }
        let segment = match current.upgrade() {
            Some(s) if s.reserved.load(Relaxed) + size <= 2 * GIB => s,
            _ => {
                let s = Arc::new(Segment {
                    file: Mutex::new(tempfile::tempfile().ok()?),
                    reserved: AtomicU64::new(0),
                });
                *current = Arc::downgrade(&s);
                s
            }
        };
        let offset = segment.reserved.fetch_add(size, Relaxed);
        RESERVED.fetch_add(size, Relaxed);
        Some(Self {
            cache: PlaybackCache {
                segment,
                offset,
                key,
            },
            written: 0,
        })
    }

    pub fn append(&mut self, frames: &[[f32; 2]]) -> io::Result<()> {
        let mut bytes = [0; WINDOW * 8];
        if frames.len() > WINDOW || frames.len() as u64 > self.cache.key.frames - self.written {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        for (sample, dst) in frames.as_flattened().iter().zip(bytes.chunks_exact_mut(4)) {
            dst.copy_from_slice(&sample.to_ne_bytes());
        }
        let mut file = self
            .cache
            .segment
            .file
            .lock()
            .map_err(|_| io::ErrorKind::Other)?;
        file.seek(SeekFrom::Start(self.cache.offset + self.written * 8))?;
        file.write_all(&bytes[..frames.len() * 8])?;
        self.written += frames.len() as u64;
        Ok(())
    }

    /// Caller must first confirm successful verification of the complete source.
    pub fn finish(self) -> Option<PlaybackCache> {
        (self.written == self.cache.key.frames).then_some(self.cache)
    }
}

impl PlaybackCache {
    /// Charge per handle conservatively even when several share one file.
    pub const fn owner_payload_bytes() -> usize {
        std::mem::size_of::<Segment>()
    }

    pub fn key(&self) -> PlaybackKey {
        self.key
    }

    /// Control worker only. Output is usable only on success.
    pub fn read(&self, start: u64, frames: &mut [[f32; 2]]) -> io::Result<()> {
        if frames.len() > WINDOW
            || start > self.key.frames
            || frames.len() as u64 > self.key.frames - start
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut bytes = [0; WINDOW * 8];
        let mut file = self.segment.file.lock().map_err(|_| io::ErrorKind::Other)?;
        // A shared descriptor sees scattered reads across stems. Give
        // the OS each stem's sequential window explicitly. Stagger the
        // hints after startup and never advise past the immutable extent.
        #[cfg(target_os = "macos")]
        if start == 0
            || (start / WINDOW as u64 + u64::from(self.key.fingerprint[0])).is_multiple_of(4)
        {
            let ahead = (self.key.frames - start).min(8 * WINDOW as u64);
            let _ = rustix::fs::fcntl_rdadvise(&*file, self.offset + start * 8, ahead * 8);
        }
        file.seek(SeekFrom::Start(self.offset + start * 8))?;
        file.read_exact(&mut bytes[..frames.len() * 8])?;
        drop(file);
        for (sample, b) in frames
            .as_flattened_mut()
            .iter_mut()
            .zip(bytes.chunks_exact(4))
        {
            *sample = f32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
            if !sample.is_finite() {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interleaved_writes_keep_distinct_extents_and_partial_writes_are_unreadable() {
        let key = PlaybackKey {
            fingerprint: [0; 32],
            frames: 2,
            rate: 44100,
            conversion: 0,
        };
        assert!(
            PlaybackWriter::new(PlaybackKey {
                frames: u64::MAX,
                ..key
            })
            .is_none()
        );
        let mut first = PlaybackWriter::new(key).unwrap();
        let mut second = PlaybackWriter::new(key).unwrap();
        first.append(&[[1.; 2]]).unwrap();
        second.append(&[[3.; 2]]).unwrap();
        first.append(&[[2.; 2]]).unwrap();
        assert!(second.finish().is_none());
        let cache = first.finish().unwrap();
        let mut output = [[0.; 2]; 2];
        cache.read(0, &mut output).unwrap();
        assert_eq!(output, [[1.; 2], [2.; 2]]);
        assert!(cache.read(1, &mut output).is_err());
    }
}
