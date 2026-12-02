//! Per-frame canonical DSP kernel and test oracle for Delay (`Runtime`).
use super::*;

impl Runtime {
    #[cfg(test)]
    pub(in crate::delay) fn process_block_per_frame_oracle(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
    ) {
        if !self.open {
            self.begin_block();
        }
        if !frames.is_empty() && !self.releasing {
            self.restore_controls();
        }
        let block = self.block_settings();
        if frames.is_empty() {
            return;
        }
        let rate = self.rate;
        let max_time = self.max_delay_frames();
        let targets = *self.speculative.controls.effective_ref();
        let lfo_inc = lfo_increment(targets.lfo, rate, self.speculative.tempo);
        let base_times = timing_times(
            self.speculative.timing,
            rate,
            self.speculative.tempo,
            max_time,
        );
        for frame in frames.iter_mut() {
            self.process_frame_cached(frame, bypassed, block, lfo_inc, base_times);
        }
    }

    // Preserve block-loop optimization: an out-of-line call here regresses
    // canonical processing. The measured old/new kernel comparison covers it.
    #[inline(always)]
    pub(super) fn process_frame(
        &mut self,
        frame: &mut StereoFrame,
        tempo: Option<u32>,
        bypassed: bool,
        block: BlockSettings,
    ) {
        if let Some(tempo) = tempo.filter(|v| *v > 0) {
            self.speculative.tempo = tempo;
        }
        let rate = self.rate;
        let max_time = self.max_delay_frames();
        let targets = self.speculative.controls.effective_ref();
        let lfo_inc = lfo_increment(targets.lfo, rate, self.speculative.tempo);
        let base_times = timing_times(
            self.speculative.timing,
            rate,
            self.speculative.tempo,
            max_time,
        );
        self.process_frame_cached(frame, bypassed, block, lfo_inc, base_times);
    }

