//! Fused direct Standard L/R block Limiter stage kernel (`!true_peak`, `!soft_clip`, `!mid_side`).
use super::*;

impl Stage {
    /// Fused direct block processor for Standard L/R limiting (`!true_peak`,
    /// `!soft_clip`, `!mid_side`) with settled input/output gain ramps.
    ///
    /// Eliminates intermediate 40-byte `Sample` chunk buffers, per-chunk
    /// `detectors`/`att_buf`/`stage_gains` staging, per-sample `dirty` and
    /// `nonzero` tracking, and ring-wrap bounds checks on monotone peak deques
    /// via a bounded linear scratch deque, while preserving 0-ULP bit-exact PCM,
    /// meter, delay ring, deque, and rollback state parity with [`Self::process`].
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn process_standard_lr_block(
        &mut self,
        frames: &mut [StereoFrame],
        config: &Config,
        parameters: &Parameters,
        in_gain: f64,
        out_gain: f64,
        bypassed: bool,
        stats: &mut BlockStats,
    ) {
        match (parameters.auto_release, bypassed) {
            (false, false) => self.process_standard_lr_block_impl::<false, false>(
                frames, config, parameters, in_gain, out_gain, stats,
            ),
            (true, false) => self.process_standard_lr_block_impl::<true, false>(
                frames, config, parameters, in_gain, out_gain, stats,
            ),
            (false, true) => self.process_standard_lr_block_impl::<false, true>(
                frames, config, parameters, in_gain, out_gain, stats,
            ),
            (true, true) => self.process_standard_lr_block_impl::<true, true>(
                frames, config, parameters, in_gain, out_gain, stats,
            ),
        }
    }
}

#[cold]
#[inline(never)]
fn convert_chunk_to_in_sig_nonfinite_cold(
    chunk: &[StereoFrame],
    in_gain: f64,
    in_sig: &mut [[f64; 2]],
) -> f64 {
    let mut chunk_max_det = 0.0_f64;
    for (dst, &frame) in in_sig.iter_mut().zip(chunk) {
        let s0 = if frame[0].is_finite() {
            f64::from(frame[0]) * in_gain
        } else {
            0.0
        };
        let s1 = if frame[1].is_finite() {
            f64::from(frame[1]) * in_gain
        } else {
            0.0
        };
        *dst = [s0, s1];
        chunk_max_det = chunk_max_det.max(s0.abs().max(s1.abs()));
    }
    chunk_max_det
}

#[inline]
fn convert_chunk_to_in_sig(chunk: &[StereoFrame], in_gain: f64, in_sig: &mut [[f64; 2]]) -> f64 {
    const ABS_MASK: u32 = 0x7fff_ffff;
    const CARRY: u32 = 0x0080_0000;
    const SIGN_BIT: u32 = 0x8000_0000;

    let flat = chunk.as_flattened();
    let mut bad = 0_u32;
    let mut max_bits = 0_u32;
    for &s in flat {
        let a = s.to_bits() & ABS_MASK;
        bad |= a.wrapping_add(CARRY);
        max_bits = max_bits.max(a);
    }
    if (bad & SIGN_BIT) != 0 {
        return convert_chunk_to_in_sig_nonfinite_cold(chunk, in_gain, in_sig);
    }
    for (dst, &src) in in_sig.as_flattened_mut().iter_mut().zip(flat) {
        *dst = f64::from(src) * in_gain;
    }
    (f64::from(f32::from_bits(max_bits)) * in_gain).abs()
}

