//! Private converted PCM retained across imports on macOS. Readers verify the
//! recorded file identity, then take an isolated APFS clone of the open file.
//! Replacement, eviction, and later writes cannot change a playing snapshot.
//! Only completed conversions are admitted. A miss always permits regeneration.
use super::*;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const CAP: u64 = 64 * GIB;
const ENTRIES: usize = 2048;
const COPY_BLOCK_BYTES: u64 = 256 * 1024;
const BASE_SNAPSHOT_FD_LIMIT: u64 = 64;
const MAX_SNAPSHOT_FD_LIMIT: u64 = 1024;
const RESERVED_HEADROOM_FDS: u64 = 512;

// Leave descriptor headroom for original WAV readers, plugins and the editor.
// Once these slots are in use, copy from the verified local snapshot into
// the same packed segments as a cold import, bypassing decode and resampling.
static SNAPSHOTS: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_FD_LIMIT: AtomicU64 = AtomicU64::new(BASE_SNAPSHOT_FD_LIMIT);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirStamp {
    volume: [u8; 32],
    ino: u64,
    ctime: i64,
    ctime_nsec: i64,
}

struct DirInventory {
    stamp: DirStamp,
    used: u64,
    count: usize,
}

static DIR_INVENTORY: Mutex<Option<DirInventory>> = Mutex::new(None);

fn dir_stamp(dir: &Path) -> io::Result<DirStamp> {
    let meta = fs::metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let volume = crate::volume_identity::for_path(dir)?;
    Ok(DirStamp {
        volume,
        ino: meta.ino(),
        ctime: meta.ctime(),
        ctime_nsec: meta.ctime_nsec(),
    })
}

fn snapshot_fd_limit_for_nofile(nofile: Option<u64>) -> u64 {
    nofile
        .map(|limit| limit.saturating_sub(RESERVED_HEADROOM_FDS))
        .unwrap_or(BASE_SNAPSHOT_FD_LIMIT)
        .clamp(BASE_SNAPSHOT_FD_LIMIT, MAX_SNAPSHOT_FD_LIMIT)
}

pub(super) fn configure_snapshot_fd_limit_for_nofile(nofile: Option<u64>) -> u64 {
    let limit = snapshot_fd_limit_for_nofile(nofile);
    SNAPSHOT_FD_LIMIT.store(limit, Relaxed);
    limit
}

pub(super) fn snapshot_fd_limit() -> u64 {
    SNAPSHOT_FD_LIMIT.load(Relaxed)
}

#[derive(Debug)]
pub(super) struct SnapshotDescriptor;
impl SnapshotDescriptor {
    pub(super) fn claim(limit: u64) -> Option<Self> {
        SNAPSHOTS
            .fetch_update(Relaxed, Relaxed, |n| (n < limit).then_some(n + 1))
            .ok()?;
        Some(Self)
    }
}
impl Drop for SnapshotDescriptor {
    fn drop(&mut self) {
        SNAPSHOTS.fetch_sub(1, Relaxed);
    }
}

fn name(key: PlaybackKey) -> String {
    let mut hash = Sha256::new();
    hash.update(b"hex-prepared-pcm-v1-le");
    hash.update(key.fingerprint);
    hash.update(key.rate.to_le_bytes());
    hash.update(key.frames.to_le_bytes());
    hash.update(key.conversion.to_le_bytes());
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut name = String::with_capacity(68);
    for byte in hash.finalize() {
        name.push(char::from(DIGITS[usize::from(byte >> 4)]));
        name.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    name.push_str(".pcm");
    name
}
const SEAL_DOMAIN: &[u8] = b"hex-prepared-seal-v2\0";

fn seal_digest(
    name: &str,
    volume: &[u8; 32],
    ino: u64,
    ctime: i64,
    ctime_nsec: i64,
    len: u64,
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(SEAL_DOMAIN);
    h.update(name);
    h.update(volume);
    h.update(ino.to_le_bytes());
    h.update(ctime.to_le_bytes());
    h.update(ctime_nsec.to_le_bytes());
    h.update(len.to_le_bytes());
    h.finalize().into()
}

fn stamp(file: &File, name: &str) -> io::Result<[u8; 32]> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let volume = crate::volume_identity::for_fd(file)?;
    Ok(seal_digest(
        name,
        &volume,
        meta.ino(),
        meta.ctime(),
        meta.ctime_nsec(),
        meta.len(),
    ))
}
fn regular(path: &Path) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(f)
}
fn verified(dir: &Path, key: PlaybackKey) -> Option<(File, [u8; 32])> {
    let id = name(key);
    let path = dir.join(&id);
    let file = regular(&path).ok()?;
    if file.metadata().ok()?.len() != key.frames.checked_mul(8)? {
        return None;
    }
    let expected = stamp(&file, &id).ok()?;
    let mut saved = [0; 32];
    let mut receipt = regular(&path.with_extension("seal")).ok()?;
    if receipt.metadata().ok()?.len() != 32 {
        return None;
    }
    receipt.read_exact(&mut saved).ok()?;
    (saved == expected).then_some((file, expected))
}

