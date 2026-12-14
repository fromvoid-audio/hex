//! Device resource lease admission, inline factory accounting, and publication.
use super::*;

/// Existing current-track, outgoing-tail and selected-keyboard capacities bound physical leases
/// in one ordinary Playback. No new voices or tail slots are admitted by this accounting bound.
pub const MAX_PLAYBACK_DEVICE_RESOURCE_LEASES: usize =
    hex_project::MAX_TRACKS + hex_lattice::MAX_STATEFUL_PROCESSORS + 1;

pub(super) struct DeviceResourceLeaseObligation {
    pub(super) configuration: OwnedShared<Configuration>,
    pub(super) lease: u64,
    pub(super) anchor: u64,
    pub(super) returning: bool,
}
impl DeviceResourceLeaseObligation {
    fn visit<'a>(
        &'a self,
        ledger: &mut AudioRootStorageLedger<'a>,
    ) -> Result<u64, AudioStorageError> {
        ledger.shared(
            self.configuration.arc(),
            self.configuration.parts(),
            crate::audio_storage::Owner::exclusive(self),
            self.anchor,
            None,
        )?;
        // This sealed row was captured from the actual runtime field before its move. It remains
        // outstanding across publications until that exact lease is physically returned.
        ledger.handle_at(
            crate::audio_storage::Owner::shared(self.configuration.arc()),
            crate::audio_storage::Owner::exclusive(self),
            crate::audio_storage::Location("outstanding-runtime-resource-lease", 0),
            self.lease,
        )?;
        self.configuration.visit_backing(ledger)
    }
}

pub(crate) fn resource_factory_storage_bytes(
    factory: &dyn hex_lattice::PreparedMutableInstrumentRuntime,
    bound: usize,
) -> Result<usize, AudioStorageError> {
    if let Some(bytes) = hex_lattice::drum_rack::DrumRackRuntime::resource_factory_bytes(
        factory, bound,
    )
    .or_else(|| {
        hex_lattice::instrument_rack::InstrumentRackRuntime::resource_factory_bytes(factory, bound)
    }) {
        return Ok(bytes);
    }
    factory
        .resource_factory_inline_bytes()
        .filter(|bytes| *bytes != 0 && *bytes == std::mem::size_of_val(factory) && *bytes <= bound)
        .ok_or(AudioStorageError::UnknownStorage)
}

