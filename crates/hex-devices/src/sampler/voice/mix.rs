//! Constant-gain span mixing, steady loop rendering, `Voice` wrapper, and FIR dot-product kernels.

use super::*;

impl VoiceCoefficients {
    /// Mix an event-free, constant-gain voice span into `frames`, bit-exact with
    /// per-frame `sample_at_position` + `mix_prepared` while hoisting PCM validation,
    /// steady-sustain envelopes, and incremental loop wrapping.
    pub(in super::super) fn mix_span_constant_gain(
        &self,
        pcm: DeviceResourcePcm<'_>,
        span: MixSpanParams,
        frames: &mut [StereoFrame],
    ) {
        if frames.is_empty() || !self.matches_pcm(pcm) {
            return;
        }
        let MixSpanParams {
            start_age,
            gate_frames,
            released_level,
            start_position,
            step,
            gain,
        } = span;
        let step_u128 = u128::from(step);
        let steady_sustain = self.envelope.is_steady_sustain(
            start_age,
            frames.len(),
            gate_frames,
            self.gate == GateMode::Trigger,
        );
        let sustain = self.envelope.sustain_level();
        if steady_sustain && sustain == 0.0 {
            return;
        }
        let max_f32 = f64::from(f32::MAX);
        if self.loop_mode == v4::LoopMode::Forward
            && let Some((start, end)) = self.loop_offsets
        {
            let start_q = start as u128 * ONE;
            let end_q = end as u128 * ONE;
            let span_q = end_q - start_q;
            if step_u128 < span_q {
                let (mut pos, mut wrapped) = if start_position >= end_q {
                    (
                        wrap_loop_position(start_position, start_q, end_q),
                        self.loop_crossfade == 0,
                    )
                } else {
                    (start_position, false)
                };
                if steady_sustain
                    && self.loop_crossfade == 0
                    && self.down_pitch_interp == v4::DownPitchInterpolation::Linear
                    && self.fade_in_frames == 0
                    && self.fade_out_frames == 0
                    && !self.reverse
                    && end_q <= u128::from(u64::MAX)
                {
                    let pos_u64 = pos as u64;
                    let end_q_u64 = end_q as u64;
                    let span_q_u64 = span_q as u64;
                    if self.mix_loop_steady_forward_u64(
                        pcm,
                        SteadyLoopMixParams {
                            loop_start: start,
                            loop_end: end,
                            pos: pos_u64,
                            end_q: end_q_u64,
                            span_q: span_q_u64,
                            step,
                            wrapped,
                            env: sustain,
                            gain,
                        },
                        frames,
                    ) {
                        return;
                    }
                }
                let wrap_flag = self.loop_crossfade == 0;
                for (offset, frame) in frames.iter_mut().enumerate() {
                    let env = if steady_sustain {
                        sustain
                    } else {
                        let age = start_age.wrapping_add(offset as u64);
                        match self.gate {
                            GateMode::Gate => self.envelope.sample_with_release_level(
                                age,
                                gate_frames,
                                released_level,
                            ),
                            GateMode::Trigger => self.envelope.held(age),
                        }
                    };
                    if env != 0.0 {
                        let sample = self.sample_wrapped_inner::<false>(pcm, pos, wrapped, env);
                        if sample[0].is_finite() && sample[1].is_finite() {
                            frame[0] = (f64::from(frame[0]) + f64::from(sample[0]) * gain)
                                .clamp(-max_f32, max_f32)
                                as f32;
                            frame[1] = (f64::from(frame[1]) + f64::from(sample[1]) * gain)
                                .clamp(-max_f32, max_f32)
                                as f32;
                        }
                    }
                    pos += step_u128;
                    if pos >= end_q {
                        pos -= span_q;
                        wrapped = wrap_flag;
                    }
                }
                return;
            }
        }
        let mut pos = start_position;
        for (offset, frame) in frames.iter_mut().enumerate() {
            let env = if steady_sustain {
                sustain
            } else {
                let age = start_age.wrapping_add(offset as u64);
                match self.gate {
                    GateMode::Gate => {
                        self.envelope
                            .sample_with_release_level(age, gate_frames, released_level)
                    }
                    GateMode::Trigger => self.envelope.held(age),
                }
            };
            if env != 0.0
                && let Some((wrapped_pos, wrapped)) = self.wrap_position(pos)
            {
                let sample = self.sample_wrapped_inner::<false>(pcm, wrapped_pos, wrapped, env);
                if sample[0].is_finite() && sample[1].is_finite() {
                    frame[0] = (f64::from(frame[0]) + f64::from(sample[0]) * gain)
                        .clamp(-max_f32, max_f32) as f32;
                    frame[1] = (f64::from(frame[1]) + f64::from(sample[1]) * gain)
                        .clamp(-max_f32, max_f32) as f32;
                }
            }
            pos = pos.wrapping_add(step_u128);
        }
    }

