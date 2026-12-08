//! Shared-lock reader and prefix verification for automation draft capture files.

use super::records::{
    Record, RecordReader, RecordValidation, buffered_records, header_digest, read_record, u32_at,
    u64_at, valid_hash, validate_capture_clock, validate_provenance, validate_source,
};
use super::{
    AppliedEvent, AutomationContentIdentity, CLOCK_VERSION, CaptureClock, ClockedMetadata,
    DraftDamage, DraftError, DraftOutcome, DraftPrefixIdentity, DraftProgress, DraftProvenance,
    DraftReadLimits, DraftTarget, DraftTerminal, DraftWriter, GroupDraftEvent, GroupHeader, MAGIC,
    MAX_METADATA_BYTES, Metadata, PAYLOAD_BYTES, PREFIX_BYTES, RECORD_BYTES, VERSION,
    VST3_CLOCK_VERSION, VST3_GROUP_VERSION, group, resolve_target,
};
use crate::{FileToken, StorageError, decode, encode, files, replacement};
use hex_project::Project;
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::Path,
};

pub struct DraftReader {
    pub(super) records: RecordReader,
    pub(super) source: Project,
    pub(super) token: FileToken,
    pub(super) target: DraftTarget,
    pub(super) provenance: DraftProvenance,
    pub(super) capture_clock: Option<CaptureClock>,
    pub(super) outcome: DraftOutcome,
    pub(super) complete_identity: Option<AutomationContentIdentity>,
}

impl DraftReader {
    /// Obtain a shared lock and validate the full file with bounded read-ahead.
    /// EOF without a terminal is interrupted; damaged tails retain their valid
    /// prefix. Header damage/future versions refuse before exposing source state.
    pub fn open(path: impl AsRef<Path>, limits: DraftReadLimits) -> Result<Self, DraftError> {
        let path = path.as_ref();
        Self::open_inner(path, limits, None).map_err(|source| DraftError {
            path: path.to_path_buf(),
            progress: DraftProgress::default(),
            published: true,
            source: Box::new(source),
        })
    }

    /// Accept a validated prefix of at most `max_events`, inspecting one further
    /// record to detect excess events, a terminal, or a damaged tail.
    pub fn open_bounded(
        path: impl AsRef<Path>,
        limits: DraftReadLimits,
        max_events: u64,
    ) -> Result<Self, DraftError> {
        let path = path.as_ref();
        Self::open_inner(path, limits, Some(max_events)).map_err(|source| DraftError {
            path: path.to_path_buf(),
            progress: DraftProgress::default(),
            published: true,
            source: Box::new(source),
        })
    }

