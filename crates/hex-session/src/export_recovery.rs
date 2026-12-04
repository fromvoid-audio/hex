//! Durable, bounded recovery reporting for undelivered export failures and
//! retained staging locations across shutdown, full/disconnected result
//! channels, and application exit (`#8093`).
//!
//! # Custody & platform limits
//! - Normal in-process export results continue to deliver directly through
//!   `Service::try_export_event` without disk writes.
//! - When an export terminates during shutdown or against a saturated or
//!   disconnected result channel (or sits unread in `export_events` when
//!   `Service` is dropped on application exit), [`ExportRecoveryJournal`]
//!   records the structured destination, retained staging/recovery paths, and
//!   original failure message both in memory and durably in a bounded atomic
//!   sidecar file (`export-recovery-notices.log`, at most 32 newest entries,
//!   512 KiB read cap).
//! - Paths are stored as raw hex-encoded OS bytes (Unix `OsStrExt::as_bytes`;
//!   UTF-8 on non-Unix platforms) so mixed-case names, Unicode directional
//!   controls, and non-UTF-8 Unix filenames round-trip truthfully without loss.
//! - Recording or clearing a recovery notice NEVER deletes, renames, or mutates
//!   the retained staging or destination file on disk; it only preserves the
//!   location and failure so the user can inspect or recover it after restart.
//! - **Platform / older-version limits**:
//!   - Older Hex builds that predate this `v1` notice file ignore it safely
//!     without touching staged WAV files.
//!   - On non-Unix platforms, non-UTF-8 `OsString` surrogates fall back to
//!     lossy UTF-8 encoding.
//!   - If the recovery directory itself is read-only or full during exit, the
//!     in-memory queue still retains the notice for callers querying
//!     `Service::take_export_recovery_notices()` without stalling shutdown.

use crate::service::ExportEvent;
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

const MAX_RECOVERY_NOTICES: usize = 32;
const MAX_JOURNAL_BYTES: usize = 512 * 1024;
const SCHEMA_TAG: &str = "v1";
const NOTICE_FILENAME: &str = "export-recovery-notices.log";
// Different session owners can share a journal. Serialize rare disk mutations
// across instances without holding a service or in-memory notice lock during I/O.
static JOURNAL_WRITER: Mutex<()> = Mutex::new(());
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Classification of an undelivered export recovery notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportRecoveryKind {
    StagingRetained,
    IncompleteDestination,
    PublicationConflict,
    PublishedButNotDurable,
    PublishedNotificationFailed,
    ExportFailed,
}

impl ExportRecoveryKind {
    fn as_tag(self) -> &'static str {
        match self {
            Self::StagingRetained => "staging_retained",
            Self::IncompleteDestination => "incomplete_destination",
            Self::PublicationConflict => "publication_conflict",
            Self::PublishedButNotDurable => "published_not_durable",
            Self::PublishedNotificationFailed => "published_notification_failed",
            Self::ExportFailed => "export_failed",
        }
    }

    fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "staging_retained" => Some(Self::StagingRetained),
            "incomplete_destination" => Some(Self::IncompleteDestination),
            "publication_conflict" => Some(Self::PublicationConflict),
            "published_not_durable" => Some(Self::PublishedButNotDurable),
            "published_notification_failed" => Some(Self::PublishedNotificationFailed),
            "export_failed" => Some(Self::ExportFailed),
            _ => None,
        }
    }
}

/// Structured durable record of an export whose result could not reach the live
/// UI consumer before shutdown/disconnect, preserving exact staging/recovery
/// paths and original failure text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportRecoveryNotice {
    pub revision: u64,
    pub kind: ExportRecoveryKind,
    pub destination_path: PathBuf,
    pub staging_path: Option<PathBuf>,
    pub recovery_path: Option<PathBuf>,
    pub message: String,
}