fn reserve_stage(
    pool: &Mutex<ScratchPool>,
    same_volume: bool,
    size: u64,
    available: impl FnOnce() -> io::Result<u64>,
) -> io::Result<Option<UnwrittenBytes>> {
    if same_volume {
        return pool
            .lock()
            .map_err(|_| io::ErrorKind::Other)?
            .reserve(size, available)
            .map(Some);
    }
    if available()?.saturating_sub(8 * GIB) < size {
        return Err(io::ErrorKind::StorageFull.into());
    }
    Ok(None)
}

impl PlaybackCache {
    pub fn reopen_local(
        dir: &Path,
        key: PlaybackKey,
        cancel: impl FnMut() -> bool,
    ) -> Option<Self> {
        Self::reopen_with_limit(dir, key, snapshot_fd_limit(), cancel)
    }
    fn reopen_with_limit(
        dir: &Path,
        key: PlaybackKey,
        fd_limit: u64,
        mut cancel: impl FnMut() -> bool,
    ) -> Option<Self> {
        if cancel() {
            return None;
        }
        let size = key.frames.checked_mul(8).filter(|n| *n > 0 && *n <= CAP)?;
        let (file, before) = verified(dir, key)?;
        let scratch = tempfile::tempdir().ok()?;
        let path = scratch.path().join("audio");
        rustix::fs::fclonefileat(
            &file,
            rustix::fs::CWD,
            &path,
            rustix::fs::CloneFlags::empty(),
        )
        .ok()?;
        if stamp(&file, &name(key)).ok()? != before {
            return None;
        }
        let copy = regular(&path).ok()?;
        let Some(slot) = SnapshotDescriptor::claim(fd_limit) else {
            let mut writer = PlaybackWriter::new(key)?;
            let target = &writer.cache.segment.file;
            let mut bytes = vec![0; size.min(COPY_BLOCK_BYTES) as usize];
            let mut cursor = 0;
            while cursor < size {
                if cancel() {
                    return None;
                }
                let take = (size - cursor).min(bytes.len() as u64) as usize;
                copy.read_exact_at(&mut bytes[..take], cursor).ok()?;
                target
                    .write_all_at(&bytes[..take], writer.cache.offset + cursor)
                    .ok()?;
                writer.unwritten.release(take as u64);
                cursor += take as u64;
            }
            return writer.finish();
        };
        reserve_bytes(size)?;
        Some(Self {
            segment: Arc::new(Segment {
                file: copy,
                _snapshot: Some(slot),
                reserved: AtomicU64::new(size),
            }),
            offset: 0,
            key,
        })
    }

    /// The cache is optional. If another publisher is busy, the caller keeps
    /// its existing immutable playback slice without waiting.
    pub fn retain_local(&self, dir: &Path, cancel: impl FnMut() -> bool) -> io::Result<()> {
        self.retain_with_cap(dir, CAP, cancel)
    }
    fn retain_with_cap(
        &self,
        dir: &Path,
        cap: u64,
        cancel: impl FnMut() -> bool,
    ) -> io::Result<()> {
        self.retain_with_reservation(dir, cap, cancel, |same_volume, size| {
            reserve_stage(&SCRATCH, same_volume, size, || fs2::available_space(dir))
        })
    }

