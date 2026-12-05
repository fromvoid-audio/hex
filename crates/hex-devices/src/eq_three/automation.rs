//! Sample-accurate automation fast paths and per-frame fallback for EQ Three.

use super::{
    STATE_WORDS,
    crossover::{CrossoverPair, effective_frequencies},
    kernels::{
        STEADY_CHUNK_FRAMES, frames_all_safe_nonzero, process_frame_split,
        run_chunk_crossover_spec, run_stereo_cascade_1_spec, run_stereo_cascade_2_out_spec,
        run_stereo_cascade_2_spec, run_stereo_cascade_4_out_spec, run_stereo_cascade_4_spec,
        tdf2_unflushed_stereo,
    },
    parameter,
    runtime::EqThreeRuntime,
    settings::BINDINGS,
};
use hex_dsp::{QUIET_FLOOR, flush_quiet};
use hex_lattice::StereoFrame;
use hex_lattice_contract::{DeviceContractError, ParameterValue};

#[derive(Clone, Copy)]
struct FreqLowFastParams {
    fh_raw: f64,
    gains: [f64; 3],
}

impl EqThreeRuntime {
    #[inline(never)]
    fn process_automated_gains_fast<const SLOPE_48: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        resolved: &mut crate::parameter_binding::Resolved<STATE_WORDS>,
        varying_slot: usize,
        lane_values: &[Option<ParameterValue>],
    ) -> Result<(), DeviceContractError> {
        let silence_limit = self.base.silence_frames;
        let mut low_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut upper_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut mid_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut chunk_gains = [[0.0_f64; 3]; STEADY_CHUNK_FRAMES];
        let mut base_offset = 0_usize;
        for chunk in frames.chunks_mut(STEADY_CHUNK_FRAMES) {
            let n = chunk.len();
            for (i, slot) in chunk_gains[..n].iter_mut().enumerate() {
                let offset = base_offset + i;
                if offset > 0
                    && let Some(slot_idx) = self.controls.update_initialized_single_varying(
                        &BINDINGS,
                        resolved,
                        varying_slot,
                        lane_values[offset],
                    )?
                {
                    let effective = *self.controls.effective_ref();
                    self.apply_single_target(slot_idx, effective);
                }
                *slot = [
                    self.gains[0].advance(),
                    self.gains[1].advance(),
                    self.gains[2].advance(),
                ];
            }
            base_offset += n;
            if run_chunk_crossover_spec::<SLOPE_48>(
                chunk,
                &mut low_buf,
                &mut upper_buf,
                &mut mid_buf,
                &mut self.channels,
                &self.crossover,
            ) {
                self.silent_frames = 0;
                self.history_clear = false;
                if !BYPASSED {
                    for i in 0..n {
                        let [g0, g1, g2] = chunk_gains[i];
                        let l = flush_quiet(
                            low_buf[i][0] * g0 + mid_buf[i][0] * g1 + upper_buf[i][0] * g2,
                        );
                        let r = flush_quiet(
                            low_buf[i][1] * g0 + mid_buf[i][1] * g1 + upper_buf[i][1] * g2,
                        );
                        chunk[i] = [l as f32, r as f32];
                    }
                }
            } else {
                for (frame, &g) in chunk.iter_mut().zip(chunk_gains[..n].iter()) {
                    process_frame_split::<SLOPE_48, BYPASSED>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        g,
                        frame,
                    );
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn process_automated_freq_low_fast<const SLOPE_48: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        resolved: &mut crate::parameter_binding::Resolved<STATE_WORDS>,
        varying_slot: usize,
        lane_values: &[Option<ParameterValue>],
        params: FreqLowFastParams,
    ) -> Result<(), DeviceContractError> {
        let FreqLowFastParams { fh_raw, gains } = params;
        let rate = f64::from(self.base.sample_rate);
        let q_48 = self.base.q_48;
        let silence_limit = self.base.silence_frames;
        let mut low_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut upper_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut mid_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut chunk_fl = [0.0_f64; STEADY_CHUNK_FRAMES];
        let g0 = gains[0];
        let g1 = gains[1];
        let g2 = gains[2];
        let mut base_offset = 0_usize;
        for chunk in frames.chunks_mut(STEADY_CHUNK_FRAMES) {
            let n = chunk.len();
            for (i, slot) in chunk_fl[..n].iter_mut().enumerate() {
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
                    let hz = self.controls.effective_ref().freq_low_hz;
                    self.freq_low.set_target(f64::from(hz));
                }
                let fl = self.freq_low.advance();
                *slot = effective_frequencies(fl, fh_raw, self.base.sample_rate).0;
            }
            base_offset += n;
            let start_fl = self.crossover.eff_low_hz;
            let start_lp = self.crossover.low_lp;
            let start_hp = self.crossover.low_hp;
            let mut prev_fl = start_fl;
            let mut cur_lp = start_lp;
            let mut cur_hp = start_hp;
            let mut ch = self.channels;
            let [ch_l, ch_r] = &mut ch;
            let c = &self.crossover;
            let ok = if SLOPE_48 {
                let mut lp0_z0 = [ch_l.low_lp[0][0], ch_r.low_lp[0][0]];
                let mut lp0_z1 = [ch_l.low_lp[0][1], ch_r.low_lp[0][1]];
                let mut lp1_z0 = [ch_l.low_lp[1][0], ch_r.low_lp[1][0]];
                let mut lp1_z1 = [ch_l.low_lp[1][1], ch_r.low_lp[1][1]];
                let mut lp2_z0 = [ch_l.low_lp[2][0], ch_r.low_lp[2][0]];
                let mut lp2_z1 = [ch_l.low_lp[2][1], ch_r.low_lp[2][1]];
                let mut lp3_z0 = [ch_l.low_lp[3][0], ch_r.low_lp[3][0]];
                let mut lp3_z1 = [ch_l.low_lp[3][1], ch_r.low_lp[3][1]];
                let mut hp0_z0 = [ch_l.low_hp[0][0], ch_r.low_hp[0][0]];
                let mut hp0_z1 = [ch_l.low_hp[0][1], ch_r.low_hp[0][1]];
                let mut hp1_z0 = [ch_l.low_hp[1][0], ch_r.low_hp[1][0]];
                let mut hp1_z1 = [ch_l.low_hp[1][1], ch_r.low_hp[1][1]];
                let mut hp2_z0 = [ch_l.low_hp[2][0], ch_r.low_hp[2][0]];
                let mut hp2_z1 = [ch_l.low_hp[2][1], ch_r.low_hp[2][1]];
                let mut hp3_z0 = [ch_l.low_hp[3][0], ch_r.low_hp[3][0]];
                let mut hp3_z1 = [ch_l.low_hp[3][1], ch_r.low_hp[3][1]];
                let mut ml0 = [f64::INFINITY; 2];
                let mut ml1 = [f64::INFINITY; 2];
                let mut ml2 = [f64::INFINITY; 2];
                let mut ml3 = [f64::INFINITY; 2];
                let mut mh0 = [f64::INFINITY; 2];
                let mut mh1 = [f64::INFINITY; 2];
                let mut mh2 = [f64::INFINITY; 2];
                let mut mh3 = [f64::INFINITY; 2];
                for i in 0..n {
                    let fl = chunk_fl[i];
                    if fl != prev_fl {
                        let (lp, hp) = CrossoverPair::compute_low_side(fl, rate, true, q_48);
                        cur_lp = lp;
                        cur_hp = hp;
                        prev_fl = fl;
                    }
                    let s = [f64::from(chunk[i][0]), f64::from(chunk[i][1])];
                    let ly0 =
                        tdf2_unflushed_stereo(cur_lp[0], s, &mut lp0_z0, &mut lp0_z1, &mut ml0);
                    let ly1 =
                        tdf2_unflushed_stereo(cur_lp[1], ly0, &mut lp1_z0, &mut lp1_z1, &mut ml1);
                    let ly2 =
                        tdf2_unflushed_stereo(cur_lp[2], ly1, &mut lp2_z0, &mut lp2_z1, &mut ml2);
                    low_buf[i] =
                        tdf2_unflushed_stereo(cur_lp[3], ly2, &mut lp3_z0, &mut lp3_z1, &mut ml3);

                    let hy0 =
                        tdf2_unflushed_stereo(cur_hp[0], s, &mut hp0_z0, &mut hp0_z1, &mut mh0);
                    let hy1 =
                        tdf2_unflushed_stereo(cur_hp[1], hy0, &mut hp1_z0, &mut hp1_z1, &mut mh1);
                    let hy2 =
                        tdf2_unflushed_stereo(cur_hp[2], hy1, &mut hp2_z0, &mut hp2_z1, &mut mh2);
                    upper_buf[i] =
                        tdf2_unflushed_stereo(cur_hp[3], hy2, &mut hp3_z0, &mut hp3_z1, &mut mh3);
                }
                ch_l.low_lp = [
                    [lp0_z0[0], lp0_z1[0]],
                    [lp1_z0[0], lp1_z1[0]],
                    [lp2_z0[0], lp2_z1[0]],
                    [lp3_z0[0], lp3_z1[0]],
                ];
                ch_r.low_lp = [
                    [lp0_z0[1], lp0_z1[1]],
                    [lp1_z0[1], lp1_z1[1]],
                    [lp2_z0[1], lp2_z1[1]],
                    [lp3_z0[1], lp3_z1[1]],
                ];
                ch_l.low_hp = [
                    [hp0_z0[0], hp0_z1[0]],
                    [hp1_z0[0], hp1_z1[0]],
                    [hp2_z0[0], hp2_z1[0]],
                    [hp3_z0[0], hp3_z1[0]],
                ];
                ch_r.low_hp = [
                    [hp0_z0[1], hp0_z1[1]],
                    [hp1_z0[1], hp1_z1[1]],
                    [hp2_z0[1], hp2_z1[1]],
                    [hp3_z0[1], hp3_z1[1]],
                ];
                let min_l = ml0[0]
                    .min(ml1[0])
                    .min(ml2[0])
                    .min(ml3[0])
                    .min(mh0[0])
                    .min(mh1[0])
                    .min(mh2[0])
                    .min(mh3[0]);
                let min_r = ml0[1]
                    .min(ml1[1])
                    .min(ml2[1])
                    .min(ml3[1])
                    .min(mh0[1])
                    .min(mh1[1])
                    .min(mh2[1])
                    .min(mh3[1]);
                let low_ok = min_l >= QUIET_FLOOR
                    && min_r >= QUIET_FLOOR
                    && ch_l.low_lp.iter().flatten().all(|v| v.is_finite())
                    && ch_r.low_lp.iter().flatten().all(|v| v.is_finite())
                    && ch_l.low_hp.iter().flatten().all(|v| v.is_finite())
                    && ch_r.low_hp.iter().flatten().all(|v| v.is_finite());
                low_ok
                    & run_stereo_cascade_2_spec(
                        &mut low_buf[..n],
                        c.low_phase_ap[0],
                        c.low_phase_ap[1],
                        &mut ch_l.low_ap,
                        &mut ch_r.low_ap,
                    )
                    & run_stereo_cascade_4_out_spec(
                        &upper_buf[..n],
                        &mut mid_buf[..n],
                        &c.high_lp,
                        &mut ch_l.high_lp,
                        &mut ch_r.high_lp,
                    )
                    & run_stereo_cascade_4_spec(
                        &mut upper_buf[..n],
                        &c.high_hp,
                        &mut ch_l.high_hp,
                        &mut ch_r.high_hp,
                    )
            } else {
                let mut lp0_z0 = [ch_l.low_lp[0][0], ch_r.low_lp[0][0]];
                let mut lp0_z1 = [ch_l.low_lp[0][1], ch_r.low_lp[0][1]];
                let mut lp1_z0 = [ch_l.low_lp[1][0], ch_r.low_lp[1][0]];
                let mut lp1_z1 = [ch_l.low_lp[1][1], ch_r.low_lp[1][1]];
                let mut hp0_z0 = [ch_l.low_hp[0][0], ch_r.low_hp[0][0]];
                let mut hp0_z1 = [ch_l.low_hp[0][1], ch_r.low_hp[0][1]];
                let mut hp1_z0 = [ch_l.low_hp[1][0], ch_r.low_hp[1][0]];
                let mut hp1_z1 = [ch_l.low_hp[1][1], ch_r.low_hp[1][1]];
                let mut ml0 = [f64::INFINITY; 2];
                let mut ml1 = [f64::INFINITY; 2];
                let mut mh0 = [f64::INFINITY; 2];
                let mut mh1 = [f64::INFINITY; 2];
                for i in 0..n {
                    let fl = chunk_fl[i];
                    if fl != prev_fl {
                        let (lp, hp) = CrossoverPair::compute_low_side(fl, rate, false, q_48);
                        cur_lp = lp;
                        cur_hp = hp;
                        prev_fl = fl;
                    }
                    let s = [f64::from(chunk[i][0]), f64::from(chunk[i][1])];
                    let ly0 =
                        tdf2_unflushed_stereo(cur_lp[0], s, &mut lp0_z0, &mut lp0_z1, &mut ml0);
                    low_buf[i] =
                        tdf2_unflushed_stereo(cur_lp[1], ly0, &mut lp1_z0, &mut lp1_z1, &mut ml1);
                    let hy0 =
                        tdf2_unflushed_stereo(cur_hp[0], s, &mut hp0_z0, &mut hp0_z1, &mut mh0);
                    upper_buf[i] =
                        tdf2_unflushed_stereo(cur_hp[1], hy0, &mut hp1_z0, &mut hp1_z1, &mut mh1);
                }
                ch_l.low_lp[0] = [lp0_z0[0], lp0_z1[0]];
                ch_r.low_lp[0] = [lp0_z0[1], lp0_z1[1]];
                ch_l.low_lp[1] = [lp1_z0[0], lp1_z1[0]];
                ch_r.low_lp[1] = [lp1_z0[1], lp1_z1[1]];
                ch_l.low_hp[0] = [hp0_z0[0], hp0_z1[0]];
                ch_r.low_hp[0] = [hp0_z0[1], hp0_z1[1]];
                ch_l.low_hp[1] = [hp1_z0[0], hp1_z1[0]];
                ch_r.low_hp[1] = [hp1_z0[1], hp1_z1[1]];

                let min_l = ml0[0].min(ml1[0]).min(mh0[0]).min(mh1[0]);
                let min_r = ml0[1].min(ml1[1]).min(mh0[1]).min(mh1[1]);
                let low_ok = min_l >= QUIET_FLOOR
                    && min_r >= QUIET_FLOOR
                    && lp0_z0[0].is_finite()
                    && lp0_z0[1].is_finite()
                    && lp0_z1[0].is_finite()
                    && lp0_z1[1].is_finite()
                    && lp1_z0[0].is_finite()
                    && lp1_z0[1].is_finite()
                    && lp1_z1[0].is_finite()
                    && lp1_z1[1].is_finite()
                    && hp0_z0[0].is_finite()
                    && hp0_z0[1].is_finite()
                    && hp0_z1[0].is_finite()
                    && hp0_z1[1].is_finite()
                    && hp1_z0[0].is_finite()
                    && hp1_z0[1].is_finite()
                    && hp1_z1[0].is_finite()
                    && hp1_z1[1].is_finite();

                let ok1 = run_stereo_cascade_1_spec(
                    &mut low_buf[..n],
                    c.low_phase_ap[0],
                    &mut ch_l.low_ap[0],
                    &mut ch_r.low_ap[0],
                );
                let mut l_hlp = [ch_l.high_lp[0], ch_l.high_lp[1]];
                let mut r_hlp = [ch_r.high_lp[0], ch_r.high_lp[1]];
                let ok2 = run_stereo_cascade_2_out_spec(
                    &upper_buf[..n],
                    &mut mid_buf[..n],
                    c.high_lp[0],
                    c.high_lp[1],
                    &mut l_hlp,
                    &mut r_hlp,
                );
                ch_l.high_lp[0] = l_hlp[0];
                ch_l.high_lp[1] = l_hlp[1];
                ch_r.high_lp[0] = r_hlp[0];
                ch_r.high_lp[1] = r_hlp[1];

                let mut l_hhp = [ch_l.high_hp[0], ch_l.high_hp[1]];
                let mut r_hhp = [ch_r.high_hp[0], ch_r.high_hp[1]];
                let ok3 = run_stereo_cascade_2_spec(
                    &mut upper_buf[..n],
                    c.high_hp[0],
                    c.high_hp[1],
                    &mut l_hhp,
                    &mut r_hhp,
                );
                ch_l.high_hp[0] = l_hhp[0];
                ch_l.high_hp[1] = l_hhp[1];
                ch_r.high_hp[0] = r_hhp[0];
                ch_r.high_hp[1] = r_hhp[1];

                low_ok & ok1 & ok2 & ok3
            };
            if ok {
                self.channels = ch;
                self.silent_frames = 0;
                self.history_clear = false;
                if !BYPASSED {
                    for i in 0..n {
                        let l = flush_quiet(
                            low_buf[i][0] * g0 + mid_buf[i][0] * g1 + upper_buf[i][0] * g2,
                        );
                        let r = flush_quiet(
                            low_buf[i][1] * g0 + mid_buf[i][1] * g1 + upper_buf[i][1] * g2,
                        );
                        chunk[i] = [l as f32, r as f32];
                    }
                }
            } else {
                let mut cx = self.crossover;
                cx.eff_low_hz = start_fl;
                cx.low_lp = start_lp;
                cx.low_hp = start_hp;
                for i in 0..n {
                    let fl = chunk_fl[i];
                    if fl != cx.eff_low_hz {
                        let (lp, hp) = CrossoverPair::compute_low_side(fl, rate, SLOPE_48, q_48);
                        cx.low_lp = lp;
                        cx.low_hp = hp;
                        cx.eff_low_hz = fl;
                    }
                    process_frame_split::<SLOPE_48, BYPASSED>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &cx,
                        gains,
                        &mut chunk[i],
                    );
                }
            }
            self.crossover.low_lp = cur_lp;
            self.crossover.low_hp = cur_hp;
            self.crossover.eff_low_hz = prev_fl;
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
            if matches!(
                varying_id,
                parameter::GAIN_LOW
                    | parameter::GAIN_MID
                    | parameter::GAIN_HIGH
                    | parameter::KILL_LOW
                    | parameter::KILL_MID
                    | parameter::KILL_HIGH
            ) && self.freq_low.is_settled()
                && self.freq_high.is_settled()
                && frames_all_safe_nonzero(frames)
            {
                let lane = &lane_values[..frames.len()];
                return match (self.slope_48, bypassed) {
                    (false, false) => self.process_automated_gains_fast::<false, false>(
                        frames,
                        &mut resolved,
                        varying_slot,
                        lane,
                    ),
                    (true, false) => self.process_automated_gains_fast::<true, false>(
                        frames,
                        &mut resolved,
                        varying_slot,
                        lane,
                    ),
                    (false, true) => self.process_automated_gains_fast::<false, true>(
                        frames,
                        &mut resolved,
                        varying_slot,
                        lane,
                    ),
                    (true, true) => self.process_automated_gains_fast::<true, true>(
                        frames,
                        &mut resolved,
                        varying_slot,
                        lane,
                    ),
                };
            }
            if varying_id == parameter::FREQ_LOW
                && self.gains[0].is_settled()
                && self.gains[1].is_settled()
                && self.gains[2].is_settled()
                && self.freq_high.is_settled()
                && frames_all_safe_nonzero(frames)
            {
                let fh_raw = self.freq_high.value();
                let (_, eff_high) =
                    effective_frequencies(self.freq_low.value(), fh_raw, self.base.sample_rate);
                if eff_high == self.crossover.eff_high_hz {
                    let gains = [
                        self.gains[0].value(),
                        self.gains[1].value(),
                        self.gains[2].value(),
                    ];
                    let params = FreqLowFastParams { fh_raw, gains };
                    let lane = &lane_values[..frames.len()];
                    return match (self.slope_48, bypassed) {
                        (false, false) => self.process_automated_freq_low_fast::<false, false>(
                            frames,
                            &mut resolved,
                            varying_slot,
                            lane,
                            params,
                        ),
                        (true, false) => self.process_automated_freq_low_fast::<true, false>(
                            frames,
                            &mut resolved,
                            varying_slot,
                            lane,
                            params,
                        ),
                        (false, true) => self.process_automated_freq_low_fast::<false, true>(
                            frames,
                            &mut resolved,
                            varying_slot,
                            lane,
                            params,
                        ),
                        (true, true) => self.process_automated_freq_low_fast::<true, true>(
                            frames,
                            &mut resolved,
                            varying_slot,
                            lane,
                            params,
                        ),
                    };
                }
            }
            self.process_frame(&mut frames[0], bypassed);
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
                self.process_frame(frame, bypassed);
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
            self.process_frame(frame, bypassed);
        }
        Ok(())
    }
}
