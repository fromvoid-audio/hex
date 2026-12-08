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
/// deleting anything. On Unix, entries whose lock cannot be acquired are
/// skipped. Platforms without stage locks support read-only inspection only.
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
        let Ok(stage) = open_stage(&path, cfg!(unix)) else {
            continue;
        };
        let Ok((byte_len, header, sha256)) = stage.hash(&path) else {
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
/// regular stage with matching contents. Requires an exclusive lock through
/// removal. Platforms without stage locks return Unsupported.
pub fn discard_verified_export_stage(
    stage_path: impl AsRef<Path>,
    expected_sha256: &[u8; 32],
) -> io::Result<()> {
    let stage_path = stage_path.as_ref();
    if !stage_path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_export_stage_name)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not an export stage name",
        ));
    }
    let stage = open_stage(stage_path, true)?;
    let (_, _, actual) = stage.hash(stage_path)?;
    if &actual != expected_sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "export stage contents changed since inspection; refusing removal",
        ));
    }
    // Keep the locked descriptor alive through removal.
    fs::remove_file(stage_path)
}

struct StageFile {
    file: File,
    metadata: fs::Metadata,
}

fn open_stage(path: &Path, require_lock: bool) -> io::Result<StageFile> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular export stage",
        ));
    }
    if metadata.len() > MAX_INSPECT_DIGEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "export stage exceeds bounded verification limit",
        ));
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let file = crate::staging::open_retry_eintr(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let file = {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use rustix::fs::OFlags;
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags((OFlags::NONBLOCK | OFlags::NOFOLLOW).bits() as i32);
        }
        options.open(path)?
    };
    if require_lock && !lock(&file)? {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            "export stage is held by an active writer",
        ));
    }
    Ok(StageFile { file, metadata })
}

impl StageFile {
    fn hash(&self, path: &Path) -> io::Result<(u64, Vec<u8>, [u8; 32])> {
        let check = |current: fs::Metadata| {
            if crate::publication::unchanged_metadata(&self.metadata, &current) {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "export stage changed during verification",
                ))
            }
        };
        check(self.file.metadata()?)?;
        let digest = hash_file_bounded(&self.file, self.metadata.len())?;
        check(fs::symlink_metadata(path)?)?;
        Ok(digest)
    }
}

fn hash_file_bounded<R: Read>(
    mut file: R,
    expected_len: u64,
) -> io::Result<(u64, Vec<u8>, [u8; 32])> {
    let mut hasher = Sha256::new();
    let mut header = Vec::with_capacity(12);
    let mut buf = [0_u8; 16 * 1024];
    let mut total = 0_u64;
    loop {
        let n = match file.read(&mut buf) {
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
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
    loop {
        match flock(file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(true),
            Err(rustix::io::Errno::WOULDBLOCK) => return Ok(false),
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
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
    fn discard_requires_stage_name_and_keeps_lock_after_hashing() {
        let dir = crate::test_temp::TempDir::new("hex-export-lock");
        let original = dir.join("recording.wav");
        let path = dir.join(name(7, 8));
        fs::write(&path, b"same").unwrap();
        fs::copy(&path, &original).unwrap();
        let stage = open_stage(&path, true).unwrap();
        let (_, _, digest) = stage.hash(&path).unwrap();
        assert!(inspect_abandoned_export_stages(&dir).unwrap().is_empty());
        assert_eq!(
            discard_verified_export_stage(&path, &digest)
                .unwrap_err()
                .kind(),
            io::ErrorKind::ResourceBusy
        );
        drop(stage);
        assert!(discard_verified_export_stage(&original, &digest).is_err());
        assert_eq!(fs::read(original).unwrap(), b"same");
        discard_verified_export_stage(path, &digest).unwrap();
    }

    #[test]
    fn substituted_path_with_identical_bytes_cannot_pass_stage_verification() {
        let dir = crate::test_temp::TempDir::new("hex-stage-replaced");
        let path = dir.join(name(3, 4));
        fs::write(&path, b"test").unwrap();
        let stage = open_stage(&path, true).unwrap();
        fs::rename(&path, dir.join("original")).unwrap();
        fs::write(&path, b"test").unwrap();
        assert_eq!(
            stage.hash(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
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

    #[test]
    fn hash_file_bounded_retries_eintr() {
        struct Interrupted<'a> {
            data: &'a [u8],
            pos: usize,
            interrupt: bool,
        }
        impl Read for Interrupted<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.interrupt {
                    self.interrupt = false;
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "simulated EINTR",
                    ));
                }
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                self.interrupt = true;
                let n = buf.len().min(self.data.len() - self.pos).min(4);
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }
        let payload = b"RIFF\x24\x00\x00\x00WAVEfmt ";
        let (len, header, digest) = hash_file_bounded(
            Interrupted {
                data: payload,
                pos: 0,
                interrupt: true,
            },
            payload.len() as u64,
        )
        .unwrap();
        assert_eq!(len, payload.len() as u64);
        assert_eq!(header, &payload[..12]);
        let mut expected = Sha256::new();
        expected.update(payload);
        assert_eq!(digest, <[u8; 32]>::from(expected.finalize()));
    }
}
