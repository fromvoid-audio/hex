//! DSP shaper, noise channel, and `RattleRuntime` processor implementation.

use super::*;

/// Drive-derived shaper constants, recomputed only while the smoothed drive moves.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shape {
    pre_gain: f64,
    bias: f64,
    bias_offset: f64,
    high_drive: f64,
    high_gain: f64,
    grit: f64,
    slew_step: f64,
    output_gain: f64,
    wet: f64,
}

/// Sigmoid dry/wet balance: exactly 0 at drive 0 and 1 at full drive.
pub(super) fn wet_curve(drive: f64) -> f64 {
    let sigmoid = |x: f64| 1.0 / (1.0 + (-10.0 * (x - 0.3)).exp());
    let low = sigmoid(0.0);
    ((sigmoid(drive) - low) / (sigmoid(1.0) - low)).clamp(0.0, 1.0)
}

impl Shape {
    pub(super) fn new(drive: f64, coefficients: &Coefficients) -> Self {
        let amount = drive * drive;
        let bias = 0.2 * amount;
        let high_drive = 1.0 + 8.0 * amount;
        // Slew ceiling falls from 20 khz to 2.5 khz at full scale as drive rises.
        let slew_hz = 20_000.0 - 17_500.0 * amount;
        Self {
            pre_gain: 1.0 + 30.0 * amount,
            bias,
            bias_offset: hex_dsp::fast_tanh_f64(bias),
            high_drive,
            high_gain: high_drive.sqrt().recip(),
            grit: 0.35 * amount * drive,
            slew_step: slew_hz * coefficients.slew_per_hz,
            output_gain: (1.0 + COMPENSATION * hex_dsp::fast_tanh_f64(6.0 * amount)).recip(),
            wet: wet_curve(drive),
        }
    }
}

/// Fit so a -12 dbfs 220 hz sine stays within about 0.5 db rms across drive.
const COMPENSATION: f64 = 2.2;

pub(super) fn quiet(value: f64) -> f64 {
    hex_dsp::flush_quiet(value)
}

/// Per-channel oversampling, filter, envelope, noise and slew history.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Channel {
    halfband: hex_dsp::Halfband2x<TAPS, HISTORY>,
    dc_input: f64,
    dc_output: f64,
    out_dc: [f64; 2],
    svf: hex_dsp::SvfSection,
    envelope: f64,
    pink: [f64; 3],
    slew: f64,
    noise: u32,
    seed: u32,
}

impl Channel {
    pub(super) const fn new(seed: u32) -> Self {
        Self {
            halfband: hex_dsp::Halfband2x::new(),
            dc_input: 0.0,
            dc_output: 0.0,
            out_dc: [0.0; 2],
            svf: hex_dsp::SvfSection::new(),
            envelope: 0.0,
            pink: [0.0; 3],
            slew: 0.0,
            noise: seed,
            seed,
        }
    }

    fn is_clear(&self) -> bool {
        *self == Self::new(self.seed)
    }

    /// Uniform white noise in [-1, 1) from a xorshift generator.
    #[inline(always)]
    fn white(&mut self) -> f64 {
        let mut x = self.noise;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.noise = x;
        f64::from(x) / 2_147_483_648.0 - 1.0
    }

    /// Three-pole approximation of a -3 db/octave spectrum, roughly unit peak,
    /// using poles scaled to the 2x oversampled rate in `Coefficients`.
    #[inline(always)]
    fn pink(&mut self, c: &Coefficients) -> f64 {
        let white = self.white();
        for i in 0..3 {
            self.pink[i] = quiet(c.pink_poles[i] * self.pink[i] + c.pink_gains[i] * white);
        }
        (self.pink[0] + self.pink[1] + self.pink[2] + 0.184_8 * white) * 0.2
    }

