use super::{
    dsp::{FilterDelayScalar, pan_gains, tap_bandpass},
    settings::{BINDINGS, Settings},
};
use hex_dsp::flush_quiet;
use hex_lattice::{
    NativeInstrumentClock, NativeParameterAutomation, OwnedProcessorRuntime, StereoFrame,
};
use hex_lattice_contract::{DeviceContractError, ParameterId};
use std::any::Any;

pub struct FilterDelayRuntime {
    settings: Settings,
    rate: u32,
    tail_limit: u32,
    ring: crate::transactional_ring::TransactionalRing<[f32; 3]>,
    primary: FilterDelayScalar,
    speculative: FilterDelayScalar,
    open: bool,
    direct_commit: bool,
}

impl FilterDelayRuntime {
    pub(super) fn new(
        settings: Settings,
        rate: u32,
        tail_limit: u32,
        ring: crate::transactional_ring::TransactionalRing<[f32; 3]>,
        scalar: FilterDelayScalar,
    ) -> Self {
        Self {
            settings,
            rate,
            tail_limit,
            ring,
            primary: scalar,
            speculative: scalar,
            open: false,
            direct_commit: false,
        }
    }

    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        Some((size_of::<Self>(), self.ring.storage_bytes()?))
    }

    #[inline(always)]
    fn read_tap(&self, tap: usize, delay_frames: f64) -> f64 {
        let scratch = self.ring.scratch();
        let len = scratch.len();
        let valid = self.speculative.valid;
        if valid == 0 {
            return 0.0;
        }
        let clamped = delay_frames.clamp(1.0, (len.saturating_sub(2)) as f64);
        let whole = clamped.floor() as usize;
        let frac = clamped - whole as f64;
        let s0 = if whole <= valid {
            let idx = (self.speculative.next + len - whole) % len;
            f64::from(scratch[idx][tap])
        } else {
            0.0
        };
        let s1 = if whole < valid {
            let idx = (self.speculative.next + len - (whole + 1)) % len;
            f64::from(scratch[idx][tap])
        } else {
            0.0
        };
        s0 + (s1 - s0) * frac
    }

    #[inline(always)]
    fn process_frame(&mut self, frame: &mut StereoFrame, bypassed: bool) {
        let in_l = if frame[0].is_finite() {
            f64::from(frame[0])
        } else {
            0.0
        };
        let in_r = if frame[1].is_finite() {
            f64::from(frame[1])
        } else {
            0.0
        };
        let sr = f64::from(self.rate);
        let samples_per_ms = sr * 1e-3;
        let dry_gain = self.speculative.dry_gain.advance();

        let inputs = [in_l, 0.5 * (in_l + in_r), in_r];
        let mut wet_l = 0.0;
        let mut wet_r = 0.0;
        let mut write_entry = [0.0_f32; 3];
        let mut max_tap_energy = 0.0_f64;
        let silent_input = in_l == 0.0 && in_r == 0.0;
        let had_active_history = self.speculative.valid > 0;

        for tap in 0..3 {
            let delay_ms = self.speculative.taps[tap].time_ms.advance();
            let feedback = self.speculative.taps[tap].feedback.advance();
            let freq_moving = !self.speculative.taps[tap].freq_hz.is_settled()
                || !self.speculative.taps[tap].width.is_settled();
            let freq_hz = self.speculative.taps[tap].freq_hz.advance();
            let width = self.speculative.taps[tap].width.advance();
            if freq_moving {
                self.speculative.taps[tap].bp = tap_bandpass(freq_hz, width, self.rate);
            }
            let vol = self.speculative.taps[tap].volume.advance();
            let pan_moving = !self.speculative.taps[tap].pan.is_settled();
            let pan = self.speculative.taps[tap].pan.advance();
            if pan_moving {
                let (pl, pr) = pan_gains(pan);
                self.speculative.taps[tap].pan_l = pl;
                self.speculative.taps[tap].pan_r = pr;
            }
            let bp = self.speculative.taps[tap].bp;
            let (pl, pr) = (
                self.speculative.taps[tap].pan_l,
                self.speculative.taps[tap].pan_r,
            );

            let delayed = self.read_tap(tap, delay_ms * samples_per_ms);
            let filtered_in = self.speculative.taps[tap].filter.process(inputs[tap], bp);
            let fed = filtered_in + delayed * feedback;
            // C1-continuous soft knee: exact unity below 1.0, smoothly bounded in (-2.0, 2.0).
            let abs_fed = fed.abs();
            let stored = if abs_fed > 1.0 {
                fed.signum() * (1.0 + hex_dsp::fast_tanh_f64(abs_fed - 1.0))
            } else {
                fed
            };
            let stored_clean = flush_quiet(stored);
            write_entry[tap] = stored_clean as f32;
            max_tap_energy = max_tap_energy.max(delayed.abs()).max(stored_clean.abs());

            wet_l += delayed * vol * pl;
            wet_r += delayed * vol * pr;
        }

        let tail_gain = if silent_input {
            if !had_active_history && max_tap_energy == 0.0 {
                0.0
            } else {
                self.speculative.silent_frames = self
                    .speculative
                    .silent_frames
                    .saturating_add(1)
                    .min(self.tail_limit);
                let remaining = self
                    .tail_limit
                    .saturating_sub(self.speculative.silent_frames);
                let fade_len = 256_u32.min(self.tail_limit).max(1);
                if remaining < fade_len {
                    f64::from(remaining) / f64::from(fade_len)
                } else {
                    1.0
                }
            }
        } else {
            self.speculative.silent_frames = 0;
            1.0
        };

        if silent_input && self.speculative.silent_frames >= self.tail_limit {
            self.speculative.valid = 0;
            for tap in &mut self.speculative.taps {
                tap.filter = super::dsp::BiquadState::default();
            }
        } else if !silent_input || had_active_history || max_tap_energy > 0.0 {
            let len = self.ring.len();
            let pos = self.speculative.next;
            self.ring.scratch_mut()[pos] = write_entry;
            self.speculative.next = (pos + 1) % len;
            if self.speculative.valid < len {
                self.speculative.valid += 1;
            }
            self.ring.mark_written_one();
        }

        if !bypassed {
            *frame = [
                (in_l * dry_gain + wet_l * tail_gain) as f32,
                (in_r * dry_gain + wet_r * tail_gain) as f32,
            ];
        }
    }

    fn flush_filters(&mut self) {
        for tap in &mut self.speculative.taps {
            tap.filter.flush();
        }
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        if self.speculative.is_quiescent(self.tail_limit)
            && self.speculative.all_smoothers_settled()
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        for frame in frames {
            self.process_frame(frame, bypassed);
        }
        self.flush_filters();
    }

    fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if !self.open {
            self.begin_block();
        }
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved =
            self.speculative
                .controls
                .resolve_block(&BINDINGS, values, frames.len())?;
        if resolved.is_constant_block() {
            if let Some(next) =
                self.speculative
                    .controls
                    .sample(&BINDINGS, &mut resolved, values, 0)?
            {
                self.speculative.retarget(next.effective());
                self.speculative.controls.install(next);
            }
            self.process_frames(frames, bypassed);
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) =
                self.speculative
                    .controls
                    .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                self.speculative.retarget(next.effective());
                self.speculative.controls.install(next);
            }
            self.process_frame(frame, bypassed);
        }
        self.flush_filters();
        Ok(())
    }
}

