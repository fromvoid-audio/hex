//! Fixed-size chained record I/O, hashing, encoding, decoding, and validation.

use super::{
    AppliedEvent, CaptureClock, DraftAbortReason, DraftClock, DraftError, DraftProgress,
    DraftProvenance, DraftTarget, DraftTerminal, GroupState, PAYLOAD_BYTES, PREFIX_BYTES,
    RECORD_BATCH, RECORD_BYTES, group,
};
use crate::StorageError;
use hex_project::{AutomationValue, Project};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::PathBuf,
};

/// The only fixed-record I/O owner, shared by full recovery and lean preparation.
/// File close/unlock belongs on control/worker after native callback quiescence.
pub(super) struct RecordReader {
    pub(super) file: File,
    pub(super) path: PathBuf,
    pub(super) progress: DraftProgress,
    pub(super) records_start: u64,
    pub(super) header_chain: [u8; 32],
}

impl Drop for RecordReader {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

impl RecordReader {
    pub(super) fn read_events(
        &mut self,
        first_ordinal: u64,
        output: &mut [Option<AppliedEvent>],
    ) -> Result<usize, DraftError> {
        let mut previous = None;
        self.read_page(first_ordinal, output, |record, _| {
            let Record::Event(event) = decode_record(record)? else {
                return Err(StorageError::Invalid("automation draft prefix changed"));
            };
            validate_event(previous, event)?;
            previous = Some(event);
            Ok(event)
        })
    }

    pub(super) fn read_page<T: Copy>(
        &mut self,
        first_ordinal: u64,
        output: &mut [Option<T>],
        mut decode: impl FnMut(&[u8; RECORD_BYTES], u64) -> Result<T, StorageError>,
    ) -> Result<usize, DraftError> {
        output.fill(None);
        let result = (|| -> Result<usize, StorageError> {
            if first_ordinal > self.progress.durable_events {
                return Err(StorageError::Invalid(
                    "automation draft ordinal exceeds validated prefix",
                ));
            }
            let count =
                (self.progress.durable_events - first_ordinal).min(output.len() as u64) as usize;
            let offset = first_ordinal
                .checked_mul(RECORD_BYTES as u64)
                .and_then(|n| self.records_start.checked_add(n))
                .ok_or(StorageError::Invalid("automation draft ordinal overflow"))?;
            if count == 0 {
                return Ok(0);
            }
            let mut chain = self.header_chain;
            // Read the predecessor with the first batch, including for a
            // single-event query. Each new page still rereads its chain.
            let mut preceding = usize::from(first_ordinal != 0);
            let offset = offset
                .checked_sub((preceding * RECORD_BYTES) as u64)
                .ok_or(StorageError::Invalid(
                    "automation draft predecessor overflow",
                ))?;
            self.file.seek(SeekFrom::Start(offset))?;
            let mut batch = [[0; RECORD_BYTES]; RECORD_BATCH + 1];
            let mut ordinal = first_ordinal;
            for slots in output[..count].chunks_mut(RECORD_BATCH) {
                let records = &mut batch[..preceding + slots.len()];
                self.file.read_exact(records.as_flattened_mut())?;
                let (previous, records) = records.split_at(preceding);
                if let Some(record) = previous.first() {
                    decode(record, first_ordinal - 1)?;
                    chain.copy_from_slice(&record[PAYLOAD_BYTES..]);
                    preceding = 0;
                }
                for (slot, record) in slots.iter_mut().zip(records) {
                    if !valid_hash(record, chain) {
                        return Err(StorageError::Invalid(
                            "automation draft page integrity changed; preserve original file",
                        ));
                    }
                    *slot = Some(decode(record, ordinal)?);
                    chain.copy_from_slice(&record[PAYLOAD_BYTES..]);
                    ordinal += 1;
                }
            }
            Ok(count)
        })();
        if result.is_err() {
            output.fill(None);
        }
        result.map_err(|source| self.error(source))
    }