    #[inline(always)]
    fn shape(&mut self, input: f64, shape: &Shape, c: &Coefficients) -> f64 {
        // Biased tanh drive; subtracting the bias keeps silence at zero.
        let driven =
            hex_dsp::fast_tanh_f64(shape.pre_gain * input + shape.bias) - shape.bias_offset;
        // One-pole DC blocker removes the asymmetric stage's offset.
        let blocked = quiet(driven - self.dc_input + c.dc_pole * self.dc_output);
        self.dc_input = driven;
        self.dc_output = blocked;
        let soft = blocked / (1.0 + blocked * blocked).sqrt();
        // Topology-preserving state-variable high-pass split.
        let high = self
            .svf
            .process_outputs_precomputed(soft, c.svf_g, c.svf_damping, c.svf_norm)
            .high;
        let split =
            (soft - high) + hex_dsp::fast_tanh_f64(shape.high_drive * high) * shape.high_gain;
        // Grit follows the program envelope, so silence stays silent.
        let level = split.abs();
        let pole = if level > self.envelope {
            c.attack
        } else {
            c.release
        };
        self.envelope = quiet(level + pole * (self.envelope - level));
        let gritty = split + shape.grit * self.envelope * self.pink(c);
        let step = (gritty - self.slew).clamp(-shape.slew_step, shape.slew_step);
        self.slew = quiet(self.slew + step);
        let bounded = hex_dsp::fast_tanh_f64(self.slew);
        // The asymmetric shaping above can leave a small offset; block it again.
        let [previous_in, previous_out] = self.out_dc;
        let centred = quiet(bounded - previous_in + c.dc_pole * previous_out);
        self.out_dc = [bounded, centred];
        centred * shape.output_gain
    }

    /// Process one 2x-oversampled stereo pair `[left, right]` in lockstep so
    /// LLVM packs all three `fast_tanh_f64`, `sqrt`, SVF, DC-blocker, envelope,
    /// pink-noise, and slew stages into 128-bit NEON `f64x2` instructions while
    /// preserving bit-exact IEEE-754 parity with scalar `Channel::shape`.
    #[inline]
    fn shape_stereo(
        left: &mut Self,
        right: &mut Self,
        inputs: [f64; 2],
        shape: &Shape,
        c: &Coefficients,
    ) -> [f64; 2] {
        let driven = [
            hex_dsp::fast_tanh_f64(shape.pre_gain * inputs[0] + shape.bias) - shape.bias_offset,
            hex_dsp::fast_tanh_f64(shape.pre_gain * inputs[1] + shape.bias) - shape.bias_offset,
        ];
        let blocked = [
            quiet(driven[0] - left.dc_input + c.dc_pole * left.dc_output),
            quiet(driven[1] - right.dc_input + c.dc_pole * right.dc_output),
        ];
        left.dc_input = driven[0];
        right.dc_input = driven[1];
        left.dc_output = blocked[0];
        right.dc_output = blocked[1];

        let soft = [
            blocked[0] / (1.0 + blocked[0] * blocked[0]).sqrt(),
            blocked[1] / (1.0 + blocked[1] * blocked[1]).sqrt(),
        ];
        let high = [
            left.svf
                .process_outputs_precomputed(soft[0], c.svf_g, c.svf_damping, c.svf_norm)
                .high,
            right
                .svf
                .process_outputs_precomputed(soft[1], c.svf_g, c.svf_damping, c.svf_norm)
                .high,
        ];
        let split = [
            (soft[0] - high[0])
                + hex_dsp::fast_tanh_f64(shape.high_drive * high[0]) * shape.high_gain,
            (soft[1] - high[1])
                + hex_dsp::fast_tanh_f64(shape.high_drive * high[1]) * shape.high_gain,
        ];

        let level = [split[0].abs(), split[1].abs()];
        let pole = [
            if level[0] > left.envelope {
                c.attack
            } else {
                c.release
            },
            if level[1] > right.envelope {
                c.attack
            } else {
                c.release
            },
        ];
        let env = [
            quiet(level[0] + pole[0] * (left.envelope - level[0])),
            quiet(level[1] + pole[1] * (right.envelope - level[1])),
        ];
        left.envelope = env[0];
        right.envelope = env[1];

        let pink = [left.pink(c), right.pink(c)];
        let gritty = [
            split[0] + shape.grit * env[0] * pink[0],
            split[1] + shape.grit * env[1] * pink[1],
        ];
        let step = [
            (gritty[0] - left.slew).clamp(-shape.slew_step, shape.slew_step),
            (gritty[1] - right.slew).clamp(-shape.slew_step, shape.slew_step),
        ];
        let slew = [quiet(left.slew + step[0]), quiet(right.slew + step[1])];
        left.slew = slew[0];
        right.slew = slew[1];

        let bounded = [
            hex_dsp::fast_tanh_f64(slew[0]),
            hex_dsp::fast_tanh_f64(slew[1]),
        ];
        let [l_prev_in, l_prev_out] = left.out_dc;
        let [r_prev_in, r_prev_out] = right.out_dc;
        let centred = [
            quiet(bounded[0] - l_prev_in + c.dc_pole * l_prev_out),
            quiet(bounded[1] - r_prev_in + c.dc_pole * r_prev_out),
        ];
        left.out_dc = [bounded[0], centred[0]];
        right.out_dc = [bounded[1], centred[1]];
        [
            centred[0] * shape.output_gain,
            centred[1] * shape.output_gain,
        ]
    }

