//! In-memory `stat`-fingerprint fast path for verifying unchanged plugin bundles
//! without re-hashing multi-MB Mach-O binaries from disk on every refresh or
//! incremental scan.
//!
//! Shares symlink-safe `FileStatFingerprint` checks with
//! `hex-plugin-host/src/native/source.rs`: verifies non-symlink canonical
//! bundle path, non-symlink intermediate components, and exact `(dev, ino, len,
//! mtime, ctime)` metadata before trusting a prior SHA-256 verification.
//! Metadata is captured both *before* and *after* full SHA-256 verification and
//! cached only when both snapshots match identically (preventing hash-then-stat
//! cache poisoning under concurrent modification). Cache eviction is LRU.

use crate::{ClapBundleIdentity, MAX_MODULES};
use hex_plugin_scan::macos::identity::{
    Bundle, Executable, FileStatFingerprint, canonical_bundle_dir_no_symlink, stat_relative_member,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[cfg(test)]
thread_local! {
    // Verification is synchronous. Count work by the calling test thread
    // while leaving the production cache shared across callers.
    static VST3_FULL_HASH_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CachedSource {
    Vst3 {
        canonical_path: PathBuf,
        info_sha256: String,
        executable_relative_path: String,
        executable_sha256: String,
        info: FileStatFingerprint,
        executable: FileStatFingerprint,
    },
    Clap {
        canonical_path: PathBuf,
        info_plist_sha256: Option<String>,
        executable_relative_path: String,
        executable_sha256: String,
        info: Option<FileStatFingerprint>,
        executable: FileStatFingerprint,
    },
}

const MAX_CACHE_ENTRIES: usize = MAX_MODULES * 2;

#[derive(Clone, Debug)]
struct LruEntry {
    source: CachedSource,
    last_used: u64,
}

#[derive(Default)]
struct LruCache {
    clock: u64,
    entries: HashMap<PathBuf, LruEntry>,
    capacity: usize,
}

impl LruCache {
    fn new(capacity: usize) -> Self {
        Self {
            clock: 0,
            entries: HashMap::new(),
            capacity: capacity.max(1),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn get_and_touch(&mut self, path: &Path) -> Option<CachedSource> {
        let tick = self.next_tick();
        let entry = self.entries.get_mut(path)?;
        entry.last_used = tick;
        Some(entry.source.clone())
    }

    fn insert(&mut self, path: PathBuf, source: CachedSource) {
        let tick = self.next_tick();
        if let Some(existing) = self.entries.get_mut(&path) {
            existing.source = source;
            existing.last_used = tick;
            return;
        }
        if self.entries.len() >= self.capacity
            && let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&evict_key);
        }
        self.entries.insert(
            path,
            LruEntry {
                source,
                last_used: tick,
            },
        );
    }

    fn remove(&mut self, path: &Path) {
        self.entries.remove(path);
    }
}

fn cache() -> &'static Mutex<LruCache> {
    static CACHE: OnceLock<Mutex<LruCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(LruCache::new(MAX_CACHE_ENTRIES)))
}

fn insert_cache(path: PathBuf, entry: CachedSource) {
    if let Ok(mut guard) = cache().lock() {
        guard.insert(path, entry);
    }
}