    /// Hoisted forward, non-crossfaded, steady-sustain looping span kernel using
    /// native 64-bit Q32 phase arithmetic. Bit-exact (0-ULP) with per-sample
    /// [`Self::sample_wrapped_inner`].
    fn mix_loop_steady_forward_u64(
        &self,
        pcm: DeviceResourcePcm<'_>,
        params: SteadyLoopMixParams,
        frames: &mut [StereoFrame],
    ) -> bool {
        let SteadyLoopMixParams {
            loop_start,
            loop_end,
            mut pos,
            end_q,
            span_q,
            step,
            mut wrapped,
            env,
            gain,
        } = params;
        const INV_ONE: f64 = 1.0 / (ONE as f64);
        let max_f32 = f64::from(f32::MAX);
        let cg0 = self.channel_gain[0];
        let cg1 = self.channel_gain[1];
        let length = self.region.end - self.region.start;
        if loop_end > length {
            return false;
        }
        let mix_val = |frame: &mut StereoFrame, v0: f64, v1: f64| {
            let s0 = (v0 * cg0 * env).clamp(-max_f32, max_f32) as f32;
            let s1 = (v1 * cg1 * env).clamp(-max_f32, max_f32) as f32;
            frame[0] = (f64::from(frame[0]) + f64::from(s0) * gain).clamp(-max_f32, max_f32) as f32;
            frame[1] = (f64::from(frame[1]) + f64::from(s1) * gain).clamp(-max_f32, max_f32) as f32;
        };
        let mix_sample = |frame: &mut StereoFrame, sample: StereoFrame| {
            frame[0] =
                (f64::from(frame[0]) + f64::from(sample[0]) * gain).clamp(-max_f32, max_f32) as f32;
            frame[1] =
                (f64::from(frame[1]) + f64::from(sample[1]) * gain).clamp(-max_f32, max_f32) as f32;
        };
        match pcm {
            DeviceResourcePcm::Stereo(all_frames) => {
                let Some(region) = all_frames.get(self.region.start..self.region.end) else {
                    return false;
                };
                if let Some(kernel) = self.kernel {
                    let Some(probe) = kernel.taps(0.0) else {
                        return false;
                    };
                    let tap_count = probe.lower.len();
                    let tap_first = probe.first;
                    for frame in frames.iter_mut() {
                        let index = (pos >> FRACTION_BITS) as usize;
                        let fraction = f64::from(pos as u32) * INV_ONE;
                        if let Some(taps) = kernel.taps(fraction) {
                            if !taps.total.is_normal() {
                                mix_sample(frame, [0.0; 2]);
                            } else {
                                let min_low = if wrapped { loop_start } else { 0 };
                                let first = index as i64 + tap_first;
                                if first >= min_low as i64
                                    && (first as usize) + tap_count <= loop_end
                                {
                                    let low = first as usize;
                                    let run = &region[low..low + tap_count];
                                    let sums = dot_stereo_rows(run, taps.lower, taps.upper);
                                    let blend = f64::from(taps.blend);
                                    let total = f64::from(taps.total);
                                    let l0 = f64::from(sums[0][0]);
                                    let u0 = f64::from(sums[1][0]);
                                    let l1 = f64::from(sums[0][1]);
                                    let u1 = f64::from(sums[1][1]);
                                    let v0 = (l0 + (u0 - l0) * blend) / total;
                                    let v1 = (l1 + (u1 - l1) * blend) / total;
                                    if v0.is_finite() && v1.is_finite() {
                                        mix_val(frame, v0, v1);
                                    } else {
                                        let sample = self.sample_wrapped_inner::<true>(
                                            pcm,
                                            u128::from(pos),
                                            wrapped,
                                            env,
                                        );
                                        mix_sample(frame, sample);
                                    }
                                } else {
                                    let sample = self.sample_wrapped_inner::<true>(
                                        pcm,
                                        u128::from(pos),
                                        wrapped,
                                        env,
                                    );
                                    mix_sample(frame, sample);
                                }
                            }
                        } else {
                            mix_sample(frame, [0.0; 2]);
                        }
                        pos += step;
                        if pos >= end_q {
                            pos -= span_q;
                            wrapped = true;
                        }
                    }
                } else {
                    for frame in frames.iter_mut() {
                        let index = (pos >> FRACTION_BITS) as usize;
                        let fraction = f64::from(pos as u32) * INV_ONE;
                        let next = if index + 1 == loop_end {
                            loop_start
                        } else {
                            index + 1
                        };
                        let a = region[index];
                        let b = region[next];
                        if a[0].is_finite() & a[1].is_finite() & b[0].is_finite() & b[1].is_finite()
                        {
                            let one_minus = 1.0 - fraction;
                            let v0 = f64::from(a[0]) * one_minus + f64::from(b[0]) * fraction;
                            let v1 = f64::from(a[1]) * one_minus + f64::from(b[1]) * fraction;
                            mix_val(frame, v0, v1);
                        } else {
                            mix_sample(frame, [0.0; 2]);
                        }
                        pos += step;
                        if pos >= end_q {
                            pos -= span_q;
                        }
                    }
                }
                true
            }
            DeviceResourcePcm::Mono(all_samples) => {
                let Some(region) = all_samples.get(self.region.start..self.region.end) else {
                    return false;
                };
                if let Some(kernel) = self.kernel {
                    let Some(probe) = kernel.taps(0.0) else {
                        return false;
                    };
                    let tap_count = probe.lower.len();
                    let tap_first = probe.first;
                    for frame in frames.iter_mut() {
                        let index = (pos >> FRACTION_BITS) as usize;
                        let fraction = f64::from(pos as u32) * INV_ONE;
                        if let Some(taps) = kernel.taps(fraction) {
                            if !taps.total.is_normal() {
                                mix_sample(frame, [0.0; 2]);
                            } else {
                                let min_low = if wrapped { loop_start } else { 0 };
                                let first = index as i64 + tap_first;
                                if first >= min_low as i64
                                    && (first as usize) + tap_count <= loop_end
                                {
                                    let low = first as usize;
                                    let run = &region[low..low + tap_count];
                                    let [lower, upper] = dot_rows(run, taps.lower, taps.upper);
                                    let l = f64::from(lower);
                                    let u = f64::from(upper);
                                    let v = (l + (u - l) * f64::from(taps.blend))
                                        / f64::from(taps.total);
                                    if v.is_finite() {
                                        mix_val(frame, v, v);
                                    } else {
                                        let sample = self.sample_wrapped_inner::<true>(
                                            pcm,
                                            u128::from(pos),
                                            wrapped,
                                            env,
                                        );
                                        mix_sample(frame, sample);
                                    }
                                } else {
                                    let sample = self.sample_wrapped_inner::<true>(
                                        pcm,
                                        u128::from(pos),
                                        wrapped,
                                        env,
                                    );
                                    mix_sample(frame, sample);
                                }
                            }
                        } else {
                            mix_sample(frame, [0.0; 2]);
                        }
                        pos += step;
                        if pos >= end_q {
                            pos -= span_q;
                            wrapped = true;
                        }
                    }
                } else {
                    for frame in frames.iter_mut() {
                        let index = (pos >> FRACTION_BITS) as usize;
                        let fraction = f64::from(pos as u32) * INV_ONE;
                        let next = if index + 1 == loop_end {
                            loop_start
                        } else {
                            index + 1
                        };
                        let a = region[index];
                        let b = region[next];
                        if a.is_finite() & b.is_finite() {
                            let v = f64::from(a) * (1.0 - fraction) + f64::from(b) * fraction;
                            mix_val(frame, v, v);
                        } else {
                            mix_sample(frame, [0.0; 2]);
                        }
                        pos += step;
                        if pos >= end_q {
                            pos -= span_q;
                        }
                    }
                }
                true
            }
        }
    }
}