    fn retain_with_reservation(
        &self,
        dir: &Path,
        cap: u64,
        mut cancel: impl FnMut() -> bool,
        reserve: impl FnOnce(bool, u64) -> io::Result<Option<UnwrittenBytes>>,
    ) -> io::Result<()> {
        let size = self
            .key
            .frames
            .checked_mul(8)
            .filter(|n| *n > 0 && *n <= cap)
            .ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        if verified(dir, self.key).is_some() {
            return Ok(());
        }
        let lock = OpenOptions::new()
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("writer.lock"))?;
        let destination = lock.metadata()?;
        if !destination.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        lock.try_lock().map_err(io::Error::from)?;
        let _lock_guard = WriterLockGuard(lock);
        if verified(dir, self.key).is_some() {
            return Ok(());
        }
        let id = name(self.key);
        let path = dir.join(&id);
        let before_dir_stamp = dir_stamp(dir).ok();
        let target_exists = fs::symlink_metadata(&path).is_ok();
        let mut inventory_after_eviction: Option<(u64, usize)> = None;
        if !target_exists
            && let Some(current_stamp) = before_dir_stamp
            && let Ok(guard) = DIR_INVENTORY.lock()
            && let Some(cached) = guard.as_ref()
            && cached.stamp == current_stamp
            && let Some(projected_used) = cached.used.checked_add(size)
            && projected_used <= cap
            && cached.count < ENTRIES
        {
            inventory_after_eviction = Some((projected_used, cached.count + 1));
        }
        if inventory_after_eviction.is_none() {
            let mut entries: Vec<(std::time::SystemTime, PathBuf, u64)> = Vec::new();
            let mut used = size;
            for (i, entry) in fs::read_dir(dir)?.enumerate() {
                if i > ENTRIES * 3 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if i.is_multiple_of(32) && cancel() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let entry = entry?;
                let entry_path = entry.path();
                // The staged extent replaces this path. Its final bytes and slot
                // are already represented by the candidate.
                if entry_path == path {
                    continue;
                }
                let fname = entry.file_name();
                let Some(stem) = fname.to_str().and_then(|s| s.strip_suffix(".pcm")) else {
                    continue;
                };
                if stem.len() != 64
                    || !stem.bytes().all(|c| c.is_ascii_hexdigit())
                    || !entry.file_type()?.is_file()
                {
                    continue;
                }
                let meta = entry.metadata()?;
                used = used
                    .checked_add(meta.len())
                    .ok_or(io::ErrorKind::InvalidData)?;
                entries.push((meta.modified()?, entry_path, meta.len()));
            }
            entries.sort_by_key(|e| e.0);
            let count = entries.len();
            let mut evicted = 0usize;
            for (i, (_, old, bytes)) in entries.into_iter().enumerate() {
                if used <= cap && count - i < ENTRIES {
                    break;
                }
                if cancel() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                fs::remove_file(&old)?;
                let _ = fs::remove_file(old.with_extension("seal"));
                used -= bytes;
                evicted += 1;
            }
            inventory_after_eviction = Some((used, count - evicted + 1));
        }
        // One predictable scratch name under the writer lock bounds abandoned
        // partial data after a crash. Never open an existing pathname for writing.
        let pending = dir.join("writer.partial");
        match fs::remove_file(&pending) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        // Both packed extents and private reopened snapshots live on the scratch volume.
        let original_meta = self.segment.file.metadata()?;
        let same_volume = destination.dev() == original_meta.dev();
        let can_clone_standalone = self.segment._snapshot.is_some()
            && same_volume
            && self.offset == 0
            && original_meta.len() == size;
        let mut renamed = false;
        let result = (|| {
            let stage = if can_clone_standalone {
                if cancel() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                match rustix::fs::fclonefileat(
                    &self.segment.file,
                    rustix::fs::CWD,
                    &pending,
                    rustix::fs::CloneFlags::empty(),
                ) {
                    Ok(()) => Some(regular(&pending)?),
                    Err(_) => None,
                }
            } else {
                None
            };
            let stage = match stage {
                Some(file) => file,
                None => {
                    let mut unwritten = reserve(same_volume, size)?;
                    let mut stage = tempfile::NamedTempFile::new_in(dir)?
                        .persist_noclobber(&pending)
                        .map_err(|e| e.error)?;
                    let original = &self.segment.file;
                    let mut cursor = 0u64;
                    let mut bytes = vec![0; size.min(COPY_BLOCK_BYTES) as usize];
                    while cursor < size {
                        if cancel() {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        let take = (size - cursor).min(bytes.len() as u64) as usize;
                        original.read_exact_at(&mut bytes[..take], self.offset + cursor)?;
                        stage.write_all(&bytes[..take])?;
                        if let Some(claim) = &mut unwritten {
                            claim.release(take as u64);
                        }
                        cursor += take as u64;
                    }
                    stage
                }
            };
            if cancel() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            fs::rename(&pending, &path)?;
            renamed = true;
            let mut receipt = tempfile::NamedTempFile::new_in(dir)?;
            receipt.write_all(&stamp(&stage, &id)?)?;
            receipt
                .persist(path.with_extension("seal"))
                .map_err(|e| e.error)?;
            if let (Some((used, count)), Ok(after_stamp)) =
                (inventory_after_eviction, dir_stamp(dir))
                && let Ok(mut guard) = DIR_INVENTORY.lock()
            {
                *guard = Some(DirInventory {
                    stamp: after_stamp,
                    used,
                    count,
                });
            }
            Ok(())
        })();
        if result.is_err() && !renamed {
            let _ = fs::remove_file(&pending);
        }
        result
    }
}