fn remove_cache(path: &Path) {
    if let Ok(mut guard) = cache().lock() {
        guard.remove(path);
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn invalidate(path: &Path) {
    remove_cache(path);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Vst3StatSnapshot {
    canonical: PathBuf,
    info: FileStatFingerprint,
    executable: FileStatFingerprint,
}

pub(crate) fn capture_vst3_snapshot(
    bundle: &Bundle,
    executable: &Executable,
) -> Option<Vst3StatSnapshot> {
    let canonical = canonical_bundle_dir_no_symlink(&bundle.supplied_path, &bundle.canonical_path)?;
    let info = stat_relative_member(&canonical, "Contents/Info.plist")?;
    let exec = stat_relative_member(&canonical, &executable.relative_path)?;
    Some(Vst3StatSnapshot {
        canonical,
        info,
        executable: exec,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClapStatSnapshot {
    canonical: PathBuf,
    info: Option<FileStatFingerprint>,
    executable: FileStatFingerprint,
}

fn info_plist_absent_no_symlink(canonical: &Path) -> bool {
    let contents = canonical.join("Contents");
    if std::fs::symlink_metadata(&contents).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return false;
    }
    matches!(
        std::fs::symlink_metadata(contents.join("Info.plist")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

fn capture_clap_snapshot(identity: &ClapBundleIdentity) -> Option<ClapStatSnapshot> {
    let canonical =
        canonical_bundle_dir_no_symlink(&identity.supplied_path, &identity.canonical_path)?;
    let info = if identity.info_plist_sha256.is_some() {
        Some(stat_relative_member(&canonical, "Contents/Info.plist")?)
    } else if !info_plist_absent_no_symlink(&canonical) {
        return None;
    } else {
        None
    };
    let exec = stat_relative_member(&canonical, &identity.executable_relative_path)?;
    Some(ClapStatSnapshot {
        canonical,
        info,
        executable: exec,
    })
}

/// Record a freshly verified VST3 bundle/executable stat fingerprint in the
/// in-memory cache only when the pre-verification `stat` snapshot matches the
/// post-verification `stat` snapshot identically (closing the hash-then-stat
/// TOCTOU window on initial scans and revalidations).
///
/// Returns `true` when the fingerprint was cached and `false` when pre/post
/// metadata was unavailable or mismatched (removing any stale cache entry).
pub(crate) fn record_vst3_verified(
    bundle: &Bundle,
    executable: &Executable,
    pre_snapshot: Option<Vst3StatSnapshot>,
) -> bool {
    let post_snapshot = capture_vst3_snapshot(bundle, executable);
    if let (Some(pre), Some(post)) = (pre_snapshot, post_snapshot)
        && pre == post
    {
        insert_vst3_snapshot(bundle, executable, post);
        true
    } else {
        remove_cache(&bundle.supplied_path);
        false
    }
}

fn insert_vst3_snapshot(bundle: &Bundle, executable: &Executable, snapshot: Vst3StatSnapshot) {
    insert_cache(
        bundle.supplied_path.clone(),
        CachedSource::Vst3 {
            canonical_path: snapshot.canonical,
            info_sha256: bundle.info_sha256.clone(),
            executable_relative_path: executable.relative_path.clone(),
            executable_sha256: executable.sha256.clone(),
            info: snapshot.info,
            executable: snapshot.executable,
        },
    );
}

fn verify_vst3_unchanged_with(
    bundle: &Bundle,
    executable: &Executable,
    hash_check: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if let Ok(mut guard) = cache().lock()
        && let Some(CachedSource::Vst3 {
            canonical_path,
            info_sha256,
            executable_relative_path,
            executable_sha256,
            info,
            executable: cached_exec,
        }) = guard.get_and_touch(&bundle.supplied_path)
        && canonical_path == bundle.canonical_path
        && info_sha256 == bundle.info_sha256
        && executable_relative_path == executable.relative_path
        && executable_sha256 == executable.sha256
    {
        drop(guard);
        if let Some(current) =
            canonical_bundle_dir_no_symlink(&bundle.supplied_path, &bundle.canonical_path)
            && stat_relative_member(&current, "Contents/Info.plist") == Some(info)
            && stat_relative_member(&current, &executable.relative_path) == Some(cached_exec)
        {
            return Ok(());
        }
    }

    #[cfg(test)]
    VST3_FULL_HASH_COUNT.set(VST3_FULL_HASH_COUNT.get() + 1);

    // Capture symlink-safe stat metadata BEFORE hashing and require identical
    // metadata AFTER hashing so concurrent modification never poisons the cache.
    let pre_snapshot = capture_vst3_snapshot(bundle, executable);
    match hash_check() {
        Ok(()) => {
            record_vst3_verified(bundle, executable, pre_snapshot);
            Ok(())
        }
        Err(error) => {
            remove_cache(&bundle.supplied_path);
            Err(error)
        }
    }
}

/// Verify a cataloged VST3 bundle/executable using the O(1) `stat`-fingerprint
/// fast path first, falling back to full SHA-256 `executable_unchanged` on any
/// cache miss or metadata change.
pub(crate) fn verify_vst3_unchanged(
    bundle: &Bundle,
    executable: &Executable,
) -> Result<(), String> {
    verify_vst3_unchanged_with(bundle, executable, || {
        bundle
            .verify_catalog_executable(executable)
            .map_err(|error| error.to_string())
    })
}

fn insert_clap_snapshot(identity: &ClapBundleIdentity, snapshot: ClapStatSnapshot) {
    insert_cache(
        identity.supplied_path.clone(),
        CachedSource::Clap {
            canonical_path: snapshot.canonical,
            info_plist_sha256: identity.info_plist_sha256.clone(),
            executable_relative_path: identity.executable_relative_path.clone(),
            executable_sha256: identity.executable_sha256.clone(),
            info: snapshot.info,
            executable: snapshot.executable,
        },
    );
}

fn verify_clap_unchanged_with(
    identity: &ClapBundleIdentity,
    hash_check: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if let Ok(mut guard) = cache().lock()
        && let Some(CachedSource::Clap {
            canonical_path,
            info_plist_sha256,
            executable_relative_path,
            executable_sha256,
            info,
            executable: cached_exec,
        }) = guard.get_and_touch(&identity.supplied_path)
        && canonical_path == identity.canonical_path
        && info_plist_sha256 == identity.info_plist_sha256
        && executable_relative_path == identity.executable_relative_path
        && executable_sha256 == identity.executable_sha256
    {
        drop(guard);
        if let Some(current) =
            canonical_bundle_dir_no_symlink(&identity.supplied_path, &identity.canonical_path)
        {
            let info_ok = match info {
                Some(fp) => stat_relative_member(&current, "Contents/Info.plist") == Some(fp),
                None => info_plist_absent_no_symlink(&current),
            };
            if info_ok
                && stat_relative_member(&current, &identity.executable_relative_path)
                    == Some(cached_exec)
            {
                return Ok(());
            }
        }
    }

    let pre_snapshot = capture_clap_snapshot(identity);
    match hash_check() {
        Ok(()) => {
            let post_snapshot = capture_clap_snapshot(identity);
            if let (Some(pre), Some(post)) = (pre_snapshot, post_snapshot)
                && pre == post
            {
                insert_clap_snapshot(identity, post);
            } else {
                remove_cache(&identity.supplied_path);
            }
            Ok(())
        }
        Err(error) => {
            remove_cache(&identity.supplied_path);
            Err(error)
        }
    }
}

/// Verify a cataloged CLAP bundle using the O(1) `stat`-fingerprint fast path
/// first, falling back to full SHA-256 `identity.unchanged()` on any cache miss
/// or metadata change.
pub(crate) fn verify_clap_unchanged(identity: &ClapBundleIdentity) -> Result<(), String> {
    verify_clap_unchanged_with(identity, || identity.unchanged())
}

#[cfg(test)]
pub(crate) fn vst3_full_hash_count() -> usize {
    VST3_FULL_HASH_COUNT.get()
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn clear_entry_for_test(path: &Path) {
    remove_cache(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;
    use std::fs;

    fn sample_source(name: &str) -> CachedSource {
        let fp = FileStatFingerprint {
            dev: 1,
            ino: 2,
            len: 3,
            mtime: 4,
            mtime_nsec: 5,
            ctime: 6,
            ctime_nsec: 7,
        };
        CachedSource::Vst3 {
            canonical_path: PathBuf::from(format!("/plugins/{name}.vst3")),
            info_sha256: "a".repeat(64),
            executable_relative_path: "Contents/MacOS/plugin".into(),
            executable_sha256: "b".repeat(64),
            info: fp,
            executable: fp,
        }
    }

    #[test]
    fn lru_cache_evicts_least_recently_used_not_alphabetically_first() {
        let mut lru = LruCache::new(2);
        let a = PathBuf::from("/a.vst3");
        let b = PathBuf::from("/b.vst3");
        let c = PathBuf::from("/c.vst3");

        lru.insert(a.clone(), sample_source("a"));
        lru.insert(b.clone(), sample_source("b"));
        // Touch `a` so `b` becomes least recently used.
        assert!(lru.get_and_touch(&a).is_some());
        lru.insert(c.clone(), sample_source("c"));

        assert!(lru.entries.contains_key(&a), "recently used /a must stay");
        assert!(
            !lru.entries.contains_key(&b),
            "least recently used /b must be evicted"
        );
        assert!(lru.entries.contains_key(&c));
    }

    #[test]
    fn concurrent_modification_during_hash_never_poisons_fingerprint_cache() {
        let dir = TestTempDir::new_canonical("hex-fingerprint-toctou");
        let bundle_path = dir.join("Race.vst3");
        let macos_dir = bundle_path.join("Contents/MacOS");
        fs::create_dir_all(&macos_dir).unwrap();
        let info_path = bundle_path.join("Contents/Info.plist");
        let exec_path = macos_dir.join("Race");
        fs::write(
            &info_path,
            b"<?xml version=\"1.0\"?><plist><dict><key>CFBundleExecutable</key><string>Race</string></dict></plist>",
        )
        .unwrap();
        let mut macho: Vec<u8> = [0xfeed_facf_u32, 0x0100_000c, 0, 8, 1, 8, 0, 0, 0, 8]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        macho.resize(1024, 0x11);
        fs::write(&exec_path, &macho).unwrap();

        let bundle = Bundle::inspect(&bundle_path).unwrap();
        let executable = bundle.admit("Contents/MacOS/Race").unwrap();
        remove_cache(&bundle.supplied_path);

        // Simulate a file change occurring right after SHA-256 verification but
        // before the post-hash stat capture: the cache MUST NOT store the new
        // stat against the old digest.
        verify_vst3_unchanged_with(&bundle, &executable, || {
            bundle
                .executable_unchanged(&executable)
                .map_err(|e| e.to_string())?;
            fs::write(&exec_path, vec![0x22_u8; 2048]).unwrap();
            Ok(())
        })
        .unwrap();

        // Because the cache was not poisoned, the next call must re-hash and
        // detect the modified executable instead of returning a false Ok(()).
        assert!(
            verify_vst3_unchanged(&bundle, &executable).is_err(),
            "modified executable must not be masked by a TOCTOU-poisoned cache entry"
        );
    }

    #[test]
    fn record_vst3_verified_requires_matching_pre_and_post_stat_snapshots() {
        let dir = TestTempDir::new_canonical("hex-fingerprint-initial-scan");
        let bundle_path = dir.join("Initial.vst3");
        let macos_dir = bundle_path.join("Contents/MacOS");
        fs::create_dir_all(&macos_dir).unwrap();
        let info_path = bundle_path.join("Contents/Info.plist");
        let exec_path = macos_dir.join("Initial");
        let info_bytes = b"<?xml version=\"1.0\"?><plist><dict><key>CFBundleExecutable</key><string>Initial</string></dict></plist>";
        fs::write(&info_path, info_bytes).unwrap();
        let mut macho: Vec<u8> = [0xfeed_facf_u32, 0x0100_000c, 0, 8, 1, 8, 0, 0, 0, 8]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        macho.resize(1024, 0x33);
        fs::write(&exec_path, &macho).unwrap();

        let bundle = Bundle::inspect(&bundle_path).unwrap();
        let executable = bundle.admit("Contents/MacOS/Initial").unwrap();
        remove_cache(&bundle.supplied_path);

        // 1. Missing pre-scan snapshot refuses to cache.
        assert!(!record_vst3_verified(&bundle, &executable, None));

        // 2. Matching pre-scan and post-scan stat snapshots record cleanly and warm the fast path.
        let pre_matching = capture_vst3_snapshot(&bundle, &executable);
        assert!(pre_matching.is_some());
        bundle.unchanged().unwrap();
        bundle.executable_unchanged(&executable).unwrap();
        assert!(record_vst3_verified(&bundle, &executable, pre_matching));
        let hashes_before = vst3_full_hash_count();
        verify_vst3_unchanged(&bundle, &executable).unwrap();
        assert_eq!(
            vst3_full_hash_count(),
            hashes_before,
            "recorded initial-scan fingerprint must serve the stat fast path"
        );

        // A cold verification on a different caller warms the shared cache
        // without counting as work by this caller.
        remove_cache(&bundle.supplied_path);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let before = vst3_full_hash_count();
                verify_vst3_unchanged(&bundle, &executable).unwrap();
                assert_eq!(vst3_full_hash_count(), before + 1);
            });
        });
        verify_vst3_unchanged(&bundle, &executable).unwrap();
        assert_eq!(vst3_full_hash_count(), hashes_before);

        // 3. Executable modification between pre-scan and post-scan stat refuses to record
        //    and evicts the stale cache entry so verification detects the change.
        let pre_exec_race = capture_vst3_snapshot(&bundle, &executable);
        assert!(pre_exec_race.is_some());
        fs::write(&exec_path, vec![0x44_u8; 2048]).unwrap();
        assert!(
            !record_vst3_verified(&bundle, &executable, pre_exec_race),
            "mismatched post-scan executable stat must not be cached"
        );
        assert!(
            verify_vst3_unchanged(&bundle, &executable).is_err(),
            "modified executable must fail verification after refused record"
        );

        // 4. Info.plist modification between pre-scan and post-scan stat also refuses to record.
        fs::write(&exec_path, &macho).unwrap();
        let pre_info_race = capture_vst3_snapshot(&bundle, &executable);
        assert!(pre_info_race.is_some());
        fs::write(
            &info_path,
            b"<?xml version=\"1.0\"?><plist><dict><key>CFBundleExecutable</key><string>Initial</string><key>Mutated</key><true/></dict></plist>",
        )
        .unwrap();
        assert!(
            !record_vst3_verified(&bundle, &executable, pre_info_race),
            "mismatched post-scan Info.plist stat must not be cached"
        );
        assert!(
            verify_vst3_unchanged(&bundle, &executable).is_err(),
            "modified Info.plist must fail verification after refused record"
        );
    }

    #[cfg(unix)]
    #[test]
    fn info_plist_absent_rejects_dangling_symlink() {
        let dir = TestTempDir::new_canonical("info-plist-dangling-symlink");
        let contents = dir.join("Contents");
        fs::create_dir_all(&contents).unwrap();
        assert!(info_plist_absent_no_symlink(dir.path()));

        std::os::unix::fs::symlink(
            dir.join("nonexistent-target.plist"),
            contents.join("Info.plist"),
        )
        .unwrap();
        assert!(
            !info_plist_absent_no_symlink(dir.path()),
            "dangling Info.plist symlink must not spoof absence"
        );
    }
}
