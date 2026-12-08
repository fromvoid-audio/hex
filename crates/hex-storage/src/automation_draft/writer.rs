//! Append-only, sync-acknowledged writer for automation draft capture files.

use super::records::{
    event_record, header_digest, terminal_record, validate_capture_clock, validate_event,
    validate_provenance, validate_source, validate_terminal,
};
use super::{
    AppliedEvent, CLOCK_VERSION, CaptureClock, ClockMetadata, ClockedMetadata, DraftError,
    DraftPrefixIdentity, DraftProgress, DraftProvenance, DraftTarget, DraftTerminal, GroupHeader,
    GroupState, MAGIC, MAX_APPEND_EVENTS, PAYLOAD_BYTES, PREFIX_BYTES, RECORD_BYTES, VERSION,
    VST3_CLOCK_VERSION, VST3_GROUP_VERSION, group, metadata,
};
use crate::{FileToken, StorageError, encode, files, replacement};
use hex_project::Project;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

/// Append-only writer holding an exclusive advisory lock on the draft file.
///
/// Intentionally relies on closing the last open file descriptor to release the
/// exclusive `flock` rather than issuing `LOCK_UN` in `Drop`, so any retained
/// descriptor to the same open file description continues to block readers until
/// all writer descriptors are closed (verified by
/// `retained_writer_descriptor_blocks_completed_take_open_until_released` and
/// `test_wait_observes_actual_shared_lock_and_does_not_hide_a_retained_owner`).
pub struct DraftWriter {
    pub(super) file: File,
    path: PathBuf,
    progress: DraftProgress,
    previous: Option<AppliedEvent>,
    group: Option<GroupState>,
    chain: [u8; 32],
    durable_chain: [u8; 32],
    failed: bool,
}

impl DraftWriter {
    /// Publish a complete immutable source header with create-new semantics.
    /// Existing targets, including dangling links, are never replaced. A
    /// post-publication error retains the file and reports `published = true`.
    pub fn create_new(
        path: impl AsRef<Path>,
        source: &Project,
        target: DraftTarget,
        provenance: DraftProvenance,
    ) -> Result<Self, DraftError> {
        Self::create_with_finish(
            path.as_ref(),
            source,
            target,
            provenance,
            files::finish_publication,
        )
    }

    /// Publish a version-2 header retaining the caller's explicit configured capture clock.
    /// Version-1 `create_new` remains available for raw recovery without known loop context.
    pub fn create_with_clock(
        path: impl AsRef<Path>,
        source: &Project,
        target: DraftTarget,
        provenance: DraftProvenance,
        clock: CaptureClock,
    ) -> Result<Self, DraftError> {
        Self::create_with_clock_and_finish(
            path.as_ref(),
            source,
            target,
            provenance,
            Some(clock),
            None,
            files::finish_publication,
        )
    }

