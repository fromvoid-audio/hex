//! Undo-log custody, history inheritance/transfer, and `OwnedProcessorRuntime`
//! trait implementation for Delay (`Runtime`).
use super::*;

impl Runtime {
    #[cfg(test)]
    pub(in crate::delay) fn committed_frequency_and_feedback(&self) -> (f64, f64) {
        (self.primary.frequency, self.primary.feedback)
    }

    #[inline(always)]
    pub(super) fn record_undo_span(&mut self, start: usize, count: usize) {
        if self.direct_commit {
            return;
        }
        self.ring.record_undo_span(start, count);
    }

    fn inherit_scalars(&mut self, old: Scalar, old_settings: Settings) {
        self.pristine = false;
        let mut controls = self.primary.controls;
        controls.inherit(&old.controls);
        self.primary = old;
        self.primary.controls = controls;
        (self.primary.dry_gain, self.primary.wet_gain) = mix_gains(
            self.primary.mix,
            self.primary.controls.effective_ref().flags.equal_loudness,
        );
        // Bound targets are installed by the next borrowed sample/fallback.
        // Only unbound canonical controls retime this shared ramp immediately.
        let mut unbound = old_settings;
        for binding in &automation::BINDINGS {
            let id = binding.descriptor.id;
            unbound.set(id, self.settings.value(id));
        }
        if self.settings != unbound {
            let ramp_frames = self.rate.div_ceil(100);
            self.primary.retime_all_mismatched(ramp_frames);
        }
        self.speculative = self.primary;
        self.ring.reset_tracking(self.primary.next);
        self.open = false;
    }

    #[inline(always)]
    pub(super) fn max_delay_frames(&self) -> f64 {
        self.ring.len().saturating_sub(4) as f64
    }

    /// Actual exclusive box and both independently reserved ring capacities.
    /// This read-only accounting view exposes no ring contents or custody.
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        Some((std::mem::size_of::<Self>(), self.ring.storage_bytes()?))
    }
}

