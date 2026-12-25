//! Contributor retargeting, storage accounting, and gate-deadline reconciliation for `MutableInstrumentTrackRuntime`.

use super::*;

impl MutableInstrumentTrackRuntime {
    /// Read-only preflight for a prepared instrument-state retarget. The
    /// candidate inventory owns `proof` until control retires this graph.
    ///
    /// # Retained note deadline reconciliation contract
    ///
    /// When a prepared target runtime changes `max_release_tail_frames()`,
    /// retargeting reconciles every carried authored proof and live occurrence
    /// deadline against the target's validated tail bound without changing
    /// occurrence IDs, gate/note-off timing, gain custody, or source-owner age:
    /// - Authored proofs (`primary`): `quiet_deadline_frame = gate_end_frame + target_tail`
    ///   and, for released shared-source proofs, `quiet_deadline_age = release_origin.quiet_age(target_tail)`.
    /// - Live voices (`live.primary`): held voices keep `quiet_age = None` and
    ///   take `target_tail` on future release; released voices recompute
    ///   `quiet_age = release_origin.quiet_age(target_tail)`.
    /// - Capacity, voice/event density (`max_active_occurrences`,
    ///   `steals_releasing_voices`, `max_events_per_block`, `transition_proof_capacity`),
    ///   matching `sample_rate`, target tail bound (`<= max_mutable_tail_frames(sample_rate)`),
    ///   and checked `u64` deadline arithmetic are all verified before any
    ///   mutation so invalid, overflowing, or over-capacity retargets refuse
    ///   atomically with zero callback allocation or free.
    ///
    /// # Provider prerequisites before exposing Release automation
    ///
    /// Reconciling engine ledgers is necessary but not sufficient for a
    /// provider to expose live Release automation:
    /// 1. The provider must declare an honest finite `max_release_tail_frames()`
    ///    within `max_mutable_tail_frames(sample_rate)` that upper-bounds every
    ///    carried and newly released voice tail.
    /// 2. Its `PreparedInstrumentHistoryRetarget` / `can_retarget_from` /
    ///    `retarget_from` implementation must continue held and released voices
    ///    through the new terminal without stuck notes, voice leaks, or clicks,
    ///    and refuse incompatible rate/tuning/state/capacity atomically.
    /// 3. Control admission must re-validate compiled MIDI source density
    ///    against the candidate's new `max_release_tail_frames()`.
    /// 4. Unsupported combinations remain explicitly refused or quiescence-gated:
    ///    simultaneous tempo-map remaps + retarget, standalone non-source
    ///    keyboard release-length changes, and providers that have not opted in
    ///    (for example FM4 `#6829`, which retains its safe monotonic release
    ///    ceiling until provider integration is separately qualified).
    pub(crate) fn can_retarget_from(
        &self,
        previous: &Self,
        proof: &dyn hex_lattice::PreparedInstrumentHistoryRetarget,
    ) -> bool {
        let target_tail = self.max_release_tail_frames();
        let previous_tail = previous.max_release_tail_frames();
        if self.sample_rate != previous.sample_rate
            || max_mutable_tail_frames(self.sample_rate).is_none_or(|limit| target_tail > limit)
            || !self.resource_history_matches(previous)
            || !self.midi_processor_matches(previous)
            || self.primary.capacity() < previous.primary.len()
            || self.scratch.capacity() < previous.primary.len()
            || (previous.live.is_some() && self.live.is_none())
        {
            return false;
        }
        let total_authored = previous.primary.len();
        let held_authored = previous.primary.iter().filter(|p| !p.note_off_sent).count();
        let live_total = previous
            .live
            .as_ref()
            .map_or(0, |live| live.primary.iter().flatten().count());
        let live_held = previous.live.as_ref().map_or(0, |live| {
            live.primary
                .iter()
                .flatten()
                .filter(|voice| voice.quiet_age.is_none())
                .count()
        });
        let max_active = self
            .max_active_occurrences()
            .min(MAX_MUTABLE_OCCURRENCE_PROOFS);
        let occupied = if self.steals_releasing_voices() {
            held_authored.checked_add(live_held)
        } else {
            total_authored.checked_add(live_total)
        };
        let total_proofs = total_authored.checked_add(live_total);
        let held_total = held_authored.checked_add(live_held);
        if total_proofs.is_none_or(|n| n > self.transition_proof_capacity())
            || occupied.is_none_or(|n| n > max_active)
            || held_total.is_none_or(|n| n > self.max_events_per_block())
        {
            return false;
        }
        if !previous.primary.iter().all(|&occurrence| {
            reconcile_occurrence_deadline(occurrence, previous_tail, target_tail).is_some()
        }) {
            return false;
        }
        if previous.live.as_ref().is_some_and(|live| {
            !live.primary.iter().flatten().all(|&voice| {
                live::reconcile_live_deadline(voice, previous_tail, target_tail).is_some()
            })
        }) {
            return false;
        }
        self.pair.can_retarget_from(&previous.pair, proof)
    }