    /// Process one base-rate sample, returning `(delayed dry, wet)`.
    fn frame(&mut self, input: f64, shape: &Shape, c: &Coefficients) -> (f64, f64) {
        let (dry, first_in, second_in) = self.halfband.upsample_sample(input, c.halfband);
        let first = self.shape(first_in, shape, c);
        let second = self.shape(second_in, shape, c);
        let wet = self.halfband.downsample_sample(first, second, c.halfband);
        (dry, wet)
    }
}

/// Closed fixed-inline DSP history and effective-control owner. It owns no
/// program, asset or external handle.
#[derive(Clone, Copy, Debug)]
pub struct RattleRuntime {
    pub(super) base: PreparedRattle,
    pub(super) controls: crate::parameter_binding::Controls<RattleSettings, 1>,
    pub(super) drive: hex_dsp::OnePoleSmoother,
    pub(super) shape: Shape,
    pub(super) channels: [Channel; 2],
    pub(super) silent_frames: u32,
}

impl RattleRuntime {
    fn clear_history(&mut self) {
        self.channels = [Channel::new(NOISE_SEEDS[0]), Channel::new(NOISE_SEEDS[1])];
    }

    fn advance_drive(&mut self) {
        if self.drive.is_settled() {
            return;
        }
        let next = self.drive.advance();
        self.shape = Shape::new(next, &self.base.coefficients);
    }

    fn process_frame(&mut self, frame: &mut StereoFrame) {
        self.advance_drive();
        // Reject poisoned input before it can enter recursive histories.
        if !frame.iter().all(|sample| sample.is_finite()) {
            *frame = [0.0; 2];
        }
        if *frame == [0.0; 2] {
            let limit = self.base.coefficients.silence_frames;
            let was_at_limit = limit > 0 && self.silent_frames == limit;
            self.silent_frames = self.silent_frames.saturating_add(1).min(limit);
            if self.silent_frames == limit {
                // Explicit finite tail: every history returns to its initial state
                // once on entering the silence ceiling rather than re-comparing
                // both ~500-byte channel histories on every subsequent silent frame.
                if !was_at_limit && !self.channels.iter().all(Channel::is_clear) {
                    self.clear_history();
                }
                return;
            }
        } else {
            self.silent_frames = 0;
        }
        let wet_mix = self.shape.wet;
        for (sample, channel) in frame.iter_mut().zip(&mut self.channels) {
            let (dry, wet) =
                channel.frame(f64::from(*sample), &self.shape, &self.base.coefficients);
            *sample = if wet_mix == 0.0 {
                // Bit-exact latency-aligned input at a settled drive of zero.
                dry as f32
            } else {
                (dry + (wet - dry) * wet_mix) as f32
            };
        }
    }

    /// Scans a chunk to check whether all frames are finite and `silent_frames`
    /// stays strictly below `limit` throughout the chunk. Returns the updated
    /// `silent_frames` value after the chunk when chunked processing is exact.
    #[inline]
    fn chunk_silent_after(chunk: &[StereoFrame], initial_silent: u32, limit: u32) -> Option<u32> {
        let mut silent = initial_silent;
        for frame in chunk {
            if !frame[0].is_finite() || !frame[1].is_finite() {
                return None;
            }
            if *frame == [0.0; 2] {
                silent = silent.saturating_add(1);
                if silent >= limit {
                    return None;
                }
            } else {
                silent = 0;
            }
        }
        Some(silent)
    }

