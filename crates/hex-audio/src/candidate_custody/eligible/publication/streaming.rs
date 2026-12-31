//! Caller-finite exact demand backing follows its actual runtime State and
//! returns to the reserved Root slot before normal metadata destruction.
use super::*;
use hex_engine::StreamResourceExtent;
mod actions;
mod demand;
mod ordinary;
mod page_fade;
mod prewarm;
mod view;
pub(crate) use actions::StageAction;
pub(in crate::candidate_custody) use ordinary::OrdinaryReservation;
pub(crate) use ordinary::OrdinaryStreams;
use view::StateView;
pub(crate) use view::{ActiveView, QuantumFailure, QuantumPins};
#[derive(Clone, Copy)]
struct ScheduledAction {
    launch: bool,
    ticket: u64,
    due: u64,
    allow_prewarm: bool,
    pressure_blocked: bool,
}
#[derive(Clone, Copy)]
enum CandidateRole {
    None,
    Publication,
    LaunchPrewarm { ticket: u64, due: u64 },
}
pub(crate) use demand::{
    StreamInstall, StreamOutcome, StreamProgress, StreamRenderLanes, TempoStreamWindow,
};
struct PendingAction {
    prepared: hex_engine::PreparedStreamAction,
    ticket: u64,
    fade_in: bool,
    stopped_play_from: bool,
}
#[derive(Clone, Copy)]
struct PendingSeekFade {
    action: hex_engine::PlaybackAction,
    ticket: u64,
    elapsed: u32,
    total: u32,
}
pub(super) struct Workspace {
    page_fade: page_fade::PageFade,
    handoff_diagnostic: Option<hex_engine::PlaybackHandoffError>,
    pub(super) source_changed: bool,
    pub(super) read_failed: bool,
    pub(super) capacity_conflict: bool,
    play_preroll_attempts: u8,
    capacity_attempts: u8,
    candidate_capacity_attempts: u8,
    candidate_frame_limit: usize,
    pub(super) extents: [Vec<StreamResourceExtent>; 2],
    pub(super) quantum_extents: [Vec<StreamResourceExtent>; 2],
    pub(super) limit: usize,
    pub(super) stamps: [Option<hex_stream::ReadinessStamp>; 2],
    pub(super) active: [Option<hex_stream::ReadinessStamp>; 2],
    pub(super) role: Option<hex_stream::ProtectionRole>,
    pub(super) predecessor: Option<hex_stream::ReadinessArtifact>,
    pending_action: Option<PendingAction>,
    pending_seek_fade: Option<PendingSeekFade>,
    scheduled: Option<ScheduledAction>,
    prewarm_stamps: [Option<hex_stream::ReadinessStamp>; 2],
    candidate_role: CandidateRole,
}
impl Workspace {
    pub(super) fn take_handoff_diagnostic(&mut self) -> Option<hex_engine::PlaybackHandoffError> {
        self.handoff_diagnostic.take()
    }

    pub(super) fn permits_paused_monitor(&self) -> bool {
        self.valid()
            && !self.has_action()
            && self.scheduled.is_none()
            && !self.source_changed
            && !self.read_failed
            && !self.capacity_conflict
    }