impl OwnedProcessorRuntime for Runtime {
    fn supports_parameter_automation(&self, id: hex_lattice_contract::ParameterId) -> bool {
        self.primary.controls.supports(&automation::BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automation);

    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        let (inline, [committed, scratch]) = self.control_storage()?;
        inline.checked_add(committed)?.checked_add(scratch)
    }
    fn begin_block(&mut self) {
        if self.direct_commit {
            return;
        }
        if self.open {
            self.rollback_block();
        }
        self.ring.begin_block(self.speculative.next);
        self.open = true;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process(frames, None, false);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process(frames, clock, false);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process(frames, clock, true);
    }
    fn commit_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        self.primary = self.speculative;
        self.ring.commit();
        self.open = false;
    }
    fn rollback_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        self.ring.rollback();
        self.speculative = self.primary;
        self.open = false;
    }
    fn set_direct_commit(&mut self, enabled: bool) -> bool {
        if enabled {
            if !self.direct_commit {
                if !self.open {
                    self.begin_block();
                }
                self.direct_commit = true;
            }
        } else if self.direct_commit {
            self.direct_commit = false;
            if self.open {
                self.primary = self.speculative;
                self.ring.commit();
                self.open = false;
            }
        }
        true
    }
    fn begin_output_tail(&mut self) {
        self.pristine = false;
        self.releasing = true;
    }
    fn reset(&mut self) {
        self.pristine = false;
        self.releasing = false;
        let admitted = std::array::from_fn(|i| self.primary.controls.admitted(i));
        let mut s = Scalar::new(self.settings, self.rate, admitted, self.max_delay_frames());
        s.stale_slots = true;
        self.primary = s;
        self.speculative = s;
        self.ring.reset_tracking(0);
        self.open = self.direct_commit;
    }
    fn committed_is_quiescent(&self) -> bool {
        let scalar = if self.direct_commit {
            &self.speculative
        } else {
            &self.primary
        };
        scalar.quiet(scalar.controls.effective_ref().flags.freeze && !self.releasing)
    }
    fn speculative_is_quiescent(&self) -> bool {
        self.speculative
            .quiet(self.speculative.controls.effective_ref().flags.freeze && !self.releasing)
    }
    fn can_inherit_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        old.as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| !self.open && !old.open && self.rate == old.rate)
    }
    fn inherit_from(&mut self, old: &dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        if let Some(old) = old.as_any().downcast_ref::<Self>() {
            if self.ring.len() == old.ring.len() {
                let start =
                    (old.primary.next + old.ring.len() - old.primary.valid) % old.ring.len();
                self.ring
                    .copy_committed_range_from(&old.ring, start, old.primary.valid);
                self.inherit_scalars(old.primary, old.settings);
            } else {
                // Cross-tier inheritance: copy the most recent chronological frames
                // that fit the new ring and re-index cursor/valid/nonzero cleanly.
                let new_len = self.ring.len();
                let old_len = old.ring.len();
                let copy_len = old.primary.valid.min(new_len);
                let start = (old.primary.next + old_len - copy_len) % old_len;
                let first = copy_len.min(old_len - start);
                let old_scratch = old.ring.scratch();
                let dst_scratch = self.ring.scratch_mut();
                dst_scratch[..first].copy_from_slice(&old_scratch[start..start + first]);
                dst_scratch[first..copy_len].copy_from_slice(&old_scratch[..copy_len - first]);
                let mut inherited = old.primary;
                inherited.next = copy_len % new_len;
                inherited.valid = copy_len;
                if copy_len < old.primary.valid {
                    inherited.nonzero = self.ring.scratch()[..copy_len]
                        .iter()
                        .filter(|f| **f != [0.0; 2])
                        .count();
                }
                let max_time = self.max_delay_frames();
                inherited.times = [
                    inherited.times[0].min(max_time),
                    inherited.times[1].min(max_time),
                ];
                inherited.old_times = [
                    inherited.old_times[0].min(max_time),
                    inherited.old_times[1].min(max_time),
                ];
                self.inherit_scalars(inherited, old.settings);
            }
            self.primary.stale_slots = true;
            self.speculative.stale_slots = true;
        }
    }
    fn transfer_history_from(&mut self, old: &mut dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        let same_len = old
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|o| self.ring.len() == o.ring.len());
        if !same_len {
            self.inherit_from(old);
            if let Some(old) = old.as_any_mut().and_then(|v| v.downcast_mut::<Self>()) {
                old.reset();
            }
            return;
        }
        if let Some(old) = old.as_any_mut().and_then(|v| v.downcast_mut::<Self>()) {
            self.ring.swap_buffers(&mut old.ring);
            self.inherit_scalars(old.primary, old.settings);
            old.reset();
        }
    }
    fn can_fork_timing_without_signal_history_from(
        &self,
        previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|old| {
            self.pristine
                && self.primary.valid == 0
                && self.speculative.valid == 0
                && !self.open
                && !old.open
                && !old.releasing
                && self.rate == old.rate
                && self.settings == old.settings
                && !self.settings.flag(FREEZE)
                && !old.primary.controls.effective_ref().flags.freeze
                && self.ring.len() == old.ring.len()
        })
    }
    fn fork_timing_without_signal_history_from(
        &mut self,
        previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        if !self.can_fork_timing_without_signal_history_from(previous) {
            return false;
        }
        let Some(old) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        let mut controls = self.primary.controls;
        controls.inherit(&old.primary.controls);
        let mut scalar = old.primary;
        scalar.controls = controls;
        scalar.nonzero = 0;
        scalar.filters = scalar.filters.map(BandPass::without_signal_memory);
        self.primary = scalar;
        self.speculative = scalar;
        self.ring.reset_tracking(scalar.next);
        self.pristine = false;
        true
    }
    fn can_split_tail_input_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        self.can_fork_timing_without_signal_history_from(previous)
    }
    fn can_retarget_parameters_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        self.can_inherit_from(old)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}