impl OwnedProcessorRuntime for FilterDelayRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.primary.controls.supports(&BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automation);

    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        let (inline, [a, b]) = self.control_storage()?;
        inline.checked_add(a)?.checked_add(b)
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
        if !self.open {
            self.begin_block();
        }
        self.process_frames(frames, false);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block(frames, resources);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        if !self.open {
            self.begin_block();
        }
        self.process_frames(frames, true);
    }
    fn commit_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        self.ring.commit();
        self.primary = self.speculative;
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
                self.ring.commit();
                self.primary = self.speculative;
                self.open = false;
            }
        }
        true
    }
    fn reset(&mut self) {
        let admitted = std::array::from_fn(|i| self.primary.controls.admitted(i));
        if let Ok(fresh) = FilterDelayScalar::new(self.settings, self.rate, admitted) {
            self.primary = fresh;
            self.speculative = fresh;
        }
        self.ring.reset_tracking(0);
        self.open = self.direct_commit;
    }
    fn committed_is_quiescent(&self) -> bool {
        if self.direct_commit {
            self.speculative.is_quiescent(self.tail_limit)
        } else {
            self.primary.is_quiescent(self.tail_limit)
        }
    }
    fn speculative_is_quiescent(&self) -> bool {
        self.speculative.is_quiescent(self.tail_limit)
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
            let len = old.ring.len();
            let start = (old.primary.next + len - old.primary.valid) % len;
            self.ring
                .copy_committed_range_from(&old.ring, start, old.primary.valid);
            self.primary.next = old.primary.next;
            self.primary.valid = old.primary.valid;
            self.primary.silent_frames = old.primary.silent_frames;
            self.primary.dry_gain.inherit_value(&old.primary.dry_gain);
            for (dst, src) in self.primary.taps.iter_mut().zip(&old.primary.taps) {
                dst.filter = src.filter;
                dst.time_ms.inherit_value(&src.time_ms);
                dst.feedback.inherit_value(&src.feedback);
                dst.freq_hz.inherit_value(&src.freq_hz);
                dst.width.inherit_value(&src.width);
                dst.volume.inherit_value(&src.volume);
                dst.pan.inherit_value(&src.pan);
                let (pl, pr) = pan_gains(dst.pan.value());
                dst.pan_l = pl;
                dst.pan_r = pr;
                dst.bp = tap_bandpass(dst.freq_hz.value(), dst.width.value(), self.rate);
            }
            let self_automated = BINDINGS
                .iter()
                .any(|b| self.primary.controls.supports(&BINDINGS, b.descriptor.id));
            let old_automated = BINDINGS
                .iter()
                .any(|b| old.primary.controls.supports(&BINDINGS, b.descriptor.id));
            if self_automated && old_automated {
                self.primary.controls.inherit(&old.primary.controls);
                self.primary
                    .dry_gain
                    .set_target(old.primary.dry_gain.target());
                for (dst, src) in self.primary.taps.iter_mut().zip(&old.primary.taps) {
                    dst.time_ms.set_target(src.time_ms.target());
                    dst.feedback.set_target(src.feedback.target());
                    dst.freq_hz.set_target(src.freq_hz.target());
                    dst.width.set_target(src.width.target());
                    dst.volume.set_target(src.volume.target());
                    dst.pan.set_target(src.pan.target());
                }
            }
            self.speculative = self.primary;
            self.ring.reset_tracking(self.primary.next);
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
