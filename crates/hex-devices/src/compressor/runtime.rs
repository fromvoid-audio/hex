//! Compressor inline runtime state, metering, per-frame/quiescent dispatch, and trait impls.
use super::math::GainReductionLaw;
use super::settled::{
    CompressCurveCoeffs, SettledAlphas, SettledLinearCoeffs, SettledLogCoeffs, SettledPeakState,
};
use super::*;

/// Exact inline runtime recognized by the sealed constructor's storage ledger.
#[derive(Clone, Copy)]
pub struct CompressorRuntime {
    pub(super) base: PreparedCompressor,
    pub(super) controls: crate::parameter_binding::Controls<CompressorSettings, PARAM_COUNT>,
    pub(super) settings: CompressorSettings,
    pub(super) sample_rate: u32,
    pub(super) attack_alpha: f64,
    pub(super) release_alpha: f64,
    pub(super) gain_alpha: f64,
    pub(super) rms_alpha: f64,
    pub(super) auto_release_alpha: f64,
    pub(super) sidechain_gain_linear: f64,
    pub(super) lookahead_frames: u32,
    pub(super) energy: [f64; 2],
    pub(super) detector_ramp: hex_dsp::LinearRamp,
    pub(super) envelope: f64,
    pub(super) log_envelope_db: f64,
    pub(super) auto_release_env_db: f64,
    pub(super) gain_db: f64,
    /// Smoothed attenuation of the wet path, excluding automated makeup gain.
    pub(super) reduction_db: f64,
    pub(super) meter: DynamicsMeter,
    pub(super) mix_ramp: hex_dsp::LinearRamp,
    pub(super) sidechain_eq: SidechainEq,
    pub(super) lookahead_pos: usize,
    pub(super) lookahead_buf: [StereoFrame; MAX_LOOKAHEAD_FRAMES],
}

impl crate::inline_owned::InlineRuntimeState for CompressorRuntime {
    type BlockScratch = CompressorBlockScratch;