    pub(super) fn create_with_finish(
        path: &Path,
        source: &Project,
        target: DraftTarget,
        provenance: DraftProvenance,
        finish: impl FnOnce(&Path, &Path) -> Result<(), (&'static str, io::Error)>,
    ) -> Result<Self, DraftError> {
        Self::create_with_clock_and_finish(path, source, target, provenance, None, None, finish)
    }

    pub(super) fn create_with_clock_and_finish(
        path: &Path,
        source: &Project,
        target: DraftTarget,
        provenance: DraftProvenance,
        capture_clock: Option<CaptureClock>,
        canonical_source: Option<&FileToken>,
        finish: impl FnOnce(&Path, &Path) -> Result<(), (&'static str, io::Error)>,
    ) -> Result<Self, DraftError> {
        let mut published = false;
        let result = (|| -> Result<Self, StorageError> {
            validate_source(source)?;
            validate_provenance(provenance)?;
            let (version, meta, group) = if let DraftTarget::Vst3Group(target) = target {
                let clock = capture_clock.ok_or(StorageError::Invalid(
                    "grouped vst3 automation draft requires an explicit capture clock",
                ))?;
                target.validate_source(source)?;
                validate_capture_clock(source, provenance, clock)?;
                (
                    VST3_GROUP_VERSION,
                    GroupHeader::encode(target, provenance, clock)?,
                    Some(GroupState::new(target, clock)),
                )
            } else {
                let metadata = metadata(source, target, provenance)?;
                if metadata.target_kind == 4 && capture_clock.is_none() {
                    return Err(StorageError::Invalid(
                        "vst3 automation draft requires an explicit capture clock",
                    ));
                }
                if let Some(clock) = capture_clock {
                    validate_capture_clock(source, provenance, clock)?;
                    (
                        if metadata.target_kind == 4 {
                            VST3_CLOCK_VERSION
                        } else {
                            CLOCK_VERSION
                        },
                        serde_json::to_vec(&ClockedMetadata {
                            metadata,
                            capture_clock: ClockMetadata::from(clock),
                        })?,
                        None,
                    )
                } else {
                    (VERSION, serde_json::to_vec(&metadata)?, None)
                }
            };
            if path.file_name().is_none() {
                return Err(StorageError::Invalid("automation draft needs a filename"));
            }
            match fs::symlink_metadata(path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "automation draft already exists",
                    )
                    .into());
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            let source = match canonical_source.and_then(FileToken::inline_bytes) {
                Some(bytes) => std::borrow::Cow::Borrowed(bytes),
                None => std::borrow::Cow::Owned(encode(source)?),
            };
            let mut prefix = [0; PREFIX_BYTES];
            prefix[..8].copy_from_slice(MAGIC);
            prefix[8..12].copy_from_slice(&version.to_le_bytes());
            prefix[16..24].copy_from_slice(&(source.len() as u64).to_le_bytes());
            prefix[24..32].copy_from_slice(&(meta.len() as u64).to_le_bytes());
            let chain = header_digest(&prefix, &source, &meta);
            let mut temporary = replacement::prepare_temp_with(parent(path), None, |file| {
                file.write_all(&prefix)?;
                file.write_all(&source)?;
                file.write_all(&meta)?;
                file.write_all(&chain)
            })?;
            drop(source);
            let mut open_options = OpenOptions::new();
            open_options.read(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open_options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
            }
            let mut file = match open_options.open(&temporary.path) {
                Ok(file) => file,
                #[cfg(unix)]
                Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                    return Err(StorageError::Invalid(
                        "automation draft staging file must be a regular non-symbolic file",
                    ));
                }
                Err(error) => return Err(error.into()),
            };
            if !file.metadata()?.is_file() {
                return Err(StorageError::Invalid(
                    "automation draft staging file must be a regular non-symbolic file",
                ));
            }
            fs2::FileExt::try_lock_exclusive(&file)?;
            file.seek(SeekFrom::End(0))?;
            // The open locked handle must stay bound to the published draft,
            // so a non-atomic copy is not an acceptable fallback here.
            let publish_mode = crate::publication::publish_new_atomic(&temporary.path, path)?;
            published = true;
            if publish_mode.staging_remains() {
                temporary.remove_if_unsubstituted().map_err(|source| {
                    StorageError::PublishedButNotDurable {
                        path: path.to_path_buf(),
                        operation: "remove the automation draft staging file",
                        source,
                    }
                })?;
            }
            temporary.disarm();
            finish(&temporary.path, path).map_err(|(operation, source)| {
                StorageError::PublishedButNotDurable {
                    path: path.to_path_buf(),
                    operation,
                    source,
                }
            })?;
            Ok(Self {
                file,
                path: path.to_path_buf(),
                progress: DraftProgress::default(),
                previous: None,
                group,
                chain,
                durable_chain: chain,
                failed: false,
            })
        })();
        result.map_err(|source| DraftError {
            path: path.to_path_buf(),
            progress: DraftProgress::default(),
            published,
            source: Box::new(source),
        })
    }

