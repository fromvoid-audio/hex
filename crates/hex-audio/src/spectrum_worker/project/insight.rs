//! Off-callback Main-output multiband waveform history and stereo field analysis.
//!
//! Runs exclusively inside `ProjectWorker` on the already-captured contiguous
//! Master stereo (`[L, R]`) stream, keeping the audio callback untouched and
//! allocation-free. All ring buffers are fixed-size and preallocated at worker
//! construction so `ingest` performs zero heap allocations.

use super::super::SpectrumWorkerError;
use hex_engine::Frame;

/// Rolling multiband waveform history capacity (~4.27 s at 120 columns/sec).
pub const MAIN_WAVEFORM_COLUMNS: usize = 512;
/// Target scrolling column cadence in columns per second (independent of sample rate).
pub const MAIN_WAVEFORM_COLUMNS_PER_SEC: u32 = 120;
/// Number of recent L/R sample pairs published for the compact stereometer scope.
pub const MAIN_STEREO_SCOPE_POINTS: usize = 256;

const LOW_CROSSOVER_HZ: f32 = 250.0;
const HIGH_CROSSOVER_HZ: f32 = 2_500.0;
/// Decimate stereo scope input so 256 points span ~1024 samples (~21 ms at 48 kHz).
const SCOPE_DECIMATION: usize = 4;
const CORRELATION_TIME_CONSTANT_SEC: f32 = 0.14;
const PEAK_DECAY_PER_SEC_DB: f32 = 24.0;
const DENORMAL_FLUSH: f32 = 1.0e-20;
/// 16-sample sub-column buckets (0.33 ms at 48 kHz) × 4096 entries cover the
/// engine's entire `65_536`-frame maximum compensation latency in 128 KiB.
const DELAY_BUCKET_FRAMES: usize = 16;
const MAIN_DELAY_BUCKETS: usize = 4_096;

#[derive(Clone, Copy, Debug, Default)]
struct PreMainDelayBucket {
    pre_peak_l: f32,
    pre_peak_r: f32,
    pre_sum_sq: f32,
    sel_peak_l: f32,
    sel_peak_r: f32,
    sel_sum_sq: f32,
    diff_sum_sq: f32,
    /// Number of valid pre-Main frames in this bucket (`0..=DELAY_BUCKET_FRAMES`).
    pre_valid_frames: u32,
}

/// One time-slice of Main stereo amplitude and 3-band spectral energy.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MainWaveformColumn {
    /// Linear peak magnitude of the left channel in this slice (`>= 0`).
    pub peak_l: f32,
    /// Linear peak magnitude of the right channel in this slice (`>= 0`).
    pub peak_r: f32,
    /// Combined stereo RMS magnitude in this slice (`>= 0`).
    pub rms: f32,
    /// Low-band (`< 250 Hz`) stereo RMS energy (`>= 0`).
    pub low: f32,
    /// Mid-band (`250 Hz – 2.5 kHz`) stereo RMS energy (`>= 0`).
    pub mid: f32,
    /// High-band (`> 2.5 kHz`) stereo RMS energy (`>= 0`).
    pub high: f32,
    /// Combined linear peak magnitude of selected track(s) left channel (`>= 0`).
    pub selected_peak_l: f32,
    /// Combined linear peak magnitude of selected track(s) right channel (`>= 0`).
    pub selected_peak_r: f32,
    /// Combined stereo RMS magnitude of selected track(s) (`>= 0`).
    pub selected_rms: f32,
}

/// Published snapshot of Main multiband waveform history and stereo metering.
#[derive(Clone, Debug, PartialEq)]
pub struct MainInsight {
    pub sample_rate_hz: u32,
    /// Chronological rolling columns (indices `..waveform_len as usize`, oldest -> newest).
    pub waveform: [MainWaveformColumn; MAIN_WAVEFORM_COLUMNS],
    /// Number of valid columns currently in `waveform` (`0..=MAIN_WAVEFORM_COLUMNS`).
    pub waveform_len: u16,
    /// Monotonic count of committed columns since analyzer reset, anchoring
    /// scrolling groups in world-space so peaks never shimmer across buckets.
    pub column_cursor: u64,
    /// Fractional progress (`0.0..1.0`) into the next uncommitted column for
    /// continuous sub-pixel horizontal scrolling.
    pub sub_column_phase: f32,
    /// Recent Main stereo `[L, R]` pairs for the goniometer/stereometer (`..scope_len as usize`).
    pub scope_points: [[f32; 2]; MAIN_STEREO_SCOPE_POINTS],
    /// Number of valid pairs currently in `scope_points` (`0..=MAIN_STEREO_SCOPE_POINTS`).
    pub scope_len: u16,
    /// Smoothed L/R phase correlation in `-1.0..=1.0` (`0.0` when silent).
    pub correlation: f32,
    /// Smoothed stereo L/R balance in `-1.0..=1.0` (`-1` = left, `+1` = right, `0` = center).
    pub balance: f32,
    /// Ballistic linear peak magnitude of left channel (`>= 0`).
    pub peak_l: f32,
    /// Ballistic linear peak magnitude of right channel (`>= 0`).
    pub peak_r: f32,
    /// Smoothed linear RMS magnitude of left channel (`>= 0`).
    pub rms_l: f32,
    /// Smoothed linear RMS magnitude of right channel (`>= 0`).
    pub rms_r: f32,
}

