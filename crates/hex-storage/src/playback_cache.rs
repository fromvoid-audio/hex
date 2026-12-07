//! Disposable, process-local project-rate audio. Only preparation and disk
//! workers touch files. No cache path enters a document. Share anonymous
//! descriptors across stems and release the segment with its last owner.
use std::{
    fs::File,
    io,
    sync::{
        Arc, Mutex, Weak,
        atomic::{
            AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
};

#[cfg(not(unix))]
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::FileExt;

#[cfg(target_os = "macos")]
mod persistent;

/// Configure the process-wide zero-copy playback-cache snapshot descriptor
/// budget from the process's `RLIMIT_NOFILE` soft limit.
pub fn configure_snapshot_fd_limit_for_nofile(nofile: Option<u64>) -> u64 {
    #[cfg(target_os = "macos")]
    {
        persistent::configure_snapshot_fd_limit_for_nofile(nofile)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = nofile;
        0
    }
}

const GIB: u64 = 1 << 30;
const LIMIT: u64 = 64 * GIB;
#[cfg(target_os = "macos")]
const STANDALONE_CLONE_MIN_BYTES: u64 = 1024 * 1024;
const WINDOW: usize = 4096;
static RESERVED: AtomicU64 = AtomicU64::new(0);
static UNWRITTEN_BYTES: AtomicU64 = AtomicU64::new(0);
static SCRATCH: Mutex<ScratchPool> = Mutex::new(ScratchPool::new(&UNWRITTEN_BYTES));

struct ScratchPool {
    current: Weak<Segment>,
    pending: &'static AtomicU64,
}

impl ScratchPool {
    const fn new(pending: &'static AtomicU64) -> Self {
        Self {
            current: Weak::new(),
            pending,
        }
    }

    fn reserve(
        &mut self,
        size: u64,
        available: impl FnOnce() -> io::Result<u64>,
    ) -> io::Result<UnwrittenBytes> {
        // Admissions hold the pool lock. Snapshot outstanding work before
        // sampling free space because a concurrent write can release its claim.
        let pending = self.pending.load(Acquire);
        if available()?.saturating_sub(8 * GIB).saturating_sub(pending) < size {
            return Err(io::ErrorKind::StorageFull.into());
        }
        self.pending.fetch_add(size, Relaxed);
        Ok(UnwrittenBytes {
            total: self.pending,
            remaining: size,
        })
    }
}

fn reserve_bytes(size: u64) -> Option<()> {
    RESERVED
        .fetch_update(Relaxed, Relaxed, |used| {
            used.checked_add(size).filter(|total| *total <= LIMIT)
        })
        .ok()
        .map(|_| ())
}

#[derive(Debug)]
struct Segment {
    #[cfg(target_os = "macos")]
    _snapshot: Option<persistent::SnapshotDescriptor>,
    // Writers own disjoint extents. Positioned I/O leaves the file cursor alone.
    #[cfg(unix)]
    file: File,
    #[cfg(not(unix))]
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
    unwritten: UnwrittenBytes,
}

// Filesystem free space already reflects bytes that have reached the file.
// Only the outstanding part of a live writer needs a separate disk reservation.
struct UnwrittenBytes {
    total: &'static AtomicU64,
    remaining: u64,
}

impl UnwrittenBytes {
    fn release(&mut self, bytes: u64) {
        if bytes != 0 {
            self.remaining -= bytes;
            self.total.fetch_sub(bytes, Release);
        }
    }
}

impl Drop for UnwrittenBytes {
    fn drop(&mut self) {
        self.release(self.remaining);
    }
}

impl PlaybackWriter {
    /// Best effort. Leave space for user saves and fall back to the original
    /// on quota, scratch-volume or descriptor pressure. Reservation includes
    /// all abandoned slices until the whole segment is released.
    pub fn new(key: PlaybackKey) -> Option<Self> {
        Self::with_scratch_space(key, &SCRATCH, || fs2::available_space(std::env::temp_dir()))
    }

    fn with_scratch_space(
        key: PlaybackKey,
        pool: &Mutex<ScratchPool>,
        available: impl FnOnce() -> io::Result<u64>,
    ) -> Option<Self> {
        let size = key.frames.checked_mul(8)?;
        let mut pool = pool.lock().ok()?;
        if size == 0 || size > LIMIT.saturating_sub(RESERVED.load(Relaxed)) {
            return None;
        }
        let unwritten = pool.reserve(size, available).ok()?;
        #[cfg(target_os = "macos")]
        let standalone_slot = (size >= STANDALONE_CLONE_MIN_BYTES)
            .then(|| persistent::SnapshotDescriptor::claim(persistent::snapshot_fd_limit()))
            .flatten();
        let segment = {
            #[cfg(target_os = "macos")]
            if let Some(slot) = standalone_slot {
                let file = tempfile::tempfile().ok()?;
                Arc::new(Segment {
                    _snapshot: Some(slot),
                    file,
                    reserved: AtomicU64::new(0),
                })
            } else {
                match pool.current.upgrade() {
                    Some(s) if s.reserved.load(Relaxed) + size <= 2 * GIB => s,
                    _ => {
                        let file = tempfile::tempfile().ok()?;
                        let s = Arc::new(Segment {
                            _snapshot: None,
                            file,
                            reserved: AtomicU64::new(0),
                        });
                        pool.current = Arc::downgrade(&s);
                        s
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            match pool.current.upgrade() {
                Some(s) if s.reserved.load(Relaxed) + size <= 2 * GIB => s,
                _ => {
                    let file = tempfile::tempfile().ok()?;
                    #[cfg(not(unix))]
                    let file = Mutex::new(file);
                    let s = Arc::new(Segment {
                        file,
                        reserved: AtomicU64::new(0),
                    });
                    pool.current = Arc::downgrade(&s);
                    s
                }
            }
        };
        // Reopened private snapshots also draw on this budget without
        // locking the scratch pool. Qualify and claim the bytes in one operation.
        reserve_bytes(size)?;
        let offset = segment.reserved.fetch_add(size, Relaxed);
        Some(Self {
            cache: PlaybackCache {
                segment,
                offset,
                key,
            },
            unwritten,
        })
    }

    pub fn append(&mut self, frames: &[[f32; 2]]) -> io::Result<()> {
        let mut bytes = [0; WINDOW * 8];
        if frames.len() > WINDOW || frames.len() as u64 > self.unwritten.remaining / 8 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        for (sample, dst) in frames.as_flattened().iter().zip(bytes.chunks_exact_mut(4)) {
            dst.copy_from_slice(&sample.to_ne_bytes());
        }
        let written_bytes = self.cache.key.frames * 8 - self.unwritten.remaining;
        let offset = self.cache.offset + written_bytes;
        let bytes = &bytes[..frames.len() * 8];
        #[cfg(unix)]
        self.cache.segment.file.write_all_at(bytes, offset)?;
        #[cfg(not(unix))]
        {
            let mut file = self
                .cache
                .segment
                .file
                .lock()
                .map_err(|_| io::ErrorKind::Other)?;
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(bytes)?;
        }
        self.unwritten.release(bytes.len() as u64);
        Ok(())
    }

    /// Caller must first confirm successful verification of the complete source.
    pub fn finish(self) -> Option<PlaybackCache> {
        (self.unwritten.remaining == 0).then_some(self.cache)
    }

    /// Finalize after single-pass verification once the whole-file fingerprint
    /// is known. Caller must confirm complete verification of the source.
    pub fn finish_with_fingerprint(mut self, fingerprint: [u8; 32]) -> Option<PlaybackCache> {
        self.cache.key.fingerprint = fingerprint;
        self.finish()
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
        let bytes = &mut bytes[..frames.len() * 8];
        self.read_bytes(start, bytes, true)?;
        decode(bytes, frames)
    }

    fn read_bytes(&self, start: u64, bytes: &mut [u8], advise: bool) -> io::Result<()> {
        if !bytes.len().is_multiple_of(8)
            || start > self.key.frames
            || (bytes.len() / 8) as u64 > self.key.frames - start
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let offset = self.offset + start * 8;
        #[cfg(target_os = "macos")]
        if advise
            && (start == 0
                || (start / WINDOW as u64 + u64::from(self.key.fingerprint[0])).is_multiple_of(4))
        {
            let ahead = (self.key.frames - start).min(8 * WINDOW as u64);
            let _ = rustix::fs::fcntl_rdadvise(&self.segment.file, offset, ahead * 8);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = advise;
        #[cfg(unix)]
        {
            self.segment.file.read_exact_at(bytes, offset)
        }
        #[cfg(not(unix))]
        {
            let mut file = self.segment.file.lock().map_err(|_| io::ErrorKind::Other)?;
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(bytes)
        }
    }
}

fn decode(bytes: &[u8], frames: &mut [[f32; 2]]) -> io::Result<()> {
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

/// A private sequential disk window for one stream worker and one immutable
/// cache extent. Its caller reserves and accounts the backing before playback.
/// Consecutive page requests share one larger read. A seek refills from its
/// own page immediately. Stagger window boundaries across independent stems.
#[derive(Default)]
pub struct PlaybackWindow {
    bytes: Vec<u8>,
    first: u64,
    valid: usize,
    key: Option<PlaybackKey>,
}
impl PlaybackWindow {
    pub fn new(size: usize) -> io::Result<Self> {
        if size > 8 * WINDOW * 8 || !size.is_multiple_of(WINDOW * 8) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| io::ErrorKind::OutOfMemory)?;
        if bytes.capacity() > size {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        bytes.resize(size, 0);
        Ok(Self {
            bytes,
            ..Default::default()
        })
    }
    pub fn backing_bytes(&self) -> usize {
        self.bytes.capacity()
    }
    pub fn read(
        &mut self,
        cache: &PlaybackCache,
        start: u64,
        output: &mut [[f32; 2]],
    ) -> io::Result<()> {
        if self.bytes.is_empty() || output.len() > WINDOW || !start.is_multiple_of(WINDOW as u64) {
            return cache.read(start, output);
        }
        let end = start
            .checked_add(output.len() as u64)
            .filter(|end| *end <= cache.key.frames)
            .ok_or(io::ErrorKind::InvalidInput)?;
        if self.key != Some(cache.key)
            || start < self.first
            || end > self.first.saturating_add(self.valid as u64)
        {
            let pages = (self.bytes.len() / (WINDOW * 8)) as u64;
            let position = (start / WINDOW as u64 + u64::from(cache.key.fingerprint[0])) % pages;
            let span = ((pages - position) * WINDOW as u64).min(cache.key.frames - start) as usize;
            self.valid = 0;
            cache.read_bytes(start, &mut self.bytes[..span * 8], false)?;
            self.key = Some(cache.key);
            self.first = start;
            self.valid = span;
        }
        let offset = ((start - self.first) as usize) * 8;
        decode(&self.bytes[offset..offset + output.len() * 8], output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_ahead_serves_seeks_tail_and_changed_source_without_aliasing() {
        let key = PlaybackKey {
            fingerprint: [1; 32],
            frames: (5 * WINDOW + 3) as u64,
            rate: 44100,
            conversion: 0,
        };
        let build = |k: PlaybackKey, sign: f32| {
            let mut writer = PlaybackWriter::new(k).unwrap();
            let samples = (0..k.frames)
                .map(|i| [i as f32 * sign; 2])
                .collect::<Vec<_>>();
            for chunk in samples.chunks(WINDOW) {
                writer.append(chunk).unwrap();
            }
            writer.finish().unwrap()
        };
        let a = build(key, 1.);
        let b = build(
            PlaybackKey {
                fingerprint: [2; 32],
                ..key
            },
            -1.,
        );
        let mut window = PlaybackWindow::new(4 * WINDOW * 8).unwrap();
        for (cache, sign, index) in [
            (&a, 1., 2),
            (&a, 1., 3),
            (&a, 1., 0),
            (&a, 1., 5),
            (&b, -1., 5),
        ] {
            let start = index * WINDOW;
            let mut output = [[0.; 2]; 3];
            window.read(cache, start as u64, &mut output).unwrap();
            assert_eq!(
                output,
                std::array::from_fn(|i| [(start + i) as f32 * sign; 2])
            );
        }
        assert!(window.read(&a, key.frames, &mut [[0.; 2]; 1]).is_err());
    }
    #[test]
    fn unfinished_writers_share_scratch_headroom_and_release_unused_bytes() {
        static PENDING: AtomicU64 = AtomicU64::new(0);
        let pool = Mutex::new(ScratchPool::new(&PENDING));
        let admit = |frames, headroom| {
            let key = PlaybackKey {
                fingerprint: [1; 32],
                frames,
                rate: 44_100,
                conversion: 0,
            };
            PlaybackWriter::with_scratch_space(key, &pool, || Ok(8 * GIB + headroom))
        };
        let mut first = admit(3, 32).unwrap();
        assert!(
            admit(3, 32).is_none(),
            "two unwritten 24-byte extents exceed 32 bytes"
        );
        assert!(first.append(&[[0.; 2]; 4]).is_err());
        assert!(admit(2, 32).is_none());

        first.append(&[[0.25, -0.5]; 2]).unwrap();
        // The volume reports 16 fewer free bytes after this write.
        let second = admit(1, 16).unwrap();
        assert!(admit(1, 16).is_none());
        assert!(first.finish().is_none());
        assert!(admit(2, 16).is_none());
        drop(second);
        let mut retry = admit(2, 16).unwrap();
        retry.append(&[[0.5, -0.25]; 2]).unwrap();
        let cache = retry.finish().unwrap();
        let mut out = [[0.; 2]; 2];
        cache.read(0, &mut out).unwrap();
        assert_eq!(out, [[0.5, -0.25]; 2]);
        let mut racing = admit(3, 32).unwrap();
        let during_write = PlaybackWriter::with_scratch_space(racing.cache.key(), &pool, || {
            // The writer finishes after the space sample but before admission.
            let sampled = 8 * GIB + 32;
            racing.append(&[[1.; 2]; 3]).unwrap();
            Ok(sampled)
        });
        assert!(during_write.is_none());
        assert!(racing.finish().is_some());
        assert_eq!(PENDING.load(Relaxed), 0);
    }

    #[test]
    fn concurrent_reads_preserve_separate_extents_during_append() {
        const PAGES: usize = 32;
        const PAGE: usize = 64;
        let writer = |id| {
            PlaybackWriter::new(PlaybackKey {
                fingerprint: [id; 32],
                frames: (PAGES * PAGE) as u64,
                rate: 44_100,
                conversion: 0,
            })
            .unwrap()
        };
        let mut first = writer(1);
        let mut second = writer(2);
        for page in 0..PAGES {
            first.append(&[[page as f32; 2]; PAGE]).unwrap();
        }
        let first = first.finish().unwrap();
        std::thread::scope(|scope| {
            for shift in [0, PAGES / 2] {
                let cache = &first;
                scope.spawn(move || {
                    let mut out = [[0.; 2]; PAGE];
                    for i in 0..PAGES {
                        let page = (i + shift) % PAGES;
                        cache.read((page * PAGE) as u64, &mut out).unwrap();
                        assert_eq!(out, [[page as f32; 2]; PAGE]);
                    }
                });
            }
            for page in 0..PAGES {
                second.append(&[[-(page as f32); 2]; PAGE]).unwrap();
            }
        });
        let second = second.finish().unwrap();
        for page in 0..PAGES {
            let mut out = [[0.; 2]; PAGE];
            second.read((page * PAGE) as u64, &mut out).unwrap();
            assert_eq!(out, [[-(page as f32); 2]; PAGE]);
        }
    }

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
