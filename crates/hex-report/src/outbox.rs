//! Atomic offline outbox for pending issue reports keyed by UUID `request_id`.

use crate::{
    model::{IntakeReceipt, MAX_REPORT_PAYLOAD_BYTES, ReportEnvelope},
    transport::ReportTransport,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_RETRY_ATTEMPTS: u32 = 10;
pub const MAX_OUTBOX_ITEMS: usize = 64;
pub const MAX_OUTBOX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const OUTBOX_SCHEMA: u32 = 1;
const MAX_OUTBOX_FILE_BYTES: u64 = 6 * 1024 * 1024;

/// Persisted on-disk outbox item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxItem {
    pub schema: u32,
    pub envelope: ReportEnvelope,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub created_at_unix_secs: u64,
    pub last_attempt_unix_secs: Option<u64>,
}

/// Summary of one `flush_pending` pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlushReport {
    pub succeeded: Vec<IntakeReceipt>,
    pub failed: Vec<(String, String)>,
    pub skipped_exhausted: usize,
}

/// Default outbox directory (`~/Library/Application Support/hex/report-outbox` on macOS).
pub fn default_outbox_dir() -> Result<PathBuf, String> {
    hex_diagnostics::paths::app_state_dir().map(|dir| dir.join("report-outbox"))
}

/// Atomic directory-backed report outbox.
#[derive(Clone, Debug)]
pub struct ReportOutbox {
    root: PathBuf,
    max_items: usize,
    max_total_bytes: u64,
}

impl ReportOutbox {
    pub fn new(root: PathBuf) -> Self {
        Self::with_limits(root, MAX_OUTBOX_ITEMS, MAX_OUTBOX_TOTAL_BYTES)
    }

