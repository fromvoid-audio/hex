//! Constant-tempo block LFO phase stepping for settled Filter blocks.
use super::*;

impl FilterRuntime {
    pub(in crate::filter::runtime) fn constant_lfo_step_for_block(
        &self,
        clock: Option<&dyn NativeInstrumentClock>,
        len: usize,
    ) -> Option<f64> {
        if !self.base.lfo_sync {
            return Some(self.phase_step);
        }
        let bpm = if let Some(clock) = clock {
            let u = clock.constant_tempo_micro_bpm(0, len)?;
            let b = f64::from(u) / 1_000_000.0;
            if b.is_finite() && (20.0..=999.0).contains(&b) {
                b
            } else {
                DEFAULT_BPM
            }
        } else {
            DEFAULT_BPM
        };
        Some((bpm / 60.0) / self.base.lfo_sync_beats.max(1e-6) / f64::from(self.base.rate))
    }

    pub(in crate::filter::runtime) fn advance_lfo_phases_n(&mut self, step_l: f64, count: usize) {
        if count == 0 {
            return;
        }
        if step_l == 0.0 {
            if !self.base.lfo_spin_mode {
                self.phase_r = if self.phase_offset == 0.0 {
                    self.phase_l
                } else {
                    wrap_unit_nonneg(self.phase_l + self.phase_offset)
                };
            }
            return;
        }
        // Fast wrap-free path (0-ULP bit-exact with per-sample `advance_lfo_phases`):
        // when neither channel can cross an integer phase boundary over `count`
        // additions, S&H cannot retrigger and wrapping is needed at most once
        // for `phase_r` at the end of the block.
        if count <= 1024 && step_l > 0.0 && step_l < 1.0 && self.phase_l >= 0.0 {
            let span_l = (count as f64) * step_l;
            if self.phase_l + span_l < 0.999 {
                if !self.base.lfo_spin_mode {
                    let off = self.phase_offset;
                    let r_no_wrap = off == 0.0
                        || (off >= 0.0
                            && (self.phase_l + span_l + off < 0.999
                                || (self.phase_l + off >= 1.001
                                    && self.phase_l + span_l + off < 1.999)));
                    if r_no_wrap {
                        let mut p = self.phase_l;
                        for _ in 0..count {
                            p += step_l;
                        }
                        self.phase_l = p;
                        self.phase_r = if off == 0.0 {
                            p
                        } else {
                            wrap_unit_nonneg(p + off)
                        };
                        return;
                    }
                } else {
                    let step_r = step_l * (1.0 + self.lfo_spin_ratio);
                    if step_r >= 0.0
                        && self.phase_r >= 0.0
                        && self.phase_r + (count as f64) * step_r < 0.999
                    {
                        let mut ph = [self.phase_l, self.phase_r];
                        for _ in 0..count {
                            ph = [ph[0] + step_l, ph[1] + step_r];
                        }
                        self.phase_l = ph[0];
                        self.phase_r = ph[1];
                        return;
                    }
                }
            }
        }
        if !self.base.lfo_spin_mode && self.phase_offset == 0.0 && step_l < 1.0 {
            let mut p = self.phase_l;
            for _ in 0..count {
                let next = p + step_l;
                if next >= 1.0 {
                    self.sh_value[0] = next_xorshift64(&mut self.sh_rng[0]);
                    self.sh_value[1] = next_xorshift64(&mut self.sh_rng[1]);
                    p = wrap_unit_nonneg(next);
                } else {
                    p = next;
                }
            }
            self.phase_l = p;
            self.phase_r = p;
            return;
        }
        for _ in 0..count {
            self.advance_lfo_phases(step_l);
        }
    }
}