impl ExportRecoveryNotice {
    /// Extract a structured recovery notice from an undelivered [`ExportEvent`].
    /// Returns `None` only for clean successful exports with no retained
    /// previous-file recovery path.
    pub fn from_export_event(event: &ExportEvent) -> Option<Self> {
        match &event.result {
            Ok(report) => {
                if report.recovery_path.is_none() && report.retained_stage.is_none() {
                    return None;
                }
                let mut msg = format!(
                    "export published at {}",
                    hex_storage::text::verbatim(report.path.display())
                );
                if let Some(recovery) = &report.recovery_path {
                    msg.push_str(&format!(
                        "; previous file retained at {}",
                        hex_storage::text::verbatim(recovery.display())
                    ));
                }
                if let Some(stage) = &report.retained_stage {
                    msg.push_str(&format!(
                        "; inspect the staging path at {} before removing anything",
                        hex_storage::text::verbatim(stage.display())
                    ));
                }
                Some(Self {
                    revision: event.revision,
                    kind: ExportRecoveryKind::PublishedNotificationFailed,
                    destination_path: report.path.clone(),
                    staging_path: report.retained_stage.clone(),
                    recovery_path: report.recovery_path.clone(),
                    message: msg,
                })
            }
            Err(failure) => {
                if let Some(source) = failure.source_error() {
                    let (kind, destination_path, staging_path, recovery_path) = match source {
                        hex_export::ExportError::StagingRetained { path, .. } => (
                            ExportRecoveryKind::StagingRetained,
                            event.path.clone(),
                            Some(path.clone()),
                            None,
                        ),
                        hex_export::ExportError::IncompleteDestination { path, .. } => (
                            ExportRecoveryKind::IncompleteDestination,
                            path.clone(),
                            Some(path.clone()),
                            None,
                        ),
                        hex_export::ExportError::PublicationConflict {
                            path,
                            recovery_path,
                        } => (
                            ExportRecoveryKind::PublicationConflict,
                            path.clone(),
                            None,
                            Some(recovery_path.clone()),
                        ),
                        hex_export::ExportError::PublishedButNotDurable {
                            path,
                            recovery_path,
                            retained_stage,
                            ..
                        } => (
                            ExportRecoveryKind::PublishedButNotDurable,
                            path.clone(),
                            retained_stage.clone(),
                            recovery_path.clone(),
                        ),
                        _ => (
                            ExportRecoveryKind::ExportFailed,
                            event.path.clone(),
                            None,
                            None,
                        ),
                    };
                    Some(Self {
                        revision: event.revision,
                        kind,
                        destination_path,
                        staging_path,
                        recovery_path,
                        message: failure.message().to_owned(),
                    })
                } else if let Some(report) = failure.published_report() {
                    Some(Self {
                        revision: event.revision,
                        kind: ExportRecoveryKind::PublishedNotificationFailed,
                        destination_path: report.path.clone(),
                        staging_path: report.retained_stage.clone(),
                        recovery_path: report.recovery_path.clone(),
                        message: failure.message().to_owned(),
                    })
                } else {
                    Some(Self {
                        revision: event.revision,
                        kind: ExportRecoveryKind::ExportFailed,
                        destination_path: event.path.clone(),
                        staging_path: None,
                        recovery_path: None,
                        message: failure.message().to_owned(),
                    })
                }
            }
        }
    }

    fn encoded_len(&self) -> usize {
        fn path_len(path: &Path) -> usize {
            #[cfg(unix)]
            let len = path.as_os_str().len();
            #[cfg(not(unix))]
            let len = path.to_string_lossy().len();
            len.saturating_mul(2)
        }
        // Six separators and a newline. Missing paths use one dash.
        let digits = self.revision.checked_ilog10().unwrap_or(0) as usize + 1;
        (SCHEMA_TAG.len() + digits + self.kind.as_tag().len() + 7)
            .saturating_add(path_len(&self.destination_path))
            .saturating_add(self.staging_path.as_deref().map_or(1, path_len))
            .saturating_add(self.recovery_path.as_deref().map_or(1, path_len))
            .saturating_add(self.message.len().saturating_mul(2))
    }