    pub fn with_limits(root: PathBuf, max_items: usize, max_total_bytes: u64) -> Self {
        Self {
            root,
            max_items,
            max_total_bytes,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Persist a report envelope atomically as `<request_id>.json`.
    pub fn enqueue(&self, envelope: &ReportEnvelope) -> io::Result<PathBuf> {
        validate_request_id(&envelope.request_id)?;
        ensure_private_dir(&self.root)?;
        let item = OutboxItem {
            schema: OUTBOX_SCHEMA,
            envelope: envelope.clone(),
            attempts: 0,
            last_error: None,
            created_at_unix_secs: now_unix_secs(),
            last_attempt_unix_secs: None,
        };
        let target = self.item_path(&envelope.request_id);
        let bytes = serde_json::to_vec(&item)?;
        // The compact outbox wrapper includes the entire wire envelope.
        // Only borderline items need a second encoding to measure it exactly.
        if bytes.len() > MAX_REPORT_PAYLOAD_BYTES {
            envelope
                .to_wire_json()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        }
        self.check_outbox_capacity(&target, bytes.len() as u64)?;
        atomic_write(&target, &bytes)?;
        Ok(target)
    }

    fn check_outbox_capacity(&self, target: &Path, incoming_bytes: u64) -> io::Result<()> {
        let mut other_items: usize = 0;
        let mut other_bytes: u64 = 0;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            if path == target || path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if let Ok(meta) = fs::symlink_metadata(&path)
                && meta.is_file()
            {
                other_items = other_items.saturating_add(1);
                other_bytes = other_bytes.saturating_add(meta.len());
            }
        }
        if other_items >= self.max_items {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                format!("report outbox limit of {} items reached", self.max_items),
            ));
        }
        if other_bytes.saturating_add(incoming_bytes) > self.max_total_bytes {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                format!(
                    "report outbox byte limit of {} bytes reached",
                    self.max_total_bytes
                ),
            ));
        }
        Ok(())
    }

    /// Read valid pending outbox items sorted oldest-first, strictly bounded by
    /// `max_items` and `max_total_bytes` so stray or accumulated files cannot
    /// trigger unbounded disk-to-RAM reads.
    pub fn list_pending(&self) -> io::Result<Vec<OutboxItem>> {
        if self.max_items == 0 || self.max_total_bytes == 0 {
            return Ok(Vec::new());
        }
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut items = Vec::new();
        let mut total_bytes = 0_u64;
        for entry in entries {
            if items.len() >= self.max_items || total_bytes >= self.max_total_bytes {
                break;
            }
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if validate_request_id(stem).is_err() {
                continue;
            }
            let remaining_bytes = self.max_total_bytes.saturating_sub(total_bytes);
            if let Ok((item, bytes_read)) = read_pending_item_bounded(&path, remaining_bytes) {
                total_bytes = total_bytes.saturating_add(bytes_read);
                items.push(item);
            }
        }
        items.sort_by_key(|item| (item.created_at_unix_secs, item.envelope.request_id.clone()));
        Ok(items)
    }

    /// Remove an outbox item by `request_id` if present.
    pub fn remove(&self, request_id: &str) -> io::Result<()> {
        validate_request_id(request_id)?;
        let path = self.item_path(request_id);
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Record a failed direct submission by reading only its matching on-disk item.
    pub fn record_failure(&self, request_id: &str, error: &str) -> io::Result<()> {
        validate_request_id(request_id)?;
        let item = read_pending_item(&self.item_path(request_id))?;
        self.write_failure(item, error)
    }

    fn write_failure(&self, mut item: OutboxItem, error: &str) -> io::Result<()> {
        item.attempts = item.attempts.saturating_add(1);
        item.last_error = Some(error.chars().take(512).collect());
        item.last_attempt_unix_secs = Some(now_unix_secs());
        let target = self.item_path(&item.envelope.request_id);
        atomic_write(&target, &serde_json::to_vec(&item)?)
    }

    /// Flush all eligible pending items idempotently via `transport`.
    /// Removes succeeded items and preserves failed items with updated retry counts.
    pub fn flush_pending(&self, transport: &dyn ReportTransport) -> io::Result<FlushReport> {
        let pending = self.list_pending()?;
        let mut report = FlushReport::default();
        for item in pending {
            if item.attempts >= MAX_RETRY_ATTEMPTS {
                report.skipped_exhausted = report.skipped_exhausted.saturating_add(1);
                continue;
            }
            match transport.submit(&item.envelope) {
                Ok(receipt) => {
                    self.remove(&item.envelope.request_id)?;
                    report.succeeded.push(receipt);
                }
                Err(error) => {
                    let message = error.to_string();
                    let request_id = item.envelope.request_id.clone();
                    self.write_failure(item, &message).map_err(|write_err| {
                        io::Error::new(
                            write_err.kind(),
                            format!(
                                "could not persist failure state for {request_id}: {write_err}"
                            ),
                        )
                    })?;
                    report.failed.push((request_id, message));
                }
            }
        }
        Ok(report)
    }

    fn item_path(&self, request_id: &str) -> PathBuf {
        self.root.join(format!("{request_id}.json"))
    }
}

fn open_regular_no_follow(path: &Path) -> io::Result<fs::File> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::{
            fs::{Mode, OFlags, open},
            io::Errno,
        };
        match open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(fd) => Ok(fs::File::from(fd)),
            Err(Errno::LOOP) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "outbox item must not be a symlink",
            )),
            Err(error) => Err(io::Error::from(error)),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid outbox file",
            ));
        }
        fs::File::open(path)
    }
}

fn read_pending_item(path: &Path) -> io::Result<OutboxItem> {
    read_pending_item_bounded(path, MAX_OUTBOX_FILE_BYTES).map(|(item, _)| item)
}

fn read_pending_item_bounded(path: &Path, max_bytes: u64) -> io::Result<(OutboxItem, u64)> {
    let limit = MAX_OUTBOX_FILE_BYTES.min(max_bytes);
    let file = open_regular_no_follow(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid outbox file",
        ));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "outbox file exceeds size limit",
        ));
    }
    let item: OutboxItem = serde_json::from_slice(&bytes)?;
    validate_request_id(&item.envelope.request_id)?;
    if item.schema != OUTBOX_SCHEMA
        || path.file_stem().and_then(|stem| stem.to_str())
            != Some(item.envelope.request_id.as_str())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid outbox record",
        ));
    }
    Ok((item, bytes.len() as u64))
}