impl Stage {
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn process_standard_lr_block_impl<const AUTO_RELEASE: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        config: &Config,
        parameters: &Parameters,
        in_gain: f64,
        out_gain: f64,
        stats: &mut BlockStats,
    ) {
        const BLOCK_CHUNK: usize = 256;
        if frames.is_empty() {
            return;
        }
        let window = config.delay + 1;
        let window_u64 = window as u64;
        let link = parameters.link;
        let ceiling = parameters.ceiling;
        let program_coeff = config.program_coefficient;
        let attack_win_inv = config.attack_window_inverse;
        let inv_rate = config.inv_rate;
        let fixed_release_coeff = parameters.release_coefficient;

        let mut in_sig = [[0.0_f64; 2]; BLOCK_CHUNK];

        for chunk in frames.chunks_mut(BLOCK_CHUNK) {
            let n = chunk.len();
            let chunk_max_det = convert_chunk_to_in_sig(chunk, in_gain, &mut in_sig[..n]);
            stats.post_input_peak = stats.post_input_peak.max(chunk_max_det);

            if n >= TAPS {
                let tail = n - TAPS;
                for i in 0..TAPS {
                    let sig = in_sig[tail + i];
                    self.scalar.input[i] = sig;
                    self.scalar.input[TAPS + i] = sig;
                }
                self.scalar.input_next = 0;
            } else {
                let mut write_idx = self.scalar.input_next;
                for &sig in &in_sig[..n] {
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

            let full_overwrite =
                n >= window && n >= cap0 && n >= cap1 && window <= cap0 && window <= cap1;
            let prev_worst = (if len0 > 0 { peaks0[head0].value } else { 0.0 }).max(if len1 > 0 {
                peaks1[head1].value
            } else {
                0.0
            });

            if full_overwrite {
                // Full-window chunk: every slot in `signal_buf` and `peaks` is
                // superseded, so omit per-sample `dirty` and `nonzero` math and
                // mark `dirty.full = true` + count the trailing `window - 1`
                // frames once after the loop.
                self.dirty.full = true;
                if chunk_max_det <= ceiling && prev_worst <= ceiling && gain == [1.0, 1.0] {
                    // Every sample pushed before `n - window` expires by the end
                    // of the chunk. Scanning backwards over the trailing `window`
                    // frames constructs the exact monotonic suffix deque directly
                    // into `peaks[pos..cap]` in chronological order with zero
                    // inner pops, zero wraparound, and zero reverse pass.
                    let win_start = n - window;
                    let mut pos0 = cap0;
                    let mut max0 = -1.0_f64;
                    let mut pos1 = cap1;
                    let mut max1 = -1.0_f64;
                    for off in (win_start..n).rev() {
                        let s = in_sig[off];
                        let d0 = s[0].abs();
                        if d0 > max0 {
                            max0 = d0;
                            pos0 -= 1;
                            peaks0[pos0] = Peak {
                                value: d0,
                                stamp: stamp.wrapping_add(off as u64),
                            };
                        }
                        let d1 = s[1].abs();
                        if d1 > max1 {
                            max1 = d1;
                            pos1 -= 1;
                            peaks1[pos1] = Peak {
                                value: d1,
                                stamp: stamp.wrapping_add(off as u64),
                            };
                        }
                    }
                    head0 = pos0;
                    len0 = cap0 - pos0;
                    head1 = pos1;
                    len1 = cap1 - pos1;

                    let delay = window - 1;
                    if !BYPASSED {
                        // First `delay` outputs read the existing ring history
                        // starting at `(next + 1) % window` in at most two
                        // contiguous slices.
                        let read_start = if next + 1 == window { 0 } else { next + 1 };
                        let first_len = (window - read_start).min(delay);
                        for (frame, sample) in chunk[..first_len]
                            .iter_mut()
                            .zip(&signal_buf[read_start..read_start + first_len])
                        {
                            *frame = [
                                (sample.signal[0] * out_gain) as f32,
                                (sample.signal[1] * out_gain) as f32,
                            ];
                        }
                        let rem_len = delay - first_len;
                        if rem_len > 0 {
                            for (frame, sample) in chunk[first_len..delay]
                                .iter_mut()
                                .zip(&signal_buf[..rem_len])
                            {
                                *frame = [
                                    (sample.signal[0] * out_gain) as f32,
                                    (sample.signal[1] * out_gain) as f32,
                                ];
                            }
                        }
                        // Remaining `n - delay` outputs read straight from
                        // `in_sig[..n - delay]` without touching `signal_buf`.
                        for (frame, &s) in chunk[delay..n].iter_mut().zip(&in_sig[..n - delay]) {
                            *frame = [(s[0] * out_gain) as f32, (s[1] * out_gain) as f32];
                        }
                    }

                    // Write only the surviving trailing `delay` frames into
                    // `signal_buf` starting at `(final_next + 1) % window`.
                    let final_next = (next + n) % window;
                    let write_start = if final_next + 1 == window {
                        0
                    } else {
                        final_next + 1
                    };
                    let tail_sig = &in_sig[n - delay..n];
                    let w_first = (window - write_start).min(delay);
                    let mut nz = 0_usize;
                    for (slot, &s) in signal_buf[write_start..write_start + w_first]
                        .iter_mut()
                        .zip(&tail_sig[..w_first])
                    {
                        nz += usize::from(s != [0.0; 2]);
                        *slot = Sample {
                            signal: s,
                            attenuation: [0.0; 2],
                            detector: [s[0].abs(), s[1].abs()],
                        };
                    }
                    let w_rem = delay - w_first;
                    if w_rem > 0 {
                        for (slot, &s) in signal_buf[..w_rem].iter_mut().zip(&tail_sig[w_first..]) {
                            nz += usize::from(s != [0.0; 2]);
                            *slot = Sample {
                                signal: s,
                                attenuation: [0.0; 2],
                                detector: [s[0].abs(), s[1].abs()],
                            };
                        }
                    }
                    signal_buf[final_next] = Sample::default();

                    self.scalar.next = final_next;
                    self.scalar.stamp = stamp.wrapping_add(n as u64);
                    self.scalar.nonzero = nz;
                    self.scalar.head = [head0, head1];
                    self.scalar.len = [len0, len1];
                    self.scalar.attack_step = [0.0, 0.0];
                    self.scalar.program = [0.0, 0.0];
                    continue;
                }

                let mut min_g0 = 1.0_f64;
                let mut min_g1 = 1.0_f64;
                for (sig, frame) in in_sig[..n].iter().zip(chunk.iter_mut()) {
                    let s = *sig;
                    let d0 = s[0].abs();
                    let d1 = s[1].abs();

                    if len0 > 0 && stamp.wrapping_sub(peaks0[head0].stamp) >= window_u64 {
                        let nh = head0 + 1;
                        head0 = if nh == cap0 { 0 } else { nh };
                        len0 -= 1;
                    }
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
                    let mut tail0 = head0 + len0;
                    if tail0 >= cap0 {
                        tail0 -= cap0;
                    }
                    peaks0[tail0] = Peak { value: d0, stamp };
                    len0 += 1;
                    let max0 = peaks0[head0].value;

                    if len1 > 0 && stamp.wrapping_sub(peaks1[head1].stamp) >= window_u64 {
                        let nh = head1 + 1;
                        head1 = if nh == cap1 { 0 } else { nh };
                        len1 -= 1;
                    }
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
                    let mut tail1 = head1 + len1;
                    if tail1 >= cap1 {
                        tail1 -= cap1;
                    }
                    peaks1[tail1] = Peak { value: d1, stamp };
                    len1 += 1;
                    let max1 = peaks1[head1].value;

                    let worst = max0.max(max1);
                    let old_next = next;
                    signal_buf[old_next] = Sample {
                        signal: s,
                        attenuation: [0.0; 2],
                        detector: [d0, d1],
                    };
                    next = if old_next + 1 == window {
                        0
                    } else {
                        old_next + 1
                    };
                    let delayed = signal_buf[next].signal;

                    let check_immediate = worst > ceiling;
                    let (imm0, imm1) = if check_immediate {
                        (delayed[0].abs(), delayed[1].abs())
                    } else {
                        (0.0, 0.0)
                    };
                    let imm_worst = imm0.max(imm1);

                    let peak0 = max0 + link * (worst - max0);
                    let peak1 = max1 + link * (worst - max1);
                    let (target0, target1) = if peak0 == peak1 {
                        let t = if peak0 > ceiling {
                            ceiling / peak0
                        } else {
                            1.0
                        };
                        (t, t)
                    } else {
                        (
                            if peak0 > ceiling {
                                ceiling / peak0
                            } else {
                                1.0
                            },
                            if peak1 > ceiling {
                                ceiling / peak1
                            } else {
                                1.0
                            },
                        )
                    };
                    let targets = [target0, target1];
                    let (imm_cap0, imm_cap1) = if check_immediate {
                        let ip0 = imm0 + link * (imm_worst - imm0);
                        let ip1 = imm1 + link * (imm_worst - imm1);
                        if ip0 == ip1 {
                            let c = if ip0 > ceiling {
                                ceiling / ip0
                            } else {
                                f64::INFINITY
                            };
                            (c, c)
                        } else {
                            (
                                if ip0 > ceiling {
                                    ceiling / ip0
                                } else {
                                    f64::INFINITY
                                },
                                if ip1 > ceiling {
                                    ceiling / ip1
                                } else {
                                    f64::INFINITY
                                },
                            )
                        }
                    } else {
                        (f64::INFINITY, f64::INFINITY)
                    };
                    let imm_caps = [imm_cap0, imm_cap1];

                    for lane in 0..2 {
                        let target = targets[lane];
                        if target < 0.999999 {
                            program[lane] += program_coeff * ((1.0 - target) - program[lane]);
                        } else if gain[lane] >= 0.999999 {
                            program[lane] = 0.0;
                        }
                        let mut g = if target < gain[lane] {
                            attack_step[lane] =
                                attack_step[lane].max((gain[lane] - target) * attack_win_inv);
                            (gain[lane] - attack_step[lane]).max(target)
                        } else {
                            attack_step[lane] = 0.0;
                            if target == gain[lane] {
                                target
                            } else {
                                let coefficient = if AUTO_RELEASE {
                                    let x = inv_rate / (0.05 + 0.22 * program[lane]);
                                    x * (1.0 - x * (0.5 - x * ((1.0 / 6.0) - x * (1.0 / 24.0))))
                                } else {
                                    fixed_release_coeff
                                };
                                target.min(gain[lane] + coefficient * (target - gain[lane]))
                            }
                        };
                        if check_immediate {
                            g = g.min(imm_caps[lane]);
                        }
                        if g <= target {
                            attack_step[lane] = 0.0;
                        }
                        gain[lane] = g;
                    }
                    min_g0 = min_g0.min(gain[0]);
                    min_g1 = min_g1.min(gain[1]);
                    if !BYPASSED {
                        *frame = [
                            ((delayed[0] * gain[0]) * out_gain) as f32,
                            ((delayed[1] * gain[1]) * out_gain) as f32,
                        ];
                    }
                    stamp = stamp.wrapping_add(1);
                }

                signal_buf[next] = Sample::default();
                nonzero = in_sig[n + 1 - window..n]
                    .iter()
                    .filter(|&&s| s != [0.0; 2])
                    .count();
                stats.min_attenuation[0] = stats.min_attenuation[0].min(meter_factor(min_g0));
                stats.min_attenuation[1] = stats.min_attenuation[1].min(meter_factor(min_g1));

                self.scalar.next = next;
                self.scalar.stamp = stamp;
                self.scalar.nonzero = nonzero;
                self.scalar.head = [head0, head1];
                self.scalar.len = [len0, len1];
                self.scalar.gain = gain;
                self.scalar.attack_step = attack_step;
                self.scalar.program = program;
                continue;
            }

            if self.dirty.signal_len == 0 {
                self.dirty.signal_start = self.scalar.next;
                self.dirty.signal_len = (n + 1).min(window);
            } else {
                self.dirty.signal_len = (self.dirty.signal_len + n).min(window);
            }
            let mut head_off0 = self.dirty.peaks_head_off[0];
            let mut head_off1 = self.dirty.peaks_head_off[1];
            let mut pmin0 = self.dirty.peaks_min[0];
            let mut pmin1 = self.dirty.peaks_min[1];
            let mut pmax0 = self.dirty.peaks_max[0];
            let mut pmax1 = self.dirty.peaks_max[1];

            if signal_buf[next].signal != [0.0; 2] {
                nonzero -= 1;
            }
            let mut min_g0 = 1.0_f64;
            let mut min_g1 = 1.0_f64;

            for (sig, frame) in in_sig[..n].iter().zip(chunk.iter_mut()) {
                let s = *sig;
                let d0 = s[0].abs();
                let d1 = s[1].abs();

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
                peaks0[tail0] = Peak { value: d0, stamp };
                len0 += 1;
                let max0 = peaks0[head0].value;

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
                peaks1[tail1] = Peak { value: d1, stamp };
                len1 += 1;
                let max1 = peaks1[head1].value;

                let worst = max0.max(max1);
                if s != [0.0; 2] {
                    nonzero += 1;
                }
                let old_next = next;
                signal_buf[old_next] = Sample {
                    signal: s,
                    attenuation: [0.0; 2],
                    detector: [d0, d1],
                };
                next = if old_next + 1 == window {
                    0
                } else {
                    old_next + 1
                };
                let delayed = signal_buf[next].signal;
                if delayed != [0.0; 2] {
                    nonzero -= 1;
                }

                let check_immediate = worst > ceiling;
                let (imm0, imm1) = if check_immediate {
                    (delayed[0].abs(), delayed[1].abs())
                } else {
                    (0.0, 0.0)
                };
                let imm_worst = imm0.max(imm1);
                let maxima = [max0, max1];
                let immediates = [imm0, imm1];
                for lane in 0..2 {
                    let peak = maxima[lane] + link * (worst - maxima[lane]);
                    let target = if peak > ceiling { ceiling / peak } else { 1.0 };
                    if target < 0.999999 {
                        program[lane] += program_coeff * ((1.0 - target) - program[lane]);
                    } else if gain[lane] >= 0.999999 {
                        program[lane] = 0.0;
                    }
                    let mut g = if target < gain[lane] {
                        attack_step[lane] =
                            attack_step[lane].max((gain[lane] - target) * attack_win_inv);
                        (gain[lane] - attack_step[lane]).max(target)
                    } else {
                        attack_step[lane] = 0.0;
                        if target == gain[lane] {
                            target
                        } else {
                            let coefficient = if AUTO_RELEASE {
                                let x = inv_rate / (0.05 + 0.22 * program[lane]);
                                x * (1.0 - x * (0.5 - x * ((1.0 / 6.0) - x * (1.0 / 24.0))))
                            } else {
                                fixed_release_coeff
                            };
                            target.min(gain[lane] + coefficient * (target - gain[lane]))
                        }
                    };
                    if check_immediate {
                        let ip = immediates[lane] + link * (imm_worst - immediates[lane]);
                        if ip > ceiling {
                            g = g.min(ceiling / ip);
                        }
                    }
                    if g <= target {
                        attack_step[lane] = 0.0;
                    }
                    gain[lane] = g;
                }
                min_g0 = min_g0.min(gain[0]);
                min_g1 = min_g1.min(gain[1]);
                if !BYPASSED {
                    *frame = [
                        ((delayed[0] * gain[0]) * out_gain) as f32,
                        ((delayed[1] * gain[1]) * out_gain) as f32,
                    ];
                }
                stamp = stamp.wrapping_add(1);
            }

            signal_buf[next] = Sample::default();
            stats.min_attenuation[0] = stats.min_attenuation[0].min(meter_factor(min_g0));
            stats.min_attenuation[1] = stats.min_attenuation[1].min(meter_factor(min_g1));

            self.scalar.next = next;
            self.scalar.stamp = stamp;
            self.scalar.nonzero = nonzero;
            self.scalar.head = [head0, head1];
            self.scalar.len = [len0, len1];
            self.scalar.gain = gain;
            self.scalar.attack_step = attack_step;
            self.scalar.program = program;
            self.dirty.peaks_head_off = [head_off0, head_off1];
            self.dirty.peaks_min = [pmin0, pmin1];
            self.dirty.peaks_max = [pmax0, pmax1];
        }
    }
}
