//! Naming, live-writer custody, and explicit read-only inspection/discard of
//! hidden export staging files (`.hex-export-*.tmp`).
//!
//! # Custody & platform limits (`#8087`)
//! - A filename, process ID, and available advisory lock do not prove ownership:
//!   automatic stale-file cleanup is suspended, and unclaimed files remain for
//!   deliberate inspection. Older running hex versions can still sweep matching
//!   files; when the writer's advisory lock is available, keep it while
//!   rendering and publishing so those versions cannot remove the active stage.
//! - [`inspect_abandoned_export_stages`] scans a single directory non-recursively
//!   read-only (skipping symbolic links and actively locked live writers) and
//!   classifies `.hex-export-*.tmp` regular files with exact SHA-256 digests.
//! - [`discard_verified_export_stage`] removes a single inspected stage only
//!   when it is still a regular unlocked file (never a symlink) whose exact
//!   bounded contents match the caller's inspected SHA-256 digest.
//!   **Platform limitation**: POSIX/macOS lacks a kernel-atomic
//!   `unlink-if-inode-and-content-unchanged` syscall; a concurrent same-user
//!   pathname replacement inside the final `lstat`/`unlink` window cannot be
//!   eliminated at the kernel boundary.

use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

const PREFIX: &str = ".hex-export-";
const SUFFIX: &str = ".tmp";
const MAX_INSPECT_DIGEST_BYTES: u64 = 512 * 1024 * 1024;

pub(crate) fn name(pid: u32, identifier: u64) -> String {
    format!("{PREFIX}{pid}-{identifier}{SUFFIX}")
}

/// Keep the writer's lock for as long as the returned handle lives.
pub(crate) fn hold(file: &File) -> Option<File> {
    let held = file.try_clone().ok()?;
    lock(&held).ok().filter(|locked| *locked).map(|_| held)
}

/// Classification of an unlocked regular file matching `.hex-export-*.tmp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbandonedExportKind {
    WavCandidate,
    FlacCandidate,
    Unrecognized,
}

/// Read-only inspection report for one regular `.hex-export-*.tmp` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbandonedExportStage {
    pub path: PathBuf,
    pub file_name: String,
    pub byte_len: u64,
    pub sha256: [u8; 32],
    pub kind: AbandonedExportKind,
}

fn is_export_stage_name(name: &str) -> bool {
    name.starts_with(PREFIX) && name.ends_with(SUFFIX)
}

/// Read-only, non-recursive inspection of unlocked regular `.hex-export-*.tmp`
/// files inside `directory`. Symbolic links, directories, actively locked live
/// export writers, and files exceeding 512 MiB are skipped without mutating or
/// deleting anything.
pub fn inspect_abandoned_export_stages(
    directory: impl AsRef<Path>,
) -> io::Result<Vec<AbandonedExportStage>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory.as_ref())? {
        let entry = entry?;
        let os_name = entry.file_name();
        let Some(file_name) = os_name.to_str() else {
            continue;
        };
        if !is_export_stage_name(file_name) {
            continue;
        }
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        if metadata.len() > MAX_INSPECT_DIGEST_BYTES {
            continue;
        }
        let Ok(file) = File::open(&path) else {
            continue;
        };
        // Skip actively held live export writers.
        if matches!(lock(&file), Ok(false)) {
            continue;
        }
        let Ok((byte_len, header, sha256)) = hash_file_bounded(file, metadata.len()) else {
            continue;
        };
        let kind = if header.starts_with(b"RIFF") && header.len() >= 12 && &header[8..12] == b"WAVE"
        {
            AbandonedExportKind::WavCandidate
        } else if header.starts_with(b"fLaC") {
            AbandonedExportKind::FlacCandidate
        } else {
            AbandonedExportKind::Unrecognized
        };
        found.push(AbandonedExportStage {
            path,
            file_name: file_name.to_owned(),
            byte_len,
            sha256,
            kind,
        });
    }
    found.sort_by(|left, right| left.file_name.cmp(&right.file_name));
    Ok(found)
}

/// Explicitly discard one inspected export stage only when it is still a
/// regular unlocked file (never a symlink) whose exact bounded contents match
/// `expected_sha256`. Never relies on filename, PID, or mtime as ownership.
pub fn discard_verified_export_stage(
    stage_path: impl AsRef<Path>,
    expected_sha256: &[u8; 32],
) -> io::Result<()> {
    let stage_path = stage_path.as_ref();
    let metadata = fs::symlink_metadata(stage_path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to discard non-regular or symbolic-link export stage",
        ));
    }
    if metadata.len() > MAX_INSPECT_DIGEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "export stage exceeds bounded verification limit",
        ));
    }
    let file = File::open(stage_path)?;
    if matches!(lock(&file), Ok(false)) {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            "export stage is held by an active writer",
        ));
    }
    let (_, _, actual) = hash_file_bounded(file, metadata.len())?;
    if &actual != expected_sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "export stage contents changed since inspection; refusing removal",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let current = fs::symlink_metadata(stage_path)?;
        if current.file_type().is_symlink()
            || !current.is_file()
            || (current.dev(), current.ino()) != (metadata.dev(), metadata.ino())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "export stage identity changed since inspection; refusing removal",
            ));
        }
    }
    fs::remove_file(stage_path)
}