#[inline(always)]
pub(super) fn wrap_loop_position(position: u128, start: u128, end: u128) -> u128 {
    let delta = position - end;
    let span = end - start;
    if delta < span {
        start + delta
    } else if delta <= u128::from(u64::MAX) && span <= u128::from(u64::MAX) {
        start + u128::from((delta as u64) % (span as u64))
    } else {
        start + delta % span
    }
}

/// Original stereo borrowed-voice API. It delegates to the same scalar plan;
/// existing PCM, envelope, pitch and checked lifetime laws remain unchanged.
#[derive(Clone, Copy, Debug)]
pub struct Voice<'a> {
    pub(in super::super) frames: &'a [StereoFrame],
    pub(in super::super) coefficients: VoiceCoefficients,
}
impl Voice<'_> {
    pub fn coefficients(&self) -> VoiceCoefficients {
        self.coefficients
    }
    pub const fn algorithmic_latency_frames(&self) -> u32 {
        self.coefficients.algorithmic_latency_frames()
    }
    pub const fn release_frames(&self) -> u64 {
        self.coefficients.release_frames()
    }
    pub fn natural_frames(&self) -> Option<u64> {
        self.coefficients.natural_frames()
    }
    pub fn end_age_frames(&self, gate_frames: u64) -> Result<u64, Invalid> {
        self.coefficients.end_age_frames(gate_frames)
    }
    #[inline]
    pub fn sample(&self, age_frames: u64, gate_frames: u64) -> StereoFrame {
        // Sample::new already validated every immutable frame on control.
        // Keep that original path free of redundant per-frame finite checks;
        // public raw-PCM queries still use the checked specialization above.
        self.coefficients.sample_inner::<false>(
            DeviceResourcePcm::Stereo(self.frames),
            age_frames,
            gate_frames,
        )
    }
    pub fn render(&self, start_age: u64, gate_frames: u64, output: &mut [StereoFrame]) {
        self.coefficients.render_inner::<false>(
            DeviceResourcePcm::Stereo(self.frames),
            start_age,
            gate_frames,
            output,
        )
    }
}