/// Borrowed actual registered-resource owners in one control admission phase.
/// Source banks deduplicate against Session stores and other selected owners in the same ledger.
/// This view grants neither publication authority nor a complete graph/retirement proof.
#[derive(Clone, Copy, Default)]
pub struct DeviceResourceAdmission<'a> {
    sets: &'a [&'a PreparedDeviceResources],
    revisions: &'a [&'a crate::PreparedRevision],
    set: Option<&'a PreparedDeviceResources>,
    revision: Option<&'a crate::PreparedRevision>,
    books: &'a [&'a DeviceResourcePublication],
    book: Option<&'a DeviceResourcePublication>,
    playback: Option<&'a crate::playback::Playback>,
    playback_resources: Option<&'a PreparedDeviceResources>,
    batch: Option<&'a DeviceResourcePublicationBatch>,
    paused_monitor: Option<&'a crate::PausedMonitorStorageHold>,
    repitch_requirements: Option<&'a crate::audio_transform::StreamedRepitchRequirements>,
    granular_requirements: Option<&'a crate::audio_transform::StreamedGranularRequirements>,
}
impl<'a> DeviceResourceAdmission<'a> {
    pub fn new(
        sets: &'a [&'a PreparedDeviceResources],
        books: &'a [&'a DeviceResourcePublication],
    ) -> Self {
        Self {
            sets,
            revisions: &[],
            set: None,
            revision: None,
            books,
            book: None,
            playback: None,
            playback_resources: None,
            batch: None,
            paused_monitor: None,
            repitch_requirements: None,
            granular_requirements: None,
        }
    }
    /// Borrow actual unpublished worker-owned runtime leases while an output is unavailable or
    /// a seek/preview result awaits publication/retirement. Cancellation does not release custody.
    pub fn unpublished_on_control(
        playback: &'a crate::playback::Playback,
        resources: Option<&'a PreparedDeviceResources>,
    ) -> Self {
        Self {
            playback: Some(playback),
            playback_resources: resources,
            ..Self::default()
        }
    }
    /// Select compiled resource-factory backing against one of this view's exact resource sets.
    /// Each actual resource set/revision must be selected once per phase, not repeated through
    /// both current/export aliases. Ordinary non-resource factory contracts remain unchanged.
    pub fn with_prepared_revisions(mut self, revisions: &'a [&'a crate::PreparedRevision]) -> Self {
        self.revisions = revisions;
        self
    }
    /// Retain a paused monitor's actual prepared PCM and bounded private
    /// storage. The monitor creates no original-source lease.
    pub fn with_paused_monitor(mut self, hold: &'a crate::PausedMonitorStorageHold) -> Self {
        self.paused_monitor = Some(hold);
        self
    }
    /// Include a control-owned requirement set in the same native storage ledger.
    /// Repeated shared maps are counted once; this grants no publication authority.
    pub fn with_repitch_requirements(
        mut self,
        requirements: &'a crate::audio_transform::StreamedRepitchRequirements,
    ) -> Self {
        self.repitch_requirements = Some(requirements);
        self
    }
    /// Include complete control-owned granular roots in the existing storage
    /// ledger. Shared aliases count once; no worker or publication lease is granted.
    pub fn with_granular_requirements(
        mut self,
        requirements: &'a crate::audio_transform::StreamedGranularRequirements,
    ) -> Self {
        self.granular_requirements = Some(requirements);
        self
    }
    /// One actual captured set and its exact compiled revision, suitable for a bounded worker
    /// job inventory without allocating a separate array of borrowed selections.
    pub fn prepared_on_control(
        set: &'a PreparedDeviceResources,
        revision: &'a crate::PreparedRevision,
    ) -> Self {
        Self {
            set: Some(set),
            revision: Some(revision),
            ..Self::default()
        }
    }
    pub(in super::super) fn legacy_sources(
        &self,
    ) -> impl Iterator<Item = &'a crate::Audio> + Clone {
        self.revisions
            .iter()
            .copied()
            .chain(self.revision)
            .chain(self.paused_monitor.map(|hold| hold.revision.as_ref()))
            .flat_map(|revision| {
                revision
                    .arrangement()
                    .tracks()
                    .iter()
                    .flat_map(|t| t.clips.iter().filter_map(|c| c.audio.as_ref()))
                    .chain(
                        revision
                            .session()
                            .audio_clips()
                            .iter()
                            .filter_map(|c| c.resident_audio()),
                    )
            })
            .chain(
                self.books
                    .iter()
                    .copied()
                    .chain(self.book)
                    .flat_map(|book| book.pcm.sources()),
            )
            .chain(self.batch.into_iter().flat_map(|batch| batch.pcm.sources()))
            .chain(
                self.playback
                    .into_iter()
                    .flat_map(|playback| playback.resident_pcm_sources()),
            )
    }
    pub(in super::super) fn visit(
        &self,
        ledger: &mut AudioRootStorageLedger<'a>,
    ) -> Result<u64, AudioStorageError> {
        let mut frames = 0u64;
        if let Some(requirements) = self.repitch_requirements {
            requirements.visit(ledger)?;
        }
        if let Some(requirements) = self.granular_requirements {
            requirements.visit(ledger)?;
        }
        if let Some(hold) = self.paused_monitor {
            ledger.root(hold, crate::AudioStorageRole::Caller)?;
            ledger.bytes(
                crate::audio_storage::Owner::exclusive(hold),
                crate::audio_storage::Location("paused-monitor-storage", 0),
                hold.allowance_bytes,
            )?;
        }
        for set in self.sets.iter().copied().chain(self.set) {
            frames = frames
                .checked_add(set.visit(ledger)?)
                .ok_or(AudioStorageError::Overflow)?;
        }
        for revision in self.revisions.iter().copied().chain(self.revision) {
            let set = self
                .sets
                .iter()
                .copied()
                .chain(self.set)
                .find(|set| Some(set.id()) == revision.device_resource_scope)
                .ok_or(AudioStorageError::SourceMismatch)?;
            revision
                .session()
                .visit_device_resource_factories(ledger, set)?;
            ledger.bytes(
                crate::audio_storage::Owner::exclusive(revision),
                crate::audio_storage::Location("ordinary-handoff-evidence-capacity", 0),
                revision.device_handoff_metadata_bytes()?,
            )?;
        }
        for book in self.books.iter().copied().chain(self.book) {
            ledger.root(book, crate::AudioStorageRole::Current)?;
            ledger.vec(&book.obligations)?;
            book.pcm.metadata(ledger)?;
            ledger.bytes(
                crate::audio_storage::Owner::exclusive(book),
                crate::audio_storage::Location("resource-graph-control-metadata-allowance", 0),
                book.graph_control_metadata_bytes,
            )?;
            for obligation in &book.obligations {
                frames = frames
                    .checked_add(obligation.visit(ledger)?)
                    .ok_or(AudioStorageError::Overflow)?;
            }
        }
        if let Some(playback) = self.playback {
            ledger.root(playback, crate::AudioStorageRole::Caller)?;
            let continuation_bytes = playback.foreign_continuation_metadata_bytes_on_control()?;
            if continuation_bytes != 0 {
                ledger.bytes(
                    crate::audio_storage::Owner::exclusive(playback),
                    crate::audio_storage::Location("unpublished-foreign-continuation", 0),
                    continuation_bytes,
                )?;
            }
            if let Some(resources) = self.playback_resources {
                let revision = playback
                    .prepared_revision()
                    .ok_or(AudioStorageError::SourceMismatch)?;
                if revision.device_resource_scope != Some(resources.id()) {
                    return Err(AudioStorageError::SourceMismatch);
                }
                frames = frames
                    .checked_add(resources.visit(ledger)?)
                    .ok_or(AudioStorageError::Overflow)?;
                revision
                    .session()
                    .visit_device_resource_factories(ledger, resources)?;
                ledger.bytes(
                    crate::audio_storage::Owner::exclusive(revision),
                    crate::audio_storage::Location("ordinary-handoff-evidence-capacity", 0),
                    revision.device_handoff_metadata_bytes()?,
                )?;
            } else if playback
                .prepared_revision()
                .is_some_and(|revision| revision.device_resource_scope.is_some())
            {
                return Err(AudioStorageError::SourceMismatch);
            }
            for lease in playback.device_resource_leases() {
                frames = frames
                    .checked_add(lease.visit(ledger)?)
                    .ok_or(AudioStorageError::Overflow)?;
            }
        }
        if let Some(batch) = self.batch {
            ledger.root(batch, crate::AudioStorageRole::FailedConstruction)?;
            ledger.vec(&batch.obligations)?;
            batch.pcm.metadata(ledger)?;
            ledger.bytes(
                crate::audio_storage::Owner::exclusive(batch),
                crate::audio_storage::Location("resource-graph-control-metadata-allowance", 0),
                batch.graph_control_metadata_bytes,
            )?;
            for obligation in &batch.obligations {
                frames = frames
                    .checked_add(obligation.visit(ledger)?)
                    .ok_or(AudioStorageError::Overflow)?;
            }
        }
        Ok(frames)
    }
}

