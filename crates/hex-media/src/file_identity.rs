//! Identity of a decoded source file, captured from its open handle.
//!
//! Resident imports and previews compare length and modification time,
//! plus the file identity and change time on Unix. These observations are
//! ephemeral. Edits that preserve every observed field can still go unnoticed.
use crate::ImportError;
use std::{
    fs::{File, Metadata},
    path::Path,
    time::SystemTime,
};

/// Follow links to audio files, but never wait for a writer on a named pipe.
/// Inspect the open handle and reuse its metadata for the reader's baseline.
pub(crate) fn open_source(path: &Path) -> Result<(File, Metadata), ImportError> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(ImportError::Invalid("audio source is not a regular file"));
    }
    Ok((file, metadata))
}

pub(crate) fn check_metadata(
    file: &File,
    len: u64,
    modified: SystemTime,
) -> Result<(), ImportError> {
    check_observation(&file.metadata()?, len, modified)
}

pub(crate) fn check_observation(
    current: &Metadata,
    len: u64,
    modified: SystemTime,
) -> Result<(), ImportError> {
    if current.modified()? != modified || current.len() != len {
        return Err(ImportError::SourceChanged);
    }
    Ok(())
}

/// Metadata of the file a decode actually read. Unix identities include the
/// device, inode and change time to detect replacements with restored mtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceFileIdentity {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    stamp: UnixStamp,
}

impl SourceFileIdentity {
    /// Persistent file-metadata observation for local WAV analysis reuse.
    ///
    /// Omits `st_dev` because macOS (and removable/FUSE mounts on Linux)
    /// reassign device numbers across reboots and remounts; persistent cache
    /// stores bind mount-stable volume identity separately. Disabled on
    /// platforms lacking inode and change time. Never replaces a digest.
    pub fn analysis_stamp(self) -> Option<[u8; 48]> {
        #[cfg(unix)]
        {
            let time = self.modified.duration_since(SystemTime::UNIX_EPOCH).ok()?;
            let fields = [
                self.len,
                time.as_secs(),
                u64::from(time.subsec_nanos()),
                self.stamp.inode,
                self.stamp.ctime as u64,
                self.stamp.ctime_nsec as u64,
            ];
            let mut out = [0; 48];
            for (dst, value) in out.chunks_exact_mut(8).zip(fields) {
                dst.copy_from_slice(&value.to_le_bytes());
            }
            Some(out)
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// File length in bytes.
    pub const fn len(&self) -> u64 {
        self.len
    }

    /// True only for an empty file, which never decodes as WAV.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// File modification time reported by the filesystem.
    pub const fn modified(&self) -> SystemTime {
        self.modified
    }

    /// Local save cache key for regular files with inode and subsecond
    /// change time. Skip observations indistinguishable from whole-second
    /// timestamps to avoid stale reuse on coarse filesystems.
    pub fn save_cache_key(metadata: &Metadata) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.is_file() && metadata.ino() != 0 && metadata.ctime_nsec() != 0 {
                return Observation::of(metadata).identity();
            }
        }
        #[cfg(not(unix))]
        let _ = metadata;
        None
    }

    /// Current metadata identity of the file at `path`, for
    /// recognising an unchanged file before reading it. `None` when the
    /// platform reports no modification time. Like every identity here, this
    /// is not a content fingerprint, and a decode still checks its own read.
    pub fn observe(path: impl AsRef<Path>) -> Result<Option<Self>, ImportError> {
        let observation = Observation::of(&std::fs::metadata(path)?);
        Ok(observation.identity())
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct UnixStamp {
    device: u64,
    inode: u64,
    ctime: i64,
    ctime_nsec: i64,
}

/// Metadata observed at one instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Observation {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    stamp: UnixStamp,
}

impl Observation {
    pub(crate) fn of(metadata: &Metadata) -> Self {
        Self {
            len: metadata.len(),
            // A platform without modification times yields no identity below.
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            stamp: {
                use std::os::unix::fs::MetadataExt;
                UnixStamp {
                    device: metadata.dev(),
                    inode: metadata.ino(),
                    ctime: metadata.ctime(),
                    ctime_nsec: metadata.ctime_nsec(),
                }
            },
        }
    }

    /// The file may have been rewritten or the pathname rebound while
    /// decoding the already-read bytes. Retain the original observation.
    pub(crate) fn confirm_path(self, path: &Path) -> Result<(), ImportError> {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(ImportError::SourceChanged);
            }
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_file() || Self::of(&metadata) != self {
            return Err(ImportError::SourceChanged);
        }
        Ok(())
    }

    pub(crate) fn identity(self) -> Option<SourceFileIdentity> {
        Some(SourceFileIdentity {
            len: self.len,
            modified: self.modified?,
            #[cfg(unix)]
            stamp: self.stamp,
        })
    }
}