/// Width of the independent accumulator lanes in the dot products below.
const LANES: usize = 8;

/// Dot products of `samples` with two weight rows, in eight independent
/// lanes split into two 4-wide vectors so LLVM emits 128-bit NEON `4s`
/// instructions with zero spills and 0-ULP bit-exact summation order.
#[inline(always)]
pub(super) fn dot_rows(samples: &[f32], lower: &[f32], upper: &[f32]) -> [f32; 2] {
    let mut lo0 = [0.0_f32; 4];
    let mut lo1 = [0.0_f32; 4];
    let mut hi0 = [0.0_f32; 4];
    let mut hi1 = [0.0_f32; 4];
    let len = samples.len().min(lower.len()).min(upper.len());
    let (x_chunks, _) = samples[..len].as_chunks::<LANES>();
    let (a_chunks, _) = lower[..len].as_chunks::<LANES>();
    let (b_chunks, _) = upper[..len].as_chunks::<LANES>();
    let chunk_count = x_chunks.len().min(a_chunks.len()).min(b_chunks.len());
    let x_chunks = &x_chunks[..chunk_count];
    let a_chunks = &a_chunks[..chunk_count];
    let b_chunks = &b_chunks[..chunk_count];
    for c in 0..chunk_count {
        let x = x_chunks[c];
        let a = a_chunks[c];
        let b = b_chunks[c];
        for j in 0..4 {
            lo0[j] += x[j] * a[j];
        }
        for j in 0..4 {
            hi0[j] += x[j] * b[j];
        }
        for j in 0..4 {
            lo1[j] += x[4 + j] * a[4 + j];
        }
        for j in 0..4 {
            hi1[j] += x[4 + j] * b[4 + j];
        }
    }
    let mut r0 = 0.0_f32;
    let mut r1 = 0.0_f32;
    for j in 0..4 {
        r0 += lo0[j];
        r1 += hi0[j];
    }
    for j in 0..4 {
        r0 += lo1[j];
        r1 += hi1[j];
    }
    let main_len = chunk_count * LANES;
    let x_tail = &samples[main_len..len];
    let a_tail = &lower[main_len..len];
    let b_tail = &upper[main_len..len];
    let tail_len = x_tail.len().min(a_tail.len()).min(b_tail.len());
    for i in 0..tail_len {
        let x = x_tail[i];
        r0 += x * a_tail[i];
        r1 += x * b_tail[i];
    }
    [r0, r1]
}

