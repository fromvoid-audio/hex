//! Original source queries through bounded scalar coefficients and PCM borrows.
use super::*;
use hex_lattice::DeviceResourcePcm;

mod mix;
pub use mix::Voice;
use mix::{
    dot_rows, dot_rows_reversed, dot_stereo_rows, dot_stereo_rows_reversed, wrap_loop_position,
};

/// Parameters for mixing a constant-gain voice span into an output slice.
#[derive(Clone, Copy, Debug)]
pub(super) struct MixSpanParams {
    pub(super) start_age: u64,
    pub(super) gate_frames: u64,
    pub(super) released_level: Option<f64>,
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
    pub(super) loop_mode: v4::LoopMode,
    pub(super) crossfade_law: v4::CrossfadeLaw,
    pub(super) down_pitch_interp: v4::DownPitchInterpolation,
    pub(super) fade_in_frames: u32,
    pub(super) fade_out_frames: u32,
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
        self.sample_position_inner::<CHECK_FINITE>(pcm, age_frames, gate_frames, None, position)
    }

    /// Mutable gated voices carry actual source distance through tuning changes;
    /// envelope age and gate remain independent output-frame clocks.
    #[inline]
    pub(super) fn sample_at_position_with_release(
        &self,
        pcm: DeviceResourcePcm<'_>,
        age_frames: u64,
        gate_frames: u64,
        released_level: Option<f64>,
        position: u128,
    ) -> StereoFrame {
        // Runtime PCM is already verified finite on control; guard the final
        // two-element output as defense-in-depth instead of per-tap checks.
        let out = self.sample_position_inner::<false>(
            pcm,
            age_frames,
            gate_frames,
            released_level,
            position,
        );
        if out[0].is_finite() && out[1].is_finite() {
            out
        } else {
            [0.0; 2]
        }
    }

    /// Full-precision f64 sample query for per-voice v4 DSP stages (filter/LFO).
    #[inline]
    pub(super) fn sample_f64_at_position_with_release(
        &self,
        pcm: DeviceResourcePcm<'_>,
        age_frames: u64,
        gate_frames: u64,
        released_level: Option<f64>,
        position: u128,
    ) -> [f64; 2] {
        if !self.matches_pcm(pcm) {
            return [0.0; 2];
        }
        let envelope = match self.gate {
            GateMode::Gate => {
                self.envelope
                    .sample_with_release_level(age_frames, gate_frames, released_level)
            }
            GateMode::Trigger => self.envelope.held(age_frames),
        };
        if envelope == 0.0 {
            return [0.0; 2];
        }
        let Some((wrapped_pos, wrapped)) = self.wrap_position(position) else {
            return [0.0; 2];
        };
        let out = self.sample_f64_wrapped_inner::<false>(pcm, wrapped_pos, wrapped, envelope);
        if out[0].is_finite() && out[1].is_finite() {
            out
        } else {
            [0.0; 2]
        }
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
        released_level: Option<f64>,
        position: u128,
    ) -> StereoFrame {
        if !self.matches_pcm(pcm) {
            return [0.0; 2];
        }
        let envelope = match self.gate {
            GateMode::Gate => {
                self.envelope
                    .sample_with_release_level(age_frames, gate_frames, released_level)
            }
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
    pub(super) fn source_frame(&self, position: u128) -> Option<u64> {
        let (wrapped, _) = self.wrap_position(position)?;
        let offset = usize::try_from(wrapped >> FRACTION_BITS).ok()?;
        let index = if self.reverse {
            self.region.end.checked_sub(1)?.checked_sub(offset)?
        } else {
            self.region.start.checked_add(offset)?
        };
        Some(index as u64)
    }

    pub(super) fn wrap_position(&self, position: u128) -> Option<(u128, bool)> {
        if let Some((start, end)) = self.loop_offsets {
            let start_q = start as u128 * ONE;
            let end_q = end as u128 * ONE;
            if self.loop_mode == v4::LoopMode::PingPong {
                let max_q = end.saturating_sub(1) as u128 * ONE;
                if position <= max_q {
                    return Some((position, false));
                }
                let bounce_span = max_q.saturating_sub(start_q);
                if bounce_span == 0 {
                    return Some((start_q, false));
                }
                let delta = position - max_q;
                let period = bounce_span.saturating_mul(2);
                let cycle = delta % period;
                let mirrored = if cycle < bounce_span {
                    max_q - cycle
                } else {
                    start_q + (cycle - bounce_span)
                };
                return Some((mirrored, false));
            }
            if position >= end_q {
                Some((
                    wrap_loop_position(position, start_q, end_q),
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
    fn fade_gain(&self, wrapped_pos: u128, wrapped: bool) -> f64 {
        if self.fade_in_frames == 0 && self.fade_out_frames == 0 {
            return 1.0;
        }
        let length = self.region.end - self.region.start;
        let pos_frames = wrapped_pos as f64 / ONE as f64;
        let mut gain = 1.0;
        if self.fade_in_frames > 0 && !wrapped {
            let eff_in = (self.fade_in_frames as usize).min(length) as f64;
            if eff_in > 0.0 && pos_frames < eff_in {
                gain *= (pos_frames / eff_in).clamp(0.0, 1.0);
            }
        }
        if self.fade_out_frames > 0 && self.loop_offsets.is_none() {
            let eff_out = (self.fade_out_frames as usize).min(length) as f64;
            let rem = length as f64 - pos_frames;
            if eff_out > 0.0 && rem < eff_out {
                gain *= (rem / eff_out).clamp(0.0, 1.0);
            }
        }
        gain
    }

    #[inline]
    fn sample_f64_wrapped_inner<const CHECK_FINITE: bool>(
        &self,
        pcm: DeviceResourcePcm<'_>,
        wrapped_pos: u128,
        wrapped: bool,
        envelope: f64,
    ) -> [f64; 2] {
        let Some(value) = self.source_at_wrapped::<CHECK_FINITE>(pcm, wrapped_pos, wrapped) else {
            return [0.0; 2];
        };
        let Some(value) = self.loop_crossfade_wrapped::<CHECK_FINITE>(pcm, wrapped_pos, value)
        else {
            return [0.0; 2];
        };
        let env = envelope * self.fade_gain(wrapped_pos, wrapped);
        [
            value[0] * self.channel_gain[0] * env,
            value[1] * self.channel_gain[1] * env,
        ]
    }

    #[inline]
    fn sample_wrapped_inner<const CHECK_FINITE: bool>(
        &self,
        pcm: DeviceResourcePcm<'_>,
        wrapped_pos: u128,
        wrapped: bool,
        envelope: f64,
    ) -> StereoFrame {
        let value =
            self.sample_f64_wrapped_inner::<CHECK_FINITE>(pcm, wrapped_pos, wrapped, envelope);
        // Gain in f64 so finite f32 sources do not overflow. Saturation at
        // the representation boundary avoids NaN/Inf from otherwise valid
        // finite PCM and the bounded gain domain.
        std::array::from_fn(|channel| {
            value[channel].clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32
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
        let step_next = |i: usize| -> usize {
            let mut n = i + 1;
            if let Some((start, end)) = self.loop_offsets {
                if self.loop_mode == v4::LoopMode::Forward && n == end {
                    n = start;
                } else if self.loop_mode == v4::LoopMode::PingPong && n >= end {
                    n = end.saturating_sub(1);
                }
            }
            n.min(length - 1)
        };
        let next = step_next(index);
        if self.down_pitch_interp == v4::DownPitchInterpolation::CubicHermite {
            let prev = if index == 0 {
                0
            } else if wrapped
                && self.loop_mode == v4::LoopMode::Forward
                && let Some((start, end)) = self.loop_offsets
                && index == start
            {
                end - 1
            } else {
                index - 1
            };
            let next2 = step_next(next);
            let (Some(f0), Some(f1), Some(f2), Some(f3)) = (
                pcm.frame(source_index(prev)),
                pcm.frame(source_index(index)),
                pcm.frame(source_index(next)),
                pcm.frame(source_index(next2)),
            ) else {
                return None;
            };
            if CHECK_FINITE
                && f0
                    .iter()
                    .chain(&f1)
                    .chain(&f2)
                    .chain(&f3)
                    .any(|value| !value.is_finite())
            {
                return None;
            }
            return Some(std::array::from_fn(|channel| {
                v4::cubic_hermite(
                    f64::from(f0[channel]),
                    f64::from(f1[channel]),
                    f64::from(f2[channel]),
                    f64::from(f3[channel]),
                    fraction,
                )
            }));
        }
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
        if self.loop_crossfade == 0 || self.loop_mode == v4::LoopMode::PingPong {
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
        let (w_out, w_in) = match self.crossfade_law {
            v4::CrossfadeLaw::Linear => (1.0 - weight, weight),
            v4::CrossfadeLaw::EqualPower => {
                let angle = weight * std::f64::consts::FRAC_PI_2;
                (angle.cos(), angle.sin())
            }
        };
        Some(std::array::from_fn(|channel| {
            direct[channel] * w_out + pre_roll[channel] * w_in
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
        if self.loop_mode == v4::LoopMode::Forward
            && let Some((start, end)) = self.loop_offsets
        {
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
}

#[cfg(test)]
mod tests;
