//! Main-bus loudness, waveform, stereo scope, and 3-band energy analyzer.
use super::*;

pub(in super::super) struct MainInsightAnalyzer {
    rate: u32,
    samples_per_column: usize,
    crossover: StereoThreeBand,
    columns: Box<[MainWaveformColumn; MAIN_WAVEFORM_COLUMNS]>,
    column_write: usize,
    column_len: usize,
    column_cursor: u64,
    // Partial column accumulator
    acc_frames: usize,
    acc_peak_l: f32,
    acc_peak_r: f32,
    acc_sum_sq: f32,
    acc_low_sq: f32,
    acc_mid_sq: f32,
    acc_high_sq: f32,
    acc_selected_peak_l: f32,
    acc_selected_peak_r: f32,
    acc_selected_sum_sq: f32,
    acc_pre_peak_l: f32,
    acc_pre_peak_r: f32,
    acc_pre_sum_sq: f32,
    acc_diff_sum_sq: f32,
    acc_pre_valid_frames: usize,
    // Preallocated Main-latency alignment ring (16-sample buckets × 4096 = 65,536 frames)
    delay_ring: Box<[PreMainDelayBucket]>,
    delay_write: usize,
    bucket_cursor: u64,
    selected_valid_from_bucket: u64,
    bucket_frames: usize,
    bucket_cur: PreMainDelayBucket,
    unselected_active_hold: usize,
    selected_active_hold: usize,
    // Decimated stereo vectorscope ring
    scope: Box<[[f32; 2]; MAIN_STEREO_SCOPE_POINTS]>,
    scope_write: usize,
    scope_len: usize,
    scope_phase: usize,
    // Smoothed stereo correlation / balance / peak followers
    corr_lr: f32,
    corr_ll: f32,
    corr_rr: f32,
    peak_l: f32,
    peak_r: f32,
    corr_alpha: f32,
    peak_decay_per_sample: f32,
    lufs: ShortTermLufsMeter,
    generation: Option<u64>,
}

pub(in super::super) struct InsightBlock<'a> {
    pub(in super::super) generation: u64,
    pub(in super::super) samples: &'a [Frame],
    pub(in super::super) layer_count: usize,
    pub(in super::super) frames: usize,
    pub(in super::super) layer_stride: usize,
    pub(in super::super) pre_main: Option<&'a [Frame]>,
    pub(in super::super) main_latency_frames: u32,
}

impl MainInsightAnalyzer {
    pub(in super::super) fn new(rate: u32) -> Result<Self, SpectrumWorkerError> {
        if !hex_lattice_contract::is_supported_device_sample_rate(rate) {
            return Err(SpectrumWorkerError::InvalidSampleRate(rate));
        }
        let samples_per_column = (rate / MAIN_WAVEFORM_COLUMNS_PER_SEC).max(1) as usize;
        let corr_alpha =
            (-1.0_f64 / (f64::from(rate) * f64::from(CORRELATION_TIME_CONSTANT_SEC))).exp() as f32;
        let peak_decay_per_sample =
            10.0_f64.powf(-f64::from(PEAK_DECAY_PER_SEC_DB) / (20.0 * f64::from(rate))) as f32;
        let columns = try_boxed_array([MainWaveformColumn::default(); MAIN_WAVEFORM_COLUMNS])?;
        let scope = try_boxed_array([[0.0; 2]; MAIN_STEREO_SCOPE_POINTS])?;
        let delay_ring = try_boxed_slice(PreMainDelayBucket::default(), MAIN_DELAY_BUCKETS)?;
        Ok(Self {
            rate,
            samples_per_column,
            crossover: StereoThreeBand::new(rate),
            columns,
            column_write: 0,
            column_len: 0,
            column_cursor: 0,
            acc_frames: 0,
            acc_peak_l: 0.0,
            acc_peak_r: 0.0,
            acc_sum_sq: 0.0,
            acc_low_sq: 0.0,
            acc_mid_sq: 0.0,
            acc_high_sq: 0.0,
            acc_selected_peak_l: 0.0,
            acc_selected_peak_r: 0.0,
            acc_selected_sum_sq: 0.0,
            acc_pre_peak_l: 0.0,
            acc_pre_peak_r: 0.0,
            acc_pre_sum_sq: 0.0,
            acc_diff_sum_sq: 0.0,
            acc_pre_valid_frames: 0,
            delay_ring,
            delay_write: 0,
            bucket_cursor: 0,
            selected_valid_from_bucket: 0,
            bucket_frames: 0,
            bucket_cur: PreMainDelayBucket::default(),
            unselected_active_hold: 0,
            selected_active_hold: 0,
            scope,
            scope_write: 0,
            scope_len: 0,
            scope_phase: 0,
            corr_lr: 0.0,
            corr_ll: 0.0,
            corr_rr: 0.0,
            peak_l: 0.0,
            peak_r: 0.0,
            corr_alpha,
            peak_decay_per_sample,
            lufs: ShortTermLufsMeter::new(rate),
            generation: None,
        })
    }