#[inline(always)]
pub(super) fn dot_rows_reversed(samples: &[f32], lower: &[f32], upper: &[f32]) -> [f32; 2] {
    let mut lo0 = [0.0_f32; 4];
    let mut lo1 = [0.0_f32; 4];
    let mut hi0 = [0.0_f32; 4];
    let mut hi1 = [0.0_f32; 4];
    let len = samples.len().min(lower.len()).min(upper.len());
    let sample_start = samples.len() - len;
    let (a_chunks, _) = lower[..len].as_chunks::<LANES>();
    let (b_chunks, _) = upper[..len].as_chunks::<LANES>();
    let chunk_count = (len / LANES).min(a_chunks.len()).min(b_chunks.len());
    let main_len = chunk_count * LANES;
    let tail_len = len - main_len;
    for c in 0..chunk_count {
        let end = samples.len() - c * LANES;
        let start = end - LANES;
        let x = &samples[start..end];
        let a = a_chunks[c];
        let b = b_chunks[c];
        let xr0 = [x[7], x[6], x[5], x[4]];
        for j in 0..4 {
            lo0[j] += xr0[j] * a[j];
        }
        for j in 0..4 {
            hi0[j] += xr0[j] * b[j];
        }
        let xr1 = [x[3], x[2], x[1], x[0]];
        for j in 0..4 {
            lo1[j] += xr1[j] * a[4 + j];
        }
        for j in 0..4 {
            hi1[j] += xr1[j] * b[4 + j];
        }
    }
    let mut r0 = 0.0_f32;
    let mut r1 = 0.0_f32;
    for j in 0..4 {
        r0 += lo0[j];
        r1 += hi0[j];
    }
    for j in 0..4 {
        r0 += lo1[j];
        r1 += hi1[j];
    }
    for i in 0..tail_len {
        let x = samples[sample_start + tail_len - 1 - i];
        let a = lower[main_len + i];
        let b = upper[main_len + i];
        r0 += x * a;
        r1 += x * b;
    }
    [r0, r1]
}

/// Per row, per channel sums: `[[lower_left, lower_right], [upper_left, upper_right]]`.
/// Uses two 4-wide SoA vectors per output component so LLVM emits 128-bit NEON
/// `ld2.4s`/`fmul.4s`/`fadd.4s` with zero spills and 0-ULP bit-exact summation.
#[inline(always)]
pub(super) fn dot_stereo_rows(frames: &[[f32; 2]], lower: &[f32], upper: &[f32]) -> [[f32; 2]; 2] {
    let mut lo_l0 = [0.0_f32; 4];
    let mut lo_l1 = [0.0_f32; 4];
    let mut lo_r0 = [0.0_f32; 4];
    let mut lo_r1 = [0.0_f32; 4];
    let mut hi_l0 = [0.0_f32; 4];
    let mut hi_l1 = [0.0_f32; 4];
    let mut hi_r0 = [0.0_f32; 4];
    let mut hi_r1 = [0.0_f32; 4];
    let len = frames.len().min(lower.len()).min(upper.len());
    let (f_chunks, _) = frames[..len].as_chunks::<LANES>();
    let (a_chunks, _) = lower[..len].as_chunks::<LANES>();
    let (b_chunks, _) = upper[..len].as_chunks::<LANES>();
    let chunk_count = f_chunks.len().min(a_chunks.len()).min(b_chunks.len());
    let f_chunks = &f_chunks[..chunk_count];
    let a_chunks = &a_chunks[..chunk_count];
    let b_chunks = &b_chunks[..chunk_count];
    for c in 0..chunk_count {
        let x = f_chunks[c];
        let a = a_chunks[c];
        let b = b_chunks[c];
        let xl0 = [x[0][0], x[1][0], x[2][0], x[3][0]];
        let xr0 = [x[0][1], x[1][1], x[2][1], x[3][1]];
        for j in 0..4 {
            lo_l0[j] += xl0[j] * a[j];
        }
        for j in 0..4 {
            lo_r0[j] += xr0[j] * a[j];
        }
        for j in 0..4 {
            hi_l0[j] += xl0[j] * b[j];
        }
        for j in 0..4 {
            hi_r0[j] += xr0[j] * b[j];
        }

        let xl1 = [x[4][0], x[5][0], x[6][0], x[7][0]];
        let xr1 = [x[4][1], x[5][1], x[6][1], x[7][1]];
        for j in 0..4 {
            lo_l1[j] += xl1[j] * a[4 + j];
        }
        for j in 0..4 {
            lo_r1[j] += xr1[j] * a[4 + j];
        }
        for j in 0..4 {
            hi_l1[j] += xl1[j] * b[4 + j];
        }
        for j in 0..4 {
            hi_r1[j] += xr1[j] * b[4 + j];
        }
    }
    let mut r00 = 0.0_f32;
    let mut r01 = 0.0_f32;
    let mut r10 = 0.0_f32;
    let mut r11 = 0.0_f32;
    for j in 0..4 {
        r00 += lo_l0[j];
        r01 += lo_r0[j];
        r10 += hi_l0[j];
        r11 += hi_r0[j];
    }
    for j in 0..4 {
        r00 += lo_l1[j];
        r01 += lo_r1[j];
        r10 += hi_l1[j];
        r11 += hi_r1[j];
    }
    let main_len = chunk_count * LANES;
    let f_tail = &frames[main_len..len];
    let a_tail = &lower[main_len..len];
    let b_tail = &upper[main_len..len];
    let tail_len = f_tail.len().min(a_tail.len()).min(b_tail.len());
    for i in 0..tail_len {
        let x = f_tail[i];
        let a = a_tail[i];
        let b = b_tail[i];
        r00 += x[0] * a;
        r01 += x[1] * a;
        r10 += x[0] * b;
        r11 += x[1] * b;
    }
    [[r00, r01], [r10, r11]]
}

