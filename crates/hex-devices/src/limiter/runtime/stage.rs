use super::*;

pub(super) const TAPS: usize = 32;
pub(super) const PHASES: usize = 32;
pub(super) const CHUNK: usize = 64;
// Zero is the untouched-slot sentinel for unity. Every stored first-stage
// factor is floored at 1e-30, so it remains strictly positive in f32.
#[derive(Clone, Copy, Default)]
pub(super) struct Sample {
    pub(super) signal: [f64; 2],
    pub(super) attenuation: [f32; 2],
    pub(super) detector: [f64; 2],
}
#[derive(Clone, Copy, Default)]
pub(super) struct Peak {
    pub(super) value: f64,
    pub(super) stamp: u64,
}
#[derive(Clone, Copy)]
pub(super) struct Scalar {
    pub(super) next: usize,
    pub(super) stamp: u64,
    pub(super) nonzero: usize,
    pub(super) head: [usize; 2],
    pub(super) len: [usize; 2],
    pub(super) gain: [f64; 2],
    pub(super) attack_step: [f64; 2],
    pub(super) program: [f64; 2],
    // Doubled interleaved stereo ring buffer so `[input_next..input_next + TAPS]`
    // is a contiguous 32-frame stereo slice with zero modulo indexing and natural
    // `f64x2` alignment for lockstep true-peak detection.
    pub(super) input: [[f64; 2]; TAPS * 2],
    pub(super) input_next: usize,
    // Lazy-rescan argmax cache for the 32-slot immediate true-peak window.
    // `imm_remaining[lane]` is the number of future frames the cached peak
    // stays inside `[next..next + TAPS]`; `0` forces a rescan on next use.
    pub(super) imm_max: [f64; 2],
    pub(super) imm_remaining: [u8; 2],
}
impl Default for Scalar {
    fn default() -> Self {
        Self {
            next: 0,
            stamp: 0,
            nonzero: 0,
            head: [0; 2],
            len: [0; 2],
            gain: [1.0; 2],
            attack_step: [0.0; 2],
            program: [0.0; 2],
            input: [[0.0; 2]; TAPS * 2],
            input_next: 0,
            imm_max: [0.0; 2],
            imm_remaining: [0; 2],
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct StageDirty {
    pub(super) full: bool,
    pub(super) signal_start: usize,
    pub(super) signal_len: usize,
    pub(super) peaks_base_head: [usize; 2],
    pub(super) peaks_head_off: [usize; 2],
    pub(super) peaks_min: [usize; 2],
    pub(super) peaks_max: [usize; 2],
}
impl Default for StageDirty {
    fn default() -> Self {
        Self {
            full: false,
            signal_start: 0,
            signal_len: 0,
            peaks_base_head: [0; 2],
            peaks_head_off: [0; 2],
            peaks_min: [usize::MAX; 2],
            peaks_max: [0; 2],
        }
    }
}
impl StageDirty {
    pub(super) fn begin(scalar: &Scalar) -> Self {
        Self {
            full: false,
            signal_start: scalar.next,
            signal_len: 0,
            peaks_base_head: scalar.head,
            peaks_head_off: [0; 2],
            peaks_min: [usize::MAX; 2],
            peaks_max: [0; 2],
        }
    }
    pub(super) fn has_writes(&self) -> bool {
        self.full
            || self.signal_len > 0
            || self.peaks_min[0] < self.peaks_max[0]
            || self.peaks_min[1] < self.peaks_max[1]
    }
}
pub(super) fn copy_cyclic<T: Copy>(
    source: &[T],
    target: &mut [T],
    start: usize,
    length: usize,
    ring_len: usize,
) {
    if length == 0 {
        return;
    }
    if length >= ring_len {
        target[..ring_len].copy_from_slice(&source[..ring_len]);
        return;
    }
    let first = length.min(ring_len - start);
    target[start..start + first].copy_from_slice(&source[start..start + first]);
    let rest = length - first;
    if rest > 0 {
        target[..rest].copy_from_slice(&source[..rest]);
    }
}
pub(super) struct Stage {
    pub(super) signal: Vec<Sample>,
    pub(super) peaks: [Vec<Peak>; 2],
    pub(super) scalar: Scalar,
    pub(super) dirty: StageDirty,
}
pub(super) fn allocate<T: Clone + Default>(length: usize) -> Result<Vec<T>, DeviceContractError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| DeviceContractError::RuntimeAllocation)?;
    values.resize(length, T::default());
    Ok(values)
}
impl Stage {
    pub(super) fn new(length: usize) -> Result<Self, DeviceContractError> {
        Ok(Self {
            signal: allocate(length)?,
            peaks: [allocate(length)?, allocate(length)?],
            scalar: Scalar::default(),
            dirty: StageDirty::default(),
        })
    }
    pub(super) fn begin_block(&mut self) {
        self.dirty = StageDirty::begin(&self.scalar);
    }
    pub(super) fn copy_from(&mut self, old: &Self) {
        self.signal.copy_from_slice(&old.signal);
        for (target, source) in self.peaks.iter_mut().zip(&old.peaks) {
            target.copy_from_slice(source);
        }
        self.scalar = old.scalar;
        self.dirty = StageDirty::default();
    }
    pub(super) fn sync_from(&mut self, source: &Self, dirty: &StageDirty, window: usize) {
        if dirty.full {
            self.signal.copy_from_slice(&source.signal);
            for (target, src) in self.peaks.iter_mut().zip(&source.peaks) {
                target.copy_from_slice(src);
            }
        } else {
            copy_cyclic(
                &source.signal,
                &mut self.signal,
                dirty.signal_start,
                dirty.signal_len,
                window,
            );
            for lane in 0..2 {
                if dirty.peaks_min[lane] < dirty.peaks_max[lane] {
                    let capacity = self.peaks[lane].len();
                    let span = dirty.peaks_max[lane] - dirty.peaks_min[lane];
                    let start = (dirty.peaks_base_head[lane] + dirty.peaks_min[lane]) % capacity;
                    copy_cyclic(
                        &source.peaks[lane],
                        &mut self.peaks[lane],
                        start,
                        span,
                        capacity,
                    );
                }
            }
        }
        self.scalar = source.scalar;
        self.dirty = StageDirty::default();
    }
    pub(super) fn bytes(&self) -> usize {
        self.signal.capacity() * std::mem::size_of::<Sample>()
            + self
                .peaks
                .iter()
                .map(|p| p.capacity() * std::mem::size_of::<Peak>())
                .sum::<usize>()
    }
    pub(super) fn quiet(&self) -> bool {
        self.scalar.nonzero == 0
    }
    pub(super) fn is_idle_unity(&self, config: &Config) -> bool {
        let s = &self.scalar;
        if s.nonzero != 0
            || s.gain != [1.0; 2]
            || s.program != [0.0; 2]
            || s.attack_step != [0.0; 2]
            || (s.len[0] > 0 && self.peaks[0][s.head[0]].value != 0.0)
            || (s.len[1] > 0 && self.peaks[1][s.head[1]].value != 0.0)
            || s.input[..TAPS].iter().any(|&v| v != [0.0; 2])
        {
            return false;
        }
        if config.true_peak {
            let window = config.delay + 1;
            if self.signal[..window]
                .iter()
                .any(|sample| sample.detector != [0.0; 2])
            {
                return false;
            }
        }
        true
    }
    pub(super) fn advance_silent(&mut self, count: usize, window: usize) {
        if self.dirty.has_writes() {
            self.dirty.full = true;
        }
        let s = &mut self.scalar;
        s.next = (s.next + count) % window;
        s.input_next = (s.input_next + count) % TAPS;
        s.stamp = s.stamp.wrapping_add(count as u64);
        s.len = [0, 0];
        s.imm_max = [0.0; 2];
        s.imm_remaining = [0; 2];
    }
    pub(super) fn reset(&mut self) {
        self.signal.fill(Sample::default());
        self.scalar = Scalar::default();
        self.dirty.full = true;
    }
    pub(super) fn same_storage_layout(&self, previous: &Self) -> bool {
        self.signal.len() == previous.signal.len()
            && self
                .peaks
                .iter()
                .zip(&previous.peaks)
                .all(|(a, b)| a.len() == b.len())
    }
    #[inline(always)]
    pub(super) fn maximum(&mut self, lane: usize, value: f64, window: usize) -> f64 {
        let s = &mut self.scalar;
        let queue = &mut self.peaks[lane];
        let capacity = queue.len();
        while s.len[lane] > 0 && s.stamp.wrapping_sub(queue[s.head[lane]].stamp) >= window as u64 {
            let next_head = s.head[lane] + 1;
            s.head[lane] = if next_head == capacity { 0 } else { next_head };
            s.len[lane] -= 1;
            self.dirty.peaks_head_off[lane] = self.dirty.peaks_head_off[lane].saturating_add(1);
        }
        while s.len[lane] > 0 {
            let mut last = s.head[lane] + s.len[lane] - 1;
            if last >= capacity {
                last -= capacity;
            }
            if queue[last].value > value {
                break;
            }
            s.len[lane] -= 1;
        }
        let pos = self.dirty.peaks_head_off[lane].saturating_add(s.len[lane]);
        self.dirty.peaks_min[lane] = self.dirty.peaks_min[lane].min(pos);
        self.dirty.peaks_max[lane] = self.dirty.peaks_max[lane].max(pos.saturating_add(1));
        let mut tail = s.head[lane] + s.len[lane];
        if tail >= capacity {
            tail -= capacity;
        }
        queue[tail] = Peak {
            value,
            stamp: s.stamp,
        };
        s.len[lane] += 1;
        queue[s.head[lane]].value
    }
    pub(super) fn process(
        &mut self,
        mut sample: Sample,
        config: &Config,
        parameters: &Parameters,
        link: f64,
        physical_guard: bool,
    ) -> (Sample, [f64; 2]) {
        let s = &mut self.scalar;
        let write_idx = s.input_next;
        s.input[write_idx] = sample.signal;
        s.input[write_idx + TAPS] = sample.signal;
        s.input_next = if write_idx + 1 == TAPS {
            0
        } else {
            write_idx + 1
        };
        let mut detector = sample.signal.map(f64::abs);
        if config.true_peak {
            let start = s.input_next;
            if let Ok(win) = <&[[f64; 2]; TAPS]>::try_from(&s.input[start..start + TAPS]) {
                let tp = config.reconstruction.true_peak_stereo_pair_f64(win);
                detector[0] = detector[0].max(tp[0]);
                detector[1] = detector[1].max(tp[1]);
            }
        }
        // Construction validates this logical window against both backing
        // stores. Physical capacity does not define latency or peak lifetime.
        let window = config.delay + 1;
        let maxima = [
            self.maximum(0, detector[0], window),
            self.maximum(1, detector[1], window),
        ];
        let worst = maxima[0].max(maxima[1]);
        sample.detector = detector;
        let s = &mut self.scalar;
        let old_next = s.next;
        if self.dirty.signal_len == 0 {
            self.dirty.signal_start = old_next;
            self.dirty.signal_len = 2.min(window);
        } else {
            self.dirty.signal_len = (self.dirty.signal_len + 1).min(window);
        }
        if self.signal[old_next].signal != [0.0; 2] {
            s.nonzero -= 1;
        }
        if sample.signal != [0.0; 2] {
            s.nonzero += 1;
        }
        self.signal[old_next] = sample;
        s.next = if old_next + 1 == window {
            0
        } else {
            old_next + 1
        };
        let mut delayed = self.signal[s.next];
        // Current-output constraints are separate from the long anticipation
        // maximum, allowing a smooth attack before the transient reaches output.
        // Every non-zero slot in `self.signal[..window]` was pushed into
        // `self.peaks` within the last `window` frames, so `immediate_peak <= worst`.
        // When `worst <= parameters.ceiling`, no immediate ceiling trim can trigger.
        let check_immediate = worst > parameters.ceiling;
        let mut immediate = [0.0; 2];
        if check_immediate {
            immediate = delayed.signal.map(f64::abs);
            if config.true_peak {
                let enter_idx = {
                    let idx = s.next + TAPS - 1;
                    if idx >= window { idx - window } else { idx }
                };
                let entering = self.signal[enter_idx].detector;
                let mut need_rescan = [false; 2];
                for lane in 0..2 {
                    if s.imm_remaining[lane] > 0 {
                        s.imm_remaining[lane] -= 1;
                        if entering[lane] >= s.imm_max[lane] {
                            s.imm_max[lane] = entering[lane];
                            s.imm_remaining[lane] = (TAPS - 1) as u8;
                        }
                    } else {
                        need_rescan[lane] = true;
                    }
                }
                if need_rescan[0] || need_rescan[1] {
                    let first = TAPS.min(window - s.next);
                    if need_rescan[0] {
                        s.imm_max[0] = 0.0;
                        s.imm_remaining[0] = 0;
                    }
                    if need_rescan[1] {
                        s.imm_max[1] = 0.0;
                        s.imm_remaining[1] = 0;
                    }
                    for (offset, slot) in self.signal[s.next..s.next + first].iter().enumerate() {
                        if need_rescan[0] && slot.detector[0] >= s.imm_max[0] {
                            s.imm_max[0] = slot.detector[0];
                            s.imm_remaining[0] = offset as u8;
                        }
                        if need_rescan[1] && slot.detector[1] >= s.imm_max[1] {
                            s.imm_max[1] = slot.detector[1];
                            s.imm_remaining[1] = offset as u8;
                        }
                    }
                    for (offset, slot) in self.signal[..TAPS - first].iter().enumerate() {
                        let age = (first + offset) as u8;
                        if need_rescan[0] && slot.detector[0] >= s.imm_max[0] {
                            s.imm_max[0] = slot.detector[0];
                            s.imm_remaining[0] = age;
                        }
                        if need_rescan[1] && slot.detector[1] >= s.imm_max[1] {
                            s.imm_max[1] = slot.detector[1];
                            s.imm_remaining[1] = age;
                        }
                    }
                }
                immediate[0] = immediate[0].max(s.imm_max[0]);
                immediate[1] = immediate[1].max(s.imm_max[1]);
            }
        } else if config.true_peak {
            s.imm_remaining = [0; 2];
        }
        self.signal[s.next] = Sample::default();
        if delayed.signal != [0.0; 2] {
            s.nonzero -= 1;
        }
        let immediate_worst = immediate[0].max(immediate[1]);
        let mut applied = [1.0; 2];
        for lane in 0..2 {
            let peak = maxima[lane] + link * (worst - maxima[lane]);
            let target = if peak > parameters.ceiling {
                parameters.ceiling / peak
            } else {
                1.0
            };
            if target < 0.999999 {
                s.program[lane] += config.program_coefficient * ((1.0 - target) - s.program[lane]);
            } else if s.gain[lane] >= 0.999999 {
                s.program[lane] = 0.0;
            }
            let mut gain = if target < s.gain[lane] && !config.soft_clip {
                if config.true_peak {
                    s.attack_step[lane] = 0.0;
                    s.gain[lane] + config.attack_coefficient * (target - s.gain[lane])
                } else {
                    // Never relax an in-flight ramp: a less urgent later peak
                    // cannot postpone the deadline of one already detected.
                    s.attack_step[lane] = s.attack_step[lane]
                        .max((s.gain[lane] - target) * config.attack_window_inverse);
                    (s.gain[lane] - s.attack_step[lane]).max(target)
                }
            } else {
                s.attack_step[lane] = 0.0;
                if target == s.gain[lane] {
                    target
                } else {
                    let coefficient = if physical_guard {
                        config.guard_release_coefficient
                    } else if parameters.auto_release {
                        // x = 1 / (seconds * rate) <= 0.0025 (seconds >= 0.05, rate >= 8 kHz).
                        // 4-term Horner series for 1 - exp(-x) has max error < 1e-15.
                        let x = config.inv_rate / (0.05 + 0.22 * s.program[lane]);
                        x * (1.0 - x * (0.5 - x * ((1.0 / 6.0) - x * (1.0 / 24.0))))
                    } else {
                        parameters.release_coefficient
                    };
                    let coefficient = if config.true_peak {
                        coefficient.min(config.antimodulation_coefficient)
                    } else {
                        coefficient
                    };
                    target.min(s.gain[lane] + coefficient * (target - s.gain[lane]))
                }
            };
            if check_immediate {
                let immediate_peak = immediate[lane] + link * (immediate_worst - immediate[lane]);
                if immediate_peak > parameters.ceiling {
                    gain = gain.min(parameters.ceiling / immediate_peak);
                }
            }
            if gain <= target {
                s.attack_step[lane] = 0.0;
            }
            s.gain[lane] = gain;
            applied[lane] = gain;
        }
        for (lane, gain) in applied.into_iter().enumerate() {
            delayed.signal[lane] *= gain;
        }
        s.stamp = s.stamp.wrapping_add(1);
        (delayed, applied)
    }

    /// Block-chunked equivalent of [`Self::process`] over `n <= CHUNK` frames.
    ///
    /// Evaluates stereo true-peak detection via lockstep `f64x2` NEON once per
    /// chunk, unswitches mode/release flags outside the loop, keeps ring/deque/gain
    /// scalars in registers across the chunk, and hoists `dirty.signal_len` and
    /// delayed-slot zeroing to chunk boundaries. Bit-exact with `Self::process`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn process_chunk(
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

    /// Fused direct block processor for Standard L/R limiting (`!true_peak`,
    /// `!soft_clip`, `!mid_side`) with settled input/output gain ramps.
    ///
    /// Eliminates intermediate 40-byte `Sample` chunk buffers, per-chunk
    /// `detectors`/`att_buf`/`stage_gains` staging, per-sample `dirty` and
    /// `nonzero` tracking, and ring-wrap bounds checks on monotone peak deques
    /// via a bounded linear scratch deque, while preserving 0-ULP bit-exact PCM,
    /// meter, delay ring, deque, and rollback state parity with [`Self::process`].
    #[allow(clippy::too_many_arguments)]
    pub(super) fn process_standard_lr_block(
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