    fn prepare(limit: usize) -> Result<Self, &'static str> {
        let mut extents: [Vec<StreamResourceExtent>; 2] = std::array::from_fn(|_| Vec::new());
        for rows in &mut extents {
            rows.try_reserve_exact(limit)
                .map_err(|_| "stream demand reservation failed")?;
        }
        let mut quantum_extents: [Vec<StreamResourceExtent>; 2] =
            std::array::from_fn(|_| Vec::new());
        for rows in &mut quantum_extents {
            rows.try_reserve_exact(limit)
                .map_err(|_| "stream quantum demand reservation failed")?;
        }
        Ok(Self {
            handoff_diagnostic: None,
            source_changed: false,
            read_failed: false,
            capacity_conflict: false,
            page_fade: Default::default(),
            play_preroll_attempts: 0,
            capacity_attempts: 0,
            candidate_capacity_attempts: 0,
            candidate_frame_limit: 256,
            extents,
            quantum_extents,
            limit,
            stamps: [None; 2],
            active: [None; 2],
            role: None,
            predecessor: None,
            pending_action: None,
            pending_seek_fade: None,
            scheduled: None,
            prewarm_stamps: [None; 2],
            candidate_role: CandidateRole::None,
        })
    }
    pub(super) fn backing_bytes(&self) -> Option<usize> {
        self.extents
            .iter()
            .chain(&self.quantum_extents)
            .try_fold(0usize, |bytes, rows| {
                rows.capacity()
                    .checked_mul(std::mem::size_of::<StreamResourceExtent>())?
                    .checked_add(bytes)
            })
    }
    pub(super) fn valid(&self) -> bool {
        self.limit != 0
            && self
                .extents
                .iter()
                .chain(&self.quantum_extents)
                .all(|rows| rows.len() <= self.limit && rows.capacity() >= self.limit)
    }
    pub(super) fn clear(&mut self) {
        self.page_fade = Default::default();
        self.handoff_diagnostic = None;
        self.source_changed = false;
        self.read_failed = false;
        self.capacity_conflict = false;
        self.capacity_attempts = 0;
        self.candidate_capacity_attempts = 0;
        self.candidate_frame_limit = 256;
        for rows in &mut self.extents {
            rows.clear();
        }
        for rows in &mut self.quantum_extents {
            rows.clear();
        }
        self.stamps = [None; 2];
        self.active = [None; 2];
        self.role = None;
        self.predecessor = None;
        self.pending_action = None;
        self.pending_seek_fade = None;
        self.scheduled = None;
        self.prewarm_stamps = [None; 2];
        self.candidate_role = CandidateRole::None;
    }

    pub(super) fn has_action(&self) -> bool {
        self.pending_action.is_some() || self.pending_seek_fade.is_some()
    }

    /// Retry a bounded number of current-window capacity conflicts before
    /// returning a capacity-specific refusal to the publication owner.
    pub(super) fn retry_capacity_conflict(&mut self) -> bool {
        const MAX_CAPACITY_ATTEMPTS: u8 = 8;
        self.capacity_attempts = self.capacity_attempts.saturating_add(1);
        self.capacity_attempts < MAX_CAPACITY_ATTEMPTS
    }

    /// Candidate windows can halve from 256 to one; permit the one-frame
    /// attempt before returning a bounded capacity refusal.
    pub(super) fn retry_candidate_capacity_conflict(&mut self) -> bool {
        const MAX_CANDIDATE_ATTEMPTS: u8 = 9;
        self.candidate_capacity_attempts = self.candidate_capacity_attempts.saturating_add(1);
        self.candidate_capacity_attempts < MAX_CANDIDATE_ATTEMPTS
    }
}
impl Custody {
    pub(in crate::candidate_custody) fn configure_streaming(
        &self,
        limit: usize,
    ) -> Result<(), &'static str> {
        let (count, max_retained, max_peak, current, retained_base, peak_base) = {
            let bank = lock(&self.bank);
            let reservation = bank
                .publication
                .reservation
                .ok_or("constructor publication is not reserved")?;
            if limit == 0
                || bank.closing
                || bank.publication.stream_extents.is_some()
                || bank
                    .publication
                    .slots
                    .iter()
                    .any(|slot| slot.phase != Phase::Vacant)
                || bank.domains.iter().any(|slot| slot.phase != Phase::Vacant)
            {
                return Err("stream demand requires a vacant constructor Root");
            }
            (
                bank.publication.slots.len(),
                reservation.max_retained_data_bytes,
                reservation.max_construction_peak_data_bytes,
                bank.metadata_bytes,
                bank.accounted_base(false)?,
                bank.accounted_base(true)?,
            )
        };
        // One receipt can accompany each retained constructor State, plus
        // the last attempted receipt retained by its control publisher.
        let receipt_bytes = count
            .checked_add(1)
            .and_then(|n| {
                n.checked_mul(crate::prepared::CancellablePublicationReceipt::payload_bytes())
            })
            .ok_or("stream receipt storage overflow")?;
        let requested = count
            .checked_mul(4)
            .and_then(|n| n.checked_mul(limit))
            .and_then(|n| n.checked_mul(std::mem::size_of::<StreamResourceExtent>()))
            .and_then(|n| n.checked_add(receipt_bytes))
            .ok_or("stream demand storage overflow")?;
        let temporary = count
            .checked_mul(std::mem::size_of::<Workspace>())
            .ok_or("stream demand construction overflow")?;
        if retained_base
            .checked_add(requested)
            .is_none_or(|n| n > max_retained)
            || peak_base
                .checked_add(requested)
                .and_then(|n| n.checked_add(temporary))
                .is_none_or(|n| n > max_peak)
        {
            return Err("stream demand DATA reservation exceeded");
        }
        let mut workspaces = Vec::new();
        workspaces
            .try_reserve_exact(count)
            .map_err(|_| "stream workspace reservation failed")?;
        for _ in 0..count {
            workspaces.push(Workspace::prepare(limit)?);
        }
        let actual = workspaces
            .iter()
            .try_fold(receipt_bytes, |bytes, rows| {
                rows.backing_bytes()?.checked_add(bytes)
            })
            .ok_or("stream demand storage overflow")?;
        let overlap = workspaces
            .capacity()
            .checked_mul(std::mem::size_of::<Workspace>())
            .ok_or("stream demand construction overflow")?;
        let mut bank = lock(&self.bank);
        if bank.closing
            || bank.metadata_bytes != current
            || bank.accounted_base(false)? != retained_base
            || bank.accounted_base(true)? != peak_base
            || bank.publication.stream_extents.is_some()
            || bank
                .publication
                .slots
                .iter()
                .any(|slot| slot.phase != Phase::Vacant)
            || bank.domains.iter().any(|slot| slot.phase != Phase::Vacant)
        {
            return Err("stream demand constructor changed during reservation");
        }
        let retained = current
            .checked_add(actual)
            .ok_or("stream demand storage overflow")?;
        if retained_base
            .checked_add(actual)
            .is_none_or(|n| n > max_retained)
            || peak_base
                .checked_add(actual)
                .and_then(|n| n.checked_add(overlap))
                .is_none_or(|n| n > max_peak)
        {
            return Err("stream demand actual DATA reservation exceeded");
        }
        // No allocation or destructor between validated vacancies and moves.
        for (slot, workspace) in bank.publication.slots.iter_mut().zip(workspaces.drain(..)) {
            slot.streaming = Some(workspace);
        }
        bank.metadata_bytes = retained;
        bank.publication.stream_extents = Some(limit);
        Ok(())
    }
}