    fn encode_line(&self, out: &mut String) {
        use std::fmt::Write as _;
        write!(
            out,
            "{SCHEMA_TAG}\t{}\t{}",
            self.revision,
            self.kind.as_tag()
        )
        .expect("formatting into a String is infallible");
        for field in [
            Some(self.destination_path.as_path()),
            self.staging_path.as_deref(),
            self.recovery_path.as_deref(),
        ] {
            out.push('\t');
            if let Some(path) = field {
                encode_path_hex(path, out);
            } else {
                out.push('-');
            }
        }
        out.push('\t');
        encode_hex(self.message.as_bytes(), out);
        out.push('\n');
    }

    fn decode_line(line: &str) -> Result<Self, String> {
        let mut parts = line.split('\t');
        let Some(version) = parts.next() else {
            return Err("empty export recovery record".into());
        };
        if version != SCHEMA_TAG {
            return Err(format!("unsupported export recovery schema: {version}"));
        }
        let revision = parts
            .next()
            .ok_or("missing revision")?
            .parse::<u64>()
            .map_err(|_| "invalid revision")?;
        let kind_tag = parts.next().ok_or("missing recovery kind")?;
        let kind = ExportRecoveryKind::from_tag(kind_tag)
            .ok_or_else(|| format!("unknown recovery kind: {kind_tag}"))?;
        let dest_hex = parts.next().ok_or("missing destination path")?;
        let stage_hex = parts.next().ok_or("missing staging path")?;
        let recovery_hex = parts.next().ok_or("missing recovery path")?;
        let message_hex = parts.next().ok_or("missing failure message")?;
        if parts.next().is_some() {
            return Err("unexpected trailing export recovery field".into());
        }
        let destination_path = decode_path_hex(dest_hex)?;
        let staging_path = if stage_hex == "-" {
            None
        } else {
            Some(decode_path_hex(stage_hex)?)
        };
        let recovery_path = if recovery_hex == "-" {
            None
        } else {
            Some(decode_path_hex(recovery_hex)?)
        };
        let message_bytes = decode_hex(message_hex)?;
        let message =
            String::from_utf8(message_bytes).map_err(|_| "invalid utf-8 in recovery message")?;
        Ok(Self {
            revision,
            kind,
            destination_path,
            staging_path,
            recovery_path,
            message,
        })
    }
}

/// Bounded in-memory and optional durable store for undelivered export
/// recovery notices across shutdown and application exit.
pub struct ExportRecoveryJournal {
    path: Mutex<Option<PathBuf>>,
    in_memory: Mutex<Vec<ExportRecoveryNotice>>,
    last_durable_error: Mutex<Option<String>>,
}

