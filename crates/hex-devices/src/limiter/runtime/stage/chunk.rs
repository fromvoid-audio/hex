//! Chunked 64-frame NEON-vectorized true-peak, M/S, and soft-clip Limiter stage kernel.
use super::*;

impl Stage {
    /// Block-chunked equivalent of [`Self::process`] over `n <= CHUNK` frames.
    ///
    /// Evaluates stereo true-peak detection via lockstep `f64x2` NEON once per
    /// chunk, unswitches mode/release flags outside the loop, keeps ring/deque/gain
    /// scalars in registers across the chunk, and hoists `dirty.signal_len` and
    /// delayed-slot zeroing to chunk boundaries. Bit-exact with `Self::process`.
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn process_chunk(
        &mut self,
        in_samples: &[Sample; CHUNK],
        n: usize,
        config: &Config,
        parameters: &Parameters,
        link: f64,
        physical_guard: bool,
        out_samples: &mut [Sample; CHUNK],
        out_gains: &mut [[f64; 2]; CHUNK],
    ) {
        let n = n.min(CHUNK);
        if n == 0 {
            return;
        }
        match (
            config.true_peak,
            config.soft_clip,
            physical_guard,
            parameters.auto_release,
        ) {
            (true, false, false, true) => self.process_chunk_impl::<true, false, false, true>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (true, false, false, false) => self.process_chunk_impl::<true, false, false, false>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (true, false, true, _) => self.process_chunk_impl::<true, false, true, false>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (false, false, false, true) => self.process_chunk_impl::<false, false, false, true>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (false, false, false, false) => self.process_chunk_impl::<false, false, false, false>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (false, false, true, _) => self.process_chunk_impl::<false, false, true, false>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (false, true, false, true) => self.process_chunk_impl::<false, true, false, true>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (false, true, false, false) => self.process_chunk_impl::<false, true, false, false>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (false, true, true, _) => self.process_chunk_impl::<false, true, true, false>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (true, true, false, true) => self.process_chunk_impl::<true, true, false, true>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (true, true, false, false) => self.process_chunk_impl::<true, true, false, false>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
            (true, true, true, _) => self.process_chunk_impl::<true, true, true, false>(
                in_samples,
                n,
                config,
                parameters,
                link,
                out_samples,
                out_gains,
            ),
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn process_chunk_impl<
        const TRUE_PEAK: bool,
        const SOFT_CLIP: bool,
        const PHYSICAL_GUARD: bool,
        const AUTO_RELEASE: bool,
    >(
        &mut self,
        in_samples: &[Sample; CHUNK],
        n: usize,
        config: &Config,
        parameters: &Parameters,
        link: f64,
        out_samples: &mut [Sample; CHUNK],
        out_gains: &mut [[f64; 2]; CHUNK],
    ) {
        let n = n.min(CHUNK);
        let mut detectors = [[0.0_f64; 2]; CHUNK];
        let mut chunk_max_det = 0.0_f64;
        if TRUE_PEAK {
            let mut hist = [[0.0_f64; 2]; TAPS + CHUNK];
            let input_start = self.scalar.input_next;
            hist[..TAPS].copy_from_slice(&self.scalar.input[input_start..input_start + TAPS]);
            for k in 0..n {
                hist[TAPS + k] = in_samples[k].signal;
            }
            config
                .reconstruction
                .true_peak_stereo_chunk_f64(&hist[..TAPS + n], &mut detectors[..n]);
            let new_hist = &hist[n..n + TAPS];
            self.scalar.input[..TAPS].copy_from_slice(new_hist);
            self.scalar.input[TAPS..TAPS * 2].copy_from_slice(new_hist);
            self.scalar.input_next = 0;
            for det in &detectors[..n] {
                chunk_max_det = chunk_max_det.max(det[0]).max(det[1]);
            }
        } else {
            for k in 0..n {
                let sig = in_samples[k].signal;
                let a0 = sig[0].abs();
                let a1 = sig[1].abs();
                detectors[k] = [a0, a1];
                chunk_max_det = chunk_max_det.max(a0).max(a1);
            }
            if n >= TAPS {
                let tail = n - TAPS;
                for i in 0..TAPS {
                    let sig = in_samples[tail + i].signal;
                    self.scalar.input[i] = sig;
                    self.scalar.input[TAPS + i] = sig;
                }
                self.scalar.input_next = 0;
            } else {
                let mut write_idx = self.scalar.input_next;
                for sample in &in_samples[..n] {
                    let sig = sample.signal;
                    self.scalar.input[write_idx] = sig;
                    self.scalar.input[write_idx + TAPS] = sig;
                    write_idx = if write_idx + 1 == TAPS {
                        0
                    } else {
                        write_idx + 1
                    };
                }
                self.scalar.input_next = write_idx;
            }
        }

        let window = config.delay + 1;
        let window_u64 = window as u64;
        if self.dirty.signal_len == 0 {
            self.dirty.signal_start = self.scalar.next;
            self.dirty.signal_len = (n + 1).min(window);
        } else {
            self.dirty.signal_len = (self.dirty.signal_len + n).min(window);
        }

        let signal_buf = &mut self.signal[..window];
        let [peaks0_vec, peaks1_vec] = &mut self.peaks;
        let peaks0 = peaks0_vec.as_mut_slice();
        let peaks1 = peaks1_vec.as_mut_slice();
        let cap0 = peaks0.len();
        let cap1 = peaks1.len();

        let mut next = self.scalar.next;
        let mut stamp = self.scalar.stamp;
        let mut nonzero = self.scalar.nonzero;
        let mut head0 = self.scalar.head[0];
        let mut head1 = self.scalar.head[1];
        let mut len0 = self.scalar.len[0];
        let mut len1 = self.scalar.len[1];
        if cap0 == 0
            || cap1 == 0
            || window == 0
            || head0 >= cap0
            || head1 >= cap1
            || len0 > cap0
            || len1 > cap1
            || next >= window
        {
            return;
        }
        let mut gain = self.scalar.gain;
        let mut attack_step = self.scalar.attack_step;
        let mut program = self.scalar.program;
        let mut imm_max = self.scalar.imm_max;
        let mut imm_remaining = self.scalar.imm_remaining;

        let mut head_off0 = self.dirty.peaks_head_off[0];
        let mut head_off1 = self.dirty.peaks_head_off[1];
        let mut pmin0 = self.dirty.peaks_min[0];
        let mut pmin1 = self.dirty.peaks_min[1];
        let mut pmax0 = self.dirty.peaks_max[0];
        let mut pmax1 = self.dirty.peaks_max[1];

        let ceiling = parameters.ceiling;
        let prev_worst = (if len0 > 0 { peaks0[head0].value } else { 0.0 }).max(if len1 > 0 {
            peaks1[head1].value
        } else {
            0.0
        });

        if chunk_max_det <= ceiling && prev_worst <= ceiling && gain == [1.0, 1.0] {
            // Entire chunk stays at or below ceiling with unity gain: skip all
            // per-sample gain/program/attack/release/immediate-peak math while
            // maintaining bit-exact monotone deque, delay ring, and dirty state.
            let mut st0 = stamp;
            for det in &detectors[..n] {
                if len0 > 0 && st0.wrapping_sub(peaks0[head0].stamp) >= window_u64 {
                    let nh = head0 + 1;
                    head0 = if nh == cap0 { 0 } else { nh };
                    len0 -= 1;
                    head_off0 = head_off0.saturating_add(1);
                }
                let d0 = det[0];
                while len0 > 0 {
                    let mut last = head0 + (len0 - 1);
                    if last >= cap0 {
                        last -= cap0;
                    }
                    if peaks0[last].value > d0 {
                        break;
                    }
                    len0 -= 1;
                }
                if len0 >= cap0 {
                    break;
                }
                let pos0 = head_off0.saturating_add(len0);
                pmin0 = pmin0.min(pos0);
                pmax0 = pmax0.max(pos0.saturating_add(1));
                let mut tail0 = head0 + len0;
                if tail0 >= cap0 {
                    tail0 -= cap0;
                }
                peaks0[tail0] = Peak {
                    value: d0,
                    stamp: st0,
                };
                len0 += 1;
                st0 = st0.wrapping_add(1);
            }

            let mut st1 = stamp;
            for det in &detectors[..n] {
                if len1 > 0 && st1.wrapping_sub(peaks1[head1].stamp) >= window_u64 {
                    let nh = head1 + 1;
                    head1 = if nh == cap1 { 0 } else { nh };
                    len1 -= 1;
                    head_off1 = head_off1.saturating_add(1);
                }
                let d1 = det[1];
                while len1 > 0 {
                    let mut last = head1 + (len1 - 1);
                    if last >= cap1 {
                        last -= cap1;
                    }
                    if peaks1[last].value > d1 {
                        break;
                    }
                    len1 -= 1;
                }
                if len1 >= cap1 {
                    break;
                }
                let pos1 = head_off1.saturating_add(len1);
                pmin1 = pmin1.min(pos1);
                pmax1 = pmax1.max(pos1.saturating_add(1));
                let mut tail1 = head1 + len1;
                if tail1 >= cap1 {
                    tail1 -= cap1;
                }
                peaks1[tail1] = Peak {
                    value: d1,
                    stamp: st1,
                };
                len1 += 1;
                st1 = st1.wrapping_add(1);
            }

            if signal_buf[next].signal != [0.0; 2] {
                nonzero -= 1;
            }
            for k in 0..n {
                let mut sample = in_samples[k];
                sample.detector = detectors[k];
                if sample.signal != [0.0; 2] {
                    nonzero += 1;
                }
                let old_next = next;
                signal_buf[old_next] = sample;
                next = if old_next + 1 == window {
                    0
                } else {
                    old_next + 1
                };
                let delayed = signal_buf[next];
                if delayed.signal != [0.0; 2] {
                    nonzero -= 1;
                }
                out_samples[k] = delayed;
                out_gains[k] = [1.0, 1.0];
            }
            signal_buf[next] = Sample::default();

            self.scalar.next = next;
            self.scalar.stamp = st0;
            self.scalar.nonzero = nonzero;
            self.scalar.head = [head0, head1];
            self.scalar.len = [len0, len1];
            self.scalar.attack_step = [0.0, 0.0];
            self.scalar.program = [0.0, 0.0];
            if TRUE_PEAK {
                self.scalar.imm_remaining = [0, 0];
            }
            self.dirty.peaks_head_off = [head_off0, head_off1];
            self.dirty.peaks_min = [pmin0, pmin1];
            self.dirty.peaks_max = [pmax0, pmax1];
            return;
        }

        let program_coeff = config.program_coefficient;
        let attack_coeff = config.attack_coefficient;
        let attack_win_inv = config.attack_window_inverse;
        let inv_rate = config.inv_rate;
        let antimod_coeff = config.antimodulation_coefficient;
        let fixed_release_coeff = if PHYSICAL_GUARD {
            if TRUE_PEAK {
                config.guard_release_coefficient.min(antimod_coeff)
            } else {
                config.guard_release_coefficient
            }
        } else if TRUE_PEAK {
            parameters.release_coefficient.min(antimod_coeff)
        } else {
            parameters.release_coefficient
        };

        if signal_buf[next].signal != [0.0; 2] {
            nonzero -= 1;
        }

        for k in 0..n {
            let det = detectors[k];

            // Lane 0 monotone deque update (at most 1 entry expires per sample)
            if len0 > 0 && stamp.wrapping_sub(peaks0[head0].stamp) >= window_u64 {
                let nh = head0 + 1;
                head0 = if nh == cap0 { 0 } else { nh };
                len0 -= 1;
                head_off0 = head_off0.saturating_add(1);
            }
            while len0 > 0 {
                let mut last = head0 + (len0 - 1);
                if last >= cap0 {
                    last -= cap0;
                }
                if peaks0[last].value > det[0] {
                    break;
                }
                len0 -= 1;
            }
            if len0 >= cap0 {
                break;
            }
            let pos0 = head_off0.saturating_add(len0);
            pmin0 = pmin0.min(pos0);
            pmax0 = pmax0.max(pos0.saturating_add(1));
            let mut tail0 = head0 + len0;
            if tail0 >= cap0 {
                tail0 -= cap0;
            }
            peaks0[tail0] = Peak {
                value: det[0],
                stamp,
            };
            len0 += 1;
            let max0 = peaks0[head0].value;

            // Lane 1 monotone deque update (at most 1 entry expires per sample)
            if len1 > 0 && stamp.wrapping_sub(peaks1[head1].stamp) >= window_u64 {
                let nh = head1 + 1;
                head1 = if nh == cap1 { 0 } else { nh };
                len1 -= 1;
                head_off1 = head_off1.saturating_add(1);
            }
            while len1 > 0 {
                let mut last = head1 + (len1 - 1);
                if last >= cap1 {
                    last -= cap1;
                }
                if peaks1[last].value > det[1] {
                    break;
                }
                len1 -= 1;
            }
            if len1 >= cap1 {
                break;
            }
            let pos1 = head_off1.saturating_add(len1);
            pmin1 = pmin1.min(pos1);
            pmax1 = pmax1.max(pos1.saturating_add(1));
            let mut tail1 = head1 + len1;
            if tail1 >= cap1 {
                tail1 -= cap1;
            }
            peaks1[tail1] = Peak {
                value: det[1],
                stamp,
            };
            len1 += 1;
            let max1 = peaks1[head1].value;

            let maxima = [max0, max1];
            let worst = max0.max(max1);

            let mut sample = in_samples[k];
            sample.detector = det;
            if sample.signal != [0.0; 2] {
                nonzero += 1;
            }
            let old_next = next;
            signal_buf[old_next] = sample;
            next = if old_next + 1 == window {
                0
            } else {
                old_next + 1
            };
            let mut delayed = signal_buf[next];

            let check_immediate = worst > ceiling;
            let mut immediate = [0.0; 2];
            if check_immediate {
                immediate = [delayed.signal[0].abs(), delayed.signal[1].abs()];
                if TRUE_PEAK {
                    let idx = next + TAPS - 1;
                    let enter_idx = if idx >= window { idx - window } else { idx };
                    let entering = signal_buf[enter_idx].detector;
                    let mut need_rescan = [false; 2];
                    for lane in 0..2 {
                        if imm_remaining[lane] > 0 {
                            imm_remaining[lane] -= 1;
                            if entering[lane] >= imm_max[lane] {
                                imm_max[lane] = entering[lane];
                                imm_remaining[lane] = (TAPS - 1) as u8;
                            }
                        } else {
                            need_rescan[lane] = true;
                        }
                    }
                    if need_rescan[0] || need_rescan[1] {
                        let first = TAPS.min(window - next);
                        if need_rescan[0] {
                            imm_max[0] = 0.0;
                            imm_remaining[0] = 0;
                        }
                        if need_rescan[1] {
                            imm_max[1] = 0.0;
                            imm_remaining[1] = 0;
                        }
                        for (offset, slot) in signal_buf[next..next + first].iter().enumerate() {
                            if need_rescan[0] && slot.detector[0] >= imm_max[0] {
                                imm_max[0] = slot.detector[0];
                                imm_remaining[0] = offset as u8;
                            }
                            if need_rescan[1] && slot.detector[1] >= imm_max[1] {
                                imm_max[1] = slot.detector[1];
                                imm_remaining[1] = offset as u8;
                            }
                        }
                        for (offset, slot) in signal_buf[..TAPS - first].iter().enumerate() {
                            let age = (first + offset) as u8;
                            if need_rescan[0] && slot.detector[0] >= imm_max[0] {
                                imm_max[0] = slot.detector[0];
                                imm_remaining[0] = age;
                            }
                            if need_rescan[1] && slot.detector[1] >= imm_max[1] {
                                imm_max[1] = slot.detector[1];
                                imm_remaining[1] = age;
                            }
                        }
                    }
                    immediate[0] = immediate[0].max(imm_max[0]);
                    immediate[1] = immediate[1].max(imm_max[1]);
                }
            } else if TRUE_PEAK {
                imm_remaining = [0; 2];
            }
            if delayed.signal != [0.0; 2] {
                nonzero -= 1;
            }

            let immediate_worst = immediate[0].max(immediate[1]);
            let mut applied = [1.0; 2];
            for lane in 0..2 {
                let peak = maxima[lane] + link * (worst - maxima[lane]);
                let target = if peak > ceiling { ceiling / peak } else { 1.0 };
                if target < 0.999999 {
                    program[lane] += program_coeff * ((1.0 - target) - program[lane]);
                } else if gain[lane] >= 0.999999 {
                    program[lane] = 0.0;
                }
                let mut g = if target < gain[lane] && !SOFT_CLIP {
                    if TRUE_PEAK {
                        attack_step[lane] = 0.0;
                        gain[lane] + attack_coeff * (target - gain[lane])
                    } else {
                        attack_step[lane] =
                            attack_step[lane].max((gain[lane] - target) * attack_win_inv);
                        (gain[lane] - attack_step[lane]).max(target)
                    }
                } else {
                    attack_step[lane] = 0.0;
                    if target == gain[lane] {
                        target
                    } else {
                        let coefficient = if !PHYSICAL_GUARD && AUTO_RELEASE {
                            let x = inv_rate / (0.05 + 0.22 * program[lane]);
                            let c = x * (1.0 - x * (0.5 - x * ((1.0 / 6.0) - x * (1.0 / 24.0))));
                            if TRUE_PEAK { c.min(antimod_coeff) } else { c }
                        } else {
                            fixed_release_coeff
                        };
                        target.min(gain[lane] + coefficient * (target - gain[lane]))
                    }
                };
                if check_immediate {
                    let immediate_peak =
                        immediate[lane] + link * (immediate_worst - immediate[lane]);
                    if immediate_peak > ceiling {
                        g = g.min(ceiling / immediate_peak);
                    }
                }
                if g <= target {
                    attack_step[lane] = 0.0;
                }
                gain[lane] = g;
                applied[lane] = g;
            }
            delayed.signal[0] *= applied[0];
            delayed.signal[1] *= applied[1];
            stamp = stamp.wrapping_add(1);
            out_samples[k] = delayed;
            out_gains[k] = applied;
        }

        signal_buf[next] = Sample::default();

        self.scalar.next = next;
        self.scalar.stamp = stamp;
        self.scalar.nonzero = nonzero;
        self.scalar.head = [head0, head1];
        self.scalar.len = [len0, len1];
        self.scalar.gain = gain;
        self.scalar.attack_step = attack_step;
        self.scalar.program = program;
        self.scalar.imm_max = imm_max;
        self.scalar.imm_remaining = imm_remaining;

        self.dirty.peaks_head_off = [head_off0, head_off1];
        self.dirty.peaks_min = [pmin0, pmin1];
        self.dirty.peaks_max = [pmax0, pmax1];
    }
}
