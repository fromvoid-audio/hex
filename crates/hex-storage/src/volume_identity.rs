//! Mount-stable persistent volume identity for local cache receipts and seals.
//!
//! POSIX `st_dev` (and macOS `statfs.f_fsid` / `f_mntfromname`) are ephemeral
//! mount-order identifiers that change across macOS reboots and external-drive
//! remounts, causing persistent caches to miss on every restart. This module
//! hashes mount-stable volume geometry and mount metadata via `rustix` without
//! unsafe code.
use sha2::{Digest, Sha256};
#[cfg(target_os = "macos")]
use std::fs::File;
use std::{io, path::Path};

/// Compute a mount-stable volume digest for `path`.
///
/// If `path` itself does not yet exist (for example, a synthetic or not-yet-
/// created file path), falls back to its parent directory so the receipt binds
/// the containing volume.
pub(crate) fn for_path(path: &Path) -> io::Result<[u8; 32]> {
    #[cfg(target_os = "macos")]
    {
        let stat = match rustix::fs::statfs(path) {
            Ok(stat) => stat,
            Err(rustix::io::Errno::NOENT) => {
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                rustix::fs::statfs(parent).map_err(io::Error::from)?
            }
            Err(err) => return Err(io::Error::from(err)),
        };
        Ok(hash_macos_statfs(&stat))
    }
    #[cfg(target_os = "linux")]
    {
        let stat = match rustix::fs::statvfs(path) {
            Ok(stat) => stat,
            Err(rustix::io::Errno::NOENT) => {
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                rustix::fs::statvfs(parent).map_err(io::Error::from)?
            }
            Err(err) => return Err(io::Error::from(err)),
        };
        Ok(hash_linux_statvfs(&stat))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = path;
        Ok(Sha256::digest(b"hex-fallback-vol-v1\0").into())
    }
}

/// Compute a mount-stable volume digest directly from an open file descriptor,
/// avoiding any path re-resolution race.
#[cfg(target_os = "macos")]
pub(crate) fn for_fd(file: &File) -> io::Result<[u8; 32]> {
    let stat = rustix::fs::fstatfs(file).map_err(io::Error::from)?;
    Ok(hash_macos_statfs(&stat))
}

#[cfg(target_os = "macos")]
fn update_cstr(h: &mut Sha256, field: &[libc::c_char]) {
    let len = field.iter().position(|&c| c == 0).unwrap_or(field.len());
    h.update((len as u64).to_le_bytes());
    for &c in &field[..len] {
        h.update([c as u8]);
    }
}

#[cfg(target_os = "macos")]
fn hash_macos_statfs(stat: &rustix::fs::StatFs) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"hex-macos-vol-v1\0");
    update_cstr(&mut h, &stat.f_fstypename);
    update_cstr(&mut h, &stat.f_mntonname);
    h.update(u64::from(stat.f_bsize).to_le_bytes());
    h.update(stat.f_blocks.to_le_bytes());
    h.finalize().into()
}

#[cfg(target_os = "linux")]
fn hash_linux_statvfs(stat: &rustix::fs::StatVfs) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"hex-linux-vol-v1\0");
    h.update(stat.f_fsid.to_le_bytes());
    h.update(stat.f_bsize.to_le_bytes());
    h.update(stat.f_frsize.to_le_bytes());
    h.update(stat.f_blocks.to_le_bytes());
    h.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_volume_identity_ignores_ephemeral_mount_fields_and_tracks_volume_fields() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("sample.wav");
        std::fs::write(&file_path, b"test").unwrap();
        let file = File::open(&file_path).unwrap();

        let by_path = for_path(&file_path).unwrap();
        let by_fd = for_fd(&file).unwrap();
        assert_eq!(
            by_path, by_fd,
            "path and open fd must produce equal volume id"
        );

        let nonexistent = dir.path().join("does-not-exist.wav");
        assert_eq!(
            for_path(&nonexistent).unwrap(),
            by_path,
            "missing file should fall back to parent directory volume"
        );

        let base = rustix::fs::fstatfs(&file).unwrap();
        let base_hash = hash_macos_statfs(&base);

        // Changing ephemeral fields (f_fsid / st_dev, f_mntfromname /dev/diskNsM,
        // free block/file counts, mount flags) must NOT change the digest.
        let mut remounted = base;
        if let Ok(root) = rustix::fs::statfs("/") {
            remounted.f_fsid = root.f_fsid;
        }
        remounted.f_mntfromname[0] = b'X' as libc::c_char;
        remounted.f_bfree = remounted.f_bfree.wrapping_add(12345);
        remounted.f_bavail = remounted.f_bavail.wrapping_add(6789);
        remounted.f_ffree = remounted.f_ffree.wrapping_add(99);
        remounted.f_flags ^= 0x1;
        assert_eq!(
            hash_macos_statfs(&remounted),
            base_hash,
            "remount-ephemeral fields must not invalidate volume identity"
        );

        // Changing persistent volume identity fields MUST change the digest.
        let mut diff_blocks = base;
        diff_blocks.f_blocks = diff_blocks.f_blocks.wrapping_add(1);
        assert_ne!(hash_macos_statfs(&diff_blocks), base_hash);

        let mut diff_bsize = base;
        diff_bsize.f_bsize = diff_bsize.f_bsize.wrapping_add(4096);
        assert_ne!(hash_macos_statfs(&diff_bsize), base_hash);

        let mut diff_mnt = base;
        diff_mnt.f_mntonname[0] = b'Z' as libc::c_char;
        assert_ne!(hash_macos_statfs(&diff_mnt), base_hash);

        let mut diff_fstype = base;
        diff_fstype.f_fstypename[0] = b'Z' as libc::c_char;
        assert_ne!(hash_macos_statfs(&diff_fstype), base_hash);
    }
}