    /// Apply a retarget only after every affected runtime, deadline
    /// reconciliation, and both lattice twins have passed preflight.
    pub(crate) fn retarget_from(
        &mut self,
        previous: &Self,
        proof: &dyn hex_lattice::PreparedInstrumentHistoryRetarget,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        if !self.can_retarget_from(previous, proof) {
            return Err(MutableInstrumentRuntimeError::Runtime(
                NativeInstrumentRuntimeError::IncompatibleHistory,
            ));
        }
        let previous_tail = previous.max_release_tail_frames();
        let target_tail = self.max_release_tail_frames();
        self.pair
            .retarget_from(&previous.pair, proof)
            .map_err(map_runtime_error)?;
        for (next, old) in self
            .midi_processors
            .iter_mut()
            .zip(previous.midi_processors.iter())
        {
            next.inherit_from(old)?;
        }
        for (next, old) in self
            .source_midi_processors
            .iter_mut()
            .zip(previous.source_midi_processors.iter())
        {
            next.inherit_from(old)?;
        }
        self.inherit_modulation(previous);
        self.bypass_state.inherit_from(&previous.bypass_state);
        self.primary.clear();
        for &occurrence in &previous.primary {
            let reconciled = reconcile_occurrence_deadline(occurrence, previous_tail, target_tail)
                .ok_or(MutableInstrumentRuntimeError::Arithmetic)?;
            self.primary.push(reconciled);
        }
        self.scratch.clear();
        self.scratch.extend_from_slice(&self.primary);
        self.expression = previous
            .expression
            .filter(|_| self.supports_live_expression());
        self.next_id = previous.next_id;
        self.next_id_scratch = previous.next_id;
        if let Some((next, old)) = self.live.as_mut().zip(previous.live.as_ref()) {
            for (dst, src) in next.primary.iter_mut().zip(old.primary.iter()) {
                *dst = match *src {
                    Some(voice) => Some(
                        live::reconcile_live_deadline(voice, previous_tail, target_tail)
                            .ok_or(MutableInstrumentRuntimeError::Arithmetic)?,
                    ),
                    None => None,
                };
            }
            next.scratch = next.primary;
            next.age = old.age;
            next.scratch_age = old.age;
            next.monitor_anchor = old.monitor_anchor;
            next.scratch_monitor_anchor = old.monitor_anchor;
            next.pending_len = 0;
        }
        Ok(())
    }

