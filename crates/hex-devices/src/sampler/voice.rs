//! Original source queries through bounded scalar coefficients and PCM borrows.
use super::*;
use hex_lattice::DeviceResourcePcm;

/// Parameters for mixing a constant-gain voice span into an output slice.
#[derive(Clone, Copy, Debug)]
pub(super) struct MixSpanParams {
    pub(super) start_age: u64,
    pub(super) gate_frames: u64,
    pub(super) start_position: u128,
    pub(super) step: u64,
    pub(super) gain: f64,
}

#[derive(Clone, Copy)]
struct SteadyLoopMixParams {
    loop_start: usize,
    loop_end: usize,
    pos: u64,
    end_q: u64,
    span_q: u64,
    step: u64,
    wrapped: bool,
    env: f64,
    gain: f64,
}

/// Copyable scalar-only voice coefficients. Gate duration and age use output frames. Releasing
/// a gated voice freezes its ADS level at note-off and ramps to zero; source
/// playback (and a Classic loop) continues during release. Age queries may be
/// made in any order, enabling seek/block-independent original render fixtures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoiceCoefficients {
    pub(super) expected_frames: usize,
    pub(super) channels: SampleChannels,
    pub(super) region: Region,
    pub(super) loop_offsets: Option<(usize, usize)>,
    /// Effective seam crossfade in source frames (offset order). Zero is a
    /// hard seam; otherwise it never exceeds the loop length or its pre-roll.
    pub(super) loop_crossfade: usize,
    pub(super) reverse: bool,
    pub(super) step: u64,
    /// Band-limited reconstruction above unity rate; derived from `step`.
    pub(super) kernel: Option<super::interpolation::Kernel>,
    pub(super) channel_gain: [f64; 2],
    pub(super) gate: GateMode,
    pub(super) envelope: envelope::PreparedEnvelope,
}

impl VoiceCoefficients {
    /// Zero fixed buffering/lookahead; source resampling and envelope timing
    /// do not introduce a block of host latency.
    pub const fn algorithmic_latency_frames(&self) -> u32 {
        0
    }

    pub const fn release_frames(&self) -> u64 {
        match self.gate {
            GateMode::Gate => self.envelope.release_frames(),
            GateMode::Trigger => 0,
        }
    }

    /// Length in output frames for a nonlooping source, excluding envelope
    /// truncation. A loop is unbounded until its gate/release ends. Trigger
    /// voices must be retained to this natural end even after MIDI note-off.
    pub fn natural_frames(&self) -> Option<u64> {
        if self.loop_offsets.is_some() {
            return None;
        }
        let length = (self.region.end - self.region.start) as u128 * ONE;
        u64::try_from(length.div_ceil(u128::from(self.step))).ok()
    }

    /// Exclusive onset-relative lifetime bound for this voice and gate duration.
    /// Trigger ignores note-off; gated playback ends at the earlier of source
    /// exhaustion and envelope release. Loops require a representable gate plus
    /// release. This is not a silence detector or authority to retain resources;
    /// the host must separately check onset addition, cancellation and leases.
    pub fn end_age_frames(&self, gate_frames: u64) -> Result<u64, Invalid> {
        let natural = self.natural_frames();
        if self.gate == GateMode::Trigger {
            return natural.ok_or(Invalid("trigger sample needs a finite natural end"));
        }
        match (natural, gate_frames.checked_add(self.release_frames())) {
            (Some(source), Some(release)) => Ok(source.min(release)),
            (Some(source), None) => Ok(source),
            (None, Some(release)) => Ok(release),
            (None, None) => Err(Invalid("sample gate and release end age overflow")),
        }
    }

    #[inline]
    pub fn sample(
        &self,
        pcm: DeviceResourcePcm<'_>,
        age_frames: u64,
        gate_frames: u64,
    ) -> StereoFrame {
        self.sample_inner::<true>(pcm, age_frames, gate_frames)
    }

    #[inline]
    fn sample_inner<const CHECK_FINITE: bool>(
        &self,
        pcm: DeviceResourcePcm<'_>,
        age_frames: u64,
        gate_frames: u64,
    ) -> StereoFrame {
        // u64 * u64 fits u128 exactly, even at u64::MAX age. Stateless
        // public queries retain their original age-relative source law.
        let position = u128::from(age_frames) * u128::from(self.step);
        self.sample_position_inner::<CHECK_FINITE>(pcm, age_frames, gate_frames, position)
    }