    pub(in super::super) fn reset(&mut self) {
        self.crossover.reset();
        self.columns.fill(MainWaveformColumn::default());
        self.column_write = 0;
        self.column_len = 0;
        self.column_cursor = 0;
        self.acc_frames = 0;
        self.acc_peak_l = 0.0;
        self.acc_peak_r = 0.0;
        self.acc_sum_sq = 0.0;
        self.acc_low_sq = 0.0;
        self.acc_mid_sq = 0.0;
        self.acc_high_sq = 0.0;
        self.acc_selected_peak_l = 0.0;
        self.acc_selected_peak_r = 0.0;
        self.acc_selected_sum_sq = 0.0;
        self.acc_pre_peak_l = 0.0;
        self.acc_pre_peak_r = 0.0;
        self.acc_pre_sum_sq = 0.0;
        self.acc_diff_sum_sq = 0.0;
        self.acc_pre_valid_frames = 0;
        self.delay_ring.fill(PreMainDelayBucket::default());
        self.delay_write = 0;
        self.bucket_cursor = 0;
        self.selected_valid_from_bucket = 0;
        self.bucket_frames = 0;
        self.bucket_cur = PreMainDelayBucket::default();
        self.unselected_active_hold = 0;
        self.selected_active_hold = 0;
        self.scope.fill([0.0; 2]);
        self.scope_write = 0;
        self.scope_len = 0;
        self.scope_phase = 0;
        self.corr_lr = 0.0;
        self.corr_ll = 0.0;
        self.corr_rr = 0.0;
        self.peak_l = 0.0;
        self.peak_r = 0.0;
        self.lufs.reset();
        self.generation = None;
    }

    /// Clear only the selected-track overlay history (e.g. when track selection
    /// changes) while preserving uninterrupted Main scrolling and stereo state.
    pub(in super::super) fn clear_selected(&mut self) {
        for col in self.columns.iter_mut() {
            col.selected_peak_l = 0.0;
            col.selected_peak_r = 0.0;
            col.selected_rms = 0.0;
        }
        self.acc_selected_peak_l = 0.0;
        self.acc_selected_peak_r = 0.0;
        self.acc_selected_sum_sq = 0.0;
        self.acc_diff_sum_sq = 0.0;
        self.selected_valid_from_bucket = self.bucket_cursor;
        self.bucket_cur.sel_peak_l = 0.0;
        self.bucket_cur.sel_peak_r = 0.0;
        self.bucket_cur.sel_sum_sq = 0.0;
        self.bucket_cur.diff_sum_sq = 0.0;
        self.unselected_active_hold = 0;
        self.selected_active_hold = 0;
    }