impl ExportRecoveryJournal {
    pub fn new(path: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            path: Mutex::new(path),
            in_memory: Mutex::new(Vec::new()),
            last_durable_error: Mutex::new(None),
        })
    }

    /// Derive the default durable export-recovery notice path beside a session
    /// recovery slot (e.g. `<recovery_dir>/export-recovery-notices.log`).
    pub fn default_path_for_recovery_slot(slot: &Path) -> Option<PathBuf> {
        slot.parent().map(|parent| parent.join(NOTICE_FILENAME))
    }

    /// Configure or replace the durable file path used when recording future
    /// undelivered export events.
    pub fn set_path(&self, path: Option<PathBuf>) {
        let mut slot = self
            .path
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = path;
    }

    pub(crate) fn path(&self) -> Option<PathBuf> {
        self.path
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Record an undelivered [`ExportEvent`] in memory and, when a durable path
    /// is configured, atomically append it to the bounded notice file.
    /// Never blocks on channels and never deletes/modifies any staged export file.
    pub fn record_event(&self, event: &ExportEvent) -> Option<ExportRecoveryNotice> {
        let notice = ExportRecoveryNotice::from_export_event(event)?;
        {
            let mut entries = self
                .in_memory
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !entries.contains(&notice) {
                entries.push(notice.clone());
                if entries.len() > MAX_RECOVERY_NOTICES {
                    let excess = entries.len() - MAX_RECOVERY_NOTICES;
                    entries.drain(..excess);
                }
            }
        }
        if let Some(path) = self.path() {
            match append_notice_durable(&path, &notice) {
                Ok(()) => {
                    *self
                        .last_durable_error
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                }
                Err(error) => {
                    eprintln!(
                        "hex-session: failed to persist export recovery notice to {}: {error}",
                        path.display()
                    );
                    *self
                        .last_durable_error
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some(error.to_string());
                }
            }
        }
        Some(notice)
    }

    /// Inspect the most recent durable persistence failure without clearing it.
    pub fn last_durable_error(&self) -> Option<String> {
        self.last_durable_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Take and clear the most recent durable persistence failure, if any.
    pub fn take_durable_error(&self) -> Option<String> {
        self.last_durable_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Drain notices captured in memory by this journal instance.
    pub fn take_notices(&self) -> Vec<ExportRecoveryNotice> {
        let mut entries = self
            .in_memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *entries)
    }

    /// Load persisted export recovery notices from `path`. Returns an empty
    /// list when the file does not exist; refuses symbolic links and oversized
    /// or non-regular files.
    pub fn load_notices(path: &Path) -> Result<Vec<ExportRecoveryNotice>, String> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("could not inspect export recovery log: {error}")),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err("export recovery log must be a regular file, not a symbolic link".into());
        }
        if metadata.len() > MAX_JOURNAL_BYTES as u64 {
            return Err("export recovery log exceeds the 512 kib safety bound".into());
        }
        let file = File::open(path).map_err(|error| error.to_string())?;
        let mut raw = Vec::new();
        file.take(MAX_JOURNAL_BYTES as u64 + 1)
            .read_to_end(&mut raw)
            .map_err(|error| error.to_string())?;
        if raw.len() > MAX_JOURNAL_BYTES {
            return Err("export recovery log exceeds the 512 kib safety bound".into());
        }
        let text = String::from_utf8(raw)
            .map_err(|_| "export recovery log contains invalid utf-8".to_owned())?;
        let mut notices = Vec::new();
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if notices.len() == MAX_RECOVERY_NOTICES {
                return Err("too many export recovery notices".into());
            }
            notices.push(ExportRecoveryNotice::decode_line(line)?);
        }
        Ok(notices)
    }

    /// Explicitly dismiss one matching notice after user inspection without
    /// modifying or deleting any staged export file on disk.
    pub fn clear_notice(
        path: &Path,
        revision: u64,
        staging_path: Option<&Path>,
    ) -> Result<bool, String> {
        let _writer = JOURNAL_WRITER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut notices = Self::load_notices(path)?;
        let before = notices.len();
        notices.retain(|item| {
            !(item.revision == revision && item.staging_path.as_deref() == staging_path)
        });
        if notices.len() == before {
            return Ok(false);
        }
        if before - notices.len() != 1 {
            return Err("multiple export recovery notices match this dismissal".into());
        }
        write_notices_atomic(path, &notices).map_err(|error| error.to_string())?;
        Ok(true)
    }
}

fn append_notice_durable(path: &Path, notice: &ExportRecoveryNotice) -> io::Result<()> {
    let _writer = JOURNAL_WRITER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut existing = match ExportRecoveryJournal::load_notices(path) {
        Ok(entries) => entries,
        Err(_) => return Err(io::Error::other("refusing invalid export recovery log")),
    };
    if existing.contains(notice) {
        return Ok(());
    }
    existing.push(notice.clone());
    write_notices_atomic(path, &existing)
}