    /// Mutable gated voices carry actual source distance through tuning changes;
    /// envelope age and gate remain independent output-frame clocks.
    #[inline]
    pub(super) fn sample_at_position(
        &self,
        pcm: DeviceResourcePcm<'_>,
        age_frames: u64,
        gate_frames: u64,
        position: u128,
    ) -> StereoFrame {
        self.sample_position_inner::<true>(pcm, age_frames, gate_frames, position)
    }

    #[inline]
    fn matches_pcm(&self, pcm: DeviceResourcePcm<'_>) -> bool {
        let channels = match pcm {
            DeviceResourcePcm::Mono(_) => SampleChannels::Mono,
            DeviceResourcePcm::Stereo(_) => SampleChannels::Stereo,
        };
        pcm.frames() == self.expected_frames && channels == self.channels
    }

    #[inline]
    fn sample_position_inner<const CHECK_FINITE: bool>(
        &self,
        pcm: DeviceResourcePcm<'_>,
        age_frames: u64,
        gate_frames: u64,
        position: u128,
    ) -> StereoFrame {
        if !self.matches_pcm(pcm) {
            return [0.0; 2];
        }
        let envelope = match self.gate {
            GateMode::Gate => self.envelope.sample(age_frames, gate_frames),
            GateMode::Trigger => self.envelope.held(age_frames),
        };
        if envelope == 0.0 {
            return [0.0; 2];
        }
        let Some((wrapped_pos, wrapped)) = self.wrap_position(position) else {
            return [0.0; 2];
        };
        self.sample_wrapped_inner::<CHECK_FINITE>(pcm, wrapped_pos, wrapped, envelope)
    }

    #[inline(always)]
    fn wrap_position(&self, position: u128) -> Option<(u128, bool)> {
        if let Some((start, end)) = self.loop_offsets {
            let end = end as u128 * ONE;
            let start = start as u128 * ONE;
            if position >= end {
                Some((
                    wrap_loop_position(position, start, end),
                    // With a seam crossfade, playback reached the loop start
                    // through the faded-in pre-roll, so band-limited taps before
                    // the loop start read that pre-roll, not the loop end.
                    self.loop_crossfade == 0,
                ))
            } else {
                Some((position, false))
            }
        } else {
            let length = self.region.end - self.region.start;
            (position < length as u128 * ONE).then_some((position, false))
        }
    }

    #[inline]
    fn sample_wrapped_inner<const CHECK_FINITE: bool>(
        &self,
        pcm: DeviceResourcePcm<'_>,
        wrapped_pos: u128,
        wrapped: bool,
        envelope: f64,
    ) -> StereoFrame {
        let Some(value) = self.source_at_wrapped::<CHECK_FINITE>(pcm, wrapped_pos, wrapped) else {
            return [0.0; 2];
        };
        let Some(value) = self.loop_crossfade_wrapped::<CHECK_FINITE>(pcm, wrapped_pos, value)
        else {
            return [0.0; 2];
        };
        // Gain in f64 so finite f32 sources do not overflow. Saturation at
        // the representation boundary avoids NaN/Inf from otherwise valid
        // finite PCM and the bounded gain domain.
        std::array::from_fn(|channel| {
            let value = value[channel] * self.channel_gain[channel] * envelope;
            value.clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32
        })
    }

    /// Reconstructed source at a Q32 playback position, before gain and
    /// envelope. `None` means silence (past a nonlooping end, a missing frame
    /// or, when checked, non-finite PCM).
    #[inline]
    pub(super) fn source_value<const CHECK_FINITE: bool>(
        &self,
        pcm: DeviceResourcePcm<'_>,
        position: u128,
    ) -> Option<[f64; 2]> {
        let (wrapped_pos, wrapped) = self.wrap_position(position)?;
        self.source_at_wrapped::<CHECK_FINITE>(pcm, wrapped_pos, wrapped)
    }