    /// Ingest one validated Master stereo block (`layer 0`) plus optional
    /// selected-track layers (`1..layer_count`) laid out at `layer * layer_stride`,
    /// along with the optional pre-Main bus sum and Main's serial latency in frames.
    /// Returns `false` and resets state if any sample is non-finite or out of bounds.
    /// Zero allocations.
    pub(in super::super) fn ingest(&mut self, block: InsightBlock<'_>) -> bool {
        let InsightBlock {
            generation,
            samples,
            layer_count,
            frames,
            layer_stride,
            pre_main,
            main_latency_frames,
        } = block;
        let required = layer_count
            .checked_sub(1)
            .and_then(|last| last.checked_mul(layer_stride))
            .and_then(|offset| offset.checked_add(frames));
        if layer_count == 0
            || frames > layer_stride
            || required.is_none_or(|needed| needed > samples.len())
            || pre_main.is_some_and(|slice| slice.len() < frames)
        {
            self.reset();
            return false;
        }
        if self.generation != Some(generation) {
            self.reset();
            self.generation = Some(generation);
        }
        for layer in 0..layer_count {
            let start = layer * layer_stride;
            if samples[start..start + frames]
                .iter()
                .any(|f| !f[0].is_finite() || !f[1].is_finite())
            {
                self.reset();
                return false;
            }
        }
        if let Some(pre) = pre_main
            && pre[..frames]
                .iter()
                .any(|f| !f[0].is_finite() || !f[1].is_finite())
        {
            self.reset();
            return false;
        }
        if !self.lufs.ingest(&samples[..frames]) {
            self.reset();
            return false;
        }
        let delay_buckets = ((main_latency_frames as usize + DELAY_BUCKET_FRAMES / 2)
            / DELAY_BUCKET_FRAMES)
            .min(MAIN_DELAY_BUCKETS - 1);
        let hold_frames = self.rate as usize;
        let one_minus_alpha = 1.0 - self.corr_alpha;
        for frame_idx in 0..frames {
            let [l, r] = samples[frame_idx];
            let abs_l = l.abs();
            let abs_r = r.abs();

            // Peak ballistics
            self.peak_l = (self.peak_l * self.peak_decay_per_sample).max(abs_l);
            self.peak_r = (self.peak_r * self.peak_decay_per_sample).max(abs_r);
            if self.peak_l < DENORMAL_FLUSH {
                self.peak_l = 0.0;
            }
            if self.peak_r < DENORMAL_FLUSH {
                self.peak_r = 0.0;
            }

            // Exponentially weighted L*R, L^2, R^2 for smooth phase correlation & RMS
            let ll = l * l;
            let rr = r * r;
            let lr = l * r;
            self.corr_ll = self.corr_alpha * self.corr_ll + one_minus_alpha * ll;
            self.corr_rr = self.corr_alpha * self.corr_rr + one_minus_alpha * rr;
            self.corr_lr = self.corr_alpha * self.corr_lr + one_minus_alpha * lr;
            if self.corr_ll < DENORMAL_FLUSH {
                self.corr_ll = 0.0;
            }
            if self.corr_rr < DENORMAL_FLUSH {
                self.corr_rr = 0.0;
            }
            if self.corr_lr.abs() < DENORMAL_FLUSH {
                self.corr_lr = 0.0;
            }

            // Decimated vectorscope point ring
            if self.scope_phase == 0 {
                self.scope[self.scope_write] = [l, r];
                self.scope_write = (self.scope_write + 1) & (MAIN_STEREO_SCOPE_POINTS - 1);
                if self.scope_len < MAIN_STEREO_SCOPE_POINTS {
                    self.scope_len += 1;
                }
            }
            self.scope_phase += 1;
            if self.scope_phase >= SCOPE_DECIMATION {
                self.scope_phase = 0;
            }

            // 3-band multiband waveform column accumulator
            let (lo_sq, mi_sq, hi_sq) = self.crossover.process_energy(l, r);
            self.acc_peak_l = self.acc_peak_l.max(abs_l);
            self.acc_peak_r = self.acc_peak_r.max(abs_r);
            self.acc_sum_sq += 0.5 * (ll + rr);
            self.acc_low_sq += 0.5 * lo_sq;
            self.acc_mid_sq += 0.5 * mi_sq;
            self.acc_high_sq += 0.5 * hi_sq;

            // Collect raw selected track(s) and pre-Main frame into 16-sample buckets
            // and align by Main's serial latency so selected audio lines up with Master.
            let mut raw_sel_l = 0.0_f32;
            let mut raw_sel_r = 0.0_f32;
            if layer_count > 1 {
                for layer in 1..layer_count {
                    let s = samples[layer * layer_stride + frame_idx];
                    raw_sel_l += s[0];
                    raw_sel_r += s[1];
                }
                if !raw_sel_l.is_finite() || !raw_sel_r.is_finite() {
                    self.reset();
                    return false;
                }
            }
            let (pre_frame, has_pre) = match pre_main {
                Some(slice) => (slice[frame_idx], true),
                None => ([0.0, 0.0], false),
            };
            self.bucket_cur.sel_peak_l = self.bucket_cur.sel_peak_l.max(raw_sel_l.abs());
            self.bucket_cur.sel_peak_r = self.bucket_cur.sel_peak_r.max(raw_sel_r.abs());
            self.bucket_cur.sel_sum_sq += 0.5 * (raw_sel_l * raw_sel_l + raw_sel_r * raw_sel_r);
            if has_pre {
                self.bucket_cur.pre_peak_l = self.bucket_cur.pre_peak_l.max(pre_frame[0].abs());
                self.bucket_cur.pre_peak_r = self.bucket_cur.pre_peak_r.max(pre_frame[1].abs());
                self.bucket_cur.pre_sum_sq +=
                    0.5 * (pre_frame[0] * pre_frame[0] + pre_frame[1] * pre_frame[1]);
                let diff_l = pre_frame[0] - raw_sel_l;
                let diff_r = pre_frame[1] - raw_sel_r;
                self.bucket_cur.diff_sum_sq += 0.5 * (diff_l * diff_l + diff_r * diff_r);
                self.bucket_cur.pre_valid_frames += 1;
            }
            self.bucket_frames += 1;
            if self.bucket_frames >= DELAY_BUCKET_FRAMES {
                let completed = std::mem::take(&mut self.bucket_cur);
                self.bucket_frames = 0;
                self.delay_ring[self.delay_write] = completed;
                let read_idx =
                    self.delay_write.wrapping_sub(delay_buckets) & (MAIN_DELAY_BUCKETS - 1);
                let aligned = self.delay_ring[read_idx];
                let read_bucket = self.bucket_cursor.saturating_sub(delay_buckets as u64);
                self.delay_write = (self.delay_write + 1) & (MAIN_DELAY_BUCKETS - 1);
                self.bucket_cursor = self.bucket_cursor.saturating_add(1);

                if layer_count > 1 && read_bucket >= self.selected_valid_from_bucket {
                    self.acc_selected_peak_l = self.acc_selected_peak_l.max(aligned.sel_peak_l);
                    self.acc_selected_peak_r = self.acc_selected_peak_r.max(aligned.sel_peak_r);
                    self.acc_selected_sum_sq += aligned.sel_sum_sq;
                    if aligned.pre_valid_frames > 0 {
                        self.acc_pre_valid_frames += aligned.pre_valid_frames as usize;
                        self.acc_pre_peak_l = self.acc_pre_peak_l.max(aligned.pre_peak_l);
                        self.acc_pre_peak_r = self.acc_pre_peak_r.max(aligned.pre_peak_r);
                        self.acc_pre_sum_sq += aligned.pre_sum_sq;
                        self.acc_diff_sum_sq += aligned.diff_sum_sq;
                        if aligned.diff_sum_sq > 1.0e-12 {
                            self.unselected_active_hold = hold_frames;
                        } else {
                            self.unselected_active_hold = self
                                .unselected_active_hold
                                .saturating_sub(DELAY_BUCKET_FRAMES);
                        }
                        if aligned.sel_sum_sq > 1.0e-12 {
                            self.selected_active_hold = hold_frames;
                        } else {
                            self.selected_active_hold = self
                                .selected_active_hold
                                .saturating_sub(DELAY_BUCKET_FRAMES);
                        }
                    }
                }
            }
            self.acc_frames += 1;

            if self.acc_frames >= self.samples_per_column {
                let inv = 1.0 / self.acc_frames as f32;
                let rms = (self.acc_sum_sq * inv).sqrt();
                let raw_sel_rms = (self.acc_selected_sum_sq * inv).sqrt();
                let (selected_peak_l, selected_peak_r, selected_rms) = if layer_count <= 1 {
                    (0.0, 0.0, 0.0)
                } else if self.acc_pre_valid_frames == 0 {
                    (
                        self.acc_selected_peak_l,
                        self.acc_selected_peak_r,
                        raw_sel_rms,
                    )
                } else {
                    let pre_inv = 1.0 / self.acc_pre_valid_frames as f32;
                    let pre_rms = (self.acc_pre_sum_sq * pre_inv).sqrt();
                    let diff_rms = (self.acc_diff_sum_sq * pre_inv).sqrt();
                    let sole_contributor = (raw_sel_rms > 1.0e-6
                        && diff_rms <= raw_sel_rms * 1.0e-3)
                        || (self.unselected_active_hold == 0 && self.selected_active_hold > 0);
                    if sole_contributor {
                        (self.acc_peak_l, self.acc_peak_r, rms)
                    } else {
                        let gain_rms = if pre_rms > 1.0e-5 {
                            (rms / pre_rms).clamp(0.0, 16.0)
                        } else {
                            0.0
                        };
                        let gain_l = if self.acc_pre_peak_l > 1.0e-5
                            && self.acc_pre_peak_l >= self.acc_selected_peak_l * 0.25
                        {
                            (self.acc_peak_l / self.acc_pre_peak_l).clamp(0.0, 16.0)
                        } else {
                            gain_rms
                        };
                        let gain_r = if self.acc_pre_peak_r > 1.0e-5
                            && self.acc_pre_peak_r >= self.acc_selected_peak_r * 0.25
                        {
                            (self.acc_peak_r / self.acc_pre_peak_r).clamp(0.0, 16.0)
                        } else {
                            gain_rms
                        };
                        (
                            self.acc_selected_peak_l * gain_l,
                            self.acc_selected_peak_r * gain_r,
                            raw_sel_rms * gain_rms,
                        )
                    }
                };
                let col = MainWaveformColumn {
                    peak_l: self.acc_peak_l,
                    peak_r: self.acc_peak_r,
                    rms,
                    low: (self.acc_low_sq * inv).sqrt(),
                    mid: (self.acc_mid_sq * inv).sqrt(),
                    high: (self.acc_high_sq * inv).sqrt(),
                    selected_peak_l,
                    selected_peak_r,
                    selected_rms,
                };
                self.columns[self.column_write] = col;
                self.column_write = (self.column_write + 1) & (MAIN_WAVEFORM_COLUMNS - 1);
                if self.column_len < MAIN_WAVEFORM_COLUMNS {
                    self.column_len += 1;
                }
                self.column_cursor = self.column_cursor.saturating_add(1);
                self.acc_frames = 0;
                self.acc_peak_l = 0.0;
                self.acc_peak_r = 0.0;
                self.acc_sum_sq = 0.0;
                self.acc_low_sq = 0.0;
                self.acc_mid_sq = 0.0;
                self.acc_high_sq = 0.0;
                self.acc_selected_peak_l = 0.0;
                self.acc_selected_peak_r = 0.0;
                self.acc_selected_sum_sq = 0.0;
                self.acc_pre_peak_l = 0.0;
                self.acc_pre_peak_r = 0.0;
                self.acc_pre_sum_sq = 0.0;
                self.acc_diff_sum_sq = 0.0;
                self.acc_pre_valid_frames = 0;
            }
        }
        true
    }