    pub(super) fn inherit_modulation(&mut self, previous: &Self) {
        if self.expression_identity.is_some()
            && self.expression_identity == previous.expression_identity
            && let (Some(current), Some(old)) = (&mut self.modulation, &previous.modulation)
        {
            current.inherit_graph_committed(old);
            if let (Some(trim), Some(old)) = (&mut self.output_trim, previous.output_trim) {
                trim.committed = old.committed;
                trim.scratch = old.committed;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn ledger_capacity_bytes(&self) -> Option<usize> {
        self.primary
            .capacity()
            .checked_add(self.scratch.capacity())?
            .checked_mul(std::mem::size_of::<MutableOccurrence>())
    }

    #[cfg(test)]
    pub(crate) fn runtime_pair_storage_bytes(&self) -> Option<usize> {
        self.pair.fixed_storage_pair_bytes()
    }

    #[cfg(test)]
    pub(crate) fn proof_auxiliary_storage_bytes(&self) -> Option<(usize, usize)> {
        Some((
            self.frozen_parameters.storage_bytes()?,
            self.modulation_bytes()?,
        ))
    }

    pub(crate) fn speculative_is_quiescent(&self) -> bool {
        // Logical live origins still owe scoped terminal processing even when
        // a one-shot provider has already become acoustically quiet.
        self.live.as_ref().is_none_or(|ledger| {
            ledger.pending_len == 0 && ledger.scratch.iter().all(Option::is_none)
        }) && self.pair.speculative_is_quiescent()
            && self
                .midi_processors
                .iter()
                .all(|stage| stage.speculative_is_quiescent())
            && self
                .source_midi_processors
                .iter()
                .all(|stage| stage.speculative_is_quiescent())
    }

    pub(crate) fn declared_pair_bytes(&self) -> usize {
        self.pair
            .declared_pair_bytes()
            .saturating_add(self.modulation_bytes().unwrap_or(usize::MAX))
            .saturating_add(self.midi_processor_declared_bytes().unwrap_or(0))
    }

    fn modulation_bytes(&self) -> Option<usize> {
        self.modulation
            .as_ref()
            .map_or(Some(0), |runtime| runtime.storage_bytes())
    }

    /// Account this control-owned runtime and both reserved occurrence ledgers.
    /// Dynamic processor state is charged by the processor's fixed-storage
    /// contract; allocator bookkeeping is excluded.
    pub(crate) fn accounted_storage_bytes(&self) -> Option<usize> {
        std::mem::size_of::<Self>()
            .checked_add(
                self.primary
                    .capacity()
                    .checked_add(self.scratch.capacity())?
                    .checked_mul(std::mem::size_of::<MutableOccurrence>())?,
            )?
            .checked_add(self.pair.fixed_storage_pair_bytes()?)?
            .checked_add(self.frozen_parameters.storage_bytes()?)?
            .checked_add(self.modulation_bytes()?)?
            .checked_add(self.midi_processor_storage_bytes()?)?
            .checked_add(
                self.live
                    .as_ref()
                    .map_or(0, |_| std::mem::size_of::<live::LiveLedger>()),
            )
    }

    pub(crate) fn transition_proofs(&self, speculative: bool) -> &[MutableOccurrence] {
        if speculative {
            &self.scratch
        } else {
            &self.primary
        }
    }
    pub(crate) fn transition_proof_capacity(&self) -> usize {
        self.primary.capacity().min(self.scratch.capacity())
    }
    pub(crate) fn max_events_per_block(&self) -> usize {
        self.pair.max_events_per_block()
    }
    pub(crate) fn cut_speculative_gate_deadlines_at(&mut self, performance_frame: u64) {
        for occurrence in &mut self.scratch {
            occurrence.gain_frozen = true;
        }
        let tail = self.max_release_tail_frames();
        for occurrence in &mut self.scratch {
            if !occurrence.note_off_sent && occurrence.gate_end_frame > performance_frame {
                occurrence.gate_end_frame = performance_frame;
                occurrence.quiet_deadline_frame = performance_frame.saturating_add(tail);
            }
        }
    }
    /// Release one contributor in the existing source kernel. Other tracks'
    /// occurrences and feedback state remain owned by this same runtime.
    pub(crate) fn cut_contributor_speculative_at(&mut self, track: TrackId, frame: u64) {
        let tail = self.max_release_tail_frames();
        for occurrence in &mut self.scratch {
            if occurrence.signature.key().track == track {
                occurrence.gain_frozen = true;
                if !occurrence.note_off_sent && occurrence.gate_end_frame > frame {
                    occurrence.gate_end_frame = frame;
                    occurrence.quiet_deadline_frame = frame.saturating_add(tail);
                }
            }
        }
    }

    pub(crate) fn cut_contributor_at(&mut self, track: TrackId, frame: u64) {
        for occurrence in &mut self.primary {
            if occurrence.signature.key().track == track {
                occurrence.gain_frozen = true;
            }
        }
        self.reconcile_gate_deadlines_at(frame, |signature| {
            (signature.key().track == track).then_some(frame)
        });
    }

    pub(crate) fn can_admit_contributor_chase(&self) -> bool {
        self.can_admit_contributor_chases(1)
    }

    pub(crate) fn can_admit_contributor_chases(&self, additional: usize) -> bool {
        self.is_source_owner()
            && self.pair.supports_occurrence_gain()
            && self
                .primary
                .len()
                .checked_add(self.transition_live_count(false))
                .and_then(|used| used.checked_add(additional))
                .is_some_and(|needed| {
                    needed
                        <= self
                            .max_active_occurrences()
                            .min(MAX_MUTABLE_OCCURRENCE_PROOFS)
                })
    }

    pub(crate) fn max_active_occurrences(&self) -> usize {
        self.pair.max_active_occurrences()
    }

    /// The pair's admission-time `steals_releasing_voices` declaration.
    pub(crate) const fn steals_releasing_voices(&self) -> bool {
        self.pair.steals_releasing_voices()
    }

    pub(crate) fn max_release_tail_frames(&self) -> u64 {
        self.pair.max_release_tail_frames()
    }

    pub(crate) fn proofs(&self) -> impl Iterator<Item = MutableOccurrence> + '_ {
        self.primary.iter().copied()
    }

    /// Apply already validated deadlines to both inherited ledger twins.
    /// The caller proves these exact held IDs belong to the candidate stream;
    /// no arithmetic or fallible work remains once runtime inheritance starts.
    pub(crate) fn retime_held_gates(
        &mut self,
        retime: impl Fn(&MutableOccurrence) -> Option<(u64, u64)>,
    ) {
        for proof in self.primary.iter_mut().chain(self.scratch.iter_mut()) {
            if !proof.note_off_sent
                && let Some((gate, quiet)) = retime(proof)
            {
                proof.gate_end_frame = gate;
                proof.quiet_deadline_frame = quiet;
            }
        }
    }

    /// Retarget held authored occurrences without creating a second source.
    /// The source-owned age advances even while stopped monitoring renders.
    pub(crate) fn retarget_authored_contributor(
        &mut self,
        track: TrackId,
        muted: bool,
        sample_rate: u32,
    ) -> bool {
        let Some(age) = self.live.as_ref().map(|live| live.age) else {
            return false;
        };
        if !self.pair.supports_occurrence_gain() || sample_rate == 0 {
            return false;
        }
        let frames = u64::from(sample_rate.div_ceil(200).max(1));
        for occurrence in &mut self.primary {
            if occurrence.signature.key().track != track || (!muted && occurrence.note_off_sent) {
                continue;
            }
            let current = occurrence
                .contributor_fade
                .map_or(1.0, |fade| fade.value(age));
            occurrence.contributor_fade = Some(ContributorFade {
                start_age: age,
                frames,
                start_bits: current.to_bits(),
                muted,
            });
            if !muted {
                occurrence.gain_frozen = false;
            }
        }
        true
    }

    /// Retain held live IDs through the same source-age contributor ramp.
    pub(crate) fn retarget_live_contributor(
        &mut self,
        track: TrackId,
        muted: bool,
        sample_rate: u32,
    ) -> bool {
        if !self.pair.supports_occurrence_gain() || sample_rate == 0 {
            return false;
        }
        let Some(live) = &mut self.live else {
            return false;
        };
        let frames = u64::from(sample_rate.div_ceil(200).max(1));
        for voice in live.primary.iter_mut().flatten() {
            if voice.input.track != track || voice.quiet_age.is_some() || voice.release_requested {
                continue;
            }
            let current = voice
                .contributor_fade
                .map_or(1.0, |fade| fade.value(live.age));
            voice.contributor_fade = Some(ContributorFade {
                start_age: live.age,
                frames,
                start_bits: current.to_bits(),
                muted,
            });
        }
        true
    }

    /// Release inherited voices at a section cut. The destination can
    /// replay the exact same authored notes before these tails go quiet.
    pub(crate) fn release_for_arrangement_jump(&mut self, performance_frame: u64) {
        self.cut_gate_deadlines_at(performance_frame);
        for occurrence in &mut self.primary {
            occurrence.signature.before_jump = true;
        }
    }

    /// Cut still-gated occurrences at a publication boundary when the
    /// candidate has no enabled instrument. The runtime receives the matching
    /// frame-zero NoteOff in its next segment; feedback and release state stay
    /// owned and are not reset.
    pub(crate) fn cut_gate_deadlines_at(&mut self, performance_frame: u64) {
        for occurrence in &mut self.primary {
            occurrence.gain_frozen = true;
        }
        self.reconcile_gate_deadlines_at(performance_frame, |_| Some(performance_frame));
    }

    /// Apply admitted per-occurrence gate cuts without resetting voices or
    /// changing their dispatch identity. The existing event path emits the
    /// NoteOff at the exact future offset, or zero at a publication cutoff.
    pub(crate) fn reconcile_gate_deadlines_at(
        &mut self,
        performance_frame: u64,
        mut cutoff: impl FnMut(MutableOccurrenceSignature) -> Option<u64>,
    ) {
        let release_tail_frames = self.max_release_tail_frames();
        for occurrence in &mut self.primary {
            if !occurrence.note_off_sent
                && occurrence.gate_end_frame > performance_frame
                && let Some(deadline) = cutoff(occurrence.signature)
                    .map(|deadline| deadline.max(performance_frame))
                    .filter(|deadline| *deadline < occurrence.gate_end_frame)
            {
                occurrence.gate_end_frame = deadline;
                occurrence.quiet_deadline_frame = deadline.saturating_add(release_tail_frames);
            }
        }
    }
}