    #[inline]
    fn process_block_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) {
        self.process_frames_with_scratch(frames, false, scratch);
    }

    #[inline]
    fn process_block_with_clock_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        _resources: &dyn hex_lattice::DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) {
        self.process_frames_with_scratch(frames, false, scratch);
    }

    #[inline]
    fn process_bypassed_block_with_clock_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        _resources: &dyn hex_lattice::DeviceResources,
        scratch: &mut Self::BlockScratch,
    ) {
        self.process_frames_with_scratch(frames, true, scratch);
    }

    #[inline]
    fn copy_state_from(&mut self, source: &Self) {
        let Self {
            base,
            controls,
            settings,
            sample_rate,
            attack_alpha,
            release_alpha,
            gain_alpha,
            rms_alpha,
            auto_release_alpha,
            sidechain_gain_linear,
            lookahead_frames,
            energy,
            detector_ramp,
            envelope,
            log_envelope_db,
            auto_release_env_db,
            gain_db,
            reduction_db,
            meter,
            mix_ramp,
            sidechain_eq,
            lookahead_pos,
            lookahead_buf,
        } = source;
        let len = (self.lookahead_frames.max(*lookahead_frames) as usize).min(MAX_LOOKAHEAD_FRAMES);
        self.base = *base;
        self.controls = *controls;
        self.settings = *settings;
        self.sample_rate = *sample_rate;
        self.attack_alpha = *attack_alpha;
        self.release_alpha = *release_alpha;
        self.gain_alpha = *gain_alpha;
        self.rms_alpha = *rms_alpha;
        self.auto_release_alpha = *auto_release_alpha;
        self.sidechain_gain_linear = *sidechain_gain_linear;
        self.lookahead_frames = *lookahead_frames;
        self.energy = *energy;
        self.detector_ramp = *detector_ramp;
        self.envelope = *envelope;
        self.log_envelope_db = *log_envelope_db;
        self.auto_release_env_db = *auto_release_env_db;
        self.gain_db = *gain_db;
        self.reduction_db = *reduction_db;
        self.meter = *meter;
        self.mix_ramp = *mix_ramp;
        self.sidechain_eq = *sidechain_eq;
        self.lookahead_pos = *lookahead_pos;
        if len > 0 {
            self.lookahead_buf[..len].copy_from_slice(&lookahead_buf[..len]);
        }
    }

    #[inline]
    fn copy_settled_state_from(&mut self, source: &Self) {
        let Self {
            base: _,
            controls: _,
            settings: _,
            sample_rate: _,
            attack_alpha: _,
            release_alpha: _,
            gain_alpha: _,
            rms_alpha: _,
            auto_release_alpha: _,
            sidechain_gain_linear: _,
            lookahead_frames: _,
            energy,
            detector_ramp,
            envelope,
            log_envelope_db,
            auto_release_env_db,
            gain_db,
            reduction_db,
            meter,
            mix_ramp,
            sidechain_eq,
            lookahead_pos,
            lookahead_buf,
        } = source;
        self.energy = *energy;
        if !self.detector_ramp.is_settled() || !detector_ramp.is_settled() {
            self.detector_ramp = *detector_ramp;
        }
        self.envelope = *envelope;
        self.log_envelope_db = *log_envelope_db;
        self.auto_release_env_db = *auto_release_env_db;
        self.gain_db = *gain_db;
        self.reduction_db = *reduction_db;
        self.meter = *meter;
        if !self.mix_ramp.is_settled() || !mix_ramp.is_settled() {
            self.mix_ramp = *mix_ramp;
        }
        if self.settings.sidechain_eq_mode != SidechainEqMode::Off {
            self.sidechain_eq = *sidechain_eq;
        }
        let len = (self.lookahead_frames as usize).min(MAX_LOOKAHEAD_FRAMES);
        if len > 0 {
            self.lookahead_pos = *lookahead_pos;
            self.lookahead_buf[..len].copy_from_slice(&lookahead_buf[..len]);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct CompressorBlockMeter {
    pub(super) has_frames: bool,
    pub(super) peak_reduction_db: f32,
    pub(super) post_input_peak: f32,
    pub(super) max_log_envelope_db: f64,
}

impl CompressorBlockMeter {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            has_frames: false,
            peak_reduction_db: f32::NEG_INFINITY,
            post_input_peak: f32::NEG_INFINITY,
            max_log_envelope_db: f64::NEG_INFINITY,
        }
    }

    #[inline]
    pub(super) fn finish(self, dst: &mut DynamicsMeter, bypassed: bool) {
        if bypassed || !self.has_frames {
            return;
        }
        let peak_reduction = dst.reduction_db[0].max(self.peak_reduction_db);
        dst.reduction_db = [peak_reduction; 2];
        let mut post_peak = dst.post_input_peak.max(self.post_input_peak);
        if self.max_log_envelope_db.is_finite() {
            let log_peak = hex_dsp::Decibels::new(self.max_log_envelope_db)
                .and_then(hex_dsp::Decibels::linear_amplitude)
                .map_or(0.0, |v| v.value() as f32);
            post_peak = post_peak.max(log_peak);
        }
        dst.post_input_peak = post_peak;
    }
}

impl CompressorRuntime {
    pub(super) fn reset_history(&mut self) {
        self.energy = [0.0; 2];
        self.detector_ramp
            .reset(f64::from(self.settings.detector == Detector::Rms));
        self.envelope = 0.0;
        self.log_envelope_db = SILENCE_FLOOR_DB;
        self.auto_release_env_db = 0.0;
        self.gain_db = f64::from(self.settings.makeup_db) + auto_makeup_db(self.settings);
        self.reduction_db = 0.0;
        self.meter = DynamicsMeter::default();
        self.mix_ramp.reset(f64::from(self.settings.dry_wet));
        self.sidechain_eq.reset();
        self.lookahead_pos = 0;
        self.lookahead_buf[..self.lookahead_frames as usize].fill([0.0; 2]);
    }

