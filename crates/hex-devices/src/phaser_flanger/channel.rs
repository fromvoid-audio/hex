use hex_dsp::flush_quiet;

use super::{DELAY_RING_LEN, DELAY_RING_MASK, MAX_ALLPASS_STAGES};

/// First-order bilinear all-pass coefficient with `-90°` phase shift at `freq_hz`.
#[inline]
pub(super) fn allpass_coeff_scaled(freq_hz: f64, pi_over_sr: f64, max_freq: f64) -> f64 {
    let clamped = freq_hz.clamp(20.0, max_freq);
    let tan_w = (clamped * pi_over_sr).tan();
    (tan_w - 1.0) / (tan_w + 1.0)
}

#[inline]
pub(super) fn wrap_unit_phase(phase: f64) -> f64 {
    if (0.0..1.0).contains(&phase) {
        phase
    } else if (1.0..2.0).contains(&phase) {
        phase - 1.0
    } else {
        phase - phase.floor()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ChannelState {
    allpass_z: [f64; MAX_ALLPASS_STAGES],
    feedback_sample: f64,
    ring: [f32; DELAY_RING_LEN],
    write_pos: usize,
    sh_value: f64,
    sh_last_phase: f64,
    rng: u32,
    seed: u32,
}

impl ChannelState {
    pub(super) const fn new(seed: u32) -> Self {
        Self {
            allpass_z: [0.0; MAX_ALLPASS_STAGES],
            feedback_sample: 0.0,
            ring: [0.0; DELAY_RING_LEN],
            write_pos: 0,
            sh_value: 0.0,
            sh_last_phase: 1.0,
            rng: seed,
            seed,
        }
    }

    #[inline]
    pub(super) fn copy_non_ring_from(&mut self, src: &Self) {
        let Self {
            allpass_z,
            feedback_sample,
            ring: _,
            write_pos,
            sh_value,
            sh_last_phase,
            rng,
            seed,
        } = src;
        self.allpass_z = *allpass_z;
        self.feedback_sample = *feedback_sample;
        self.write_pos = *write_pos;
        self.sh_value = *sh_value;
        self.sh_last_phase = *sh_last_phase;
        self.rng = *rng;
        self.seed = *seed;
    }

    pub(super) fn is_clear(&self) -> bool {
        self.write_pos == 0
            && self.feedback_sample == 0.0
            && self.allpass_z == [0.0; MAX_ALLPASS_STAGES]
            && self.rng == self.seed
            && self.ring.iter().all(|&s| s == 0.0)
    }

    fn next_sh(&mut self) -> f64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        f64::from(x) / 2_147_483_648.0 - 1.0
    }

    #[inline]
    pub(super) fn advance_sh(&mut self, p: f64) -> f64 {
        if p < self.sh_last_phase {
            self.sh_value = self.next_sh();
        }
        self.sh_last_phase = p;
        self.sh_value
    }

    #[inline]
    pub(super) fn eval_lfo_wrapped(&mut self, p: f64, shape: u32) -> f64 {
        let sh = self.advance_sh(p);
        match shape {
            0 => hex_dsp::fast_sin_half_pi_f64(4.0 * p),
            1 => {
                if p < 0.25 {
                    4.0 * p
                } else if p < 0.75 {
                    2.0 - 4.0 * p
                } else {
                    4.0 * p - 4.0
                }
            }
            2 => 2.0 * p - 1.0,
            3 => 1.0 - 2.0 * p,
            _ => sh,
        }
    }

    #[inline]
    fn read_ring_hermite(&self, delay_frames: f64) -> f64 {
        let clamped = if delay_frames.is_finite() {
            delay_frames.clamp(1.0, (DELAY_RING_LEN - 4) as f64)
        } else {
            1.0
        };
        let int_delay = clamped as usize;
        let frac = clamped - int_delay as f64;
        let idx0 = self.write_pos.wrapping_sub(int_delay) & DELAY_RING_MASK;
        let idx1 = idx0.wrapping_sub(1) & DELAY_RING_MASK;
        let y0 = f64::from(self.ring[idx0]);
        let y1 = f64::from(self.ring[idx1]);
        if int_delay < 2 {
            // `read_ring_hermite` runs before writing `self.ring[self.write_pos]`, so
            // `idx_m1 == write_pos` would read stale `x[n - DELAY_RING_LEN]`.
            return flush_quiet(y0 + (y1 - y0) * frac);
        }
        let idx_m1 = idx0.wrapping_add(1) & DELAY_RING_MASK;
        let idx2 = idx1.wrapping_sub(1) & DELAY_RING_MASK;
        let ym1 = f64::from(self.ring[idx_m1]);
        let y2 = f64::from(self.ring[idx2]);
        let c0 = y0;
        let c1 = 0.5 * (y1 - ym1);
        let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
        let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
        flush_quiet(((c3 * frac + c2) * frac + c1) * frac + c0)
    }

    #[inline]
    pub(super) fn process_phaser(
        &mut self,
        input: f64,
        stages: usize,
        coeff: f64,
        feedback: f64,
    ) -> f64 {
        let fb = if feedback.abs() > 1.0e-12 {
            hex_dsp::fast_tanh_f64(self.feedback_sample * feedback)
        } else {
            0.0
        };
        let mut x = input + fb;
        for z in &mut self.allpass_z[..stages] {
            let y = coeff * x + *z;
            *z = flush_quiet(x - coeff * y);
            x = y;
        }
        self.feedback_sample = flush_quiet(hex_dsp::fast_tanh_f64(x));
        x
    }

    #[inline]
    pub(super) fn process_delay_mode(
        &mut self,
        input: f64,
        delay_frames: f64,
        feedback: f64,
    ) -> f64 {
        let delayed = self.read_ring_hermite(delay_frames);
        let fb = if feedback.abs() > 1.0e-6 {
            hex_dsp::fast_tanh_f64(delayed * feedback)
        } else {
            0.0
        };
        let to_write = flush_quiet((input + fb).clamp(-4.0, 4.0));
        self.ring[self.write_pos] = to_write as f32;
        self.write_pos = (self.write_pos + 1) & DELAY_RING_MASK;
        delayed
    }
}