    fn open_inner(
        path: &Path,
        limits: DraftReadLimits,
        max_events: Option<u64>,
    ) -> Result<Self, StorageError> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(StorageError::Invalid(
                "automation draft must be a regular non-symbolic file",
            ));
        }
        let (mut file, opened) = match crate::files::open_regular_nofollow(path) {
            Ok(pair) => pair,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
                return Err(StorageError::Invalid(
                    "automation draft must be a regular non-symbolic file",
                ));
            }
            Err(error) => return Err(error.into()),
        };
        if replacement::FileFingerprint::from_metadata(&metadata)
            != replacement::FileFingerprint::from_metadata(&opened)
        {
            return Err(StorageError::Conflict {
                path: path.to_owned(),
            });
        }
        fs2::FileExt::try_lock_shared(&file).map_err(|error| {
            if error.raw_os_error().is_some()
                && error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
            {
                StorageError::AutomationDraftBusy(error)
            } else {
                StorageError::Io(error)
            }
        })?;
        let mut prefix = [0; PREFIX_BYTES];
        file.read_exact(&mut prefix)?;
        if &prefix[..8] != MAGIC || prefix[12..16] != [0; 4] {
            return Err(StorageError::Invalid("invalid automation draft header"));
        }
        let version = u32_at(&prefix, 8);
        if !matches!(
            version,
            VERSION | CLOCK_VERSION | VST3_CLOCK_VERSION | VST3_GROUP_VERSION
        ) {
            return Err(StorageError::Invalid(
                "unsupported automation draft version; preserve original file and open it with a compatible hex build",
            ));
        }
        let source_len = u64_at(&prefix, 16);
        let meta_len = u64_at(&prefix, 24);
        if source_len > limits.max_source_bytes || meta_len > MAX_METADATA_BYTES {
            return Err(StorageError::Invalid(
                "automation draft header exceeds caller read budget",
            ));
        }
        if source_len > crate::MAX_PROJECT_DOCUMENT_BYTES as u64 {
            return Err(StorageError::Invalid(
                "automation draft source exceeds project byte limit",
            ));
        }
        let total = source_len
            .checked_add(meta_len)
            .and_then(|n| n.checked_add(PREFIX_BYTES as u64 + 32))
            .ok_or(StorageError::Invalid(
                "automation draft header size overflow",
            ))?;
        if total > opened.len() {
            return Err(StorageError::Invalid(
                "truncated automation draft source header",
            ));
        }
        let source_bytes = read_sized(&mut file, source_len)?;
        let meta_bytes = read_sized(&mut file, meta_len)?;
        let mut chain = [0; 32];
        file.read_exact(&mut chain)?;
        let expected = header_digest(&prefix, &source_bytes, &meta_bytes);
        if chain != expected {
            return Err(StorageError::Invalid(
                "automation draft source integrity failure",
            ));
        }
        let source = decode(&source_bytes)?;
        drop(source_bytes);
        validate_source(&source)?;
        let (target, provenance, capture_clock) = if version == VST3_GROUP_VERSION {
            let (target, provenance, clock) = GroupHeader::decode(&meta_bytes, &source)?;
            (DraftTarget::Vst3Group(target), provenance, Some(clock))
        } else {
            let (meta, capture_clock) = if version == VERSION {
                (serde_json::from_slice::<Metadata>(&meta_bytes)?, None)
            } else {
                let clocked: ClockedMetadata = serde_json::from_slice(&meta_bytes)?;
                let clock = CaptureClock::try_from(clocked.capture_clock)?;
                validate_capture_clock(&source, clocked.metadata.provenance, clock)?;
                (clocked.metadata, Some(clock))
            };
            let target = resolve_target(&source, &meta, version)?;
            (target, meta.provenance, capture_clock)
        };
        validate_provenance(provenance)?;
        // Keep the source file bytes untouched. Identity uses the owning codec's
        // canonical current representation after any explicitly supported
        // migration, so a later project schema need not strand an older draft.
        let token = FileToken::from_encoded(encode(&source)?.into(), &source);
        let mut reader = Self {
            records: RecordReader {
                file,
                path: path.to_path_buf(),
                progress: DraftProgress::default(),
                records_start: total,
                header_chain: chain,
            },
            source,
            token,
            target,
            provenance,
            capture_clock,
            outcome: DraftOutcome::Interrupted,
            complete_identity: None,
        };
        let mut validator = RecordValidation::new(target, capture_clock)?;
        // Allow one lookahead record and a trailing-byte probe after a terminal.
        let limit = max_events.map_or(u64::MAX, |n| {
            n.saturating_add(1)
                .saturating_mul(RECORD_BYTES as u64)
                .saturating_add(1)
        });
        let mut input = buffered_records(&mut reader.records.file, limit);
        loop {
            let mut record = [0; RECORD_BYTES];
            let count = read_record(&mut input, &mut record)?;
            if count == 0 {
                break;
            }
            let damage = if count != RECORD_BYTES {
                Some(DraftDamage::TruncatedRecord)
            } else if !valid_hash(&record, chain) {
                Some(DraftDamage::Integrity)
            } else {
                None
            };
            if let Some(reason) = damage {
                reader.outcome = DraftOutcome::Damaged { reason };
                break;
            }
            match validator.inspect(&record) {
                Ok(Record::Event(_) | Record::GroupEvent) => {
                    if max_events.is_some_and(|max| reader.records.progress.durable_events >= max) {
                        return Err(StorageError::Invalid(
                            "automation draft exceeds caller event budget; preserve original file",
                        ));
                    }
                    let Some(count) = reader.records.progress.durable_events.checked_add(1) else {
                        reader.outcome = DraftOutcome::Damaged {
                            reason: DraftDamage::InvalidRecord,
                        };
                        break;
                    };
                    reader.records.progress.durable_events = count;
                    reader.records.progress.accepted_events = count;
                    chain.copy_from_slice(&record[PAYLOAD_BYTES..]);
                }
                Ok(Record::Terminal(terminal)) => {
                    reader.records.progress.durable_terminal = Some(terminal);
                    reader.outcome = match terminal {
                        DraftTerminal::Finished(clock) => DraftOutcome::Finished(clock),
                        DraftTerminal::Aborted(reason) => DraftOutcome::Aborted(reason),
                        DraftTerminal::Interrupted => DraftOutcome::Interrupted,
                    };
                    let mut extra = [0; 1];
                    if read_record(&mut input, &mut extra)? != 0 {
                        reader.records.progress.durable_terminal = None;
                        reader.outcome = DraftOutcome::Damaged {
                            reason: DraftDamage::TrailingData,
                        };
                    } else if matches!(terminal, DraftTerminal::Finished(_)) {
                        // EOF consumed the buffer. The descriptor is at the terminal end.
                        drop(input);
                        let mut terminal_chain = [0; 32];
                        terminal_chain.copy_from_slice(&record[PAYLOAD_BYTES..]);
                        reader.complete_identity = Some(AutomationContentIdentity {
                            version,
                            file_bytes: reader.records.file.stream_position()?,
                            terminal_chain,
                        });
                    }
                    break;
                }
                _ => {
                    reader.outcome = DraftOutcome::Damaged {
                        reason: DraftDamage::InvalidRecord,
                    };
                    break;
                }
            }
        }
        confirm_draft_path(path, &opened)?;
        Ok(reader)
    }

    pub fn source(&self) -> &Project {
        &self.source
    }

    pub fn target(&self) -> DraftTarget {
        self.target
    }

    pub fn provenance(&self) -> DraftProvenance {
        self.provenance
    }

    pub fn capture_clock(&self) -> Option<CaptureClock> {
        self.capture_clock
    }

    pub fn progress(&self) -> DraftProgress {
        self.records.progress
    }

    pub fn outcome(&self) -> DraftOutcome {
        self.outcome
    }

    pub fn path(&self) -> &Path {
        &self.records.path
    }

    /// Publish a fresh header using this immutable source's canonical bytes.
    /// The token includes any migration performed when opening the draft.
    pub fn create_recovery_writer(&self, destination: &Path) -> Result<DraftWriter, DraftError> {
        DraftWriter::create_with_clock_and_finish(
            destination,
            &self.source,
            self.target,
            self.provenance,
            self.capture_clock,
            Some(&self.token),
            files::finish_publication,
        )
    }

    /// Revalidate and compare the writer's acknowledged prefix under the reader lock.
    /// Work is proportional to the identity's event count and bounded by the opened prefix.
    pub fn matches_prefix(&mut self, identity: DraftPrefixIdentity) -> Result<bool, DraftError> {
        let result = (|| -> Result<bool, StorageError> {
            if identity.events > self.records.progress.durable_events {
                return Ok(false);
            }
            self.records
                .file
                .seek(SeekFrom::Start(self.records.records_start))?;
            let mut chain = self.records.header_chain;
            let mut validator = RecordValidation::new(self.target, self.capture_clock)?;
            let mut input = buffered_records(
                &mut self.records.file,
                identity.events.saturating_mul(RECORD_BYTES as u64),
            );
            for _ in 0..identity.events {
                let mut record = [0; RECORD_BYTES];
                input.read_exact(&mut record)?;
                if !valid_hash(&record, chain) {
                    return Err(StorageError::Invalid(
                        "automation draft prefix integrity changed",
                    ));
                }
                if !matches!(
                    validator.inspect(&record)?,
                    Record::Event(_) | Record::GroupEvent
                ) {
                    return Err(StorageError::Invalid("automation draft prefix changed"));
                }
                chain.copy_from_slice(&record[PAYLOAD_BYTES..]);
            }
            Ok(chain == identity.chain)
        })();
        result.map_err(|source| self.error(source))
    }

    /// Compare complete strict canonical project encoding, not volatile identity.
    pub fn source_matches(&self, source: &Project) -> Result<bool, DraftError> {
        encode(source)
            .map(|bytes| self.token.matches_slice(&bytes))
            .map_err(|source| self.error(source))
    }

    /// Read a caller-owned ordinal page from the validated prefix. Unused slots
    /// are cleared. There is no retained event list/index and no duration cap.
    /// Shared locks exclude cooperating writers; external noncooperating writes
    /// are outside this lock contract and require opening/validating a new reader.
    pub fn read_events(
        &mut self,
        first_ordinal: u64,
        output: &mut [Option<AppliedEvent>],
    ) -> Result<usize, DraftError> {
        if matches!(self.target, DraftTarget::Vst3Group(_)) {
            output.fill(None);
            return Err(self.error(StorageError::Invalid(
                "grouped draft requires grouped reads",
            )));
        }
        self.records.read_events(first_ordinal, output)
    }

    /// Read only from the full validated group prefix under the same lock.
    pub fn read_group_events(
        &mut self,
        first_ordinal: u64,
        output: &mut [Option<GroupDraftEvent>],
    ) -> Result<usize, DraftError> {
        let DraftTarget::Vst3Group(group) = self.target else {
            output.fill(None);
            return Err(self.error(StorageError::Invalid(
                "single target draft has no grouped records",
            )));
        };
        self.records
            .read_page(first_ordinal, output, |record, ordinal| {
                let event = group::decode(record)?;
                if event.ordinal.checked_sub(1) != Some(ordinal)
                    || group.ids().binary_search(&event.parameter).is_err()
                {
                    return Err(StorageError::Invalid(
                        "grouped automation draft page identity changed",
                    ));
                }
                Ok(event)
            })
    }

    pub(super) fn error(&self, source: StorageError) -> DraftError {
        self.records.error(source)
    }
}

pub(super) fn confirm_draft_path(path: &Path, opened: &fs::Metadata) -> Result<(), StorageError> {
    use replacement::FileFingerprint;
    let current = fs::symlink_metadata(path)?;
    if !current.is_file()
        || FileFingerprint::from_metadata(&current) != FileFingerprint::from_metadata(opened)
    {
        return Err(StorageError::Conflict {
            path: path.to_owned(),
        });
    }
    Ok(())
}

fn read_sized(file: &mut File, count: u64) -> Result<Vec<u8>, StorageError> {
    let size = usize::try_from(count)
        .map_err(|_| StorageError::Invalid("automation draft header exceeds address space"))?;
    // Bound the document reader's EOF probe to this field.
    Ok(crate::files::read_sized(file.take(count), size)?)
}