impl Default for MainInsight {
    fn default() -> Self {
        Self {
            sample_rate_hz: 48_000,
            waveform: [MainWaveformColumn::default(); MAIN_WAVEFORM_COLUMNS],
            waveform_len: 0,
            column_cursor: 0,
            sub_column_phase: 0.0,
            scope_points: [[0.0; 2]; MAIN_STEREO_SCOPE_POINTS],
            scope_len: 0,
            correlation: 0.0,
            balance: 0.0,
            peak_l: 0.0,
            peak_r: 0.0,
            rms_l: 0.0,
            rms_r: 0.0,
        }
    }
}

impl MainInsight {
    pub fn waveform_columns(&self) -> &[MainWaveformColumn] {
        let len = usize::from(self.waveform_len).min(MAIN_WAVEFORM_COLUMNS);
        &self.waveform[..len]
    }

    pub fn scope(&self) -> &[[f32; 2]] {
        let len = usize::from(self.scope_len).min(MAIN_STEREO_SCOPE_POINTS);
        &self.scope_points[..len]
    }
}

/// 2-pole Butterworth TPT state-variable low-pass filter (zero-delay feedback).
#[derive(Clone, Copy, Debug)]
struct SvfLowpass {
    a1: f32,
    a2: f32,
    a3: f32,
    ic1: f32,
    ic2: f32,
}

impl SvfLowpass {
    fn new(cutoff_hz: f32, sample_rate: u32) -> Self {
        let fs = (sample_rate.max(8_000)) as f32;
        let fc = cutoff_hz.clamp(10.0, fs * 0.42);
        let g = (std::f32::consts::PI * fc / fs).tan();
        let k = std::f32::consts::SQRT_2;
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        Self {
            a1,
            a2,
            a3,
            ic1: 0.0,
            ic2: 0.0,
        }
    }

    fn reset(&mut self) {
        self.ic1 = 0.0;
        self.ic2 = 0.0;
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let v3 = x - self.ic2;
        let v1 = self.a1 * self.ic1 + self.a2 * v3;
        let v2 = self.ic2 + self.a2 * self.ic1 + self.a3 * v3;
        let ic1 = 2.0 * v1 - self.ic1;
        let ic2 = 2.0 * v2 - self.ic2;
        self.ic1 = if ic1.abs() < DENORMAL_FLUSH || !ic1.is_finite() {
            0.0
        } else {
            ic1
        };
        self.ic2 = if ic2.abs() < DENORMAL_FLUSH || !ic2.is_finite() {
            0.0
        } else {
            ic2
        };
        if v2.is_finite() { v2 } else { 0.0 }
    }
}

/// Complementary 3-band crossover (`low + mid + high == x`) for one stereo pair.
#[derive(Clone, Copy, Debug)]
struct StereoThreeBand {
    low_l: SvfLowpass,
    low_r: SvfLowpass,
    mid_l: SvfLowpass,
    mid_r: SvfLowpass,
}

impl StereoThreeBand {
    fn new(sample_rate: u32) -> Self {
        Self {
            low_l: SvfLowpass::new(LOW_CROSSOVER_HZ, sample_rate),
            low_r: SvfLowpass::new(LOW_CROSSOVER_HZ, sample_rate),
            mid_l: SvfLowpass::new(HIGH_CROSSOVER_HZ, sample_rate),
            mid_r: SvfLowpass::new(HIGH_CROSSOVER_HZ, sample_rate),
        }
    }

    fn reset(&mut self) {
        self.low_l.reset();
        self.low_r.reset();
        self.mid_l.reset();
        self.mid_r.reset();
    }