#[cfg(all(test, feature = "allocation-probe"))]
mod tests {
    use super::*;
    use crate::prepared::candidate_tests::{
        anchored, candidate_with_context, finish, recover, serial,
    };
    fn backing(root: &CandidateRoot) -> Vec<[(usize, usize); 2]> {
        let bank = lock(&root.0.eligible.bank);
        bank.publication
            .slots
            .iter()
            .map(|slot| {
                let workspace = slot.streaming.as_ref().unwrap();
                assert!(workspace.valid());
                std::array::from_fn(|index| {
                    (
                        workspace.extents[index].as_ptr() as usize,
                        workspace.extents[index].capacity(),
                    )
                })
            })
            .collect()
    }
    #[test]
    fn finite_actual_workspace_moves_with_runtime_and_returns_before_report_slot_reuse() {
        let _serial = serial();
        let Some((mut owner, _)) = candidate_with_context(
            false,
            Some(hex_engine::AudioSourceContext {
                project_generation: 0,
                editor_revision: 0,
            }),
        ) else {
            return;
        };
        let ledger = AudioStorageLedgerReservation {
            data_rows: 4096,
            handle_rows: 2048,
            root_rows: 1,
            max_retained_bytes: 96 * 1024 * 1024,
            max_construction_peak_bytes: 96 * 1024 * 1024,
        };
        let summary = owner.seal_constructor_on_control(ledger).unwrap();
        let reservation = AudioCandidatePublicationReservation {
            runtime_slots: 2,
            archive_slots: 2,
            member_rows: summary.member_rows * 2,
            transfer_rows: summary.transfer_rows * 2,
            receipt_rows: 3,
            data_rows: ledger.data_rows,
            handle_rows: ledger.handle_rows,
            max_retained_data_bytes: ledger.max_retained_bytes,
            max_construction_peak_data_bytes: ledger.max_construction_peak_bytes,
        };
        let (mut control, mut data, errors, mut retirement) = anchored();
        control
            .configure_audio_candidate_publication(reservation)
            .unwrap();
        let measured = allocation_counter::measure(|| {
            assert!(
                control
                    .configure_audio_candidate_streaming(usize::MAX)
                    .is_err()
            )
        });
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
        control.configure_audio_candidate_streaming(8).unwrap();
        let domain = control
            .register_audio_candidate_domain_with_readiness(
                crate::prepared::candidate_tests::pair(),
                hex_stream::StreamReadinessReservation {
                    extents_per_role: 2,
                },
            )
            .ok()
            .unwrap();
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            callback.render(&mut [[0.0; 2]; 8]).unwrap();
        });
        let root = control.native_candidate_root();
        let original = backing(&root);
        assert_eq!(original.len(), 2);
        assert!(
            original
                .iter()
                .flatten()
                .all(|(ptr, capacity)| *ptr != 0 && *capacity >= 8)
        );
        let ticket = control
            .stage_eligible_audio_candidate(
                owner,
                Vec::from([domain]),
                crate::prepared::PublicationPolicy::InheritRuntime,
                0,
            )
            .ok()
            .unwrap();
        assert_eq!(
            control.cancel_audio_candidate(&ticket),
            AudioCandidateCancellationResult::Cancelled
        );
        assert!(control.configure_audio_candidate_streaming(8).is_err());
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            // Opted-in resident/empty owners share the actual render-slice
            // transaction; begin_block alone never certifies installation.
            callback.render(&mut [[0.0; 2]; 8]).unwrap();
        });
        let recovered = recover(&mut control, &ticket);
        assert_eq!(backing(&root), original);
        assert_eq!(
            recovered.return_kind,
            AudioCandidateReturnKind::NeverInstalled
        );
        drop(recovered);
        drop(control);
        drop(data);
        drop(errors);
        // This fixture exposed an actual callback page endpoint. Its terminal
        // extraction needs the same completed-handle frontier as native output.
        let mut backend = Some(());
        let mut pending = false;
        let mut disposed = false;
        crate::lifecycle::test_dispose_backend(
            &mut backend,
            &mut pending,
            &mut disposed,
            &mut retirement,
            |_| Ok(()),
        )
        .unwrap();
        finish(&mut retirement);
    }
}