#[inline(always)]
pub(super) fn dot_stereo_rows_reversed(
    frames: &[[f32; 2]],
    lower: &[f32],
    upper: &[f32],
) -> [[f32; 2]; 2] {
    let mut lo_l0 = [0.0_f32; 4];
    let mut lo_l1 = [0.0_f32; 4];
    let mut lo_r0 = [0.0_f32; 4];
    let mut lo_r1 = [0.0_f32; 4];
    let mut hi_l0 = [0.0_f32; 4];
    let mut hi_l1 = [0.0_f32; 4];
    let mut hi_r0 = [0.0_f32; 4];
    let mut hi_r1 = [0.0_f32; 4];
    let len = frames.len().min(lower.len()).min(upper.len());
    let frame_start = frames.len() - len;
    let (a_chunks, _) = lower[..len].as_chunks::<LANES>();
    let (b_chunks, _) = upper[..len].as_chunks::<LANES>();
    let chunk_count = (len / LANES).min(a_chunks.len()).min(b_chunks.len());
    let main_len = chunk_count * LANES;
    let tail_len = len - main_len;
    for c in 0..chunk_count {
        let end = frames.len() - c * LANES;
        let start = end - LANES;
        let x = &frames[start..end];
        let a = a_chunks[c];
        let b = b_chunks[c];
        let xl0 = [x[7][0], x[6][0], x[5][0], x[4][0]];
        let xr0 = [x[7][1], x[6][1], x[5][1], x[4][1]];
        for j in 0..4 {
            lo_l0[j] += xl0[j] * a[j];
        }
        for j in 0..4 {
            lo_r0[j] += xr0[j] * a[j];
        }
        for j in 0..4 {
            hi_l0[j] += xl0[j] * b[j];
        }
        for j in 0..4 {
            hi_r0[j] += xr0[j] * b[j];
        }
        let xl1 = [x[3][0], x[2][0], x[1][0], x[0][0]];
        let xr1 = [x[3][1], x[2][1], x[1][1], x[0][1]];
        for j in 0..4 {
            lo_l1[j] += xl1[j] * a[4 + j];
        }
        for j in 0..4 {
            lo_r1[j] += xr1[j] * a[4 + j];
        }
        for j in 0..4 {
            hi_l1[j] += xl1[j] * b[4 + j];
        }
        for j in 0..4 {
            hi_r1[j] += xr1[j] * b[4 + j];
        }
    }
    let mut r00 = 0.0_f32;
    let mut r01 = 0.0_f32;
    let mut r10 = 0.0_f32;
    let mut r11 = 0.0_f32;
    for j in 0..4 {
        r00 += lo_l0[j];
        r01 += lo_r0[j];
        r10 += hi_l0[j];
        r11 += hi_r0[j];
    }
    for j in 0..4 {
        r00 += lo_l1[j];
        r01 += lo_r1[j];
        r10 += hi_l1[j];
        r11 += hi_r1[j];
    }
    for i in 0..tail_len {
        let x = frames[frame_start + tail_len - 1 - i];
        let a = lower[main_len + i];
        let b = upper[main_len + i];
        r00 += x[0] * a;
        r01 += x[1] * a;
        r10 += x[0] * b;
        r11 += x[1] * b;
    }
    [[r00, r01], [r10, r11]]
}