fn write_notices_atomic(path: &Path, notices: &[ExportRecoveryNotice]) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to overwrite non-regular or symlink export recovery log",
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut bytes = 0;
    let mut first = notices.len();
    for notice in notices.iter().rev().take(MAX_RECOVERY_NOTICES) {
        let len = notice.encoded_len();
        if len > MAX_JOURNAL_BYTES - bytes {
            if first == notices.len() {
                return Err(io::Error::other(
                    "export recovery notice exceeds the journal byte limit",
                ));
            }
            break;
        }
        bytes += len;
        first -= 1;
    }
    let mut encoded = String::with_capacity(bytes);
    for notice in &notices[first..] {
        notice.encode_line(&mut encoded);
    }
    if encoded.len() != bytes {
        return Err(io::Error::other("invalid export recovery record size"));
    }
    fs::create_dir_all(parent)?;
    let mut temp = None;
    for _ in 0..32 {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".hex-export-recovery-{}-{id}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => {
                temp = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let (temp_path, mut file) = temp.ok_or_else(|| {
        io::Error::other("could not reserve temporary export recovery journal file")
    })?;
    let write_res = file
        .write_all(encoded.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    #[cfg(unix)]
    {
        let _ = File::open(parent).and_then(|dir| dir.sync_all());
    }
    Ok(())
}

fn encode_path_hex(path: &Path, out: &mut String) {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        encode_hex(path.as_os_str().as_bytes(), out)
    }
    #[cfg(not(unix))]
    {
        encode_hex(path.to_string_lossy().as_bytes(), out)
    }
}

fn decode_path_hex(hex: &str) -> Result<PathBuf, String> {
    let bytes = decode_hex(hex)?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        let text = String::from_utf8(bytes).map_err(|_| "invalid utf-8 in recovery path")?;
        Ok(PathBuf::from(OsString::from(text)))
    }
}

fn encode_hex(bytes: &[u8], out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
}

fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err("odd-length hex string in export recovery record".into());
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let raw = text.as_bytes();
    for pair in raw.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err("invalid hex digit in export recovery record".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export_error::ExportFailure;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "hex-export-recovery-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir(&path).expect("test dir");
            Self(path)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn notice_encoding_matches_v1_bytes_without_growing_scratch() {
        let notice = ExportRecoveryNotice {
            revision: 12,
            kind: ExportRecoveryKind::ExportFailed,
            destination_path: "Ab".into(),
            staging_path: None,
            recovery_path: Some("c".into()),
            message: "é\n".into(),
        };
        let expected = "v1\t12\texport_failed\t4162\t-\t63\tc3a90a\n";
        let mut out = String::with_capacity(notice.encoded_len());
        let capacity = out.capacity();
        notice.encode_line(&mut out);
        assert_eq!(out, expected);
        assert_eq!(notice.encoded_len(), out.len());
        assert_eq!(out.capacity(), capacity);
    }

    #[test]
    fn concurrent_journals_keep_distinct_failures_with_the_same_revision() {
        let dir = Dir::new();
        let path = dir.0.join("notices");
        let gate = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for index in 0..4 {
                let path = &path;
                let gate = &gate;
                scope.spawn(move || {
                    let notice = ExportRecoveryNotice {
                        revision: 7,
                        kind: ExportRecoveryKind::ExportFailed,
                        destination_path: format!("{index}.wav").into(),
                        staging_path: None,
                        recovery_path: None,
                        message: "write failed".into(),
                    };
                    gate.wait();
                    append_notice_durable(path, &notice).unwrap();
                });
            }
        });
        let before = ExportRecoveryJournal::load_notices(&path).unwrap();
        assert_eq!(before.len(), 4);
        assert!(ExportRecoveryJournal::clear_notice(&path, 7, None).is_err());
        assert_eq!(ExportRecoveryJournal::load_notices(&path).unwrap(), before);
    }

    #[test]
    fn byte_limit_keeps_whole_newest_notices_and_rejects_an_oversized_append() {
        let dir = Dir::new();
        let path = dir.0.join("notices");
        let mut notice = ExportRecoveryNotice {
            revision: 0,
            kind: ExportRecoveryKind::StagingRetained,
            destination_path: "out".into(),
            staging_path: Some("stage".into()),
            recovery_path: None,
            message: "a".repeat(MAX_JOURNAL_BYTES / 5),
        };
        for revision in [0, 9, u64::MAX] {
            notice.revision = revision;
            append_notice_durable(&path, &notice).unwrap();
        }
        let entries = ExportRecoveryJournal::load_notices(&path).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].revision, 9);
        assert_eq!(entries[1], notice);
        notice.message = "z".repeat(MAX_JOURNAL_BYTES / 2);
        assert!(append_notice_durable(&path, &notice).is_err());
        assert_eq!(ExportRecoveryJournal::load_notices(&path).unwrap(), entries);
    }

    #[test]
    fn durable_journal_preserves_raw_unix_paths_bounds_entries_and_refuses_symlinks() {
        let dir = Dir::new();
        let journal_path = dir.0.join("export-recovery-notices.log");
        let journal = ExportRecoveryJournal::new(Some(journal_path.clone()));

        #[cfg(unix)]
        let stage = {
            use std::os::unix::ffi::OsStringExt;
            PathBuf::from(OsString::from_vec(b"/MixedCase/Stage-\xff.wav".to_vec()))
        };
        #[cfg(not(unix))]
        let stage = PathBuf::from("/MixedCase/Stage.wav");

        let event = ExportEvent {
            revision: 7,
            path: PathBuf::from("/MixedCase/Target.WAV"),
            result: Err(ExportFailure::from(
                hex_export::ExportError::StagingRetained {
                    path: stage.clone(),
                    cause: Box::new(hex_export::ExportError::Cancelled),
                },
            )),
        };
        let recorded = journal
            .record_event(&event)
            .expect("staging retained yields notice");
        assert_eq!(recorded.kind, ExportRecoveryKind::StagingRetained);
        assert_eq!(recorded.staging_path.as_deref(), Some(stage.as_path()));
        assert!(recorded.message.contains("export cancelled"));

        // Reloading from disk recovers exact path bytes and failure message.
        let loaded = ExportRecoveryJournal::load_notices(&journal_path).expect("reload");
        assert_eq!(loaded, vec![recorded.clone()]);

        // Duplicate recording is idempotent.
        journal.record_event(&event);
        assert_eq!(
            ExportRecoveryJournal::load_notices(&journal_path)
                .expect("dedup")
                .len(),
            1
        );

        // Bounding keeps at most MAX_RECOVERY_NOTICES newest entries.
        for rev in 10..55 {
            let e = ExportEvent {
                revision: rev,
                path: PathBuf::from(format!("/tmp/out-{rev}.wav")),
                result: Err(ExportFailure::from(
                    hex_export::ExportError::StagingRetained {
                        path: PathBuf::from(format!("/tmp/.hex-export-{rev}.wav")),
                        cause: Box::new(hex_export::ExportError::Cancelled),
                    },
                )),
            };
            journal.record_event(&e);
        }
        let bounded = ExportRecoveryJournal::load_notices(&journal_path).expect("bounded");
        assert_eq!(bounded.len(), MAX_RECOVERY_NOTICES);
        assert_eq!(bounded.last().unwrap().revision, 54);

        // Explicit dismissal removes only the target notice without touching files.
        let fake_stage = dir.0.join(".hex-export-54.wav");
        fs::write(&fake_stage, b"staged audio").unwrap();
        assert!(
            ExportRecoveryJournal::clear_notice(
                &journal_path,
                54,
                Some(Path::new("/tmp/.hex-export-54.wav"))
            )
            .expect("clear")
        );
        assert_eq!(fs::read(&fake_stage).unwrap(), b"staged audio");

        // Symlink log path is refused and surfaces the durable write failure.
        #[cfg(unix)]
        {
            let target = dir.0.join("victim.txt");
            fs::write(&target, b"keep me").unwrap();
            let link = dir.0.join("symlink.log");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(ExportRecoveryJournal::load_notices(&link).is_err());
            let symlink_journal = ExportRecoveryJournal::new(Some(link));
            assert!(symlink_journal.record_event(&event).is_some());
            assert_eq!(fs::read(&target).unwrap(), b"keep me");
            let surfaced = symlink_journal
                .take_durable_error()
                .expect("durable write error must be surfaced instead of dropped");
            assert!(
                surfaced.contains("refusing invalid export recovery log"),
                "unexpected durable error: {surfaced}"
            );
            assert!(symlink_journal.last_durable_error().is_none());
            // In-memory retention still preserves the notice for the live session.
            assert_eq!(symlink_journal.take_notices().len(), 1);
        }
    }
}