    #[inline]
    pub(super) fn process_frame_metered(
        &mut self,
        frame: &mut StereoFrame,
        key: StereoFrame,
        bypassed: bool,
        meter: &mut CompressorBlockMeter,
    ) {
        let left = if frame[0].is_finite() {
            f64::from(frame[0])
        } else {
            0.0
        };
        let right = if frame[1].is_finite() {
            f64::from(frame[1])
        } else {
            0.0
        };
        let [raw_key_left, raw_key_right] = key.map(|sample| {
            if sample.is_finite() {
                f64::from(sample)
            } else {
                0.0
            }
        });
        let sc_mix = f64::from(self.settings.sidechain_mix);
        let [mut key_left, mut key_right] = if sc_mix == 1.0 {
            [raw_key_left, raw_key_right]
        } else if sc_mix == 0.0 {
            [left, right]
        } else {
            [
                left * (1.0 - sc_mix) + raw_key_left * sc_mix,
                right * (1.0 - sc_mix) + raw_key_right * sc_mix,
            ]
        };
        if self.sidechain_gain_linear != 1.0 {
            key_left *= self.sidechain_gain_linear;
            key_right *= self.sidechain_gain_linear;
        }
        if self.settings.sidechain_eq_mode != SidechainEqMode::Off {
            let filtered = self.sidechain_eq.process([key_left, key_right]);
            key_left = filtered[0];
            key_right = filtered[1];
        }
        let peak = key_left.abs().max(key_right.abs());
        // Independent mean-square histories stay warm even while Peak is selected.
        for (energy, input) in self.energy.iter_mut().zip([key_left, key_right]) {
            *energy = hex_dsp::flush_below(
                self.rms_alpha * *energy + (1.0 - self.rms_alpha) * input * input,
                hex_dsp::POWER_FLOOR,
            );
        }
        let detector_mix = self.detector_ramp.advance_by_remaining();
        // Exact Peak fast path retains the original amplitude-follower arithmetic.
        let detector = if detector_mix == 0.0 {
            peak
        } else {
            let rms = self.energy[0].max(self.energy[1]).sqrt();
            if detector_mix == 1.0 {
                rms
            } else {
                (1.0 - detector_mix) * peak + detector_mix * rms
            }
        };
        let effective_release = if self.settings.auto_release {
            let sustained = (self.auto_release_env_db / 12.0).clamp(0.0, 1.0);
            let fast_ms = f64::from(self.settings.release_ms).min(50.0);
            let slow_ms = f64::from(self.settings.release_ms).max(250.0);
            let eff_ms = (fast_ms + (slow_ms - fast_ms) * sustained).clamp(5.0, 1_000.0);
            hex_dsp::one_pole_pole(self.sample_rate, eff_ms * 0.001).unwrap_or(self.release_alpha)
        } else {
            self.release_alpha
        };
        let coefficient = if detector > self.envelope {
            self.attack_alpha
        } else {
            effective_release
        };
        self.envelope =
            hex_dsp::flush_quiet(coefficient * self.envelope + (1.0 - coefficient) * detector);
        if self.settings.envelope == EnvelopeMode::Logarithmic {
            let detector_db = if detector == 0.0 {
                SILENCE_FLOOR_DB
            } else {
                fast_db_from_linear(detector).max(SILENCE_FLOOR_DB)
            };
            let log_coeff = if detector_db > self.log_envelope_db {
                self.attack_alpha
            } else {
                effective_release
            };
            self.log_envelope_db = (log_coeff * self.log_envelope_db
                + (1.0 - log_coeff) * detector_db)
                .clamp(SILENCE_FLOOR_DB, 60.0);
        }
        // Any linear envelope below 1e-4 (-80 dB) sits strictly below the lowest
        // possible Compress knee start (-60 - 24/2 = -72 dB), guaranteeing 0 dB
        // reduction without calling `log10` on quiet release tails.
        let reduction_db = if self.settings.envelope == EnvelopeMode::Linear
            && self.settings.mode == CompressorMode::Compress
            && self.envelope < 1.0e-4
        {
            0.0
        } else {
            let level_db = match self.settings.envelope {
                EnvelopeMode::Linear => fast_db_from_linear(self.envelope),
                EnvelopeMode::Logarithmic => self.log_envelope_db,
            };
            gain_reduction_db_for_mode(
                level_db,
                f64::from(self.settings.threshold_db),
                f64::from(self.settings.ratio),
                f64::from(self.settings.knee_db),
                self.settings.mode,
            )
        };
        self.auto_release_env_db = hex_dsp::flush_quiet(
            self.auto_release_alpha * self.auto_release_env_db
                + (1.0 - self.auto_release_alpha) * reduction_db.abs(),
        );
        let target_gain_db =
            reduction_db + f64::from(self.settings.makeup_db) + auto_makeup_db(self.settings);
        self.gain_db = hex_dsp::flush_subnormal(
            self.gain_alpha * self.gain_db + (1.0 - self.gain_alpha) * target_gain_db,
        );
        self.reduction_db = hex_dsp::flush_quiet(
            self.gain_alpha * self.reduction_db + (1.0 - self.gain_alpha) * reduction_db,
        );
        if !bypassed {
            meter.has_frames = true;
            meter.peak_reduction_db = meter.peak_reduction_db.max(-self.reduction_db as f32);
            match self.settings.envelope {
                EnvelopeMode::Linear => {
                    meter.post_input_peak = meter.post_input_peak.max(self.envelope as f32);
                }
                EnvelopeMode::Logarithmic => {
                    meter.max_log_envelope_db = meter.max_log_envelope_db.max(self.log_envelope_db);
                }
            }
        }
        let (audio_left, audio_right) = if self.lookahead_frames > 0 {
            let delayed = self.lookahead_buf[self.lookahead_pos];
            self.lookahead_buf[self.lookahead_pos] = [left as f32, right as f32];
            self.lookahead_pos += 1;
            if self.lookahead_pos >= self.lookahead_frames as usize {
                self.lookahead_pos = 0;
            }
            (f64::from(delayed[0]), f64::from(delayed[1]))
        } else {
            (left, right)
        };
        // A finite 5 ms ramp reaches exact endpoints, independently of block
        // partitions. Detector/gain history advances even at fully dry output.
        let mix = self.mix_ramp.advance_by_remaining();
        if bypassed {
            if self.lookahead_frames > 0 {
                frame[0] = audio_left as f32;
                frame[1] = audio_right as f32;
            }
            return;
        }
        if mix == 0.0 {
            frame[0] = audio_left as f32;
            frame[1] = audio_right as f32;
            return;
        }
        if audio_left.to_bits() == 0 && audio_right.to_bits() == 0 {
            frame[0] = 0.0;
            frame[1] = 0.0;
            return;
        }
        let gain = if self.gain_db == 0.0 {
            1.0
        } else {
            fast_linear_from_db(self.gain_db)
        };
        if mix == 1.0 {
            // Preserve the original fully-wet operation order and rounding.
            frame[0] = (audio_left * gain) as f32;
            frame[1] = (audio_right * gain) as f32;
        } else {
            frame[0] = (audio_left * (1.0 - mix) + audio_left * gain * mix) as f32;
            frame[1] = (audio_right * (1.0 - mix) + audio_right * gain * mix) as f32;
        }
    }