    pub(super) fn error(&self, source: StorageError) -> DraftError {
        DraftError {
            path: self.path.clone(),
            progress: self.progress,
            published: true,
            source: Box::new(source),
        }
    }
}

pub(super) fn validate_capture_clock(
    source: &Project,
    provenance: DraftProvenance,
    clock: CaptureClock,
) -> Result<(), StorageError> {
    if clock.sample_rate != source.sample_rate() || clock.sample_rate != provenance.sample_rate {
        return Err(StorageError::Invalid(
            "automation capture clock rate must match source and provenance",
        ));
    }
    if clock.loop_region.is_some_and(|region| !region.enabled()) {
        return Err(StorageError::Invalid(
            "automation capture loop must be enabled or explicitly linear",
        ));
    }
    Ok(())
}

pub(super) fn validate_source(source: &Project) -> Result<(), StorageError> {
    if source.assets().any(|asset| !asset.path().is_absolute()) {
        return Err(StorageError::Invalid(
            "automation draft source media paths must be absolute",
        ));
    }
    Ok(())
}

pub(super) fn validate_provenance(p: DraftProvenance) -> Result<(), StorageError> {
    if p.sample_rate == 0
        || p.output_identity == 0
        || p.editor_revision == 0
        || p.audio_revision == 0
        || p.transport_epoch == 0
        || p.gesture_serial == 0
    {
        return Err(StorageError::Invalid("invalid automation draft provenance"));
    }
    Ok(())
}

pub(super) fn validate_event(
    previous: Option<AppliedEvent>,
    event: AppliedEvent,
) -> Result<(), StorageError> {
    if event.sequence == 0 {
        return Err(StorageError::Invalid(
            "automation draft sequence must be nonzero",
        ));
    }
    AutomationValue::new(event.value.get())
        .map_err(|_| StorageError::Invalid("invalid automation draft value"))?;
    if let Some(previous) = previous
        && (event.sequence <= previous.sequence || !clock_follows(clock(previous), clock(event)))
    {
        return Err(StorageError::Invalid(
            "automation draft sequence or clocks are out of order",
        ));
    }
    Ok(())
}

pub(super) fn clock(event: AppliedEvent) -> DraftClock {
    DraftClock {
        performance_frame: event.performance_frame,
        content_frame: event.content_frame,
        loop_pass: event.loop_pass,
    }
}

pub(super) fn clock_follows(previous: DraftClock, next: DraftClock) -> bool {
    next.performance_frame >= previous.performance_frame
        && next.loop_pass >= previous.loop_pass
        && (next.loop_pass > previous.loop_pass || next.content_frame >= previous.content_frame)
}

pub(super) fn validate_terminal(
    previous: Option<AppliedEvent>,
    terminal: DraftTerminal,
) -> Result<(), StorageError> {
    if let (Some(previous), DraftTerminal::Finished(next)) = (previous, terminal)
        && !clock_follows(clock(previous), next)
    {
        return Err(StorageError::Invalid(
            "automation draft terminal clocks are out of order",
        ));
    }
    Ok(())
}

pub(super) fn buffered_records<R: Read>(input: R, limit: u64) -> io::BufReader<io::Take<R>> {
    let capacity = limit.min((RECORD_BYTES * RECORD_BATCH) as u64) as usize;
    io::BufReader::with_capacity(capacity, input.take(limit))
}

pub(super) fn read_record(file: &mut impl Read, record: &mut [u8]) -> io::Result<usize> {
    let mut read = 0;
    while read < record.len() {
        match file.read(&mut record[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(read)
}

pub(super) fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    let mut value = [0; 8];
    value.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(value)
}

pub(super) fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    let mut value = [0; 4];
    value.copy_from_slice(&bytes[offset..offset + 4]);
    u32::from_le_bytes(value)
}

pub(super) fn put(record: &mut [u8], field: usize, value: u64) {
    record[field * 8..field * 8 + 8].copy_from_slice(&value.to_le_bytes());
}

pub(super) fn header_digest(
    prefix: &[u8; PREFIX_BYTES],
    source: &[u8],
    metadata: &[u8],
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(prefix);
    hash.update(source);
    hash.update(metadata);
    hash.finalize().into()
}

pub(super) fn seal(mut record: [u8; RECORD_BYTES], chain: [u8; 32]) -> [u8; RECORD_BYTES] {
    let mut hash = Sha256::new();
    hash.update(chain);
    hash.update(&record[..PAYLOAD_BYTES]);
    record[PAYLOAD_BYTES..].copy_from_slice(&hash.finalize());
    record
}

pub(super) fn valid_hash(record: &[u8; RECORD_BYTES], chain: [u8; 32]) -> bool {
    seal(*record, chain)[PAYLOAD_BYTES..] == record[PAYLOAD_BYTES..]
}

pub(super) fn event_record(event: AppliedEvent, chain: [u8; 32]) -> [u8; RECORD_BYTES] {
    let mut record = [0; RECORD_BYTES];
    put(&mut record, 0, 1);
    put(&mut record, 1, event.sequence);
    put(&mut record, 2, event.performance_frame);
    put(&mut record, 3, event.content_frame);
    put(&mut record, 4, event.loop_pass);
    put(&mut record, 5, u64::from(event.value.get().to_bits()));
    seal(record, chain)
}

fn abort_code(reason: DraftAbortReason) -> u64 {
    match reason {
        DraftAbortReason::Cancelled => 1,
        DraftAbortReason::SourceChanged => 2,
        DraftAbortReason::TargetUnavailable => 3,
        DraftAbortReason::TransportChanged => 4,
        DraftAbortReason::OutputFailed => 5,
        DraftAbortReason::UnsupportedOutput => 6,
        DraftAbortReason::ClockExhausted => 7,
    }
}

pub(super) fn terminal_record(terminal: DraftTerminal, chain: [u8; 32]) -> [u8; RECORD_BYTES] {
    let mut record = [0; RECORD_BYTES];
    match terminal {
        DraftTerminal::Finished(c) => {
            put(&mut record, 0, 2);
            put(&mut record, 2, c.performance_frame);
            put(&mut record, 3, c.content_frame);
            put(&mut record, 4, c.loop_pass);
        }
        DraftTerminal::Aborted(reason) => {
            put(&mut record, 0, 3);
            put(&mut record, 6, abort_code(reason));
        }
        DraftTerminal::Interrupted => put(&mut record, 0, 4),
    }
    seal(record, chain)
}

pub(super) enum Record {
    Event(AppliedEvent),
    GroupEvent,
    Terminal(DraftTerminal),
}

/// Shared validator for the initial scan and later durable prefix verification.
pub(super) struct RecordValidation {
    previous: Option<AppliedEvent>,
    group: Option<GroupState>,
}

impl RecordValidation {
    pub(super) fn new(
        target: DraftTarget,
        clock: Option<CaptureClock>,
    ) -> Result<Self, StorageError> {
        let group = if let DraftTarget::Vst3Group(target) = target {
            let clock =
                clock.ok_or(StorageError::Invalid("grouped automation clock is missing"))?;
            Some(GroupState::new(target, clock))
        } else {
            None
        };
        Ok(Self {
            previous: None,
            group,
        })
    }

    pub(super) fn inspect(&mut self, bytes: &[u8; RECORD_BYTES]) -> Result<Record, StorageError> {
        if let Some(group) = self.group.as_mut()
            && matches!(bytes[0], 5 | 6)
        {
            group.validate(group::decode(bytes)?)?;
            return Ok(Record::GroupEvent);
        }
        let record = decode_record(bytes)?;
        match record {
            Record::Event(event) if self.group.is_none() => {
                validate_event(self.previous, event)?;
                self.previous = Some(event);
            }
            Record::Terminal(terminal) => {
                if let Some(group) = self.group {
                    group.finish(terminal)?;
                } else {
                    validate_terminal(self.previous, terminal)?;
                }
            }
            _ => {
                return Err(StorageError::Invalid(
                    "automation draft record differs from its format",
                ));
            }
        }
        Ok(record)
    }
}

fn decode_record(record: &[u8; RECORD_BYTES]) -> Result<Record, StorageError> {
    let invalid = || StorageError::Invalid("invalid automation draft record");
    if u64_at(record, 56) != 0 {
        return Err(invalid());
    }
    let kind = u64_at(record, 0);
    if kind != 1 && (u64_at(record, 8) != 0 || u64_at(record, 40) != 0) {
        return Err(invalid());
    }
    if kind != 3 && u64_at(record, 48) != 0 {
        return Err(invalid());
    }
    if matches!(kind, 3 | 4) && record[8..48].iter().any(|b| *b != 0) {
        return Err(invalid());
    }
    match kind {
        1 => {
            let bits = u32::try_from(u64_at(record, 40)).map_err(|_| invalid())?;
            let value = AutomationValue::new(f32::from_bits(bits)).map_err(|_| invalid())?;
            if value.get().to_bits() != bits {
                return Err(invalid());
            }
            Ok(Record::Event(AppliedEvent {
                sequence: u64_at(record, 8),
                performance_frame: u64_at(record, 16),
                content_frame: u64_at(record, 24),
                loop_pass: u64_at(record, 32),
                value,
            }))
        }
        2 => Ok(Record::Terminal(DraftTerminal::Finished(DraftClock {
            performance_frame: u64_at(record, 16),
            content_frame: u64_at(record, 24),
            loop_pass: u64_at(record, 32),
        }))),
        3 => {
            let reason = match u64_at(record, 48) {
                1 => DraftAbortReason::Cancelled,
                2 => DraftAbortReason::SourceChanged,
                3 => DraftAbortReason::TargetUnavailable,
                4 => DraftAbortReason::TransportChanged,
                5 => DraftAbortReason::OutputFailed,
                6 => DraftAbortReason::UnsupportedOutput,
                7 => DraftAbortReason::ClockExhausted,
                _ => return Err(invalid()),
            };
            Ok(Record::Terminal(DraftTerminal::Aborted(reason)))
        }
        4 => Ok(Record::Terminal(DraftTerminal::Interrupted)),
        _ => Err(invalid()),
    }
}

#[test]
fn segmented_header_matches_original_digest() {
    let prefix = [3; PREFIX_BYTES];
    let source = vec![11; 4097];
    let metadata = b"metadata";
    let bytes = [prefix.as_slice(), &source, metadata].concat();
    let expected: [u8; 32] = Sha256::digest(bytes).into();
    assert_eq!(header_digest(&prefix, &source, metadata), expected);
}