    #[inline]
    fn process_settled_chunk(
        &mut self,
        chunk: &mut [StereoFrame],
        next_silent: u32,
        bypassed: bool,
    ) {
        let n = chunk.len();
        self.silent_frames = next_silent;
        let shape = self.shape;
        let wet_mix = shape.wet;
        let coeffs = self.base.coefficients;
        let mut in_buf = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
        let mut dry = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
        let mut up0 = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
        let mut up1 = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
        let mut wet = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];

        for i in 0..n {
            in_buf[0][i] = f64::from(chunk[i][0]);
            in_buf[1][i] = f64::from(chunk[i][1]);
        }
        for (ch, channel) in self.channels.iter_mut().enumerate() {
            channel.halfband.upsample_chunk_f64(
                &in_buf[ch][..n],
                &mut dry[ch][..n],
                &mut up0[ch][..n],
                &mut up1[ch][..n],
                coeffs.halfband,
            );
        }
        // Run left and right shaper steps in paired stereo lockstep so LLVM
        // lowers the 3x tanh, sqrt, SVF, DC-blocker, envelope, pink, and slew
        // chains into 128-bit NEON `f64x2` while remaining bit-exact.
        let [left, right] = &mut self.channels;
        for i in 0..n {
            let [y0l, y0r] =
                Channel::shape_stereo(left, right, [up0[0][i], up0[1][i]], &shape, &coeffs);
            up0[0][i] = y0l;
            up0[1][i] = y0r;
            let [y1l, y1r] =
                Channel::shape_stereo(left, right, [up1[0][i], up1[1][i]], &shape, &coeffs);
            up1[0][i] = y1l;
            up1[1][i] = y1r;
        }
        for (ch, channel) in self.channels.iter_mut().enumerate() {
            channel.halfband.downsample_chunk_f64(
                &up0[ch][..n],
                &up1[ch][..n],
                &mut wet[ch][..n],
                coeffs.halfband,
            );
        }
        if !bypassed {
            if wet_mix == 0.0 {
                for i in 0..n {
                    chunk[i][0] = dry[0][i] as f32;
                    chunk[i][1] = dry[1][i] as f32;
                }
            } else {
                for i in 0..n {
                    chunk[i][0] = (dry[0][i] + (wet[0][i] - dry[0][i]) * wet_mix) as f32;
                    chunk[i][1] = (dry[1][i] + (wet[1][i] - dry[1][i]) * wet_mix) as f32;
                }
            }
        }
    }

    fn process_block_inner(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        let limit = self.base.coefficients.silence_frames;
        if self.drive.is_settled()
            && limit > 0
            && self.silent_frames == limit
            && frames.iter().all(|f| *f == [0.0; 2])
        {
            return;
        }
        if !self.drive.is_settled() {
            let coeffs = self.base.coefficients;
            for chunk in frames.chunks_mut(hex_dsp::HALFBAND_BLOCK_CHUNK) {
                let Some(next_silent) = Self::chunk_silent_after(chunk, self.silent_frames, limit)
                else {
                    if bypassed {
                        for frame in chunk {
                            let mut scratch = *frame;
                            self.process_frame(&mut scratch);
                        }
                    } else {
                        for frame in chunk {
                            self.process_frame(frame);
                        }
                    }
                    continue;
                };
                if self.drive.is_settled() {
                    self.process_settled_chunk(chunk, next_silent, bypassed);
                    continue;
                }
                let n = chunk.len();
                self.silent_frames = next_silent;
                let mut in_buf = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
                let mut dry = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
                let mut up0 = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
                let mut up1 = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
                let mut wet = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
                let mut wet_mixes = [0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK];
                for i in 0..n {
                    in_buf[0][i] = f64::from(chunk[i][0]);
                    in_buf[1][i] = f64::from(chunk[i][1]);
                }
                for (ch, channel) in self.channels.iter_mut().enumerate() {
                    channel.halfband.upsample_chunk_f64(
                        &in_buf[ch][..n],
                        &mut dry[ch][..n],
                        &mut up0[ch][..n],
                        &mut up1[ch][..n],
                        coeffs.halfband,
                    );
                }
                for i in 0..n {
                    self.advance_drive();
                    let shape = self.shape;
                    wet_mixes[i] = shape.wet;
                    let [left, right] = &mut self.channels;
                    let [y0l, y0r] =
                        Channel::shape_stereo(left, right, [up0[0][i], up0[1][i]], &shape, &coeffs);
                    up0[0][i] = y0l;
                    up0[1][i] = y0r;
                    let [y1l, y1r] =
                        Channel::shape_stereo(left, right, [up1[0][i], up1[1][i]], &shape, &coeffs);
                    up1[0][i] = y1l;
                    up1[1][i] = y1r;
                }
                for (ch, channel) in self.channels.iter_mut().enumerate() {
                    channel.halfband.downsample_chunk_f64(
                        &up0[ch][..n],
                        &up1[ch][..n],
                        &mut wet[ch][..n],
                        coeffs.halfband,
                    );
                }
                if !bypassed {
                    for i in 0..n {
                        let wet_mix = wet_mixes[i];
                        if wet_mix == 0.0 {
                            chunk[i][0] = dry[0][i] as f32;
                            chunk[i][1] = dry[1][i] as f32;
                        } else {
                            chunk[i][0] = (dry[0][i] + (wet[0][i] - dry[0][i]) * wet_mix) as f32;
                            chunk[i][1] = (dry[1][i] + (wet[1][i] - dry[1][i]) * wet_mix) as f32;
                        }
                    }
                }
            }
            return;
        }
        for chunk in frames.chunks_mut(hex_dsp::HALFBAND_BLOCK_CHUNK) {
            let Some(next_silent) = Self::chunk_silent_after(chunk, self.silent_frames, limit)
            else {
                if bypassed {
                    for frame in chunk {
                        let mut scratch = *frame;
                        self.process_frame(&mut scratch);
                    }
                } else {
                    for frame in chunk {
                        self.process_frame(frame);
                    }
                }
                continue;
            };
            self.process_settled_chunk(chunk, next_silent, bypassed);
        }
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        if frames.is_empty() {
            return Ok(());
        }
        if resolved.is_constant_block() {
            if let Some(next) = self.controls.sample(&BINDINGS, &mut resolved, values, 0)? {
                // Validated typed value; smoothing is infallible DSP-only work.
                self.drive.set_target(f64::from(next.effective().drive));
                self.controls.install(next);
            }
            self.process_block_inner(frames, bypassed);
            return Ok(());
        }
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let all_valid = lane_values[..frames.len()].iter().all(|v| match v {
                None => true,
                Some(ParameterValue::Float(x)) => x.is_finite() && (0.0..=1.0).contains(x),
                Some(_) => false,
            });
            if all_valid {
                let limit = self.base.coefficients.silence_frames;
                let coeffs = self.base.coefficients;
                let mut offset = 0;
                for chunk in frames.chunks_mut(hex_dsp::HALFBAND_BLOCK_CHUNK) {
                    let n = chunk.len();
                    let Some(next_silent) =
                        Self::chunk_silent_after(chunk, self.silent_frames, limit)
                    else {
                        for (i, frame) in chunk.iter_mut().enumerate() {
                            let idx = offset + i;
                            if idx == 0 {
                                if let Some(next) = self.controls.sample_single_varying(
                                    &BINDINGS,
                                    &mut resolved,
                                    varying_slot,
                                    lane_values[0],
                                )? {
                                    self.drive.set_target(f64::from(next.effective().drive));
                                    self.controls.install(next);
                                }
                            } else if self
                                .controls
                                .update_initialized_single_varying(
                                    &BINDINGS,
                                    &mut resolved,
                                    varying_slot,
                                    lane_values[idx],
                                )?
                                .is_some()
                            {
                                let drive = self.controls.effective_ref().drive;
                                self.drive.set_target(f64::from(drive));
                            }
                            if bypassed {
                                let mut scratch = *frame;
                                self.process_frame(&mut scratch);
                            } else {
                                self.process_frame(frame);
                            }
                        }
                        offset += n;
                        continue;
                    };

                    self.silent_frames = next_silent;
                    let mut in_buf = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
                    let mut dry = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
                    let mut up0 = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
                    let mut up1 = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
                    let mut wet = [[0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK]; 2];
                    let mut wet_mixes = [0.0_f64; hex_dsp::HALFBAND_BLOCK_CHUNK];
                    for i in 0..n {
                        in_buf[0][i] = f64::from(chunk[i][0]);
                        in_buf[1][i] = f64::from(chunk[i][1]);
                    }
                    for (ch, channel) in self.channels.iter_mut().enumerate() {
                        channel.halfband.upsample_chunk_f64(
                            &in_buf[ch][..n],
                            &mut dry[ch][..n],
                            &mut up0[ch][..n],
                            &mut up1[ch][..n],
                            coeffs.halfband,
                        );
                    }
                    for i in 0..n {
                        let idx = offset + i;
                        if idx == 0 {
                            if let Some(next) = self.controls.sample_single_varying(
                                &BINDINGS,
                                &mut resolved,
                                varying_slot,
                                lane_values[0],
                            )? {
                                self.drive.set_target(f64::from(next.effective().drive));
                                self.controls.install(next);
                            }
                        } else if self
                            .controls
                            .update_initialized_single_varying(
                                &BINDINGS,
                                &mut resolved,
                                varying_slot,
                                lane_values[idx],
                            )?
                            .is_some()
                        {
                            let drive = self.controls.effective_ref().drive;
                            self.drive.set_target(f64::from(drive));
                        }
                        self.advance_drive();
                        let shape = self.shape;
                        wet_mixes[i] = shape.wet;
                        let [left, right] = &mut self.channels;
                        up0[0][i] = left.shape(up0[0][i], &shape, &coeffs);
                        up0[1][i] = right.shape(up0[1][i], &shape, &coeffs);
                        up1[0][i] = left.shape(up1[0][i], &shape, &coeffs);
                        up1[1][i] = right.shape(up1[1][i], &shape, &coeffs);
                    }
                    for (ch, channel) in self.channels.iter_mut().enumerate() {
                        channel.halfband.downsample_chunk_f64(
                            &up0[ch][..n],
                            &up1[ch][..n],
                            &mut wet[ch][..n],
                            coeffs.halfband,
                        );
                    }
                    if !bypassed {
                        for i in 0..n {
                            let wet_mix = wet_mixes[i];
                            if wet_mix == 0.0 {
                                chunk[i][0] = dry[0][i] as f32;
                                chunk[i][1] = dry[1][i] as f32;
                            } else {
                                chunk[i][0] =
                                    (dry[0][i] + (wet[0][i] - dry[0][i]) * wet_mix) as f32;
                                chunk[i][1] =
                                    (dry[1][i] + (wet[1][i] - dry[1][i]) * wet_mix) as f32;
                            }
                        }
                    }
                    offset += n;
                }
                return Ok(());
            }
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                // Validated typed value; smoothing is infallible DSP-only work.
                self.drive.set_target(f64::from(next.effective().drive));
                self.controls.install(next);
            }
            let original = *frame;
            self.process_frame(frame);
            if bypassed {
                *frame = original;
            }
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for RattleRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process_block_inner(frames, false);
    }
    /// Bypass passes input through untouched while history keeps advancing,
    /// so re-enabling resumes without a stale oversampler or envelope.
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block_inner(frames, true);
    }
    fn reset(&mut self) {
        self.controls.reset();
        let drive = f64::from(self.base.settings.drive);
        self.drive.reset(drive);
        self.shape = Shape::new(drive, &self.base.coefficients);
        self.clear_history();
        self.silent_frames = 0;
    }
    fn is_quiescent(&self) -> bool {
        self.channels.iter().all(Channel::is_clear)
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| previous.base.sample_rate == self.base.sample_rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|previous| previous.base.sample_rate == self.base.sample_rate)
        else {
            return;
        };
        self.channels = previous.channels;
        self.silent_frames = previous.silent_frames;
        // Continue from the audible drive; the new target is reached by smoothing.
        self.drive.inherit_value(&previous.drive);
        self.shape = previous.shape;
        if self.base.automated && previous.base.automated {
            self.controls.inherit(&previous.controls);
            self.drive.set_target(previous.drive.target());
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
