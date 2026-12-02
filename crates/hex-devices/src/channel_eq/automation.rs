//! Sample-accurate automation fast paths and per-frame fallback for Channel EQ.

use super::{
    STATE_WORDS,
    filter_bank::{db_to_linear, peaking_with_cached_gain, proportional_mid_q},
    kernels::{
        SPEC_CHUNK_FRAMES, frames_all_safe_nonzero, process_frame_split, run_hpf_low_spec_leaf,
        run_mid_high_spec_leaf, run_varying_mid_high_spec_leaf,
    },
    parameter,
    runtime::ChannelEqRuntime,
    settings::BINDINGS,
};
use hex_dsp::{BiquadCoefficients, flush_quiet};
use hex_lattice::StereoFrame;
use hex_lattice_contract::{DeviceContractError, ParameterValue};

impl ChannelEqRuntime {
    #[inline(never)]
    fn process_automated_output_gain_fast(
        &mut self,
        frames: &mut [StereoFrame],
        resolved: &mut crate::parameter_binding::Resolved<STATE_WORDS>,
        varying_slot: usize,
        lane_values: &[Option<ParameterValue>],
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let hpf_mix = self.hpf_mix.value();
        let hpf = self.filters.hpf;
        let low = self.filters.low;
        let mid = self.filters.mid;
        let high = self.filters.high;
        let silence_limit = self.base.silence_frames;
        let mut work_buf = [[0.0_f64; 2]; SPEC_CHUNK_FRAMES];
        let mut gains = [0.0_f64; SPEC_CHUNK_FRAMES];
        let mut base_offset = 0_usize;
        for chunk in frames.chunks_mut(SPEC_CHUNK_FRAMES) {
            let n = chunk.len();
            for (i, slot) in gains[..n].iter_mut().enumerate() {
                let offset = base_offset + i;
                if offset > 0
                    && self
                        .controls
                        .update_initialized_single_varying(
                            &BINDINGS,
                            resolved,
                            varying_slot,
                            lane_values[offset],
                        )?
                        .is_some()
                {
                    let db = self.controls.effective_ref().output_gain_db;
                    self.output_db.set_target(f64::from(db));
                }
                if !self.output_db.is_settled() {
                    let db = self.output_db.advance();
                    self.filters.output_gain = db_to_linear(db);
                }
                *slot = self.filters.output_gain;
            }
            base_offset += n;
            let mut ch = self.channels;
            let [ch_l, ch_r] = &mut ch;
            let ok0 = run_hpf_low_spec_leaf(
                chunk,
                &mut work_buf[..n],
                hpf,
                low,
                hpf_mix,
                &mut ch_l.hpf,
                &mut ch_r.hpf,
                &mut ch_l.low,
                &mut ch_r.low,
            );
            let ok1 = run_mid_high_spec_leaf(
                &mut work_buf[..n],
                mid,
                high,
                &mut ch_l.mid,
                &mut ch_r.mid,
                &mut ch_l.high,
                &mut ch_r.high,
            );
            if ok0 && ok1 {
                self.channels = ch;
                self.silent_frames = 0;
                self.history_clear = false;
                if !bypassed {
                    for ((dst, &src), &g) in chunk
                        .iter_mut()
                        .zip(work_buf[..n].iter())
                        .zip(gains[..n].iter())
                    {
                        *dst = [
                            flush_quiet(src[0] * g) as f32,
                            flush_quiet(src[1] * g) as f32,
                        ];
                    }
                }
            } else {
                let mut bank = self.filters;
                for (frame, &g) in chunk.iter_mut().zip(gains[..n].iter()) {
                    bank.output_gain = g;
                    if bypassed {
                        process_frame_split::<true>(
                            &mut self.channels,
                            &mut self.silent_frames,
                            &mut self.history_clear,
                            silence_limit,
                            &bank,
                            hpf_mix,
                            frame,
                        );
                    } else {
                        process_frame_split::<false>(
                            &mut self.channels,
                            &mut self.silent_frames,
                            &mut self.history_clear,
                            silence_limit,
                            &bank,
                            hpf_mix,
                            frame,
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn process_automated_mid_freq_fast(
        &mut self,
        frames: &mut [StereoFrame],
        resolved: &mut crate::parameter_binding::Resolved<STATE_WORDS>,
        varying_slot: usize,
        lane_values: &[Option<ParameterValue>],
        bypassed: bool,
        rate: f64,
        max_hz: f64,
    ) -> Result<(), DeviceContractError> {
        let hpf_mix = self.hpf_mix.value();
        let hpf = self.filters.hpf;
        let low = self.filters.low;
        let high = self.filters.high;
        let output_gain = self.filters.output_gain;
        let mid_db = self.mid_db.value();
        let mid_active = mid_db.abs() >= 1.0e-5;
        if mid_active && mid_db != self.filters.mid_cache_db {
            self.filters.mid_cache_db = mid_db;
            self.filters.mid_cache_a = 10.0_f64.powf(mid_db / 40.0);
            self.filters.mid_cache_two_q = 2.0 * proportional_mid_q(mid_db);
        }
        let mid_a = self.filters.mid_cache_a;
        let mid_two_q = self.filters.mid_cache_two_q;
        let silence_limit = self.base.silence_frames;
        let mut work_buf = [[0.0_f64; 2]; SPEC_CHUNK_FRAMES];
        let mut mid_coeffs = [BiquadCoefficients::IDENTITY; SPEC_CHUNK_FRAMES];
        let mut base_offset = 0_usize;
        for chunk in frames.chunks_mut(SPEC_CHUNK_FRAMES) {
            let n = chunk.len();
            for (i, slot) in mid_coeffs[..n].iter_mut().enumerate() {
                let offset = base_offset + i;
                if offset > 0
                    && self
                        .controls
                        .update_initialized_single_varying(
                            &BINDINGS,
                            resolved,
                            varying_slot,
                            lane_values[offset],
                        )?
                        .is_some()
                {
                    let hz = self.controls.effective_ref().mid_freq_hz;
                    self.mid_hz.set_target(f64::from(hz));
                }
                let hz = self.mid_hz.advance();
                *slot = if mid_active {
                    peaking_with_cached_gain(hz.clamp(20.0, max_hz), rate, mid_two_q, mid_a)
                } else {
                    BiquadCoefficients::IDENTITY
                };
            }
            base_offset += n;
            let mut ch = self.channels;
            let [ch_l, ch_r] = &mut ch;
            let ok0 = run_hpf_low_spec_leaf(
                chunk,
                &mut work_buf[..n],
                hpf,
                low,
                hpf_mix,
                &mut ch_l.hpf,
                &mut ch_r.hpf,
                &mut ch_l.low,
                &mut ch_r.low,
            );
            let ok1 = run_varying_mid_high_spec_leaf(
                &mut work_buf[..n],
                &mid_coeffs[..n],
                high,
                mid_active,
                &mut ch_l.mid,
                &mut ch_r.mid,
                &mut ch_l.high,
                &mut ch_r.high,
            );
            if ok0 && ok1 {
                self.channels = ch;
                self.silent_frames = 0;
                self.history_clear = false;
                if !bypassed {
                    for (dst, &src) in chunk.iter_mut().zip(work_buf[..n].iter()) {
                        *dst = [
                            flush_quiet(src[0] * output_gain) as f32,
                            flush_quiet(src[1] * output_gain) as f32,
                        ];
                    }
                }
            } else {
                let mut bank = self.filters;
                for (frame, &mid_c) in chunk.iter_mut().zip(mid_coeffs[..n].iter()) {
                    bank.mid = mid_c;
                    if bypassed {
                        process_frame_split::<true>(
                            &mut self.channels,
                            &mut self.silent_frames,
                            &mut self.history_clear,
                            silence_limit,
                            &bank,
                            hpf_mix,
                            frame,
                        );
                    } else {
                        process_frame_split::<false>(
                            &mut self.channels,
                            &mut self.silent_frames,
                            &mut self.history_clear,
                            silence_limit,
                            &bank,
                            hpf_mix,
                            frame,
                        );
                    }
                }
            }
            self.filters.mid = mid_coeffs[n - 1];
        }
        Ok(())
    }

    pub(super) fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        if resolved.is_constant_block() {
            if let Some(next) = self.controls.sample(&BINDINGS, &mut resolved, values, 0)? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frames(frames, bypassed);
            return Ok(());
        }
        let rate = f64::from(self.base.sample_rate);
        let max_hz = (rate * 0.45).max(100.0);
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let first = lane_values[0];
            if lane_values[1..frames.len()].iter().all(|&v| v == first) {
                if let Some(next) = self.controls.sample_single_varying(
                    &BINDINGS,
                    &mut resolved,
                    varying_slot,
                    first,
                )? {
                    self.apply_targets(next.effective());
                    self.controls.install(next);
                }
                self.process_frames(frames, bypassed);
                return Ok(());
            }
            if let Some(next) = self.controls.sample_single_varying(
                &BINDINGS,
                &mut resolved,
                varying_slot,
                first,
            )? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            if varying_id == parameter::OUTPUT_GAIN
                && self.hpf_mix.is_settled()
                && self.low_db.is_settled()
                && self.mid_db.is_settled()
                && self.mid_hz.is_settled()
                && self.high_db.is_settled()
                && frames_all_safe_nonzero(frames)
            {
                return self.process_automated_output_gain_fast(
                    frames,
                    &mut resolved,
                    varying_slot,
                    &lane_values[..frames.len()],
                    bypassed,
                );
            }
            if varying_id == parameter::MID_FREQ
                && self.hpf_mix.is_settled()
                && self.low_db.is_settled()
                && self.mid_db.is_settled()
                && self.high_db.is_settled()
                && self.output_db.is_settled()
                && frames_all_safe_nonzero(frames)
            {
                return self.process_automated_mid_freq_fast(
                    frames,
                    &mut resolved,
                    varying_slot,
                    &lane_values[..frames.len()],
                    bypassed,
                    rate,
                    max_hz,
                );
            }
            self.process_frame(&mut frames[0], bypassed, rate, max_hz);
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                if let Some(slot_idx) = self.controls.update_initialized_single_varying(
                    &BINDINGS,
                    &mut resolved,
                    varying_slot,
                    lane_values[offset],
                )? {
                    let effective = *self.controls.effective_ref();
                    self.apply_single_target(slot_idx, effective);
                }
                self.process_frame(frame, bypassed, rate, max_hz);
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frame(frame, bypassed, rate, max_hz);
        }
        Ok(())
    }
}