fn validate_request_id(request_id: &str) -> io::Result<()> {
    if request_id.is_empty()
        || request_id.len() > 64
        || !request_id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid report request_id",
        ));
    }
    Ok(())
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn sync_parent_directory(parent: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{Mode, OFlags, open};
        let fd = open(
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        let dir = fs::File::from(fd);
        dir.sync_all()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = parent;
        Ok(())
    }
}

fn reject_symlink_target(target: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "outbox target must not be a symlink",
        ));
    }
    Ok(())
}

fn atomic_write(target: &Path, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() as u64 > MAX_OUTBOX_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "report exceeds outbox file size limit",
        ));
    }
    reject_symlink_target(target)?;
    let file_name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid outbox target"))?;
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid outbox target"))?;
    ensure_private_dir(parent)?;
    // Canonicalize the parent directory before staging so legitimate symlinked
    // parent directories resolve to a real directory whose `O_DIRECTORY | O_NOFOLLOW`
    // fsync succeeds, while symlinked leaf targets remain rejected.
    let canonical_parent = fs::canonicalize(parent)?;
    let canonical_target = canonical_parent.join(file_name);
    reject_symlink_target(&canonical_target)?;
    let mut stage = tempfile::NamedTempFile::new_in(&canonical_parent)?;
    stage.write_all(bytes)?;
    stage.as_file().sync_all()?;
    reject_symlink_target(&canonical_target)?;
    stage
        .persist(&canonical_target)
        .map_err(|error| error.error)?;
    sync_parent_directory(&canonical_parent)?;
    Ok(())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{ReportKind, RuntimeSnapshot},
        test_temp::TestTempDir,
        transport::TransportError,
    };

    fn temp_outbox() -> (TestTempDir, ReportOutbox) {
        let dir = TestTempDir::new("hex-report-outbox");
        let outbox = ReportOutbox::new(dir.path().to_path_buf());
        (dir, outbox)
    }

    struct StubTransport {
        fail_id: Option<String>,
    }

    impl ReportTransport for StubTransport {
        fn submit(&self, envelope: &ReportEnvelope) -> Result<IntakeReceipt, TransportError> {
            if self.fail_id.as_deref() == Some(envelope.request_id.as_str()) {
                return Err(TransportError::Network("offline".into()));
            }
            Ok(IntakeReceipt {
                report_id: 7,
                project_id: envelope.project_id,
                request_id: envelope.request_id.clone(),
                status: "new".into(),
                deduplicated: false,
            })
        }
    }

    #[test]
    fn exact_intake_limit_is_replayable_and_oversized_replacement_preserves_it() {
        let (_dir, outbox) = temp_outbox();
        let mut envelope = ReportEnvelope::new(
            2,
            ReportKind::Bug,
            String::new(),
            RuntimeSnapshot::default(),
            None,
        );
        let overhead = envelope.to_wire_json().unwrap().len();
        envelope.user_summary = "a".repeat(crate::MAX_REPORT_PAYLOAD_BYTES - overhead);
        let path = outbox.enqueue(&envelope).unwrap();
        let original = fs::read(&path).unwrap();
        assert_eq!(outbox.list_pending().unwrap()[0].envelope, envelope);

        envelope.user_summary.push('b');
        let error = outbox.enqueue(&envelope).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("exceeds"));
        assert_eq!(fs::read(path).unwrap(), original);
    }

    #[test]
    fn failed_publication_keeps_existing_files_and_cleans_up_its_staging_file() {
        let (dir, outbox) = temp_outbox();
        let envelope = ReportEnvelope::new(
            2,
            ReportKind::Bug,
            "queued report".into(),
            RuntimeSnapshot::default(),
            None,
        );
        let target = outbox.item_path(&envelope.request_id);
        fs::create_dir(&target).unwrap();
        let existing = target.join("existing");
        fs::write(&existing, b"preserve").unwrap();

        assert!(outbox.enqueue(&envelope).is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"preserve");
        let files: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(
            files.as_slice(),
            std::slice::from_ref(&target),
            "failed publication left staging data"
        );

        // Move the obstruction aside to allow a retry without deleting its data.
        let saved = dir.path().join("existing-directory");
        fs::rename(&target, &saved).unwrap();
        assert_eq!(outbox.enqueue(&envelope).unwrap(), target);
        assert_eq!(outbox.list_pending().unwrap()[0].envelope, envelope);
        assert_eq!(fs::read(saved.join("existing")).unwrap(), b"preserve");
    }

    #[test]
    fn enqueues_atomically_flushes_succeeded_and_tracks_failed_retries() {
        let (_dir, outbox) = temp_outbox();
        let env1 = ReportEnvelope::with_request_id(
            "11111111-1111-4111-8111-111111111111".into(),
            2,
            ReportKind::Bug,
            "first".into(),
            RuntimeSnapshot::default(),
            None,
        );
        let env2 = ReportEnvelope::with_request_id(
            "22222222-2222-4222-8222-222222222222".into(),
            2,
            ReportKind::Feature,
            "second".into(),
            RuntimeSnapshot::default(),
            None,
        );
        outbox.enqueue(&env1).unwrap();
        outbox.enqueue(&env2).unwrap();
        assert_eq!(outbox.list_pending().unwrap().len(), 2);

        let transport = StubTransport {
            fail_id: Some(env2.request_id.clone()),
        };
        let first_pass = outbox.flush_pending(&transport).unwrap();
        assert_eq!(first_pass.succeeded.len(), 1);
        assert_eq!(first_pass.succeeded[0].request_id, env1.request_id);
        assert_eq!(first_pass.failed.len(), 1);
        assert_eq!(first_pass.failed[0].0, env2.request_id);

        let remaining = outbox.list_pending().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].envelope.request_id, env2.request_id);
        assert_eq!(remaining[0].attempts, 1);
        assert!(
            remaining[0]
                .last_error
                .as_deref()
                .unwrap()
                .contains("offline")
        );

        // Second pass with healthy transport clears remaining item
        let healthy = StubTransport { fail_id: None };
        let second_pass = outbox.flush_pending(&healthy).unwrap();
        assert_eq!(second_pass.succeeded.len(), 1);
        assert!(outbox.list_pending().unwrap().is_empty());
    }

    #[test]
    fn direct_failure_updates_the_matching_record_and_preserves_invalid_files() {
        let (dir, outbox) = temp_outbox();
        let envelope = ReportEnvelope::new(
            2,
            ReportKind::Bug,
            "first".into(),
            RuntimeSnapshot::default(),
            None,
        );
        let canonical = outbox.enqueue(&envelope).unwrap();
        let original = fs::read(&canonical).unwrap();
        let other_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        let other = dir.path().join(format!("{other_id}.json"));
        assert_eq!(
            outbox
                .record_failure(other_id, "missing")
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert!(!other.exists());
        fs::write(&other, &original).unwrap();
        assert!(outbox.record_failure(other_id, "wrong file").is_err());
        assert_eq!(fs::read(&canonical).unwrap(), original);

        outbox
            .record_failure(&envelope.request_id, "first attempt")
            .unwrap();
        outbox
            .record_failure(&envelope.request_id, "second attempt")
            .unwrap();
        let pending = outbox.list_pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].envelope, envelope);
        assert_eq!(pending[0].attempts, 2);
        assert_eq!(pending[0].last_error.as_deref(), Some("second attempt"));
        assert_eq!(fs::read(&other).unwrap(), original);

        fs::write(&other, b"unfinished").unwrap();
        assert!(outbox.record_failure(other_id, "malformed").is_err());
        assert_eq!(fs::read(&other).unwrap(), b"unfinished");
    }

    #[test]
    fn replay_leaves_a_misnamed_copy_alone_and_sends_the_canonical_item_once() {
        let (dir, outbox) = temp_outbox();
        let envelope = ReportEnvelope::with_request_id(
            "11111111-1111-4111-8111-111111111111".into(),
            2,
            ReportKind::Bug,
            "queued report".into(),
            RuntimeSnapshot::default(),
            None,
        );
        let canonical = outbox.enqueue(&envelope).unwrap();
        let bytes = fs::read(&canonical).unwrap();
        let misnamed = dir.path().join("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee.json");
        fs::write(&misnamed, &bytes).unwrap();

        let transport = StubTransport { fail_id: None };
        let first = outbox.flush_pending(&transport).unwrap();
        assert_eq!(first.succeeded.len(), 1);
        assert_eq!(first.succeeded[0].request_id, envelope.request_id);
        assert!(!canonical.exists());
        assert!(
            outbox
                .flush_pending(&transport)
                .unwrap()
                .succeeded
                .is_empty()
        );
        assert_eq!(fs::read(misnamed).unwrap(), bytes);
    }

    #[test]
    fn rejects_path_traversal_request_ids() {
        let (_dir, outbox) = temp_outbox();
        let bad = ReportEnvelope::with_request_id(
            "../escape".into(),
            2,
            ReportKind::Bug,
            "bad".into(),
            RuntimeSnapshot::default(),
            None,
        );
        assert!(outbox.enqueue(&bad).is_err());
    }

    #[test]
    fn enqueue_enforces_item_count_and_total_byte_caps() {
        let dir = TestTempDir::new("hex-report-outbox-caps");
        let env1 = ReportEnvelope::with_request_id(
            "11111111-1111-4111-8111-111111111111".into(),
            2,
            ReportKind::Bug,
            "first".into(),
            RuntimeSnapshot::default(),
            None,
        );
        let env2 = ReportEnvelope::with_request_id(
            "22222222-2222-4222-8222-222222222222".into(),
            2,
            ReportKind::Bug,
            "second".into(),
            RuntimeSnapshot::default(),
            None,
        );
        let env3 = ReportEnvelope::with_request_id(
            "33333333-3333-4333-8333-333333333333".into(),
            2,
            ReportKind::Bug,
            "third".into(),
            RuntimeSnapshot::default(),
            None,
        );

        let item_capped = ReportOutbox::with_limits(dir.path().to_path_buf(), 2, 1024 * 1024);
        item_capped.enqueue(&env1).unwrap();
        item_capped.enqueue(&env2).unwrap();
        // Updating an existing item remains allowed at the item cap.
        item_capped.enqueue(&env1).unwrap();
        let err = item_capped.enqueue(&env3).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);

        let dir2 = TestTempDir::new("hex-report-outbox-bytes");
        let first_len = fs::metadata(item_capped.item_path(&env1.request_id))
            .unwrap()
            .len();
        let byte_capped = ReportOutbox::with_limits(dir2.path().to_path_buf(), 10, first_len + 16);
        byte_capped.enqueue(&env1).unwrap();
        let err = byte_capped.enqueue(&env2).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
    }

    #[cfg(unix)]
    #[test]
    fn read_pending_item_refuses_symlinks() {
        use std::os::unix::fs::symlink;
        let (dir, outbox) = temp_outbox();
        let env = ReportEnvelope::with_request_id(
            "11111111-1111-4111-8111-111111111111".into(),
            2,
            ReportKind::Bug,
            "real".into(),
            RuntimeSnapshot::default(),
            None,
        );
        let real = outbox.enqueue(&env).unwrap();
        let link = dir.path().join("22222222-2222-4222-8222-222222222222.json");
        symlink(&real, &link).unwrap();
        let err = read_pending_item(&link).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn flush_pending_surfaces_write_failure_io_errors() {
        struct ObstructingTransport {
            target: PathBuf,
        }
        impl ReportTransport for ObstructingTransport {
            fn submit(&self, _envelope: &ReportEnvelope) -> Result<IntakeReceipt, TransportError> {
                fs::remove_file(&self.target).unwrap();
                fs::create_dir(&self.target).unwrap();
                fs::write(self.target.join("block"), b"x").unwrap();
                Err(TransportError::Network("offline".into()))
            }
        }

        let (_dir, outbox) = temp_outbox();
        let env = ReportEnvelope::with_request_id(
            "11111111-1111-4111-8111-111111111111".into(),
            2,
            ReportKind::Bug,
            "failing write".into(),
            RuntimeSnapshot::default(),
            None,
        );
        let target = outbox.enqueue(&env).unwrap();
        let err = outbox
            .flush_pending(&ObstructingTransport { target })
            .unwrap_err();
        assert!(err.to_string().contains("could not persist failure state"));
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_refuses_symlink_target_without_modifying_referent() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let referent = dir.path().join("referent.json");
        fs::write(&referent, b"original-bytes").unwrap();
        let link = dir.path().join("target.json");
        symlink(&referent, &link).unwrap();

        let err = atomic_write(&link, b"replacement").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(&referent).unwrap(), b"original-bytes");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn outbox_enqueue_and_retry_succeed_through_symlinked_parent_directory() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("real-outbox");
        fs::create_dir_all(&real_dir).unwrap();
        let linked_dir = dir.path().join("linked-outbox");
        symlink(&real_dir, &linked_dir).unwrap();

        let outbox = ReportOutbox::new(linked_dir);
        let request_id = "22222222-2222-4222-8222-222222222222";
        let env = ReportEnvelope::with_request_id(
            request_id.into(),
            2,
            ReportKind::Bug,
            "symlinked parent".into(),
            RuntimeSnapshot::default(),
            None,
        );

        outbox.enqueue(&env).unwrap();
        assert!(real_dir.join(format!("{request_id}.json")).is_file());
        let pending = outbox.list_pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].attempts, 0);

        outbox.record_failure(request_id, "transient").unwrap();
        let pending = outbox.list_pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].attempts, 1);
        assert_eq!(pending[0].last_error.as_deref(), Some("transient"));
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_refuses_symlink_leaf_inside_symlinked_parent() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("real-outbox");
        fs::create_dir_all(&real_dir).unwrap();
        let linked_dir = dir.path().join("linked-outbox");
        symlink(&real_dir, &linked_dir).unwrap();

        let referent = dir.path().join("referent.json");
        fs::write(&referent, b"original-bytes").unwrap();
        let leaf = real_dir.join("target.json");
        symlink(&referent, &leaf).unwrap();

        let err = atomic_write(&linked_dir.join("target.json"), b"replacement").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(&referent).unwrap(), b"original-bytes");
        assert!(
            fs::symlink_metadata(&leaf)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn read_pending_item_rejects_fifo_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pending.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());

        let err = read_pending_item(&fifo).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn list_pending_enforces_item_and_total_byte_limits_against_accumulated_files() {
        let dir = tempfile::tempdir().unwrap();
        let wide = ReportOutbox::with_limits(dir.path().to_path_buf(), 16, 1024 * 1024);
        let mut first_len = 0_u64;
        for idx in 1..=5_u8 {
            let env = ReportEnvelope::with_request_id(
                format!("00000000-0000-4000-8000-00000000000{idx}"),
                2,
                crate::model::ReportKind::Bug,
                format!("accumulated item {idx}"),
                crate::model::RuntimeSnapshot::default(),
                None,
            );
            let path = wide.enqueue(&env).unwrap();
            if idx == 1 {
                first_len = fs::metadata(&path).unwrap().len();
            }
        }
        // Item cap prevents reading more than max_items.
        let item_capped = ReportOutbox::with_limits(dir.path().to_path_buf(), 2, 1024 * 1024);
        assert_eq!(item_capped.list_pending().unwrap().len(), 2);

        // Total byte cap prevents reading past max_total_bytes.
        let byte_capped = ReportOutbox::with_limits(dir.path().to_path_buf(), 16, first_len + 8);
        assert_eq!(byte_capped.list_pending().unwrap().len(), 1);
    }
}