/// Accept only a read bracketed by identical metadata whose byte count equals
/// the observed length. Returns `None` when the platform reports no mtime.
pub(crate) fn stable_identity(
    before: Observation,
    after: Observation,
    bytes_read: usize,
) -> Result<Option<SourceFileIdentity>, ImportError> {
    let read = u64::try_from(bytes_read).map_err(|_| ImportError::SourceChanged)?;
    if before != after || read != before.len {
        return Err(ImportError::SourceChanged);
    }
    Ok(before.identity())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Limits, decode_wav_file};
    use std::time::Duration;

    fn wav(frames: usize) -> Vec<u8> {
        let data = vec![0_u8; frames * 2];
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00");
        bytes.extend_from_slice(&48_000_u32.to_le_bytes());
        bytes.extend_from_slice(&96_000_u32.to_le_bytes());
        bytes.extend_from_slice(b"\x02\x00\x10\x00data");
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&data);
        bytes
    }

    fn temp_path() -> crate::test_temp::TestTempFile {
        crate::test_temp::TestTempFile::new("hex-file-identity", ".wav")
    }

    fn identity(path: &std::path::Path) -> SourceFileIdentity {
        decode_wav_file(path, Limits::new(4096, 64))
            .expect("decode")
            .file_identity()
            .expect("platform reports modification times")
    }

    fn set_modified(path: &std::path::Path, time: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(time))
            .expect("set modification time");
    }

    #[test]
    fn completed_decode_must_still_name_the_file_that_was_read() {
        let path = temp_path();
        std::fs::write(&path, wav(4)).unwrap();
        let (_, metadata) = super::open_source(&path).unwrap();
        let before = super::Observation::of(&metadata);
        before.confirm_path(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(
            before.confirm_path(&path),
            Err(ImportError::SourceChanged)
        ));
        std::fs::write(&path, wav(8)).unwrap();
        assert!(matches!(
            before.confirm_path(&path),
            Err(ImportError::SourceChanged)
        ));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn observed_identity_matches_the_decoded_read() {
        let path = temp_path();
        std::fs::write(&path, wav(4)).expect("write fixture");
        let observed = SourceFileIdentity::observe(&path).expect("stat fixture");
        assert_eq!(observed, Some(identity(&path)));
        std::fs::remove_file(&path).expect("remove fixture");
        assert!(matches!(
            SourceFileIdentity::observe(&path),
            Err(ImportError::Io(_))
        ));
    }

    #[test]
    fn unchanged_file_has_equal_identity_and_rewrites_differ() {
        let path = temp_path();
        std::fs::write(&path, wav(4)).expect("write fixture");
        let fixed = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        set_modified(&path, fixed);
        let first = identity(&path);
        assert_eq!(first, identity(&path), "unchanged file");
        assert_eq!(
            (first.len(), first.modified()),
            (wav(4).len() as u64, fixed)
        );

        // Same length, newer modification time.
        set_modified(&path, fixed + Duration::from_secs(1));
        assert_ne!(first, identity(&path), "touched file");

        // Different length, same modification time.
        std::fs::write(&path, wav(5)).expect("rewrite fixture");
        set_modified(&path, fixed);
        let longer = identity(&path);
        assert_ne!(first, longer, "rewritten file");
        assert_eq!(longer.len(), wav(5).len() as u64);
    }

    #[test]
    fn metadata_change_across_the_read_is_refused() {
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let observed = Observation {
            len: 44,
            modified: Some(time),
            #[cfg(unix)]
            stamp: UnixStamp::default(),
        };
        assert_eq!(
            stable_identity(observed, observed, 44).expect("stable"),
            Some(SourceFileIdentity {
                len: 44,
                modified: time,
                #[cfg(unix)]
                stamp: UnixStamp::default(),
            })
        );
        let touched = Observation {
            modified: Some(time + Duration::from_secs(1)),
            ..observed
        };
        let grown = Observation {
            len: 46,
            ..observed
        };
        for (after, read) in [(touched, 44), (grown, 44), (observed, 46), (observed, 40)] {
            assert!(
                matches!(
                    stable_identity(observed, after, read),
                    Err(ImportError::SourceChanged)
                ),
                "{after:?} after reading {read} bytes"
            );
        }
        let no_mtime = Observation {
            modified: None,
            ..observed
        };
        assert_eq!(
            stable_identity(no_mtime, no_mtime, 44).expect("stable"),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn analysis_stamp_is_invariant_across_ephemeral_device_number_changes() {
        let time = SystemTime::UNIX_EPOCH + Duration::new(1_796_584_633, 649_040_700);
        let base = SourceFileIdentity {
            len: 113_685_568,
            modified: time,
            stamp: UnixStamp {
                device: 0x0100_0017,
                inode: 7_722_780,
                ctime: 1_796_584_633,
                ctime_nsec: 649_040_700,
            },
        };
        let remounted = SourceFileIdentity {
            stamp: UnixStamp {
                device: 0x0100_001b,
                ..base.stamp
            },
            ..base
        };
        // In-process identity still distinguishes different st_dev values.
        assert_ne!(base, remounted);
        // Persistent analysis stamp must stay identical across remounts/reboots.
        assert_eq!(base.analysis_stamp(), remounted.analysis_stamp());

        let diff_len = SourceFileIdentity {
            len: base.len + 1,
            ..base
        };
        let diff_mtime = SourceFileIdentity {
            modified: time + Duration::from_nanos(1),
            ..base
        };
        let diff_inode = SourceFileIdentity {
            stamp: UnixStamp {
                inode: base.stamp.inode + 1,
                ..base.stamp
            },
            ..base
        };
        let diff_ctime = SourceFileIdentity {
            stamp: UnixStamp {
                ctime: base.stamp.ctime + 1,
                ..base.stamp
            },
            ..base
        };
        let diff_ctime_nsec = SourceFileIdentity {
            stamp: UnixStamp {
                ctime_nsec: base.stamp.ctime_nsec + 1,
                ..base.stamp
            },
            ..base
        };
        for mutated in [
            diff_len,
            diff_mtime,
            diff_inode,
            diff_ctime,
            diff_ctime_nsec,
        ] {
            assert_ne!(base.analysis_stamp(), mutated.analysis_stamp());
        }
    }
}
