//! Redux tracking filter, companding bit-depth quantizer, and per-channel downsampler state.

use hex_dsp::{BiquadCoefficients, flush_quiet};

pub(super) const JITTER_SEEDS: [u32; 2] = [0x243f_6a88, 0x85a3_08d3];

pub(super) fn tracking_low_pass(rate_hz: f64, sample_rate: u32) -> BiquadCoefficients {
    let sr = f64::from(sample_rate);
    let cutoff = (0.45 * rate_hz.min(sr)).clamp(20.0, sr * 0.45);
    BiquadCoefficients::butterworth_low_pass(cutoff, sr).unwrap_or(BiquadCoefficients::IDENTITY)
}

/// Precomputed derived constants for `bits` (`1..=16`) and mu-law companding `shape`.
///
/// Recomputed only on prepare, reset, history copy, or while `bits`/`shape` smoothers move.
#[derive(Clone, Copy, Debug)]
pub(super) struct QuantizerParams {
    bypass_quantize: bool,
    levels: f64,
    inv_levels: f64,
    use_compand: bool,
    mu: f64,
    ln_1p_mu: f64,
    inv_ln_1p_mu: f64,
    inv_mu: f64,
}

impl QuantizerParams {
    pub(super) fn from_bits_shape(bits: f64, shape: f64) -> Self {
        if bits >= 16.0 {
            return Self {
                bypass_quantize: true,
                levels: 32_768.0,
                inv_levels: 1.0 / 32_768.0,
                use_compand: false,
                mu: 0.0,
                ln_1p_mu: 0.0,
                inv_ln_1p_mu: 0.0,
                inv_mu: 0.0,
            };
        }
        let levels = 2.0_f64.powf((bits - 1.0).clamp(0.0, 15.0));
        let inv_levels = 1.0 / levels;
        let mu = 15.0 * shape.clamp(0.0, 1.0);
        if mu <= 1.0e-6 {
            Self {
                bypass_quantize: false,
                levels,
                inv_levels,
                use_compand: false,
                mu: 0.0,
                ln_1p_mu: 0.0,
                inv_ln_1p_mu: 0.0,
                inv_mu: 0.0,
            }
        } else {
            let ln_1p_mu = mu.ln_1p();
            Self {
                bypass_quantize: false,
                levels,
                inv_levels,
                use_compand: true,
                mu,
                ln_1p_mu,
                inv_ln_1p_mu: 1.0 / ln_1p_mu,
                inv_mu: 1.0 / mu,
            }
        }
    }

    #[inline]
    pub(super) fn quantize(&self, sample: f64) -> f64 {
        if self.bypass_quantize {
            return sample;
        }
        if !self.use_compand {
            (sample * self.levels).round() * self.inv_levels
        } else {
            let sign = sample.signum();
            let mag = sample.abs().min(1.0);
            let compressed = (self.mu * mag).ln_1p() * self.inv_ln_1p_mu;
            let stepped = (compressed * self.levels).round() * self.inv_levels;
            let expanded = (stepped * self.ln_1p_mu).exp_m1() * self.inv_mu;
            sign * expanded
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ChannelProcessParams {
    pub(super) filter: BiquadCoefficients,
    pub(super) quantizer: QuantizerParams,
    pub(super) rate_ratio: f64,
    pub(super) jitter: f64,
    pub(super) pre_mix: f64,
    pub(super) post_mix: f64,
    pub(super) can_use_cache: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ChannelState {
    pre_lpf: [f64; 2],
    post_lpf: [f64; 2],
    phase: f64,
    threshold: f64,
    held: f64,
    rng: u32,
    seed: u32,
}

impl ChannelState {
    pub(super) const fn new(seed: u32) -> Self {
        Self {
            pre_lpf: [0.0; 2],
            post_lpf: [0.0; 2],
            phase: 1.0,
            threshold: 1.0,
            held: 0.0,
            rng: seed,
            seed,
        }
    }

    pub(super) fn is_clear(&self) -> bool {
        *self == Self::new(self.seed)
    }

    fn next_bipolar(&mut self) -> f64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        f64::from(x) / 2_147_483_648.0 - 1.0
    }

    #[inline]
    pub(super) fn process(
        &mut self,
        input: f64,
        params: &ChannelProcessParams,
        cached_crushed: &mut Option<f64>,
    ) -> f64 {
        let ChannelProcessParams {
            filter,
            quantizer,
            rate_ratio,
            jitter,
            pre_mix,
            post_mix,
            can_use_cache,
        } = *params;
        let pre_filtered = filter.process_tdf2_paired_flush(input, &mut self.pre_lpf);
        let pre = input + (pre_filtered - input) * pre_mix;

        let held_updated = if rate_ratio >= 1.0 && jitter <= 1.0e-6 {
            self.held = pre;
            self.phase = 1.0;
            self.threshold = 1.0;
            true
        } else {
            let mut updated = false;
            if self.phase >= self.threshold {
                self.phase -= self.threshold;
                if self.phase >= 1.0 {
                    self.phase = self.phase.fract();
                }
                self.held = pre;
                let jitter_offset = if jitter > 1.0e-6 {
                    self.next_bipolar() * 0.5 * jitter
                } else {
                    0.0
                };
                self.threshold = (1.0 + jitter_offset).clamp(0.25, 1.75);
                updated = true;
            }
            self.phase += rate_ratio;
            updated
        };

        let crushed = if !held_updated && can_use_cache {
            if let Some(cached) = *cached_crushed {
                cached
            } else {
                let c = quantizer.quantize(self.held);
                *cached_crushed = Some(c);
                c
            }
        } else {
            let c = quantizer.quantize(self.held);
            if can_use_cache {
                *cached_crushed = Some(c);
            }
            c
        };
        let post_filtered = filter.process_tdf2_paired_flush(crushed, &mut self.post_lpf);
        flush_quiet(crushed + (post_filtered - crushed) * post_mix)
    }
}