    #[inline]
    fn source_at_wrapped<const CHECK_FINITE: bool>(
        &self,
        pcm: DeviceResourcePcm<'_>,
        position: u128,
        wrapped: bool,
    ) -> Option<[f64; 2]> {
        let length = self.region.end - self.region.start;
        let index = (position >> FRACTION_BITS) as usize;
        let fraction = (position % ONE) as f64 / ONE as f64;
        let source_index = |offset: usize| {
            if self.reverse {
                self.region.end - 1 - offset
            } else {
                self.region.start + offset
            }
        };
        if let Some(kernel) = self.kernel {
            return self.band_limited::<CHECK_FINITE>(pcm, kernel, index, fraction, wrapped);
        }
        let mut next = index + 1;
        if let Some((start, end)) = self.loop_offsets
            && next == end
        {
            next = start;
        }
        next = next.min(length - 1);
        let (Some(a), Some(b)) = (
            pcm.frame(source_index(index)),
            pcm.frame(source_index(next)),
        ) else {
            return None;
        };
        if CHECK_FINITE && a.iter().chain(&b).any(|value| !value.is_finite()) {
            return None;
        }
        // Interpolate in f64 so finite f32 endpoints do not overflow the
        // subtraction.
        Some(std::array::from_fn(|channel| {
            f64::from(a[channel]) * (1.0 - fraction) + f64::from(b[channel]) * fraction
        }))
    }

    /// Classic loop seam crossfade (#4088). In the last `loop_crossfade`
    /// frames of each loop pass, the reconstructed tail blends linearly into
    /// the same-length pre-roll ending at the loop start, reconstructed by
    /// the same linear or band-limited law at its own (unwrapped) position, so
    /// the blend reaches the post-wrap source exactly at the seam. Preparation
    /// bounds the length by the pre-roll, so the earlier position never
    /// precedes the region. Off, or outside the fade, returns `direct` as is.
    #[inline(always)]
    fn loop_crossfade_wrapped<const CHECK_FINITE: bool>(
        &self,
        pcm: DeviceResourcePcm<'_>,
        phase: u128,
        direct: [f64; 2],
    ) -> Option<[f64; 2]> {
        if self.loop_crossfade == 0 {
            return Some(direct);
        }
        let Some((start, end)) = self.loop_offsets else {
            return Some(direct);
        };
        let (start, end) = (start as u128 * ONE, end as u128 * ONE);
        let fade_start = end - self.loop_crossfade as u128 * ONE;
        if phase < fade_start {
            return Some(direct);
        }
        let pre_roll = self.source_value::<CHECK_FINITE>(pcm, phase - (end - start))?;
        let weight = (phase - fade_start) as f64 / (self.loop_crossfade as u128 * ONE) as f64;
        Some(std::array::from_fn(|channel| {
            direct[channel] * (1.0 - weight) + pre_roll[channel] * weight
        }))
    }

    /// Pitched-up path; see `interpolation` for the law. Taps follow
    /// playback history: past a Classic loop end they continue at its start;
    /// before the loop start of a wrapped pass they come from the loop end
    /// (from the faded-in pre-roll when a seam crossfade is on).
    /// Other taps outside the region read silence.
    #[inline]
    fn band_limited<const CHECK_FINITE: bool>(
        &self,
        pcm: DeviceResourcePcm<'_>,
        kernel: super::interpolation::Kernel,
        index: usize,
        fraction: f64,
        wrapped: bool,
    ) -> Option<[f64; 2]> {
        let taps = kernel.taps(fraction)?;
        if !taps.total.is_normal() {
            return Some([0.0; 2]);
        }
        let count = taps.lower.len();
        let blend = f64::from(taps.blend);
        let total = f64::from(taps.total);
        let length = self.region.end - self.region.start;
        let (loop_start, contiguous_end) = match self.loop_offsets {
            Some((start, end)) => (if wrapped { start } else { 0 }, end),
            None => (0, length),
        };
        let first = i64::try_from(index).ok()? + taps.first;
        // Fast path: every tap reads one contiguous run of the region in
        // playback order. Two f32 dot products (one per phase row) over
        // fixed-width chunks vectorize; a non-finite result (non-finite PCM
        // or f32 overflow) falls back to the checked f64 path below, which
        // keeps the original guarantees.
        if let Ok(low) = usize::try_from(first) {
            let high = low + count;
            if low >= loop_start && high <= contiguous_end {
                let (from, to) = if self.reverse {
                    (self.region.end - high, self.region.end - low)
                } else {
                    (self.region.start + low, self.region.start + high)
                };
                let sums = match pcm {
                    DeviceResourcePcm::Mono(samples) => {
                        let run = samples.get(from..to)?;
                        let [lower, upper] = if self.reverse {
                            dot_rows_reversed(run, taps.lower, taps.upper)
                        } else {
                            dot_rows(run, taps.lower, taps.upper)
                        };
                        [[lower; 2], [upper; 2]]
                    }
                    DeviceResourcePcm::Stereo(frames) => {
                        let run = frames.get(from..to)?;
                        if self.reverse {
                            dot_stereo_rows_reversed(run, taps.lower, taps.upper)
                        } else {
                            dot_stereo_rows(run, taps.lower, taps.upper)
                        }
                    }
                };
                let value: [f64; 2] = std::array::from_fn(|channel| {
                    let lower = f64::from(sums[0][channel]);
                    let upper = f64::from(sums[1][channel]);
                    (lower + (upper - lower) * blend) / total
                });
                if value.iter().all(|value| value.is_finite()) {
                    return Some(value);
                }
            }
        }
        let mut sum = [0.0_f64; 2];
        for (tap, (lower, upper)) in taps.lower.iter().zip(taps.upper).enumerate() {
            let weight = f64::from(*lower) + (f64::from(*upper) - f64::from(*lower)) * blend;
            let offset = first + tap as i64;
            let offset = match self.loop_offsets {
                Some((start, end)) => {
                    let (start, end) = (start as i64, end as i64);
                    let span = end - start;
                    if offset >= end {
                        start + (offset - end) % span
                    } else if wrapped && offset < start {
                        end - 1 - (start - 1 - offset) % span
                    } else {
                        offset
                    }
                }
                None => offset,
            };
            let Some(offset) = usize::try_from(offset)
                .ok()
                .filter(|offset| *offset < length)
            else {
                continue;
            };
            let source = if self.reverse {
                self.region.end - 1 - offset
            } else {
                self.region.start + offset
            };
            let Some(value) = pcm.frame(source) else {
                continue;
            };
            if CHECK_FINITE && value.iter().any(|sample| !sample.is_finite()) {
                return None;
            }
            sum[0] += f64::from(value[0]) * weight;
            sum[1] += f64::from(value[1]) * weight;
        }
        Some([sum[0] / total, sum[1] / total])
    }