    /// Bit-exact quiescent-silence fast path for `process_block` /
    /// `process_bypassed_block` (where key == main). When all detector,
    /// envelope, and gain-smoothing states sit at their exact IEEE-754 silent
    /// fixed points and every input sample is exact `+0.0`, skip per-sample
    /// `log10`/`powf` evaluation and apply the invariant meter update once.
    fn try_process_quiescent_silence(&mut self, frames: &[StereoFrame], bypassed: bool) -> bool {
        if frames.is_empty()
            || self.lookahead_frames != 0
            || self.settings.sidechain_eq_mode != SidechainEqMode::Off
            || self.settings.auto_release
            || self.energy != [0.0; 2]
            || self.envelope != 0.0
            || self.auto_release_env_db != 0.0
            || self.reduction_db != 0.0
            || !self.detector_ramp.is_settled()
            || !self.mix_ramp.is_settled()
        {
            return false;
        }
        if self.settings.envelope == EnvelopeMode::Logarithmic {
            let log_coeff = if SILENCE_FLOOR_DB > self.log_envelope_db {
                self.attack_alpha
            } else {
                self.release_alpha
            };
            let next_log = (log_coeff * self.log_envelope_db
                + (1.0 - log_coeff) * SILENCE_FLOOR_DB)
                .clamp(SILENCE_FLOOR_DB, 60.0);
            if next_log != self.log_envelope_db {
                return false;
            }
        }
        let level_db = match self.settings.envelope {
            EnvelopeMode::Linear => SILENCE_FLOOR_DB,
            EnvelopeMode::Logarithmic => self.log_envelope_db,
        };
        let reduction_db = gain_reduction_db_for_mode(
            level_db,
            f64::from(self.settings.threshold_db),
            f64::from(self.settings.ratio),
            f64::from(self.settings.knee_db),
            self.settings.mode,
        );
        if reduction_db != 0.0 {
            return false;
        }
        let target_gain_db = f64::from(self.settings.makeup_db) + auto_makeup_db(self.settings);
        let next_gain_db = hex_dsp::flush_subnormal(
            self.gain_alpha * self.gain_db + (1.0 - self.gain_alpha) * target_gain_db,
        );
        if next_gain_db != self.gain_db {
            return false;
        }
        if !frames
            .iter()
            .all(|frame| (frame[0].to_bits() | frame[1].to_bits()) == 0)
        {
            return false;
        }
        if !bypassed {
            let meter_detector = match self.settings.envelope {
                EnvelopeMode::Linear => 0.0_f32,
                EnvelopeMode::Logarithmic => hex_dsp::Decibels::new(self.log_envelope_db)
                    .and_then(hex_dsp::Decibels::linear_amplitude)
                    .map_or(0.0, |v| v.value() as f32),
            };
            let peak_reduction = self.meter.reduction_db[0].max(-self.reduction_db as f32);
            self.meter.reduction_db = [peak_reduction; 2];
            self.meter.post_input_peak = self.meter.post_input_peak.max(meter_detector);
        }
        true
    }