/// RAII guard for the persistent cache writer advisory lock. Explicitly calls
/// `unlock()` on drop so a concurrent `fork()` child inheriting the open file
/// description before `exec()` cannot keep the `flock` pinned past return.
struct WriterLockGuard(File);

impl Drop for WriterLockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_volume_stage_and_writer_respect_each_others_outstanding_bytes() {
        static PENDING: AtomicU64 = AtomicU64::new(0);
        let pool = Mutex::new(ScratchPool::new(&PENDING));
        let available = || Ok(8 * GIB + 32);
        let dir = tempfile::tempdir().unwrap();
        let key = PlaybackKey {
            fingerprint: [93; 32],
            frames: 2,
            rate: 44_100,
            conversion: 0,
        };
        let open = |frames| {
            PlaybackWriter::with_scratch_space(PlaybackKey { frames, ..key }, &pool, available)
        };
        let mut writer = open(2).unwrap();
        let samples = [[0.25, -0.5]; 2];
        writer.append(&samples).unwrap();
        let cache = writer.finish().unwrap();
        let reserve = |same_volume: bool, size| {
            assert!(same_volume);
            reserve_stage(&pool, same_volume, size, available)
        };
        let unfinished = open(3).unwrap();
        let refused = cache.retain_with_reservation(dir.path(), CAP, || false, reserve);
        assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert!(!dir.path().join("writer.partial").exists());