    /// Returns `(low_sq, mid_sq, high_sq)` summed across L and R so anti-phase
    /// stereo content preserves accurate spectral energy.
    #[inline]
    fn process_energy(&mut self, l: f32, r: f32) -> (f32, f32, f32) {
        let lo_l = self.low_l.process(l);
        let lo_r = self.low_r.process(r);
        let hi250_l = l - lo_l;
        let hi250_r = r - lo_r;
        let mi_l = self.mid_l.process(hi250_l);
        let mi_r = self.mid_r.process(hi250_r);
        let hi_l = hi250_l - mi_l;
        let hi_r = hi250_r - mi_r;
        (
            lo_l * lo_l + lo_r * lo_r,
            mi_l * mi_l + mi_r * mi_r,
            hi_l * hi_l + hi_r * hi_r,
        )
    }
}

/// Preallocated worker-side analyzer for Main multiband waveform + stereometer.
pub(super) struct MainInsightAnalyzer {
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
    generation: Option<u64>,
}

pub(super) struct InsightBlock<'a> {
    pub(super) generation: u64,
    pub(super) samples: &'a [Frame],
    pub(super) layer_count: usize,
    pub(super) frames: usize,
    pub(super) layer_stride: usize,
    pub(super) pre_main: Option<&'a [Frame]>,
    pub(super) main_latency_frames: u32,
}