    pub(super) fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        let mut scratch = CompressorBlockScratch::default();
        self.process_frames_with_scratch(frames, bypassed, &mut scratch);
    }

    pub(super) fn process_frames_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
        scratch: &mut CompressorBlockScratch,
    ) {
        if self.try_process_quiescent_silence(frames, bypassed) {
            return;
        }
        let mut meter = CompressorBlockMeter::new();
        if !bypassed
            && self.lookahead_frames == 0
            && self.detector_ramp.is_settled()
            && self.mix_ramp.is_settled()
            && self.settings.sidechain_eq_mode == SidechainEqMode::Off
            && !self.settings.auto_release
            && (self.settings.sidechain_mix == 0.0 || self.settings.sidechain_mix == 1.0)
        {
            self.process_frames_settled(frames, &mut meter, scratch);
            meter.finish(&mut self.meter, false);
            return;
        }
        for frame in frames {
            self.process_frame_metered(frame, *frame, bypassed, &mut meter);
        }
        meter.finish(&mut self.meter, bypassed);
    }

    /// Bit-exact hoisted settled-block loop for ordinary active processing
    /// (`key == main`, no lookahead, no sidechain EQ, no auto-release, settled
    /// detector and dry/wet ramps). Keeps all state updates in registers, skips
    /// `log10` strictly below the exact linear knee start, and caches
    /// `gain_db -> linear_gain` across consecutive constant-gain frames.
    fn process_frames_settled(
        &mut self,
        frames: &mut [StereoFrame],
        meter: &mut CompressorBlockMeter,
        scratch: &mut CompressorBlockScratch,
    ) {
        let is_rms = self.detector_ramp.value() == 1.0;
        let mix = self.mix_ramp.value();
        let is_log = self.settings.envelope == EnvelopeMode::Logarithmic;
        let mode = self.settings.mode;
        let threshold_db = f64::from(self.settings.threshold_db);
        let ratio = f64::from(self.settings.ratio);
        let knee_db = f64::from(self.settings.knee_db);
        let ratio_slope = 1.0 / ratio - 1.0;
        let expand_slope = 1.0 - ratio;
        let knee_half = knee_db * 0.5;
        let inv_two_knee = if knee_db > 0.0 {
            1.0 / (2.0 * knee_db)
        } else {
            0.0
        };
        let effective_makeup_db =
            f64::from(self.settings.makeup_db) + auto_makeup_db(self.settings);
        let linear_zero_reduction_ceiling = if !is_log && mode == CompressorMode::Compress {
            (fast_linear_from_db(threshold_db - knee_half) * (1.0 - 1.0e-11)).max(1.0e-4)
        } else {
            0.0
        };
        let key_scale = self.sidechain_gain_linear;
        let has_key_scale = key_scale != 1.0;
        let rms_alpha = self.rms_alpha;
        let one_minus_rms = 1.0 - rms_alpha;
        let attack_alpha = self.attack_alpha;
        let one_minus_attack = 1.0 - attack_alpha;
        let release_alpha = self.release_alpha;
        let one_minus_release = 1.0 - release_alpha;
        let auto_release_alpha = self.auto_release_alpha;
        let one_minus_auto_release = 1.0 - auto_release_alpha;
        let gain_alpha = self.gain_alpha;
        let one_minus_gain = 1.0 - gain_alpha;

        let mut energy0 = self.energy[0];
        let mut energy1 = self.energy[1];
        let mut envelope = self.envelope;
        let mut log_envelope_db = self.log_envelope_db;
        let mut auto_release_env_db = self.auto_release_env_db;
        let mut gain_db = self.gain_db;
        let mut reduction_db = self.reduction_db;
        let mut cached_gain_db = 0.0_f64;
        let mut cached_gain_lin = 1.0_f64;
        let mut max_neg_reduction_db = f64::NEG_INFINITY;
        let mut max_envelope = f64::NEG_INFINITY;
        let mut max_log_envelope_db = meter.max_log_envelope_db;

        meter.has_frames = true;
        if !is_log && !is_rms && !has_key_scale && mix == 1.0 && mode == CompressorMode::Compress {
            let mut state = SettledPeakState {
                energy0,
                energy1,
                envelope,
                log_envelope_db,
                auto_release_env_db,
                gain_db,
                reduction_db,
                max_neg_reduction_db,
                max_envelope,
                max_log_envelope_db,
            };
            process_settled_linear_peak_compress(
                frames,
                SettledLinearCoeffs {
                    alphas: SettledAlphas {
                        rms: rms_alpha,
                        one_minus_rms,
                        attack: attack_alpha,
                        one_minus_attack,
                        release: release_alpha,
                        one_minus_release,
                        auto_release: auto_release_alpha,
                        one_minus_auto_release,
                        gain: gain_alpha,
                        one_minus_gain,
                    },
                    curve: CompressCurveCoeffs {
                        threshold_db,
                        ratio_slope,
                        knee_db,
                        knee_half,
                        inv_two_knee,
                    },
                    effective_makeup_db,
                    linear_zero_reduction_ceiling,
                },
                &mut state,
                scratch,
            );
            energy0 = state.energy0;
            energy1 = state.energy1;
            envelope = state.envelope;
            auto_release_env_db = state.auto_release_env_db;
            gain_db = state.gain_db;
            reduction_db = state.reduction_db;
            max_neg_reduction_db = state.max_neg_reduction_db;
            max_envelope = state.max_envelope;
        } else if is_log
            && !is_rms
            && !has_key_scale
            && mix == 1.0
            && mode == CompressorMode::Compress
        {
            let mut state = SettledPeakState {
                energy0,
                energy1,
                envelope,
                log_envelope_db,
                auto_release_env_db,
                gain_db,
                reduction_db,
                max_neg_reduction_db,
                max_envelope,
                max_log_envelope_db,
            };
            process_settled_log_peak_compress(
                frames,
                SettledLogCoeffs {
                    alphas: SettledAlphas {
                        rms: rms_alpha,
                        one_minus_rms,
                        attack: attack_alpha,
                        one_minus_attack,
                        release: release_alpha,
                        one_minus_release,
                        auto_release: auto_release_alpha,
                        one_minus_auto_release,
                        gain: gain_alpha,
                        one_minus_gain,
                    },
                    curve: CompressCurveCoeffs {
                        threshold_db,
                        ratio_slope,
                        knee_db,
                        knee_half,
                        inv_two_knee,
                    },
                    effective_makeup_db,
                },
                &mut state,
                scratch,
            );
            energy0 = state.energy0;
            energy1 = state.energy1;
            envelope = state.envelope;
            log_envelope_db = state.log_envelope_db;
            auto_release_env_db = state.auto_release_env_db;
            gain_db = state.gain_db;
            reduction_db = state.reduction_db;
            max_neg_reduction_db = state.max_neg_reduction_db;
            max_log_envelope_db = state.max_log_envelope_db;
        } else {
            let reduction_law = GainReductionLaw {
                threshold_db,
                ratio_slope,
                expand_slope,
                knee_db,
                knee_half,
                inv_two_knee,
                mode,
            };
            for frame in frames {
                let left = if frame[0].is_finite() {
                    f64::from(frame[0])
                } else {
                    0.0
                };
                let right = if frame[1].is_finite() {
                    f64::from(frame[1])
                } else {
                    0.0
                };
                let (key_left, key_right) = if has_key_scale {
                    (left * key_scale, right * key_scale)
                } else {
                    (left, right)
                };
                energy0 = hex_dsp::flush_below(
                    rms_alpha * energy0 + one_minus_rms * key_left * key_left,
                    hex_dsp::POWER_FLOOR,
                );
                energy1 = hex_dsp::flush_below(
                    rms_alpha * energy1 + one_minus_rms * key_right * key_right,
                    hex_dsp::POWER_FLOOR,
                );
                let detector = if is_rms {
                    energy0.max(energy1).sqrt()
                } else {
                    key_left.abs().max(key_right.abs())
                };
                let (coeff, one_minus_coeff) = if detector > envelope {
                    (attack_alpha, one_minus_attack)
                } else {
                    (release_alpha, one_minus_release)
                };
                envelope = hex_dsp::flush_quiet(coeff * envelope + one_minus_coeff * detector);
                let step_reduction_db = if is_log {
                    let detector_db = if detector == 0.0 {
                        SILENCE_FLOOR_DB
                    } else {
                        fast_db_from_linear(detector).max(SILENCE_FLOOR_DB)
                    };
                    let (log_coeff, one_minus_log_coeff) = if detector_db > log_envelope_db {
                        (attack_alpha, one_minus_attack)
                    } else {
                        (release_alpha, one_minus_release)
                    };
                    log_envelope_db = (log_coeff * log_envelope_db
                        + one_minus_log_coeff * detector_db)
                        .clamp(SILENCE_FLOOR_DB, 60.0);
                    gain_reduction_db_precomputed(log_envelope_db, reduction_law)
                } else if envelope < linear_zero_reduction_ceiling {
                    0.0
                } else {
                    let level_db = fast_db_from_linear(envelope);
                    gain_reduction_db_precomputed(level_db, reduction_law)
                };
                auto_release_env_db = hex_dsp::flush_quiet(
                    auto_release_alpha * auto_release_env_db
                        + one_minus_auto_release * step_reduction_db.abs(),
                );
                let target_gain_db = step_reduction_db + effective_makeup_db;
                gain_db = hex_dsp::flush_subnormal(
                    gain_alpha * gain_db + one_minus_gain * target_gain_db,
                );
                reduction_db = hex_dsp::flush_quiet(
                    gain_alpha * reduction_db + one_minus_gain * step_reduction_db,
                );

                max_neg_reduction_db = max_neg_reduction_db.max(-reduction_db);
                if is_log {
                    max_log_envelope_db = max_log_envelope_db.max(log_envelope_db);
                } else {
                    max_envelope = max_envelope.max(envelope);
                }

                if mix == 0.0 {
                    frame[0] = left as f32;
                    frame[1] = right as f32;
                    continue;
                }
                if left.to_bits() == 0 && right.to_bits() == 0 {
                    frame[0] = 0.0;
                    frame[1] = 0.0;
                    continue;
                }
                let gain = if gain_db == cached_gain_db {
                    cached_gain_lin
                } else {
                    let linear = fast_linear_from_db(gain_db);
                    cached_gain_db = gain_db;
                    cached_gain_lin = linear;
                    linear
                };
                if mix == 1.0 {
                    frame[0] = (left * gain) as f32;
                    frame[1] = (right * gain) as f32;
                } else {
                    frame[0] = (left * (1.0 - mix) + left * gain * mix) as f32;
                    frame[1] = (right * (1.0 - mix) + right * gain * mix) as f32;
                }
            }
        }

        meter.peak_reduction_db = meter.peak_reduction_db.max(max_neg_reduction_db as f32);
        if is_log {
            meter.max_log_envelope_db = max_log_envelope_db;
        } else {
            meter.post_input_peak = meter.post_input_peak.max(max_envelope as f32);
        }

        self.energy = [energy0, energy1];
        self.envelope = envelope;
        self.log_envelope_db = log_envelope_db;
        self.auto_release_env_db = auto_release_env_db;
        self.gain_db = gain_db;
        self.reduction_db = reduction_db;
    }
}