    /// Fill caller-owned output. Overflowed ages are defined silence; they do
    /// not wrap to frame zero. No cursor, heap, ownership or block-size state.
    pub fn render(
        &self,
        pcm: DeviceResourcePcm<'_>,
        start_age: u64,
        gate_frames: u64,
        output: &mut [StereoFrame],
    ) {
        self.render_inner::<true>(pcm, start_age, gate_frames, output);
    }

    fn render_inner<const CHECK_FINITE: bool>(
        &self,
        pcm: DeviceResourcePcm<'_>,
        start_age: u64,
        gate_frames: u64,
        output: &mut [StereoFrame],
    ) {
        if output.is_empty() {
            return;
        }
        if !self.matches_pcm(pcm) {
            output.fill([0.0; 2]);
            return;
        }
        let valid_count = match u64::MAX.checked_sub(start_age) {
            Some(rem) => output.len().min((rem as usize).saturating_add(1)),
            None => 0,
        };
        let (valid, overflowed) = output.split_at_mut(valid_count);
        overflowed.fill([0.0; 2]);
        if valid.is_empty() {
            return;
        }
        let start_pos = u128::from(start_age) * u128::from(self.step);
        let step_u128 = u128::from(self.step);
        let steady_sustain = self.envelope.is_steady_sustain(
            start_age,
            valid.len(),
            gate_frames,
            self.gate == GateMode::Trigger,
        );
        let sustain = self.envelope.sustain_level();
        if steady_sustain && sustain == 0.0 {
            valid.fill([0.0; 2]);
            return;
        }
        if let Some((start, end)) = self.loop_offsets {
            let start_q = start as u128 * ONE;
            let end_q = end as u128 * ONE;
            let span_q = end_q - start_q;
            if step_u128 < span_q {
                let (mut pos, mut wrapped) = if start_pos >= end_q {
                    (
                        wrap_loop_position(start_pos, start_q, end_q),
                        self.loop_crossfade == 0,
                    )
                } else {
                    (start_pos, false)
                };
                let wrap_flag = self.loop_crossfade == 0;
                for (offset, frame) in valid.iter_mut().enumerate() {
                    let env = if steady_sustain {
                        sustain
                    } else {
                        let age = start_age + offset as u64;
                        match self.gate {
                            GateMode::Gate => self.envelope.sample(age, gate_frames),
                            GateMode::Trigger => self.envelope.held(age),
                        }
                    };
                    *frame = if env == 0.0 {
                        [0.0; 2]
                    } else {
                        self.sample_wrapped_inner::<CHECK_FINITE>(pcm, pos, wrapped, env)
                    };
                    pos += step_u128;
                    if pos >= end_q {
                        pos -= span_q;
                        wrapped = wrap_flag;
                    }
                }
                return;
            }
        }
        let mut pos = start_pos;
        for (offset, frame) in valid.iter_mut().enumerate() {
            let env = if steady_sustain {
                sustain
            } else {
                let age = start_age + offset as u64;
                match self.gate {
                    GateMode::Gate => self.envelope.sample(age, gate_frames),
                    GateMode::Trigger => self.envelope.held(age),
                }
            };
            *frame = if env == 0.0 {
                [0.0; 2]
            } else if let Some((wrapped_pos, wrapped)) = self.wrap_position(pos) {
                self.sample_wrapped_inner::<CHECK_FINITE>(pcm, wrapped_pos, wrapped, env)
            } else {
                [0.0; 2]
            };
            pos = pos.wrapping_add(step_u128);
        }
    }