    pub(in super::super) fn snapshot(&self) -> MainInsight {
        let mut waveform = [MainWaveformColumn::default(); MAIN_WAVEFORM_COLUMNS];
        let wlen = self.column_len.min(MAIN_WAVEFORM_COLUMNS);
        if wlen > 0 {
            let start = (self.column_write + MAIN_WAVEFORM_COLUMNS - wlen) % MAIN_WAVEFORM_COLUMNS;
            let first = (MAIN_WAVEFORM_COLUMNS - start).min(wlen);
            waveform[..first].copy_from_slice(&self.columns[start..start + first]);
            if first < wlen {
                waveform[first..wlen].copy_from_slice(&self.columns[..wlen - first]);
            }
        }
        let mut scope_points = [[0.0; 2]; MAIN_STEREO_SCOPE_POINTS];
        let slen = self.scope_len.min(MAIN_STEREO_SCOPE_POINTS);
        if slen > 0 {
            let start =
                (self.scope_write + MAIN_STEREO_SCOPE_POINTS - slen) % MAIN_STEREO_SCOPE_POINTS;
            let first = (MAIN_STEREO_SCOPE_POINTS - start).min(slen);
            scope_points[..first].copy_from_slice(&self.scope[start..start + first]);
            if first < slen {
                scope_points[first..slen].copy_from_slice(&self.scope[..slen - first]);
            }
        }
        let rms_l = self.corr_ll.max(0.0).sqrt();
        let rms_r = self.corr_rr.max(0.0).sqrt();
        let denom = (self.corr_ll * self.corr_rr).sqrt();
        let correlation = if denom > 1.0e-10 {
            (self.corr_lr / denom).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let rms_sum = rms_l + rms_r;
        let balance = if rms_sum > 1.0e-5 {
            ((rms_r - rms_l) / rms_sum).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let sub_column_phase = if self.samples_per_column > 0 {
            (self.acc_frames as f32 / self.samples_per_column as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        MainInsight {
            sample_rate_hz: self.rate,
            waveform,
            waveform_len: wlen as u16,
            column_cursor: self.column_cursor,
            sub_column_phase,
            scope_points,
            scope_len: slen as u16,
            correlation,
            balance,
            peak_l: self.peak_l,
            peak_r: self.peak_r,
            rms_l,
            rms_r,
            short_term_lufs: self.lufs.short_term_lufs(),
        }
    }

    pub(in super::super) fn heap_bytes(&self) -> Option<usize> {
        let Self {
            columns,
            scope,
            rate: _,
            samples_per_column: _,
            crossover: _,
            column_write: _,
            column_len: _,
            column_cursor: _,
            acc_frames: _,
            acc_peak_l: _,
            acc_peak_r: _,
            acc_sum_sq: _,
            acc_low_sq: _,
            acc_mid_sq: _,
            acc_high_sq: _,
            acc_selected_peak_l: _,
            acc_selected_peak_r: _,
            acc_selected_sum_sq: _,
            acc_pre_peak_l: _,
            acc_pre_peak_r: _,
            acc_pre_sum_sq: _,
            acc_diff_sum_sq: _,
            acc_pre_valid_frames: _,
            delay_ring,
            delay_write: _,
            bucket_cursor: _,
            selected_valid_from_bucket: _,
            bucket_frames: _,
            bucket_cur: _,
            unselected_active_hold: _,
            selected_active_hold: _,
            scope_write: _,
            scope_len: _,
            scope_phase: _,
            corr_lr: _,
            corr_ll: _,
            corr_rr: _,
            peak_l: _,
            peak_r: _,
            corr_alpha: _,
            peak_decay_per_sample: _,
            lufs: _,
            generation: _,
        } = self;
        std::mem::size_of_val(columns.as_ref())
            .checked_add(std::mem::size_of_val(scope.as_ref()))?
            .checked_add(std::mem::size_of_val(delay_ring.as_ref()))
    }

    pub(in super::super) fn heap_storage_quote() -> Option<usize> {
        std::mem::size_of::<[MainWaveformColumn; MAIN_WAVEFORM_COLUMNS]>()
            .checked_add(std::mem::size_of::<[[f32; 2]; MAIN_STEREO_SCOPE_POINTS]>())?
            .checked_add(MAIN_DELAY_BUCKETS.checked_mul(std::mem::size_of::<PreMainDelayBucket>())?)
    }
}

fn try_boxed_slice<T: Copy>(value: T, len: usize) -> Result<Box<[T]>, SpectrumWorkerError> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(len)
        .map_err(|_| SpectrumWorkerError::Allocation)?;
    vec.resize(len, value);
    Ok(vec.into_boxed_slice())
}

fn try_boxed_array<T: Copy, const N: usize>(
    value: [T; N],
) -> Result<Box<[T; N]>, SpectrumWorkerError> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(N)
        .map_err(|_| SpectrumWorkerError::Allocation)?;
    vec.extend_from_slice(&value);
    vec.into_boxed_slice()
        .try_into()
        .map_err(|_| SpectrumWorkerError::Allocation)
}