impl NativeProcessorRuntime for CompressorRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.base.supports(id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn process_block_with_auxiliary(
        &mut self,
        block: StereoAuxiliaryBlock<'_>,
        _clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn NativeParameterAutomation>,
        bypassed: bool,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), DeviceContractError> {
        let (main, key) = block.into_parts();
        if main.is_empty() {
            return Ok(());
        }
        let mut resolved = automation
            .map(|values| self.controls.resolve_block(&BINDINGS, values, main.len()))
            .transpose()?;
        let mut meter = CompressorBlockMeter::new();
        if let (Some(values), Some(resolved)) = (automation, resolved.as_mut()) {
            if resolved.is_constant_block() {
                self.apply_values(values, resolved, 0)?;
                for (frame, key) in main.iter_mut().zip(key) {
                    let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                    self.process_frame_metered(frame, key, bypassed, &mut meter);
                }
                meter.finish(&mut self.meter, bypassed);
                return Ok(());
            }
            if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
                && main.len() <= 256
            {
                let mut lane_values = [None; 256];
                values.fill_values(varying_id, &mut lane_values[..main.len()])?;
                let first = lane_values[0];
                if lane_values[1..main.len()].iter().all(|&v| v == first) {
                    self.apply_single_varying_first(resolved, varying_slot, first)?;
                    for (frame, key) in main.iter_mut().zip(key) {
                        let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                        self.process_frame_metered(frame, key, bypassed, &mut meter);
                    }
                    meter.finish(&mut self.meter, bypassed);
                    return Ok(());
                }
                self.apply_single_varying_first(resolved, varying_slot, first)?;
                let mut iter = main.iter_mut().zip(key);
                if let Some((frame0, key0)) = iter.next() {
                    let key0 = key0.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                    self.process_frame_metered(frame0, key0, bypassed, &mut meter);
                }
                for (offset, (frame, key)) in iter.enumerate() {
                    self.apply_single_varying_next(
                        resolved,
                        varying_slot,
                        lane_values[offset + 1],
                    )?;
                    let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                    self.process_frame_metered(frame, key, bypassed, &mut meter);
                }
                meter.finish(&mut self.meter, bypassed);
                return Ok(());
            }
            for (offset, (frame, key)) in main.iter_mut().zip(key).enumerate() {
                self.apply_values(values, resolved, offset)?;
                let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
                self.process_frame_metered(frame, key, bypassed, &mut meter);
            }
            meter.finish(&mut self.meter, bypassed);
            return Ok(());
        }
        for (frame, key) in main.iter_mut().zip(key) {
            let key = key.map(|sample| if sample.is_finite() { sample } else { 0.0 });
            self.process_frame_metered(frame, key, bypassed, &mut meter);
        }
        meter.finish(&mut self.meter, bypassed);
        Ok(())
    }

    fn process_block(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_frames(frames, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_frames(frames, true);
    }
    fn reset(&mut self) {
        self.controls.reset();
        self.settings = self.base.settings;
        self.attack_alpha = self.base.attack_alpha;
        self.release_alpha = self.base.release_alpha;
        self.sidechain_gain_linear = self.base.sidechain_gain_linear;
        self.sidechain_eq = SidechainEq::new(
            self.settings.sidechain_eq_mode,
            self.settings.sidechain_eq_freq_hz,
            self.settings.sidechain_eq_q,
            self.sample_rate,
        );
        self.reset_history();
    }
    fn is_quiescent(&self) -> bool {
        self.lookahead_frames == 0
            || self.lookahead_buf[..self.lookahead_frames as usize]
                .iter()
                .all(|frame| frame[0] == 0.0 && frame[1] == 0.0)
    }
    fn take_dynamics_meter(&mut self) -> Option<DynamicsMeter> {
        Some(std::mem::take(&mut self.meter))
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                self.sample_rate == previous.sample_rate
                    && self.lookahead_frames == previous.lookahead_frames
            })
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        if let Some(previous) = previous.as_any().downcast_ref::<Self>().filter(|previous| {
            self.sample_rate == previous.sample_rate
                && self.lookahead_frames == previous.lookahead_frames
        }) {
            if self.base.admitted.iter().any(|&v| v) && previous.base.admitted.iter().any(|&v| v) {
                self.controls.inherit(&previous.controls);
                self.settings = previous.settings;
                self.attack_alpha = previous.attack_alpha;
                self.release_alpha = previous.release_alpha;
                self.sidechain_gain_linear = previous.sidechain_gain_linear;
                self.sidechain_eq = previous.sidechain_eq;
            } else {
                let mut eq = previous.sidechain_eq;
                eq.update(
                    self.settings.sidechain_eq_mode,
                    self.settings.sidechain_eq_freq_hz,
                    self.settings.sidechain_eq_q,
                    self.sample_rate,
                );
                self.sidechain_eq = eq;
            }
            self.energy = previous.energy;
            self.detector_ramp = previous.detector_ramp;
            if self.settings.detector != previous.settings.detector {
                self.detector_ramp.retarget(
                    f64::from(self.settings.detector == Detector::Rms),
                    hex_dsp::ramp_frames_for_ms(self.sample_rate, 5.0).unwrap_or(1),
                );
            }
            self.envelope = previous.envelope;
            self.log_envelope_db = if previous.settings.envelope == EnvelopeMode::Linear
                && self.settings.envelope == EnvelopeMode::Logarithmic
            {
                linear_amplitude_to_clamped_db(previous.envelope)
            } else {
                previous.log_envelope_db
            };
            self.auto_release_env_db = previous.auto_release_env_db;
            self.gain_db = previous.gain_db;
            self.reduction_db = previous.reduction_db;
            // A scratch twin starts a new render transaction. Its previous
            // readings may belong to an aborted block.
            self.meter = DynamicsMeter::default();
            self.mix_ramp = previous.mix_ramp;
            if self.settings.dry_wet != previous.settings.dry_wet {
                // Same preparation/history handoff as the existing gain smoother.
                self.mix_ramp.retarget(
                    f64::from(self.settings.dry_wet),
                    hex_dsp::ramp_frames_for_ms(self.sample_rate, 5.0).unwrap_or(1),
                );
            }
            if self.lookahead_frames > 0 {
                let len = self.lookahead_frames as usize;
                self.lookahead_buf[..len].copy_from_slice(&previous.lookahead_buf[..len]);
                self.lookahead_pos = previous.lookahead_pos % len;
            }
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                self.sample_rate == previous.sample_rate
                    && self.lookahead_frames == previous.lookahead_frames
            })
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