fn hash_file_bounded(mut file: File, expected_len: u64) -> io::Result<(u64, Vec<u8>, [u8; 32])> {
    let mut hasher = Sha256::new();
    let mut header = Vec::with_capacity(12);
    let mut buf = [0_u8; 16 * 1024];
    let mut total = 0_u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_INSPECT_DIGEST_BYTES || total > expected_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "export stage grew during verification",
            ));
        }
        if header.len() < 12 {
            let need = (12 - header.len()).min(n);
            header.extend_from_slice(&buf[..need]);
        }
        hasher.update(&buf[..n]);
    }
    if total != expected_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "export stage shrank during verification",
        ));
    }
    Ok((total, header, hasher.finalize().into()))
}

/// `Ok(true)` once this handle holds the exclusive lock, `Ok(false)` when a
/// live owner already holds it.
#[cfg(unix)]
fn lock(file: &File) -> io::Result<bool> {
    use rustix::fs::{FlockOperation, flock};
    match flock(file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
fn lock(_: &File) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "temporary ownership locks are unavailable",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_fips_test_vector() {
        let mut h = Sha256::new();
        h.update(b"abc");
        let digest: [u8; 32] = h.finalize().into();
        assert_eq!(
            digest,
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad,
            ]
        );
    }

    #[test]
    fn inspect_and_discard_abandoned_export_stages_preserve_unowned_and_changed_files() {
        let dir = crate::test_temp::TempDir::new("hex-export-abandoned");
        let wav_stage = dir.join(".hex-export-111-1.tmp");
        let flac_stage = dir.join(".hex-export-222-2.tmp");
        let user_file = dir.join(".hex-export-333-3.tmp");
        fs::write(&wav_stage, b"RIFF\x24\x00\x00\x00WAVEfmt ").unwrap();
        fs::write(&flac_stage, b"fLaC\x00\x00\x00\x22").unwrap();
        fs::write(&user_file, b"unrelated user file").unwrap();

        let inspected = inspect_abandoned_export_stages(&dir).unwrap();
        assert_eq!(inspected.len(), 3);
        let find = |name: &str| inspected.iter().find(|s| s.file_name == name).unwrap();
        assert_eq!(
            find(".hex-export-111-1.tmp").kind,
            AbandonedExportKind::WavCandidate
        );
        assert_eq!(
            find(".hex-export-222-2.tmp").kind,
            AbandonedExportKind::FlacCandidate
        );
        assert_eq!(
            find(".hex-export-333-3.tmp").kind,
            AbandonedExportKind::Unrecognized
        );

        // Wrong digest refuses and leaves user file untouched.
        assert!(discard_verified_export_stage(&user_file, &[0; 32]).is_err());
        assert_eq!(fs::read(&user_file).unwrap(), b"unrelated user file");

        // Post-inspection substitution refuses and preserves new contents.
        let wav_digest = find(".hex-export-111-1.tmp").sha256;
        fs::write(&wav_stage, b"replaced-after-inspect").unwrap();
        assert!(discard_verified_export_stage(&wav_stage, &wav_digest).is_err());
        assert_eq!(fs::read(&wav_stage).unwrap(), b"replaced-after-inspect");

        // Exact inspected digest of unchanged stage succeeds.
        let flac_digest = find(".hex-export-222-2.tmp").sha256;
        discard_verified_export_stage(&flac_stage, &flac_digest).unwrap();
        assert!(!flac_stage.exists());

        // Symlink refusal preserves target.
        let link = dir.join(".hex-export-444-4.tmp");
        std::os::unix::fs::symlink(&user_file, &link).unwrap();
        assert!(
            discard_verified_export_stage(&link, &find(".hex-export-333-3.tmp").sha256).is_err()
        );
        assert!(user_file.exists());
    }

    #[test]
    fn live_writer_lock_blocks_older_cooperating_sweeper() {
        const CHILD: &str = "HEX_EXPORT_LOCK_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // Other export tests start subprocesses. Isolate the locked file in
            // this child so a concurrent fork cannot temporarily inherit its
            // open file description and keep its flock alive after both drops.
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "stale_temporary::tests::live_writer_lock_blocks_older_cooperating_sweeper",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "lock child failed: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        let path = crate::test_temp::TempFile::new("hex-export-lock", "");
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let held = hold(&file).expect("flock on the test file system");
        let other = File::open(&path).unwrap();
        assert!(!lock(&other).unwrap(), "live writer must remain protected");
        drop(held);
        drop(file);
        assert!(
            lock(&other).unwrap(),
            "released writer must not retain the lock"
        );
        drop(other);
    }
}