        // A different volume can still admit this copy against its own reading.
        assert!(
            reserve_stage(&pool, false, 16, available)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            reserve_stage(&pool, false, 16, || Ok(8 * GIB + 15)),
            Err(e) if e.kind() == io::ErrorKind::StorageFull
        ));
        drop(unfinished);
        let cancelled = cache.retain_with_reservation(
            dir.path(),
            CAP,
            || {
                if dir.path().join("writer.partial").is_file() {
                    assert!(open(3).is_none());
                    return true;
                }
                false
            },
            reserve,
        );
        assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!dir.path().join("writer.partial").exists());
        assert!(open(4).is_some());
        cache
            .retain_with_reservation(dir.path(), CAP, || false, reserve)
            .unwrap();
        assert_eq!(PENDING.load(Relaxed), 0);
        let reopened = PlaybackCache::reopen_local(dir.path(), key, || false).unwrap();
        let mut out = [[0.; 2]; 2];
        reopened.read(0, &mut out).unwrap();
        assert_eq!(out, samples);
    }

    #[test]
    fn cancellation_during_cache_directory_scan_stops_a_small_publication() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..96 {
            fs::write(dir.path().join(format!("{n:064x}.pcm")), [0u8; 16]).unwrap();
        }
        let key = PlaybackKey {
            fingerprint: [91; 32],
            frames: 2,
            rate: 44_100,
            conversion: 0,
        };
        let mut writer = PlaybackWriter::new(key).unwrap();
        writer.append(&[[0.25, -0.5]; 2]).unwrap();
        let cache = writer.finish().unwrap();
        let pending = dir.path().join("writer.partial");
        let destination = dir.path().join(name(key));
        let mut scan_polls = 0;
        let result = cache.retain_local(dir.path(), || {
            if !pending.exists() {
                scan_polls += 1;
            }
            scan_polls >= 2
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        let result = cache.retain_local(dir.path(), || {
            pending.metadata().is_ok_and(|m| m.len() == 16)
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!destination.exists());
        assert!(!destination.with_extension("seal").exists());
        assert!(!pending.exists());
        assert!(dir.path().join(format!("{:064x}.pcm", 0)).is_file());
        cache.retain_local(dir.path(), || false).unwrap();
        let restored = PlaybackCache::reopen_local(dir.path(), key, || false).unwrap();
        let mut samples = [[0.; 2]; 2];
        restored.read(0, &mut samples).unwrap();
        assert_eq!(samples, [[0.25, -0.5]; 2]);
    }

    #[test]
    fn repairing_a_cache_extent_does_not_evict_an_unrelated_sealed_extent() {
        let dir = tempfile::tempdir().unwrap();
        let make = |n: u8| {
            let key = PlaybackKey {
                fingerprint: [n; 32],
                frames: 2,
                rate: 44_100,
                conversion: 0,
            };
            let mut writer = PlaybackWriter::new(key).unwrap();
            writer.append(&[[f32::from(n); 2]; 2]).unwrap();
            writer.finish().unwrap()
        };
        let other = make(1);
        let repair = make(2);
        other.retain_with_cap(dir.path(), 32, || false).unwrap();
        repair.retain_with_cap(dir.path(), 32, || false).unwrap();
        let path = dir.path().join(name(repair.key()));
        std::fs::write(&path, [0; 16]).unwrap();
        File::open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
            .unwrap();
        assert!(super::verified(dir.path(), repair.key()).is_none());
        assert!(super::verified(dir.path(), other.key()).is_some());
        repair.retain_with_cap(dir.path(), 32, || false).unwrap();
        for cache in [other, repair] {
            let retained = PlaybackCache::reopen_local(dir.path(), cache.key(), || false)
                .expect("retained verified extent");
            let mut read = [[0.; 2]; 2];
            retained.read(0, &mut read).unwrap();
            assert_eq!(read, [[f32::from(cache.key().fingerprint[0]); 2]; 2]);
        }
    }

    #[test]
    fn eviction_replacement_and_cancel_preserve_active_audio() {
        let dir = tempfile::tempdir().unwrap();
        let make = |n: u8| {
            let k = PlaybackKey {
                fingerprint: [n; 32],
                frames: 2,
                rate: 44100,
                conversion: 0,
            };
            let mut w = PlaybackWriter::new(k).unwrap();
            w.append(&[[n as f32; 2]; 2]).unwrap();
            w.finish().unwrap()
        };
        let a = make(1);
        a.retain_with_cap(dir.path(), 16, || false).unwrap();
        let snapshot = PlaybackCache::reopen_local(dir.path(), a.key(), || false).unwrap();
        let packed = PlaybackCache::reopen_with_limit(dir.path(), a.key(), 0, || false).unwrap();
        fs::write(dir.path().join(name(a.key())), [0u8; 16]).unwrap();
        assert!(PlaybackCache::reopen_local(dir.path(), a.key(), || false).is_none());
        let b = make(2);
        b.retain_with_cap(dir.path(), 16, || false).unwrap();
        assert!(PlaybackCache::reopen_local(dir.path(), b.key(), || false).is_some());
        assert!(!dir.path().join(name(a.key())).exists());
        let mut frames = [[0.; 2]; 2];
        snapshot.read(0, &mut frames).unwrap();
        assert_eq!(frames, [[1.; 2]; 2]);
        packed.read(0, &mut frames).unwrap();
        assert_eq!(frames, [[1.; 2]; 2]);
        assert!(a.retain_with_cap(dir.path(), 32, || true).is_err());
        assert!(PlaybackCache::reopen_local(dir.path(), a.key(), || false).is_none());
    }

    #[test]
    fn writer_lock_unlocks_open_file_description_even_with_cloned_fd() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("writer.lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        lock.try_lock().unwrap();
        // Simulate a concurrent fork() child inheriting the open file description.
        let inherited = lock.try_clone().unwrap();
        let guard = WriterLockGuard(lock);
        drop(guard);
        // A fresh open must immediately acquire the lock even while `inherited` is still open.
        let next = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        next.try_lock()
            .expect("explicit unlock must release flock despite inherited fd");
        next.unlock().unwrap();
        drop(inherited);
    }

    #[test]
    fn seal_digest_binds_volume_identity_and_file_metadata() {
        let vol_a = [0xaa; 32];
        let vol_b = [0xbb; 32];
        let base = seal_digest("entry.pcm", &vol_a, 42, 1_796_584_633, 500, 1024);
        assert_eq!(
            base,
            seal_digest("entry.pcm", &vol_a, 42, 1_796_584_633, 500, 1024)
        );
        assert_ne!(
            base,
            seal_digest("entry.pcm", &vol_b, 42, 1_796_584_633, 500, 1024)
        );
        assert_ne!(
            base,
            seal_digest("other.pcm", &vol_a, 42, 1_796_584_633, 500, 1024)
        );
        assert_ne!(
            base,
            seal_digest("entry.pcm", &vol_a, 43, 1_796_584_633, 500, 1024)
        );
        assert_ne!(
            base,
            seal_digest("entry.pcm", &vol_a, 42, 1_796_584_634, 500, 1024)
        );
        assert_ne!(
            base,
            seal_digest("entry.pcm", &vol_a, 42, 1_796_584_633, 501, 1024)
        );
        assert_ne!(
            base,
            seal_digest("entry.pcm", &vol_a, 42, 1_796_584_633, 500, 2048)
        );
    }

    #[test]
    fn snapshot_fd_limit_scales_with_nofile_while_preserving_headroom() {
        assert_eq!(snapshot_fd_limit_for_nofile(None), BASE_SNAPSHOT_FD_LIMIT);
        assert_eq!(
            snapshot_fd_limit_for_nofile(Some(256)),
            BASE_SNAPSHOT_FD_LIMIT
        );
        assert_eq!(
            snapshot_fd_limit_for_nofile(Some(512)),
            BASE_SNAPSHOT_FD_LIMIT
        );
        assert_eq!(snapshot_fd_limit_for_nofile(Some(1024)), 512);
        assert_eq!(
            snapshot_fd_limit_for_nofile(Some(10_240)),
            MAX_SNAPSHOT_FD_LIMIT
        );
        assert_eq!(
            snapshot_fd_limit_for_nofile(Some(u64::MAX)),
            MAX_SNAPSHOT_FD_LIMIT
        );
    }

    #[test]
    fn standalone_large_playback_cache_clones_and_reopens_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let frames = STANDALONE_CLONE_MIN_BYTES / 8;
        let key = PlaybackKey {
            fingerprint: [0x5a; 32],
            frames,
            rate: 48_000,
            conversion: 0,
        };
        let mut writer = PlaybackWriter::new(key).expect("standalone writer");
        let block = [[0.125_f32, -0.25_f32]; WINDOW];
        let mut remaining = frames as usize;
        while remaining > 0 {
            let take = remaining.min(WINDOW);
            writer.append(&block[..take]).unwrap();
            remaining -= take;
        }
        let cache = writer.finish().expect("finished cache");
        assert!(
            cache.segment._snapshot.is_some(),
            "1 MiB writer should claim a standalone snapshot descriptor"
        );
        assert_eq!(cache.offset, 0);
        // Must take the zero-copy fclonefileat path on macOS APFS without falling back
        // to the byte-copy `reserve` closure.
        cache
            .retain_with_reservation(
                dir.path(),
                CAP,
                || false,
                |_, _| panic!("expected zero-copy fclonefileat instead of byte-copy fallback"),
            )
            .unwrap();

        let reopened =
            PlaybackCache::reopen_local(dir.path(), key, || false).expect("reopen cloned cache");
        let mut head = [[0.0_f32; 2]; 4];
        let mut tail = [[0.0_f32; 2]; 4];
        reopened.read(0, &mut head).unwrap();
        reopened.read(frames - 4, &mut tail).unwrap();
        assert_eq!(head, [[0.125, -0.25]; 4]);
        assert_eq!(tail, [[0.125, -0.25]; 4]);
    }

    #[test]
    fn directory_inventory_cache_tracks_publications_and_evicts_when_cap_reached() {
        let dir = tempfile::tempdir().unwrap();
        let make = |n: u8| {
            let key = PlaybackKey {
                fingerprint: [n; 32],
                frames: 2,
                rate: 48_000,
                conversion: 0,
            };
            let mut w = PlaybackWriter::new(key).unwrap();
            w.append(&[[f32::from(n); 2]; 2]).unwrap();
            w.finish().unwrap()
        };
        let a = make(10);
        let b = make(11);
        let c = make(12);
        // Cap = 32 bytes fits two 16-byte entries (a and b); third entry (c) must evict.
        a.retain_with_cap(dir.path(), 32, || false).unwrap();
        b.retain_with_cap(dir.path(), 32, || false).unwrap();
        assert!(PlaybackCache::reopen_local(dir.path(), a.key(), || false).is_some());
        assert!(PlaybackCache::reopen_local(dir.path(), b.key(), || false).is_some());
        c.retain_with_cap(dir.path(), 32, || false).unwrap();
        assert!(PlaybackCache::reopen_local(dir.path(), c.key(), || false).is_some());
        let remaining = [a.key(), b.key()]
            .into_iter()
            .filter(|&k| PlaybackCache::reopen_local(dir.path(), k, || false).is_some())
            .count();
        assert_eq!(
            remaining, 1,
            "exactly one older entry should remain under 32-byte cap"
        );
    }
}