    #[inline(always)]
    pub(super) fn process_frame_cached(
        &mut self,
        frame: &mut StereoFrame,
        bypassed: bool,
        block: BlockSettings,
        lfo_inc: f64,
        base_times: [f64; 2],
    ) {
        let rate = self.rate;
        let max_time = self.max_delay_frames();
        let BlockSettings {
            freeze,
            hq,
            alpha,
            fade_frames,
            immediate:
                automation::ImmediateControls {
                    feedback: feedback_routed,
                    mix: mix_routed,
                    ..
                },
        } = block;
        let s = &mut self.speculative;
        let targets = s.controls.effective_ref();
        let oscillator = if targets.lfo.delay == 0.0 && targets.lfo.filter == 0.0 {
            s.lfo.advance_only(lfo_inc);
            0.0
        } else {
            s.lfo
                .process(targets.lfo.wave, f64::from(targets.lfo.morph), lfo_inc)
        };
        let min_time = f64::from(rate) / 1000.0;
        let lfo_scale = 1.0 + oscillator * f64::from(targets.lfo.delay);
        let requested = [
            (base_times[0] * lfo_scale).clamp(min_time, max_time),
            (base_times[1] * lfo_scale).clamp(min_time, max_time),
        ];
        if s.valid == 0 {
            s.times = requested;
            s.old_times = requested;
        }
        match targets.flags.smoothing {
            0 => {
                for (time, target) in s.times.iter_mut().zip(requested) {
                    *time += alpha * (target - *time);
                    if (target - *time).abs() < 1e-8 {
                        *time = target;
                    }
                }
                s.fade_left = 0;
            }
            1 => {
                if s.fade_left == 0
                    && s.times
                        .iter()
                        .zip(requested)
                        .any(|(a, b)| (a - b).abs() > 1e-8)
                {
                    s.old_times = s.times;
                    s.fade_left = fade_frames;
                }
                s.times = requested;
            }
            _ => {
                s.times = requested;
                s.fade_left = 0;
            }
        }
        let mut update_mix = false;
        if s.ramps_left != [0; 5] {
            if s.ramps_left[0] > 0 {
                if !feedback_routed {
                    s.feedback +=
                        (f64::from(targets.feedback) - s.feedback) / f64::from(s.ramps_left[0]);
                }
                s.ramps_left[0] -= 1;
                if s.ramps_left[0] == 0 {
                    s.feedback = f64::from(targets.feedback);
                }
            }
            if s.ramps_left[1] > 0 {
                update_mix = true;
                if !mix_routed {
                    s.mix += (f64::from(targets.mix) - s.mix) / f64::from(s.ramps_left[1]);
                }
                s.ramps_left[1] -= 1;
                if s.ramps_left[1] == 0 {
                    s.mix = f64::from(targets.mix);
                }
            }
            if s.ramps_left[2] > 0 {
                s.filter_mix +=
                    (f64::from(targets.flags.filter) - s.filter_mix) / f64::from(s.ramps_left[2]);
                s.ramps_left[2] -= 1;
                if s.ramps_left[2] == 0 {
                    s.filter_mix = f64::from(targets.flags.filter);
                }
            }
            if s.ramps_left[3] > 0 {
                s.frequency +=
                    (f64::from(targets.frequency) - s.frequency) / f64::from(s.ramps_left[3]);
                s.ramps_left[3] -= 1;
                if s.ramps_left[3] == 0 {
                    s.frequency = f64::from(targets.frequency);
                }
            }
            if s.ramps_left[4] > 0 {
                s.width += (f64::from(targets.width) - s.width) / f64::from(s.ramps_left[4]);
                s.ramps_left[4] -= 1;
                if s.ramps_left[4] == 0 {
                    s.width = f64::from(targets.width);
                }
            }
        }
        if feedback_routed {
            s.feedback = f64::from(targets.feedback);
        }
        if mix_routed && s.mix != f64::from(targets.mix) {
            s.mix = f64::from(targets.mix);
            update_mix = true;
        }
        if update_mix {
            (s.dry_gain, s.wet_gain) = mix_gains(s.mix, targets.flags.equal_loudness);
        }
        let scalar = &*s;
        let mut wet = if scalar.nonzero == 0 {
            [0.0; 2]
        } else {
            tap_stereo(&self.scratch, scalar, s.times, hq, freeze)
        };
        if s.fade_left > 0 && !freeze {
            if s.nonzero != 0 {
                let weight = 1.0 - f64::from(s.fade_left) / f64::from(fade_frames);
                let scalar = &*s;
                let old = tap_stereo(&self.scratch, scalar, s.old_times, hq, false);
                wet[0] = old[0] * (1.0 - weight) + wet[0] * weight;
                wet[1] = old[1] * (1.0 - weight) + wet[1] * weight;
            }
            s.fade_left -= 1;
        }
        if s.filter_tick == 0 {
            let frequency = if targets.lfo.filter == 0.0 {
                s.frequency.clamp(20.0, 20000.0)
            } else {
                (s.frequency * 2.0_f64.powf(oscillator * f64::from(targets.lfo.filter) * 4.0))
                    .clamp(20.0, 20000.0)
            };
            if frequency != s.tuned_frequency || s.width != s.tuned_width {
                let coeffs = BandPass::design(frequency, s.width, rate);
                s.filters[0].set_coefficients(coeffs);
                s.filters[1].set_coefficients(coeffs);
                s.tuned_frequency = frequency;
                s.tuned_width = s.width;
            }
        }
        s.filter_tick = (s.filter_tick + 1) & 15;
        let dry = [
            if frame[0].is_finite() {
                f64::from(frame[0])
            } else {
                0.0
            },
            if frame[1].is_finite() {
                f64::from(frame[1])
            } else {
                0.0
            },
        ];
        let mut write = [0.0; 2];
        for lane in 0..2 {
            let feedback = if targets.flags.ping_pong {
                wet[1 - lane]
            } else {
                wet[lane]
            };
            let input = if targets.flags.ping_pong {
                if lane == 0 {
                    (dry[0] + dry[1]) * 0.5
                } else {
                    0.0
                }
            } else {
                dry[lane]
            };
            let loop_input = if freeze {
                feedback
            } else {
                input + feedback * s.feedback
            };
            let filtered = s.filters[lane].process(if freeze { 0.0 } else { loop_input });
            let value = finite(if freeze {
                loop_input
            } else {
                loop_input * (1.0 - s.filter_mix) + filtered * s.filter_mix
            });
            write[lane] = if value.abs() < 1e-12 { 0.0 } else { value };
        }
        if !bypassed {
            *frame = [
                finite(dry[0] * s.dry_gain + wet[0] * s.wet_gain),
                finite(dry[1] * s.dry_gain + wet[1] * s.wet_gain),
            ];
        }
        let ring_len = self.scratch.len();
        if s.nonzero == 0 && !s.stale_slots && write == [0.0; 2] && self.dirty_len == 0 {
            if s.valid < ring_len {
                s.valid += 1;
            }
            s.next += 1;
            if s.next == ring_len {
                s.next = 0;
            }
            self.dirty_start = s.next;
        } else {
            if !self.direct_commit && self.dirty_len < ring_len {
                self.undo[self.dirty_len] = self.scratch[s.next];
                self.dirty_len += 1;
            }
            if s.valid == ring_len {
                s.nonzero -= usize::from(self.scratch[s.next] != [0.0; 2]);
                s.stale_slots = false;
            } else {
                s.valid += 1;
            }
            s.nonzero += usize::from(write != [0.0; 2]);
            self.scratch[s.next] = write;
            s.next += 1;
            if s.next == ring_len {
                s.next = 0;
            }
        }
    }
}