/// Output-owned immutable limits and exact outstanding resource obligations.
/// Ordinary PCM is retained by bounded control-owned records captured before enqueue.
/// Admission borrows their actual backing allocations, shared across publications and
/// selected originals. Records release only after the matching graph is destroyed
/// on control. This capacity inventory does not upgrade legacy Arc provenance. Validated fixed inline
/// resource factories and complete MIDI handoff evidence have a separate conservative
/// control-metadata allowance per accepted/unreturned graph; source-tail anchors never retain a
/// whole revision. Runtime/context/DSP buffers retain their existing budgets. No whole-graph DATA
/// or retirement proof is claimed.
/// Allocation, capture, source destruction and ledger traversal are control operations only.
pub struct DeviceResourcePublication {
    reservation: crate::AudioStorageLedgerReservation,
    obligations: Vec<DeviceResourceLeaseObligation>,
    max_obligations: usize,
    graph_control_metadata_bytes: usize,
    unreturned_graphs: usize,
    pcm: PcmPublications,
}
/// Unpublished resource obligations, captured from the actual candidate on control. A refusal
/// destroys these anchors on control while returning the unchanged candidate owner to its caller.
pub(super) struct DeviceResourcePublicationBatch {
    pcm: PcmPublication,
    obligations: Vec<DeviceResourceLeaseObligation>,
    graph_control_metadata_bytes: usize,
}
impl DeviceResourcePublication {
    pub fn reserve_on_control(
        reservation: crate::AudioStorageLedgerReservation,
        max_obligations: usize,
        max_graphs: usize,
    ) -> Result<Self, ResourcePreparationError> {
        let max_obligations = max_obligations.min(reservation.handle_rows / 2);
        Self::preflight_metadata(reservation, max_obligations, 0, max_graphs, 0)?;
        let mut result = Self {
            reservation,
            obligations: Vec::new(),
            max_obligations,
            graph_control_metadata_bytes: 0,
            unreturned_graphs: 0,
            pcm: PcmPublications::reserve(max_graphs)?,
        };
        result
            .obligations
            .try_reserve_exact(max_obligations)
            .map_err(|_| AudioStorageError::Allocation)?;
        result.inspect(None)?;
        Ok(result)
    }
    /// Borrow outstanding resource leases and actual PCM records. This grants
    /// neither callback quiescence nor retirement authority.
    pub fn admission_on_control(&self) -> DeviceResourceAdmission<'_> {
        DeviceResourceAdmission {
            book: Some(self),
            ..DeviceResourceAdmission::default()
        }
    }
    /// Accepted ordinary graph owners not yet physically destroyed on control, including graphs
    /// with no device resources. Callers retain their existing bounded per-runtime buffer allowance
    /// for each owner; this counter does not attest whole-graph allocation identity.
    pub fn unreturned_graphs_on_control(&self) -> usize {
        self.unreturned_graphs
    }
    pub fn outstanding_leases(&self) -> usize {
        self.obligations.len()
    }
    fn prepare_on_control(
        &self,
        playback: &crate::playback::Playback,
    ) -> Result<DeviceResourcePublicationBatch, ResourcePreparationError> {
        if !self.pcm.available() {
            return Err(ResourcePreparationError::MetadataCapacity);
        }
        self.unreturned_graphs
            .checked_add(1)
            .ok_or(AudioStorageError::Overflow)?;
        let count = playback.device_resource_leases().count();
        if count > MAX_PLAYBACK_DEVICE_RESOURCE_LEASES
            || self
                .obligations
                .len()
                .checked_add(count)
                .is_none_or(|count| count > self.max_obligations)
        {
            return Err(ResourcePreparationError::MetadataCapacity);
        }
        let graph_control_metadata_bytes = playback.resource_control_metadata_bytes_on_control()?;
        let total_control_metadata_bytes = self
            .graph_control_metadata_bytes
            .checked_add(graph_control_metadata_bytes)
            .ok_or(AudioStorageError::Overflow)?;
        Self::preflight_metadata(
            self.reservation,
            self.obligations.capacity(),
            count,
            0,
            total_control_metadata_bytes,
        )?;
        let mut batch = DeviceResourcePublicationBatch {
            pcm: PcmPublication::capture(playback)?,
            obligations: Vec::new(),
            graph_control_metadata_bytes,
        };
        batch
            .obligations
            .try_reserve_exact(count)
            .map_err(|_| AudioStorageError::Allocation)?;
        for lease in playback.device_resource_leases() {
            if self.obligations.iter().any(|old| old.lease == lease.id)
                || batch.obligations.iter().any(|old| old.lease == lease.id)
            {
                return Err(ResourcePreparationError::InvalidScope);
            }
            batch
                .obligations
                .push(lease.capture_obligation_on_control()?);
        }
        self.inspect(Some(&batch))?;
        Ok(batch)
    }
    fn preflight_metadata(
        reservation: crate::AudioStorageLedgerReservation,
        retained_capacity: usize,
        batch_count: usize,
        graph_capacity: usize,
        graph_control_metadata_bytes: usize,
    ) -> Result<(), ResourcePreparationError> {
        let minimum = std::mem::size_of::<Self>()
            .checked_add(std::mem::size_of::<DeviceResourcePublicationBatch>())
            .and_then(|bytes| {
                bytes.checked_add(
                    retained_capacity
                        .checked_add(batch_count)?
                        .checked_mul(std::mem::size_of::<DeviceResourceLeaseObligation>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(AudioRootStorageLedger::reserved_metadata_minimum(
                    reservation,
                )?)
            })
            .and_then(|bytes| {
                bytes.checked_add(PcmPublications::reserved_bytes(graph_capacity).ok()?)
            })
            .and_then(|bytes| bytes.checked_add(graph_control_metadata_bytes))
            .ok_or(AudioStorageError::Overflow)?;
        if minimum > reservation.max_retained_bytes
            || minimum > reservation.max_construction_peak_bytes
        {
            return Err(ResourcePreparationError::MetadataCapacity);
        }
        Ok(())
    }
    pub(super) fn inspect(
        &self,
        batch: Option<&DeviceResourcePublicationBatch>,
    ) -> Result<crate::AudioRootStorageSummary, ResourcePreparationError> {
        let registered = [DeviceResourceAdmission {
            batch,
            ..self.admission_on_control()
        }];
        let phase = super::DeviceResourcePhase {
            stores: &[],
            registered: &registered,
            selections: &[],
            outbound: &[],
            legacy: &[],
            checked_runtime_bytes: 0,
            construction_bytes: 0,
        };
        Ok(super::inspect_device_resource_union(&phase, &phase, self.reservation)?.retained)
    }
    /// Reserve actual candidate obligations, then call the output's queue operation. Only a
    /// successful move commits them; refusal returns its actual candidate through the error.
    pub fn publish_on_control<T, E>(
        &mut self,
        playback: crate::playback::Playback,
        publish: impl FnOnce(crate::playback::Playback) -> Result<T, E>,
    ) -> Result<T, DeviceResourcePublishError<E>> {
        self.publish_admitted_on_control(playback, |playback, _| publish(playback))
    }

    /// Prepare actual prospective anchors, then synchronously lend the current book and candidate
    /// batch to the caller's full control union before its final enqueue. No owner/proof escapes
    /// through the borrowed view. Refusal drops only unpublished anchors on control and returns
    /// the unchanged candidate through the caller's error; queue success commits the exact batch.
    pub fn publish_admitted_on_control<T, E>(
        &mut self,
        mut playback: crate::playback::Playback,
        publish: impl FnOnce(crate::playback::Playback, DeviceResourceAdmission<'_>) -> Result<T, E>,
    ) -> Result<T, DeviceResourcePublishError<E>> {
        let mut batch = match self.prepare_on_control(&playback) {
            Ok(batch) => batch,
            Err(reason) => return Err(DeviceResourcePublishError::Resources { reason, playback }),
        };
        let view = DeviceResourceAdmission {
            batch: Some(&batch),
            ..self.admission_on_control()
        };
        playback.resident_pcm_publication = Some(batch.pcm.id);
        let result = publish(playback, view).map_err(DeviceResourcePublishError::Publication)?;
        // The identical sum was checked before the queue move; no fallible commit remains.
        self.unreturned_graphs += 1;
        self.graph_control_metadata_bytes += batch.graph_control_metadata_bytes;
        self.obligations.append(&mut batch.obligations);
        self.pcm.commit(batch.pcm);
        Ok(result)
    }

    /// Inspect and destroy an actual returned graph on control before closing its exact leases.
    /// Migrated leases absent from that graph retain their original source obligations.
    pub fn retire_on_control(
        &mut self,
        playback: Box<crate::playback::Playback>,
    ) -> Result<(), Box<crate::playback::Playback>> {
        let Some(index) = self.pcm.find(playback.resident_pcm_publication) else {
            return Err(playback);
        };
        let Some(graphs) = self.unreturned_graphs.checked_sub(1) else {
            return Err(playback);
        };
        let Some(metadata) = playback
            .resource_control_metadata_bytes_on_control()
            .ok()
            .and_then(|bytes| self.graph_control_metadata_bytes.checked_sub(bytes))
        else {
            return Err(playback);
        };
        self.mark_returned_on_control(&playback);
        drop(playback);
        self.pcm.release(index);
        self.unreturned_graphs = graphs;
        self.graph_control_metadata_bytes = metadata;
        self.release_marked_after_drop_on_control();
        Ok(())
    }

    /// Mark only leases physically present in this returned Playback. An original publication's
    /// return does not close a lease which moved into a successor's outgoing runtime tail.
    fn mark_returned_on_control(&mut self, playback: &crate::playback::Playback) {
        for obligation in &mut self.obligations {
            obligation.returning = playback
                .device_resource_leases()
                .any(|lease| lease.matches_obligation(obligation));
        }
    }
    /// The caller must destroy the actual marked Playback before invoking this method. Anchors
    /// then close the exact obligations, possibly releasing their last original source on control.
    fn release_marked_after_drop_on_control(&mut self) {
        self.obligations.retain(|obligation| !obligation.returning);
    }
}

/// A resource refusal retains the caller's exact graph; a queue refusal retains its original error.
pub enum DeviceResourcePublishError<E> {
    Resources {
        reason: ResourcePreparationError,
        playback: crate::playback::Playback,
    },
    Publication(E),
}