    /// Mix an event-free, constant-gain voice span into `frames`, bit-exact with
    /// per-frame `sample_at_position` + `mix_prepared` while hoisting PCM validation,
    /// steady-sustain envelopes, and incremental loop wrapping.
    pub(super) fn mix_span_constant_gain(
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
        if let Some((start, end)) = self.loop_offsets {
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
                            GateMode::Gate => self.envelope.sample(age, gate_frames),
                            GateMode::Trigger => self.envelope.held(age),
                        }
                    };
                    if env != 0.0 {
                        let sample = self.sample_wrapped_inner::<true>(pcm, pos, wrapped, env);
                        frame[0] = (f64::from(frame[0]) + f64::from(sample[0]) * gain)
                            .clamp(-max_f32, max_f32) as f32;
                        frame[1] = (f64::from(frame[1]) + f64::from(sample[1]) * gain)
                            .clamp(-max_f32, max_f32) as f32;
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
                    GateMode::Gate => self.envelope.sample(age, gate_frames),
                    GateMode::Trigger => self.envelope.held(age),
                }
            };
            if env != 0.0
                && let Some((wrapped_pos, wrapped)) = self.wrap_position(pos)
            {
                let sample = self.sample_wrapped_inner::<true>(pcm, wrapped_pos, wrapped, env);
                frame[0] = (f64::from(frame[0]) + f64::from(sample[0]) * gain)
                    .clamp(-max_f32, max_f32) as f32;
                frame[1] = (f64::from(frame[1]) + f64::from(sample[1]) * gain)
                    .clamp(-max_f32, max_f32) as f32;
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
fn wrap_loop_position(position: u128, start: u128, end: u128) -> u128 {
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
    pub(super) frames: &'a [StereoFrame],
    pub(super) coefficients: VoiceCoefficients,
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
fn dot_rows(samples: &[f32], lower: &[f32], upper: &[f32]) -> [f32; 2] {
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

#[inline]
fn dot_rows_reversed(samples: &[f32], lower: &[f32], upper: &[f32]) -> [f32; 2] {
    let mut result = [0.0_f32; 2];
    for ((x, a), b) in samples.iter().rev().zip(lower).zip(upper) {
        result[0] += x * a;
        result[1] += x * b;
    }
    result
}

/// Per row, per channel sums: `[[lower_left, lower_right], [upper_left, upper_right]]`.
/// Uses two 4-wide SoA vectors per output component so LLVM emits 128-bit NEON
/// `ld2.4s`/`fmul.4s`/`fadd.4s` with zero spills and 0-ULP bit-exact summation.
#[inline(always)]
fn dot_stereo_rows(frames: &[[f32; 2]], lower: &[f32], upper: &[f32]) -> [[f32; 2]; 2] {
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

#[inline]
fn dot_stereo_rows_reversed(frames: &[[f32; 2]], lower: &[f32], upper: &[f32]) -> [[f32; 2]; 2] {
    let mut result = [[0.0_f32; 2]; 2];
    for ((x, a), b) in frames.iter().rev().zip(lower).zip(upper) {
        result[0][0] += x[0] * a;
        result[0][1] += x[1] * a;
        result[1][0] += x[0] * b;
        result[1][1] += x[1] * b;
    }
    result
}

#[cfg(test)]
mod tests;