    pub fn has_group_records(&self) -> bool {
        self.group.is_some()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn progress(&self) -> DraftProgress {
        self.progress
    }

    /// Identity advances only when the event prefix has been sync-acknowledged.
    pub fn durable_prefix_identity(&self) -> DraftPrefixIdentity {
        DraftPrefixIdentity {
            events: self.progress.durable_events,
            chain: self.durable_chain,
        }
    }

    pub fn append(&mut self, events: &[AppliedEvent]) -> Result<DraftProgress, DraftError> {
        self.append_with(events, |file, bytes| file.write_all(bytes), File::sync_all)
    }

    pub(super) fn append_with(
        &mut self,
        events: &[AppliedEvent],
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<DraftProgress, DraftError> {
        let result = (|| -> Result<(), StorageError> {
            self.check_batch(events.len())?;
            if self.group.is_some() {
                return Err(StorageError::Invalid(
                    "grouped take requires grouped records",
                ));
            }
            let mut previous = self.previous;
            for &event in events {
                validate_event(previous, event)?;
                previous = Some(event);
            }
            self.write_batch(events, event_record, write, sync)?;
            self.previous = previous;
            Ok(())
        })();
        result
            .map(|()| self.progress)
            .map_err(|source| self.error(source))
    }

    /// Validate the whole offered batch before publishing any record.
    pub fn append_group(
        &mut self,
        events: &[group::GroupDraftEvent],
    ) -> Result<DraftProgress, DraftError> {
        self.append_group_with(events, |file, bytes| file.write_all(bytes), File::sync_all)
    }

    pub(super) fn append_group_with(
        &mut self,
        events: &[group::GroupDraftEvent],
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<DraftProgress, DraftError> {
        let result = (|| -> Result<(), StorageError> {
            self.check_batch(events.len())?;
            let mut group = self.group.ok_or(StorageError::Invalid(
                "single target draft refuses grouped records",
            ))?;
            for &event in events {
                group.validate(event)?;
            }
            self.write_batch(events, group::encode, write, sync)?;
            self.group = Some(group);
            Ok(())
        })();
        result
            .map(|()| self.progress)
            .map_err(|source| self.error(source))
    }

    fn check_batch(&self, len: usize) -> Result<(), StorageError> {
        self.check_open()?;
        if len > MAX_APPEND_EVENTS {
            return Err(StorageError::Invalid(
                "automation draft append exceeds 64 events",
            ));
        }
        Ok(())
    }

    fn write_batch<T: Copy>(
        &mut self,
        events: &[T],
        encode: impl Fn(T, [u8; 32]) -> [u8; RECORD_BYTES],
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<(), StorageError> {
        let accepted = self
            .progress
            .accepted_events
            .checked_add(events.len() as u64)
            .ok_or(StorageError::Invalid(
                "automation draft event count overflow",
            ))?;
        if events.is_empty() {
            return Ok(());
        }
        self.progress.accepted_events = accepted;
        // check_batch bounded this append. Keep the same per-record chain
        // so recovery can authenticate complete records within a torn write.
        let mut records = [[0; RECORD_BYTES]; MAX_APPEND_EVENTS];
        let records = &mut records[..events.len()];
        let mut chain = self.chain;
        for (&event, record) in events.iter().zip(records.iter_mut()) {
            *record = encode(event, chain);
            chain.copy_from_slice(&record[PAYLOAD_BYTES..]);
        }
        if let Err(error) = write(&mut self.file, records.as_flattened()) {
            self.failed = true;
            return Err(error.into());
        }
        self.chain = chain;
        if let Err(error) = sync(&self.file) {
            self.failed = true;
            return Err(error.into());
        }
        self.progress.durable_events = accepted;
        self.durable_chain = self.chain;
        Ok(())
    }

    pub fn finish(&mut self, terminal: DraftTerminal) -> Result<DraftProgress, DraftError> {
        self.finish_with(
            terminal,
            |file, bytes| file.write_all(bytes),
            File::sync_all,
        )
    }

    pub(super) fn finish_with(
        &mut self,
        terminal: DraftTerminal,
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<DraftProgress, DraftError> {
        let result = (|| -> Result<(), StorageError> {
            self.check_open()?;
            if let Some(group) = self.group {
                group.finish(terminal)?;
            } else {
                validate_terminal(self.previous, terminal)?;
            }
            let record = terminal_record(terminal, self.chain);
            if let Err(error) = write(&mut self.file, &record).and_then(|()| sync(&self.file)) {
                self.failed = true;
                return Err(error.into());
            }
            self.chain.copy_from_slice(&record[PAYLOAD_BYTES..]);
            self.progress.durable_terminal = Some(terminal);
            Ok(())
        })();
        result
            .map(|()| self.progress)
            .map_err(|source| self.error(source))
    }

    fn check_open(&self) -> Result<(), StorageError> {
        if self.failed {
            Err(StorageError::Invalid(
                "automation draft writer failed; preserve file and reopen for recovery",
            ))
        } else if self.progress.durable_terminal.is_some() {
            Err(StorageError::Invalid(
                "automation draft is already terminal",
            ))
        } else {
            Ok(())
        }
    }

    fn error(&self, source: StorageError) -> DraftError {
        DraftError {
            path: self.path.clone(),
            progress: self.progress,
            published: true,
            source: Box::new(source),
        }
    }
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(test)]
mod staging_cleanup_tests {
    use super::*;
    use hex_project::{Command, Created, Editor, Project};

    #[test]
    fn create_unlinks_staging_before_finish_sync() {
        let dir = tempfile::tempdir().unwrap();
        let draft_path = dir.path().join("capture.hexadft");
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let provenance = DraftProvenance {
            sample_rate: 48_000,
            output_identity: 1,
            project_generation: 1,
            editor_revision: 1,
            audio_revision: 1,
            transport_epoch: 1,
            gesture_serial: 1,
        };
        let mut saw_finish = false;
        let writer = DraftWriter::create_with_clock_and_finish(
            &draft_path,
            editor.project(),
            DraftTarget::TrackGain { track },
            provenance,
            None,
            None,
            |temp_path, published_path| {
                saw_finish = true;
                assert!(published_path.is_file());
                assert!(
                    !temp_path.exists(),
                    "hard-link staging file must be unlinked before directory sync"
                );
                crate::files::finish_publication(temp_path, published_path)
            },
        )
        .unwrap();
        assert!(saw_finish);
        drop(writer);
    }
}