impl MainInsightAnalyzer {
    pub(super) fn new(rate: u32) -> Result<Self, SpectrumWorkerError> {
        if !(8_000..=192_000).contains(&rate) {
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
            generation: None,
        })
    }

    pub(super) fn reset(&mut self) {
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
        self.generation = None;
    }

    /// Clear only the selected-track overlay history (e.g. when track selection
    /// changes) while preserving uninterrupted Main scrolling and stereo state.
    pub(super) fn clear_selected(&mut self) {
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
    pub(super) fn ingest(&mut self, block: InsightBlock<'_>) -> bool {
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

    pub(super) fn snapshot(&self) -> MainInsight {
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
        }
    }

    pub(super) fn heap_bytes(&self) -> Option<usize> {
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
            generation: _,
        } = self;
        std::mem::size_of_val(columns.as_ref())
            .checked_add(std::mem::size_of_val(scope.as_ref()))?
            .checked_add(std::mem::size_of_val(delay_ring.as_ref()))
    }

    pub(super) fn heap_storage_quote() -> Option<usize> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_block(
        rate: u32,
        freq_hz: f32,
        start: usize,
        len: usize,
        l_gain: f32,
        r_gain: f32,
    ) -> Vec<Frame> {
        (0..len)
            .map(|i| {
                let phase = std::f32::consts::TAU * freq_hz * (start + i) as f32 / rate as f32;
                let s = phase.sin();
                [s * l_gain, s * r_gain]
            })
            .collect()
    }

    fn ingest_master(analyzer: &mut MainInsightAnalyzer, generation: u64, block: &[Frame]) -> bool {
        analyzer.ingest(InsightBlock {
            generation,
            samples: block,
            layer_count: 1,
            frames: block.len(),
            layer_stride: block.len(),
            pre_main: None,
            main_latency_frames: 0,
        })
    }

    #[test]
    fn three_band_crossover_separates_low_mid_and_high_tones() {
        let rate = 48_000;
        for (freq, dominant) in [(60.0, 0), (1_000.0, 1), (7_321.0, 2)] {
            let mut analyzer = MainInsightAnalyzer::new(rate).unwrap();
            let block = sine_block(rate, freq, 0, 4_800, 0.5, 0.5);
            assert!(ingest_master(&mut analyzer, 1, &block));
            let snap = analyzer.snapshot();
            let last = snap.waveform_columns().last().copied().unwrap();
            let bands = [last.low, last.mid, last.high];
            let max_idx = bands
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a.total_cmp(b))
                .unwrap()
                .0;
            assert_eq!(max_idx, dominant, "freq {freq} Hz produced bands {bands:?}");
            assert!((last.peak_l - 0.5).abs() < 0.05);
            assert!((last.peak_r - 0.5).abs() < 0.05);
            assert_eq!(last.selected_peak_l, 0.0);
            assert_eq!(last.selected_peak_r, 0.0);
            assert_eq!(last.selected_rms, 0.0);
        }
    }

    #[test]
    fn stereo_correlation_and_balance_distinguish_mono_antiphase_and_panned() {
        let rate = 48_000;
        let len = 12_000; // 250 ms
        // Mono in-phase -> correlation ~ +1.0, balance ~ 0.0
        let mut mono = MainInsightAnalyzer::new(rate).unwrap();
        ingest_master(&mut mono, 1, &sine_block(rate, 440.0, 0, len, 0.5, 0.5));
        let s = mono.snapshot();
        assert!(s.correlation > 0.98, "mono corr={}", s.correlation);
        assert!(s.balance.abs() < 0.02, "mono bal={}", s.balance);
        assert_eq!(s.scope().len(), MAIN_STEREO_SCOPE_POINTS);

        // Anti-phase -> correlation ~ -1.0, balance ~ 0.0, retains band energy
        let mut anti = MainInsightAnalyzer::new(rate).unwrap();
        ingest_master(&mut anti, 1, &sine_block(rate, 1_000.0, 0, len, 0.5, -0.5));
        let s = anti.snapshot();
        assert!(s.correlation < -0.98, "anti corr={}", s.correlation);
        assert!(s.waveform_columns().last().unwrap().mid > 0.2);

        // Hard left -> balance ~ -1.0, peak_l > 0, peak_r == 0
        let mut left = MainInsightAnalyzer::new(rate).unwrap();
        ingest_master(&mut left, 1, &sine_block(rate, 440.0, 0, len, 0.6, 0.0));
        let s = left.snapshot();
        assert!(s.balance < -0.98, "left bal={}", s.balance);
        assert!(s.peak_l > 0.5 && s.peak_r == 0.0);
    }

    #[test]
    fn nonfinite_input_and_generation_switch_reset_waveform_and_stereo_state() {
        let mut analyzer = MainInsightAnalyzer::new(48_000).unwrap();
        ingest_master(
            &mut analyzer,
            1,
            &sine_block(48_000, 440.0, 0, 2_000, 0.5, 0.5),
        );
        assert!(analyzer.snapshot().waveform_columns().len() > 2);

        // Switching generation clears prior project history
        ingest_master(&mut analyzer, 2, &[[0.0; 2]; 256]);
        assert!(analyzer.snapshot().waveform_columns().is_empty());

        // Non-finite sample resets cleanly
        ingest_master(
            &mut analyzer,
            2,
            &sine_block(48_000, 440.0, 0, 2_000, 0.5, 0.5),
        );
        assert!(!analyzer.snapshot().waveform_columns().is_empty());
        assert!(!ingest_master(&mut analyzer, 2, &[[f32::NAN, 0.0]]));
        let snap = analyzer.snapshot();
        assert!(snap.waveform_columns().is_empty());
        assert!(snap.scope().is_empty());
        assert_eq!(snap.correlation, 0.0);
        assert_eq!(snap.peak_l, 0.0);
    }

    #[test]
    fn selected_layers_sum_into_overlay_and_clear_without_resetting_main_history() {
        let rate = 48_000;
        let stride = 2_000;
        let master = sine_block(rate, 220.0, 0, stride, 0.8, 0.8);
        let track_a = sine_block(rate, 220.0, 0, stride, 0.25, 0.15);
        let track_b = sine_block(rate, 220.0, 0, stride, 0.20, 0.10);
        let mut packed = Vec::with_capacity(stride * 3);
        packed.extend_from_slice(&master);
        packed.extend_from_slice(&track_a);
        packed.extend_from_slice(&track_b);

        let mut analyzer = MainInsightAnalyzer::new(rate).unwrap();
        assert!(analyzer.ingest(InsightBlock {
            generation: 1,
            samples: &packed,
            layer_count: 3,
            frames: stride,
            layer_stride: stride,
            pre_main: None,
            main_latency_frames: 0,
        }));
        let snap = analyzer.snapshot();
        let last = snap.waveform_columns().last().copied().unwrap();
        assert!((last.peak_l - 0.8).abs() < 0.05);
        assert!((last.selected_peak_l - 0.45).abs() < 0.05);
        assert!((last.selected_peak_r - 0.25).abs() < 0.05);
        assert!(last.selected_rms > 0.2);

        // Selection switch clears only the selected overlay while preserving Main columns.
        let before_len = snap.waveform_columns().len();
        let before_cursor = snap.column_cursor;
        analyzer.clear_selected();
        let cleared = analyzer.snapshot();
        assert_eq!(cleared.waveform_columns().len(), before_len);
        assert_eq!(cleared.column_cursor, before_cursor);
        assert!((cleared.waveform_columns().last().unwrap().peak_l - 0.8).abs() < 0.05);
        assert!(
            cleared
                .waveform_columns()
                .iter()
                .all(|c| c.selected_peak_l == 0.0
                    && c.selected_peak_r == 0.0
                    && c.selected_rms == 0.0)
        );

        // Non-finite sample in a selected track layer resets cleanly.
        packed[stride] = [f32::NAN, 0.0];
        assert!(!analyzer.ingest(InsightBlock {
            generation: 1,
            samples: &packed,
            layer_count: 3,
            frames: stride,
            layer_stride: stride,
            pre_main: None,
            main_latency_frames: 0,
        }));
        assert!(analyzer.snapshot().waveform_columns().is_empty());
    }

    #[test]
    fn selected_overlay_accounts_for_main_processing_and_serial_latency() {
        let rate = 48_000;
        let latency = 800usize; // 2 columns of serial Main plugin latency
        let total = 4_000usize;

        // 1. Single playing track through Main (+6 dB gain + 800-sample delay):
        //    Selected waveform must match post-Main waveform identically in both
        //    timing and amplitude (no left-shift, no smaller inner-only shape).
        let mut pre_track = vec![[0.0_f32; 2]; total];
        let burst = sine_block(rate, 220.0, 0, 1_200, 0.35, 0.30);
        pre_track[400..1_600].copy_from_slice(&burst);
        let mut master = vec![[0.0_f32; 2]; total];
        for i in latency..total {
            // Simulate +6 dB Main processing (2.0x gain + soft clip) delayed by `latency`.
            master[i] = [
                (pre_track[i - latency][0] * 2.0).clamp(-0.9, 0.9),
                (pre_track[i - latency][1] * 2.0).clamp(-0.9, 0.9),
            ];
        }
        let mut packed = Vec::with_capacity(total * 2);
        packed.extend_from_slice(&master);
        packed.extend_from_slice(&pre_track);

        let mut solo = MainInsightAnalyzer::new(rate).unwrap();
        assert!(solo.ingest(InsightBlock {
            generation: 1,
            samples: &packed,
            layer_count: 2,
            frames: total,
            layer_stride: total,
            pre_main: Some(&pre_track),
            main_latency_frames: latency as u32,
        }));
        let cols = solo.snapshot();
        for col in cols.waveform_columns() {
            assert_eq!(col.selected_peak_l, col.peak_l);
            assert_eq!(col.selected_peak_r, col.peak_r);
            assert_eq!(col.selected_rms, col.rms);
        }
        // Before latency elapses (columns 0..3), both Master and selected are silent.
        assert_eq!(cols.waveform_columns()[1].selected_peak_l, 0.0);
        // Once the delayed burst arrives, both reach ~0.70 (2x 0.35).
        let peak_col = cols
            .waveform_columns()
            .iter()
            .copied()
            .max_by(|a, b| a.peak_l.total_cmp(&b.peak_l))
            .unwrap();
        assert!((peak_col.selected_peak_l - 0.70).abs() < 0.05);

        // 2. Multi-track mix (selected track = 0.2, unselected track = 0.3) through
        //    Main (+6 dB gain = 2.0x, 800-sample delay):
        //    Selected overlay should reflect 0.2 * 2.0 = 0.4, NOT full master (1.0).
        let sel_track = sine_block(rate, 220.0, 0, total, 0.20, 0.20);
        let other_track = sine_block(rate, 220.0, 0, total, 0.30, 0.30);
        let pre_mix: Vec<Frame> = sel_track
            .iter()
            .zip(&other_track)
            .map(|(a, b)| [a[0] + b[0], a[1] + b[1]])
            .collect();
        let mut mix_master = vec![[0.0_f32; 2]; total];
        for i in latency..total {
            mix_master[i] = [pre_mix[i - latency][0] * 2.0, pre_mix[i - latency][1] * 2.0];
        }
        let mut mix_packed = Vec::with_capacity(total * 2);
        mix_packed.extend_from_slice(&mix_master);
        mix_packed.extend_from_slice(&sel_track);

        let mut mix = MainInsightAnalyzer::new(rate).unwrap();
        assert!(mix.ingest(InsightBlock {
            generation: 1,
            samples: &mix_packed,
            layer_count: 2,
            frames: total,
            layer_stride: total,
            pre_main: Some(&pre_mix),
            main_latency_frames: latency as u32,
        }));
        let last = mix.snapshot().waveform_columns().last().copied().unwrap();
        assert!((last.peak_l - 1.0).abs() < 0.05);
        assert!((last.selected_peak_l - 0.40).abs() < 0.05);
        assert!((last.selected_peak_r - 0.40).abs() < 0.05);
    }
}
